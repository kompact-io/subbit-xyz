//! For benches driving the real `subbit-gate` binary as a separate process
//! over HTTP (`firehose.rs`, `stamp_overhead.rs`).

#![allow(dead_code)] // each bench includes this module and uses a different subset

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use subbit_core::{Hash28, Tag, VerifyingKey};
use subbit_gate::{Config, config::IndexSource};
use subbit_index::fake::Fake;
use subbit_l1_dto::Constants;
use subbit_l2_dto::Terms;
use tokio::process::{Child, Command};

/// How often the gate pulls the fake index: short, so `Server::back` returns soon.
const INDEX_POLL: Duration = Duration::from_millis(50);

/// Finds `target/<profile>/<name>` by anchoring on the `target` path
/// component of `current_exe()`: bench/test units sit at varying depths
/// below it (`deps/`, sometimes `build/<pkg>/<hash>/out/`).
pub fn sibling_bin(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    let components: Vec<_> = exe.components().collect();
    let target_idx = components
        .iter()
        .position(|c| c.as_os_str() == "target")
        .expect("current_exe path has no `target` component");
    let dir: PathBuf = components
        .get(..=target_idx + 1)
        .expect("current_exe path has no `<profile>` component after `target`")
        .iter()
        .collect();
    let bin = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        bin.exists(),
        "{name} binary not found at {}; run `cargo build --workspace` first",
        bin.display()
    );
    bin
}

/// On `PermissionDenied` (build tree under a locked-down ancestor dir),
/// falls back to a copy in `scratch_dir`, known traversable.
fn spawn_sibling(name: &str, scratch_dir: &Path, config_path: &Path) -> Child {
    let bin = sibling_bin(name);
    // `FIREHOSE_GATE_LOG=1` keeps the server's tracing output, for profiling.
    let inherit_log = std::env::var("FIREHOSE_GATE_LOG").is_ok_and(|v| v == "1");
    let command = |bin: &Path| {
        // `FIREHOSE_GATE_TASKSET=<cpu list>` pins the server. taskset execs,
        // so the child pid is the gate pid.
        let mut cmd = match std::env::var("FIREHOSE_GATE_TASKSET") {
            Ok(list) if !list.is_empty() => {
                let mut c = Command::new("taskset");
                c.arg("-c").arg(list).arg(bin);
                c
            }
            _ => Command::new(bin),
        };
        cmd.arg("--config")
            .arg(config_path)
            .arg("serve")
            .kill_on_drop(true)
            .stdout(Stdio::null());
        if inherit_log {
            // `main.rs::init_tracing` writes to stderr, not stdout.
            cmd.env("RUST_LOG", "subbit_gate::db=info,spend_diag=info")
                .stderr(Stdio::inherit());
        } else {
            cmd.stderr(Stdio::null());
        }
        cmd.spawn()
    };
    match command(&bin) {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let fallback = scratch_dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            std::fs::copy(&bin, &fallback).expect("copy binary into scratch dir");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod binary copy");
            }
            command(&fallback).expect("spawn binary (scratch-dir copy)")
        }
        Err(e) => panic!("spawn {name}: {e}"),
    }
}

/// A real `subbit-gate serve` on loopback with a fresh db, pulling from an
/// in-process fake index that [`Server::back`] fills.
pub struct Server {
    _child: Child,
    pid: u32,
    _dir: tempfile::TempDir,
    addr: SocketAddr,
    index: Arc<Fake>,
    terms: Terms,
}

impl Server {
    /// For /proc cpu accounting.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub async fn spawn(mut config: Config) -> Self {
        let index = Fake::new();
        let index_addr = index
            .serve("127.0.0.1:0".parse().unwrap())
            .await
            .expect("serve fake index");
        config.index = Some(IndexSource {
            poll_interval: INDEX_POLL,
            ..IndexSource::new(format!("http://{index_addr}"))
        });
        let dir = tempfile::tempdir().expect("tempdir");
        config.db.db_path = dir.path().join("db.redb").to_string_lossy().into_owned();
        let addr: SocketAddr = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        config.listen = addr.to_string();
        let config_path = dir.path().join("config.toml");
        std::fs::write(&config_path, toml::to_string_pretty(&config).unwrap()).unwrap();
        let child = spawn_sibling("subbit-gate", dir.path(), &config_path);

        let client = reqwest::Client::new();
        let ready_url = format!("http://{addr}/v1/a/ious");
        for _ in 0..200 {
            if client.get(&ready_url).send().await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self {
            pid: child.id().expect("child pid"),
            _child: child,
            _dir: dir,
            addr,
            index,
            terms: config.terms,
        }
    }

    /// Waits until the gate has applied them.
    pub async fn back(&self, channels: impl IntoIterator<Item = (VerifyingKey, Tag)>, amount: u64) {
        let point = self.index.open_all(channels.into_iter().map(|(key, tag)| {
            let constants = Constants::new(
                tag,
                self.terms.asset.clone(),
                key,
                Hash28::from([0; 28]),
                self.terms.provider,
                self.terms.close_period,
            );
            (constants, amount, 0)
        }));
        self.index.applied(point).await;
    }
}
