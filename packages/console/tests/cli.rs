//! Runs the real `subbit-console` binary against a throwaway store. Covers the
//! behaviour a user (or a script using `--json`) depends on: what is printed
//! where, how input is parsed, and that secrets never travel as arguments.
//! Nothing here touches the network.

use std::io::Write;
use std::process::{Command, Output, Stdio};

use serde_json::Value;

struct Sandbox {
    dir: std::path::PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("subbit-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_subbit-console"));
        c.env("SUBBIT_CONSOLE_PATH", self.dir.join("store.json"))
            .env_remove("NO_COLOR")
            .args(args);
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.push("--json");
        serde_json::from_str(&self.ok(&a))
            .unwrap_or_else(|e| panic!("{args:?} gave non-JSON ({e})"))
    }

    fn with_stdin(&self, args: &[&str], input: &str) -> Output {
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// A store with a key that is both consumer and iou, and a manual provider.
    fn staged(&self) {
        self.ok(&["keyring", "generate", "me", "--iou", "--consumer"]);
        self.ok(&[
            "providers",
            "manual",
            "p",
            "https://p.example",
            &"02".repeat(28),
        ]);
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn stdout_is_data_stderr_is_narration() {
    let s = Sandbox::new("streams");
    let out = s.run(&["keyring", "generate", "k"]);
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        stdout.trim().len(),
        64,
        "just the seed on stdout: {stdout:?}"
    );
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("shown once")
    );
}

#[test]
fn every_listing_has_a_json_form() {
    let s = Sandbox::new("json");
    s.staged();
    for cmd in [
        &["keyring", "list"][..],
        &["consumers", "list"],
        &["iou", "list"],
        &["whitelist", "list"],
        &["providers", "list"],
        &["assets", "list"],
        &["queue", "show"],
        &["config", "show"],
        &["wallet", "view"],
    ] {
        s.json(cmd);
    }
    assert_eq!(s.json(&["providers", "list"])[0]["label"], "p");
}

#[test]
fn export_is_always_a_json_document() {
    let s = Sandbox::new("export");
    s.staged();
    let doc: Value =
        serde_json::from_str(&s.ok(&["export"])).expect("export without --json is still JSON");
    assert!(doc["keyring"]["entries"]["me"].is_object());
}

#[test]
fn secrets_come_from_stdin_never_arguments() {
    let s = Sandbox::new("secrets");
    let seed = "07".repeat(32);
    let out = s.with_stdin(&["keyring", "add", "k", "--consumer"], &format!("{seed}\n"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(s.json(&["keyring", "list"]), serde_json::json!(["k"]));
    // The old positional form is gone: a key on the command line is rejected.
    assert!(!s.run(&["keyring", "add", "k2", &seed]).status.success());
    // And empty stdin is an error, not a silent no-op.
    assert!(
        !s.with_stdin(&["keyring", "add", "k3"], "\n")
            .status
            .success()
    );
}

#[test]
fn store_file_is_owner_only() {
    let s = Sandbox::new("perm");
    s.ok(&["keyring", "generate", "k"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(s.dir.join("store.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn tags_are_hex_unless_they_are_not_or_forced() {
    let s = Sandbox::new("tags");
    s.staged();
    let tag_of = |tag: &str| -> (String, String) {
        let v = s.json(&[
            "queue",
            "open",
            "--provider",
            "p",
            "--iou",
            "me",
            "--consumer",
            "me",
            "--tag",
            tag,
            "1000000",
        ]);
        (
            v["tag"].as_str().unwrap().to_string(),
            v["keytag"].as_str().unwrap().to_string(),
        )
    };
    // hex stays hex (shown as hex), plain text is kept as text
    let (shown, key) = tag_of("cafe");
    assert_eq!((shown.as_str(), key.ends_with("cafe")), ("cafe", true));
    assert_eq!(tag_of("my-service").0, "my-service");
    // `@` forces text even for something that parses as hex; `\@` is a literal @
    let (shown, key) = tag_of("@cafe");
    assert_eq!(
        (shown.as_str(), key.ends_with(&hex_of("cafe"))),
        ("cafe", true)
    );
    assert_eq!(tag_of("\\@x").0, "@x");
    // random default is 8 bytes of hex
    let v = s.json(&[
        "queue",
        "open",
        "--provider",
        "p",
        "--iou",
        "me",
        "--consumer",
        "me",
        "1000000",
    ]);
    assert_eq!(v["tag"].as_str().unwrap().len(), 16);
}

fn hex_of(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn tag_display_can_be_flipped_per_channel() {
    let s = Sandbox::new("flip");
    s.staged();
    let v = s.json(&[
        "queue",
        "open",
        "--provider",
        "p",
        "--iou",
        "me",
        "--consumer",
        "me",
        "--tag",
        "my-service",
        "1000000",
    ]);
    let keytag = v["keytag"].as_str().unwrap();
    assert_eq!(
        s.json(&["queue", "show"])["open_rows"][0]["tag_text"],
        "my-service"
    );
    s.ok(&["tag", keytag, "off"]);
    assert_eq!(
        s.json(&["queue", "show"])["open_rows"][0]["tag_text"],
        hex_of("my-service")
    );
}

#[test]
fn amounts_take_base_units_or_the_symbol_and_refuse_ambiguity() {
    let s = Sandbox::new("amounts");
    s.staged();
    let open = |amount: &str| {
        s.run(&[
            "queue",
            "open",
            "--provider",
            "p",
            "--iou",
            "me",
            "--consumer",
            "me",
            "--json",
            amount,
        ])
    };
    assert!(open("5000000").status.success());
    assert!(open("5 ₳").status.success());
    let rows = s.json(&["queue", "show"]);
    assert_eq!(rows["open_rows"].as_array().unwrap().len(), 2);
    assert_eq!(rows["open_rows"][0]["amount_text"], "5 ₳");
    assert_eq!(rows["open_rows"][1]["amount_text"], "5 ₳");
    let bad = open("5.5");
    assert!(!bad.status.success());
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("symbol"),
        "{}",
        String::from_utf8_lossy(&bad.stderr)
    );
}

#[test]
fn asset_classes_change_how_amounts_read() {
    let s = Sandbox::new("assets");
    s.staged();
    s.ok(&["assets", "add", "ada", "6"]);
    s.ok(&[
        "queue",
        "open",
        "--provider",
        "p",
        "--iou",
        "me",
        "--consumer",
        "me",
        "2 ada",
    ]);
    assert_eq!(
        s.json(&["queue", "show"])["open_rows"][0]["amount_text"],
        "2 ada"
    );
    assert!(
        !s.run(&["assets", "add", "bad symbol", "2"])
            .status
            .success()
    );
    assert!(
        !s.run(&["assets", "add", "x", "2", "--hash", &"01".repeat(28)])
            .status
            .success(),
        "--hash needs --name"
    );
}

#[test]
fn provider_actions_are_off_until_provider_mode_is_on() {
    let s = Sandbox::new("mode");
    let sig = "00".repeat(64);
    let off = s.run(&["queue", "claim", "k", "1", &sig, "--json"]);
    assert!(!off.status.success());
    assert!(String::from_utf8_lossy(&off.stderr).contains("provider mode is off"));
    s.ok(&["config", "provider-mode", "on"]);
    let on = s.json(&["queue", "claim", "k", "1", &sig]);
    assert!(
        on[0]["error"]
            .as_str()
            .unwrap()
            .contains("isn't a locally-known channel")
    );
}

#[test]
fn errors_are_json_on_stderr_under_json_and_exit_nonzero() {
    let s = Sandbox::new("errors");
    let out = s.run(&["queue", "close", "nope", "--json"]);
    assert!(!out.status.success());
    let err: Value = serde_json::from_slice(&out.stderr).expect("a JSON error");
    assert!(err["error"].is_string());
    assert!(out.stdout.is_empty());
}

#[test]
fn queued_open_can_be_dropped_and_cleared() {
    let s = Sandbox::new("drop");
    s.staged();
    let keytag = s.json(&[
        "queue",
        "open",
        "--provider",
        "p",
        "--iou",
        "me",
        "--consumer",
        "me",
        "1000000",
    ])["keytag"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(s.json(&["queue", "drop-open", &keytag])["removed"], true);
    assert_eq!(s.json(&["queue", "drop-open", &keytag])["removed"], false);
    s.ok(&["queue", "clear"]);
    assert_eq!(s.json(&["queue", "show"])["ready"], false);
}

#[test]
fn delete_wipes_the_store() {
    let s = Sandbox::new("delete");
    s.staged();
    s.ok(&["delete"]);
    assert_eq!(s.json(&["keyring", "list"]), serde_json::json!([]));
}
