//! The CLI's native I/O: the store file, secrets from stdin, Floe, HTTP.
//! No printing here -- that is `render`'s job alone.

use std::io::IsTerminal;
use std::path::Path;

use serde_json::json;
use subbit_core::Hash28;

use super::render::Render;
use crate::{Ctx, Error};

#[cfg(not(feature = "grpc"))]
pub(super) type Floe = floe_client::http::json::Client;
#[cfg(feature = "grpc")]
pub(super) type Floe = floe_client::grpc::Client;

/// How `ReadTx` calls get concurrent clients: HTTP clients are cheap to clone.
#[cfg(not(feature = "grpc"))]
pub(super) fn fork() -> Option<subbit_index::ingest::Fork<Floe>> {
    Some(Clone::clone)
}

/// The gRPC client cannot be cloned (upstream), so its `ReadTx` calls are sequential.
#[cfg(feature = "grpc")]
pub(super) fn fork() -> Option<subbit_index::ingest::Fork<Floe>> {
    None
}

pub(super) fn load(path: &Path) -> Result<Ctx, Error> {
    if !path.exists() {
        return Ok(Ctx::default());
    }
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

/// Atomic, and owner-only: the store holds signing keys.
pub(super) fn save(ctx: &Ctx, path: &Path) -> Result<(), Error> {
    use std::io::Write;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&tmp)?
        .write_all(serde_json::to_string(ctx)?.as_bytes())?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

/// Where the lineage sync state is kept: next to the store.
pub(super) fn sync_path(store: &Path) -> std::path::PathBuf {
    store.with_extension("sync")
}

/// The saved sync state, empty if none (or unreadable: it is only a cache).
pub(super) fn read_sync(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_default()
}

/// Best effort, atomic: a cache that cannot be written is just a slower
/// next run.
pub(super) fn write_sync(path: &Path, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let tmp = path.with_extension("sync.tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

/// One line from stdin -- how secrets come in.
pub(super) fn read_secret(r: &Render, what: &str) -> Result<String, Error> {
    if std::io::stdin().is_terminal() {
        r.note(format!("{what}:"));
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    match line.trim() {
        "" => Err(Error::Key(format!("no {what} on stdin"))),
        s => Ok(s.to_string()),
    }
}

// --- native I/O -------------------------------------------------------------

pub(super) async fn floe(ctx: &Ctx) -> Result<Floe, Error> {
    Floe::connect(&ctx.config().floe_url)
        .await
        .map_err(|e| Error::Floe(e.to_string()))
}

pub(super) async fn http_get(url: &str) -> Result<String, Error> {
    let http = |e: reqwest::Error| Error::Http(e.to_string());
    reqwest::get(url)
        .await
        .map_err(http)?
        .error_for_status()
        .map_err(http)?
        .text()
        .await
        .map_err(http)
}

/// The embedded wallet wrapped in a `Mule`: what it submits is tracked, and
/// followed to landing under `policy`.
pub(super) async fn submitter(ctx: &Ctx, policy: subbit_wallet::Policy) -> Result<Mule, Error> {
    Ok(subbit_wallet::Mule::new(
        embedded(ctx).await?,
        floe(ctx).await?,
        policy,
        crate::sleep::clock(),
    ))
}

pub(super) type Mule = subbit_wallet::Mule<subbit_wallet::Embedded<Floe>, Floe>;

pub(super) async fn embedded(ctx: &Ctx) -> Result<subbit_wallet::Embedded<Floe>, Error> {
    subbit_wallet::Embedded::from_store(
        &ctx.wallet_export(),
        floe(ctx).await?,
        ctx.config().network_id()?,
    )
    .map_err(|e| Error::Wallet(e.to_string()))
}

/// `--hash`/`--name` pair, or lovelace when neither is given.
pub(super) fn asset_of(
    hash: Option<Hash28>,
    name: Option<String>,
) -> Result<subbit_core::Asset, Error> {
    match (hash, name) {
        (Some(hash), Some(name)) => Ok(subbit_core::Asset::Native {
            hash,
            name: hex::decode(name)?,
        }),
        _ => Ok(subbit_core::Asset::Lovelace),
    }
}

/// Entropy for the engine's constructors -- the host supplies it.
pub(super) fn entropy<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    rand::fill(&mut bytes);
    bytes
}

pub(super) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Label/value rows, so `--json` gets named fields.
pub(super) fn rows<K: ToString, V: ToString>(
    name: &str,
    value: &str,
    it: impl IntoIterator<Item = (K, V)>,
) -> serde_json::Value {
    it.into_iter()
        .map(|(k, v)| json!({ name: k.to_string(), value: v.to_string() }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_roundtrips_and_a_missing_file_is_a_fresh_default() {
        let dir = std::env::temp_dir().join(format!("subbit-console-test-{}", std::process::id()));
        let path = dir.join("store.json");
        let mut ctx = load(&path).unwrap();
        assert!(ctx.keyring_labels().is_empty());
        ctx.keyring_generate("alice".to_string(), false, false, false, entropy())
            .unwrap();
        save(&ctx, &path).unwrap();
        assert_eq!(
            load(&path).unwrap().keyring_labels(),
            vec![&"alice".to_string()]
        );
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(
                &std::fs::metadata(&path).unwrap().permissions()
            ) & 0o777,
            0o600
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
