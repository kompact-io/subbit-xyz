//! The secrets `setup` writes: what each file holds now, what the run will do with it, and
//! doing it. Nothing here touches disk but [`Found::read`] and [`KeyPlans::apply`].

use std::path::{Path, PathBuf};

use super::{CLAIM_WALLET, Error, GATE_MAC, PROVIDER, Secret};

/// A secret's file as `setup` found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Missing,
    Key(subbit_core::Secret<[u8; 32]>),
    /// There, but not usable as a key: why.
    Unusable(String),
}

impl Found {
    pub fn read(path: &Path) -> Self {
        if !path.exists() {
            return Found::Missing;
        }
        match subbit_config::key::read(path) {
            Ok(key) => Found::Key(subbit_core::Secret::new(key)),
            Err(e) => Found::Unusable(e.to_string()),
        }
    }
}

/// What to do with a secret's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPlan {
    Keep,
    Generate,
    Import(subbit_core::Secret<[u8; 32]>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Generated,
    Imported,
}

/// What applying a plan does to the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Keep,
    Write(Source),
    /// The file there now moves to `backup` first.
    Replace {
        source: Source,
        backup: PathBuf,
    },
}

/// One secret's plan, resolved: the key it leaves in the file, and how.
#[derive(Debug, Clone)]
pub struct Planned {
    pub secret: Secret,
    pub path: PathBuf,
    pub key: subbit_core::Secret<[u8; 32]>,
    pub action: Action,
    /// Whether the action discards a usable key: the one a skin warns about.
    pub replaces_key: bool,
}

impl Planned {
    /// Generates a [`KeyPlan::Generate`]'s key, in memory. Fails on keeping a file that
    /// holds no key.
    pub fn new(dir: &Path, secret: Secret, found: &Found, plan: KeyPlan) -> Result<Self, Error> {
        let path = dir.join(secret.file);
        let (key, source) = match plan {
            KeyPlan::Keep => match found {
                Found::Key(key) => {
                    return Ok(Self {
                        secret,
                        path,
                        key: *key,
                        action: Action::Keep,
                        replaces_key: false,
                    });
                }
                Found::Missing => return Err(Error::NoKeyToKeep { path }),
                Found::Unusable(why) => return Err(Error::UnusableKey(why.clone())),
            },
            KeyPlan::Generate => (
                subbit_core::Secret::new(subbit_config::key::generate()),
                Source::Generated,
            ),
            KeyPlan::Import(key) => (key, Source::Imported),
        };
        let action = match found {
            Found::Missing => Action::Write(source),
            Found::Key(old) if *old == key => Action::Keep,
            Found::Key(_) | Found::Unusable(_) => Action::Replace {
                source,
                backup: backup_path(&path),
            },
        };
        let replaces_key = matches!(found, Found::Key(old) if *old != key);
        Ok(Self {
            secret,
            path,
            key,
            action,
            replaces_key,
        })
    }

    fn apply(&self) -> Result<(), subbit_config::key::Error> {
        match &self.action {
            Action::Keep => Ok(()),
            Action::Write(_) => subbit_config::key::write(&self.path, self.key.expose()),
            Action::Replace { backup, .. } => {
                subbit_config::key::replace(&self.path, self.key.expose(), backup)
            }
        }
    }
}

/// `<file>.old-<unix secs>`, next to it.
fn backup_path(path: &Path) -> PathBuf {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".old-{secs}"));
    path.with_file_name(name)
}

/// Every secret the base configs refer to, planned.
#[derive(Debug, Clone)]
pub struct KeyPlans {
    pub gate_mac: Planned,
    pub provider: Planned,
    pub claim_wallet: Planned,
}

impl KeyPlans {
    /// The secrets, in the order `setup` asks for them.
    pub const ORDER: [Secret; 3] = [GATE_MAC, PROVIDER, CLAIM_WALLET];

    /// Keeps each key there is, generates each missing one; fails on a file that holds no
    /// key.
    pub fn keep_or_generate(dir: &Path) -> Result<Self, Error> {
        let plan = |secret: Secret| {
            let found = Found::read(&dir.join(secret.file));
            let plan = match found {
                Found::Missing => KeyPlan::Generate,
                _ => KeyPlan::Keep,
            };
            Planned::new(dir, secret, &found, plan)
        };
        Ok(Self {
            gate_mac: plan(GATE_MAC)?,
            provider: plan(PROVIDER)?,
            claim_wallet: plan(CLAIM_WALLET)?,
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = &Planned> {
        [&self.gate_mac, &self.provider, &self.claim_wallet].into_iter()
    }

    /// Writes each key file the plans change, moving any it replaces to its backup.
    pub(super) fn apply(&self) -> Result<(), Error> {
        for planned in self.iter() {
            planned.apply()?;
        }
        Ok(())
    }
}
