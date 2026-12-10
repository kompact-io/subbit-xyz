//! `subbit-gate-setup` end to end: a written base passes `check`, and each service loads it
//! with its wiring from env, and only with it.
#![cfg(feature = "setup")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cardano_sdk::Network;
use subbit_core::Duration;
use subbit_gate::setup::{
    self, Action, ClaimConfig, Defaults, Found, IndexConfig, Inputs, KeyPlan, KeyPlans, Offer,
    Plan, Planned, Service, Source,
};

fn inputs(known: &Defaults) -> Inputs {
    let network = known.network();
    Inputs {
        network,
        floe: known.floe(network).unwrap(),
        ref_script_host: known.ref_script_host(),
        change_address: known.change_address(),
        offer: known.offer(),
    }
}

fn setup_defaults(dir: &Path) -> Plan {
    let known = Defaults::load(dir).unwrap();
    let plan = Plan::new(
        dir,
        KeyPlans::keep_or_generate(dir).unwrap(),
        &inputs(&known),
    )
    .unwrap();
    plan.apply().unwrap();
    plan
}

/// Every file under `dir`, with its contents.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(at) = pending.pop() {
        for entry in std::fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => pending.push(path),
                false => {
                    out.insert(path.clone(), std::fs::read(&path).unwrap());
                }
            }
        }
    }
    out
}

fn key_file(dir: &Path, secret: setup::Secret) -> [u8; 32] {
    subbit_config::key::read(&dir.join(secret.file)).unwrap()
}

fn read(dir: &Path, service: Service) -> String {
    std::fs::read_to_string(dir.join(service.file())).unwrap()
}

fn edit(dir: &Path, service: Service, from: &str, to: &str) {
    let text = read(dir, service);
    assert!(text.contains(from), "{text}");
    std::fs::write(dir.join(service.file()), text.replace(from, to)).unwrap();
}

/// A top-level key, ahead of any table.
fn prepend(dir: &Path, service: Service, line: &str) {
    let text = read(dir, service);
    std::fs::write(dir.join(service.file()), format!("{line}\n{text}")).unwrap();
}

fn smoke() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../stack/scenarios/smoke")
}

#[test]
fn a_written_base_checks_alone_and_under_a_scenario() {
    let dir = tempfile::tempdir().unwrap();
    setup_defaults(dir.path());
    let summary = setup::check(dir.path(), &[]).unwrap();
    assert_eq!(summary.network, "preprod");
    assert_eq!(summary.floe, "https://grpc.floe.kompact.io");
    assert_eq!(summary.validator, setup::validator().to_string());
    assert!(summary.secrets[&Service::Index].is_empty());
    assert_eq!(
        summary.secrets[&Service::Gate],
        [dir.path().join("secrets/gate-mac.key")]
    );
    assert_eq!(summary.secrets[&Service::Claim].len(), 2);
    setup::check(dir.path(), &[smoke()]).unwrap();
}

#[test]
fn a_rerun_keeps_keys_and_edits_and_rewrites_identity() {
    let dir = tempfile::tempdir().unwrap();
    setup_defaults(dir.path());
    let provider = setup::check(dir.path(), &[]).unwrap().provider;
    let gate = read(dir.path(), Service::Gate);
    assert!(
        !gate.contains("finality_depth"),
        "a default is not written: {gate}"
    );
    prepend(dir.path(), Service::Gate, "finality_depth = 3");
    edit(
        dir.path(),
        Service::Gate,
        &format!("provider = \"{provider}\""),
        &format!("provider = \"{}\"", "00".repeat(28)),
    );
    prepend(dir.path(), Service::Index, "poll_interval_secs = 5");

    let plan = setup_defaults(dir.path());
    assert!(plan.keys.iter().all(|p| p.action == Action::Keep));
    assert!(read(dir.path(), Service::Gate).contains("finality_depth = 3"));
    assert!(read(dir.path(), Service::Index).contains("poll_interval_secs = 5"));
    assert_eq!(setup::check(dir.path(), &[]).unwrap().provider, provider);
}

#[test]
fn a_rerun_refuses_a_secret_that_is_not_in_its_file() {
    let dir = tempfile::tempdir().unwrap();
    setup_defaults(dir.path());
    edit(
        dir.path(),
        Service::Claim,
        "wallet_key_file = \"secrets/claim-wallet.key\"",
        &format!("wallet_key = \"{}\"", "11".repeat(32)),
    );
    let before = snapshot(dir.path());
    let inputs = Inputs {
        network: Network::PREPROD,
        floe: "http://floe".into(),
        ref_script_host: None,
        change_address: None,
        offer: Offer::default(),
    };
    let keys = KeyPlans::keep_or_generate(dir.path()).unwrap();
    let err = Plan::new(dir.path(), keys, &inputs).unwrap_err();
    assert!(err.to_string().contains("wallet_key"), "{err}");
    assert_eq!(snapshot(dir.path()), before);
}

#[test]
fn planning_touches_nothing_and_defaults_need_no_keys() {
    let dir = tempfile::tempdir().unwrap();
    setup_defaults(dir.path());
    std::fs::remove_dir_all(dir.path().join("secrets")).unwrap();
    edit(
        dir.path(),
        Service::Gate,
        "min_iou_amount = 0",
        "min_iou_amount = 7",
    );
    let before = snapshot(dir.path());

    let known = Defaults::load(dir.path()).unwrap();
    assert_eq!(known.offer().min_iou_amount, 7);
    assert_eq!(known.network(), Network::PREPROD);
    let keys = KeyPlans::keep_or_generate(dir.path()).unwrap();
    assert!(
        keys.iter()
            .all(|p| p.action == Action::Write(Source::Generated))
    );
    let plan = Plan::new(dir.path(), keys, &inputs(&known)).unwrap();
    assert_eq!(snapshot(dir.path()), before);

    plan.apply().unwrap();
    assert_eq!(
        key_file(dir.path(), setup::PROVIDER),
        *plan.keys.provider.key.expose()
    );
    setup::check(dir.path(), &[]).unwrap();
}

#[test]
fn keep_keeps_generate_backs_up_import_writes_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let first = setup_defaults(dir.path());
    let plan = |secret: setup::Secret, plan| {
        let found = Found::read(&dir.path().join(secret.file));
        Planned::new(dir.path(), secret, &found, plan).unwrap()
    };
    let imported = [5; 32];
    let keys = KeyPlans {
        gate_mac: plan(setup::GATE_MAC, KeyPlan::Keep),
        provider: plan(setup::PROVIDER, KeyPlan::Generate),
        claim_wallet: plan(
            setup::CLAIM_WALLET,
            KeyPlan::Import(subbit_core::Secret::new(imported)),
        ),
    };
    assert!(keys.provider.replaces_key && keys.claim_wallet.replaces_key);
    let Action::Replace {
        source: Source::Generated,
        backup,
    } = keys.provider.action.clone()
    else {
        panic!("{:?}", keys.provider.action);
    };
    let known = Defaults::load(dir.path()).unwrap();
    Plan::new(dir.path(), keys.clone(), &inputs(&known))
        .unwrap()
        .apply()
        .unwrap();

    assert_eq!(
        key_file(dir.path(), setup::GATE_MAC),
        *first.keys.gate_mac.key.expose()
    );
    assert_eq!(
        key_file(dir.path(), setup::PROVIDER),
        *keys.provider.key.expose()
    );
    assert_ne!(keys.provider.key, first.keys.provider.key);
    assert_eq!(
        subbit_config::key::read(&backup).unwrap(),
        *first.keys.provider.key.expose()
    );
    assert_eq!(key_file(dir.path(), setup::CLAIM_WALLET), imported);
    let summary = setup::check(dir.path(), &[]).unwrap();
    assert_eq!(
        summary.provider,
        setup::provider_hash(*keys.provider.key.expose()).to_string()
    );
    assert_eq!(
        summary.claim_wallet_address,
        setup::wallet_address(Network::PREPROD, imported).to_string()
    );
}

#[test]
fn importing_the_key_there_is_keeping_it() {
    let dir = tempfile::tempdir().unwrap();
    let first = setup_defaults(dir.path());
    let path = dir.path().join(setup::GATE_MAC.file);
    let found = Found::read(&path);
    let planned = Planned::new(
        dir.path(),
        setup::GATE_MAC,
        &found,
        KeyPlan::Import(first.keys.gate_mac.key),
    )
    .unwrap();
    assert_eq!(planned.action, Action::Keep);
    assert!(!planned.replaces_key);
}

#[test]
fn an_unusable_key_file_cannot_be_kept_and_is_backed_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(setup::GATE_MAC.file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "not a key\n").unwrap();
    let found = Found::read(&path);
    assert!(matches!(found, Found::Unusable(_)), "{found:?}");
    assert!(KeyPlans::keep_or_generate(dir.path()).is_err());
    assert!(Planned::new(dir.path(), setup::GATE_MAC, &found, KeyPlan::Keep).is_err());
    let planned = Planned::new(dir.path(), setup::GATE_MAC, &found, KeyPlan::Generate).unwrap();
    assert!(!planned.replaces_key);
    assert!(matches!(planned.action, Action::Replace { .. }));
}

#[test]
fn the_offer_round_trips_through_gate_toml() {
    let dir = tempfile::tempdir().unwrap();
    setup_defaults(dir.path());
    let offer = Offer {
        close_period: Duration::from_secs(3600),
        confirmation_depth: 5,
        min_iou_amount: 2_000_000,
    };
    let known = Defaults::load(dir.path()).unwrap();
    let plan = Plan::new(
        dir.path(),
        KeyPlans::keep_or_generate(dir.path()).unwrap(),
        &Inputs {
            offer,
            ..inputs(&known)
        },
    )
    .unwrap();
    assert_eq!(
        plan.files
            .iter()
            .map(|f| (f.service, f.change))
            .collect::<Vec<_>>(),
        [
            (Service::Index, setup::Change::Unchanged),
            (Service::Gate, setup::Change::Update),
            (Service::Claim, setup::Change::Unchanged),
        ]
    );
    plan.apply().unwrap();
    assert_eq!(Defaults::load(dir.path()).unwrap().offer(), offer);
    let gate: subbit_gate::Config = Service::Gate
        .load(&[dir.path().join(Service::Gate.file())])
        .unwrap();
    assert_eq!(gate.terms.close_period, offer.close_period);
    assert_eq!(gate.terms.confirmation_depth, 5);
    assert_eq!(gate.terms.min_iou_amount, 2_000_000);
    setup::check(dir.path(), &[]).unwrap();
}

#[test]
fn check_reports_wiring_in_a_file() {
    let dir = tempfile::tempdir().unwrap();
    setup_defaults(dir.path());
    let overlay = tempfile::tempdir().unwrap();
    std::fs::write(
        overlay.path().join("index.toml"),
        "listen = \"0.0.0.0:1\"\n",
    )
    .unwrap();
    std::fs::write(overlay.path().join("gate.toml"), "[db]\ndb_path = \"/x\"\n").unwrap();
    let failures = setup::check(dir.path(), &[overlay.path().to_path_buf()]).unwrap_err();
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert!(failures.iter().any(|f| f.contains("`listen` is wiring")));
    assert!(
        failures
            .iter()
            .any(|f| f.contains("`db.db_path` is wiring"))
    );
}

#[test]
fn check_reports_a_missing_base() {
    let dir = tempfile::tempdir().unwrap();
    let failures = setup::check(dir.path(), &[]).unwrap_err();
    assert!(
        failures.iter().any(|f| f.ends_with("index.toml: missing")),
        "{failures:?}"
    );
}

/// Each service's own loader, its env prefix and the wiring env names of deploy.md.
#[test]
// `Jail`'s closure returns `figment::Result`.
#[allow(clippy::result_large_err)]
fn each_service_loads_its_file_with_wiring_env_and_fails_without_it() {
    let dir = tempfile::tempdir().unwrap();
    setup_defaults(dir.path());
    let path = |service: Service| dir.path().join(service.file());
    let (index, gate, claim) = (
        path(Service::Index),
        path(Service::Gate),
        path(Service::Claim),
    );
    fn sources<'a>(file: &'a Path, prefix: &'a str) -> subbit_config::Sources<'a> {
        subbit_config::Sources {
            files: vec![file],
            env_prefix: prefix,
        }
    }

    figment::Jail::expect_with(|jail| {
        let missing = |e: subbit_config::Error, key: &str| {
            let e = e.to_string();
            assert!(e.contains(key), "{e}");
        };
        missing(
            sources(&index, "SUBBIT_INDEX_")
                .load::<IndexConfig>()
                .unwrap_err(),
            "listen",
        );
        missing(
            sources(&gate, "SUBBIT_GATE_")
                .load::<subbit_gate::Config>()
                .unwrap_err(),
            "`db`",
        );
        missing(
            sources(&claim, "SUBBIT_CLAIM_")
                .load::<ClaimConfig>()
                .unwrap_err(),
            "server_endpoint",
        );

        jail.set_env("SUBBIT_INDEX_LISTEN", "127.0.0.1:1");
        jail.set_env("SUBBIT_INDEX_TELEMETRY__LISTEN", "127.0.0.1:2");
        jail.set_env("SUBBIT_GATE_LISTEN", "127.0.0.1:3");
        jail.set_env("SUBBIT_GATE_METRICS__LISTEN", "127.0.0.1:4");
        jail.set_env("SUBBIT_GATE_INDEX__URL", "http://127.0.0.1:1");
        jail.set_env("SUBBIT_GATE_DB__DB_PATH", "/var/lib/subbit-gate/db.redb");
        jail.set_env(
            "SUBBIT_CLAIM_SERVER_ENDPOINT",
            "http://127.0.0.1:3/v1/a/channels",
        );
        jail.set_env("SUBBIT_CLAIM_TELEMETRY__LISTEN", "127.0.0.1:5");

        let index: IndexConfig = sources(&index, "SUBBIT_INDEX_").load().unwrap();
        index.cardano.check().unwrap();
        assert_eq!(index.listen, "127.0.0.1:1");
        assert_eq!(index.telemetry.unwrap().listen, "127.0.0.1:2");

        let gate: subbit_gate::Config = sources(&gate, "SUBBIT_GATE_").load().unwrap();
        assert_eq!(gate.listen, "127.0.0.1:3");
        assert_eq!(gate.metrics.unwrap().listen, "127.0.0.1:4");
        assert_eq!(gate.index.unwrap().url, "http://127.0.0.1:1");
        assert_eq!(gate.db.db_path, "/var/lib/subbit-gate/db.redb");

        let claim: ClaimConfig = sources(&claim, "SUBBIT_CLAIM_").load().unwrap();
        assert_eq!(
            claim.server_endpoint.as_str(),
            "http://127.0.0.1:3/v1/a/channels"
        );
        assert_eq!(claim.telemetry.unwrap().listen, "127.0.0.1:5");
        Ok(())
    });
}
