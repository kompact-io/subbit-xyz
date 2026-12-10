//! Layered config: one or more TOML files, then env vars under the binary's own prefix.
//! Later wins: each file over the ones before it, env over all files.
//!
//! **File references.** In any layer, a key `<name>_file` (at any depth, including map
//! entries) is read as a path: the file's contents, whitespace trimmed, become the value of
//! `<name>`, and `<name>_file` itself is dropped. A relative path is resolved against the
//! directory of the TOML file that sets it, or against the working directory when it comes
//! from env. This is how secrets are kept out of committed configs:
//!
//! ```toml
//! mac_key_file = "secrets/gate-mac.key"   # next to this TOML; gitignored
//! ```
//!
//! A layer may set `<name>` or `<name>_file`, not both. Across layers, the later one wins
//! as usual, whichever form it takes.

use std::path::{Path, PathBuf};

use figment::providers::{Env, Format, Toml};
use figment::value::{Dict, Map, Value};
use figment::{Figment, Metadata, Profile, Provider};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Marks a key whose value is a path to read the real value from.
pub const FILE_SUFFIX: &str = "_file";

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct Error(Box<figment::Error>);

impl From<figment::Error> for Error {
    fn from(e: figment::Error) -> Self {
        Error(Box::new(e))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sources<'a> {
    /// Merged in order, each over the ones before it. Never empty.
    pub files: Vec<&'a Path>,
    /// The binary's own, e.g. `SUBBIT_GATE_`. Merged last, over every file. Nested keys
    /// use `__` as the separator: `PREFIX_LIMITER__MAX_REQUESTS` -> `limiter.max_requests`.
    pub env_prefix: &'a str,
}

impl<'a> Sources<'a> {
    pub fn new(file: &'a Path, env_prefix: &'a str) -> Self {
        Self {
            files: vec![file],
            env_prefix,
        }
    }

    /// The first file: the one an `init` command writes.
    pub fn first(&self) -> &'a Path {
        self.files[0]
    }

    /// Unextracted, so callers can merge more providers first.
    pub fn figment(&self) -> Figment {
        files(&self.files).merge(FileRefs(Env::prefixed(self.env_prefix).split("__")))
    }

    pub fn load<T: DeserializeOwned>(&self) -> Result<T, Error> {
        Ok(self.figment().extract()?)
    }
}

/// The file layers alone, merged as [`Sources::figment`] merges them: for checking files
/// apart from any env. A missing file is an empty layer; a relative path is taken from the
/// working directory only, not searched for in its parents.
pub fn files<P: AsRef<Path>>(files: &[P]) -> Figment {
    files
        .iter()
        .map(AsRef::as_ref)
        .filter(|file| file.exists())
        .fold(Figment::new(), |f, file| {
            f.merge(FileRefs(Toml::file_exact(file)))
        })
}

/// Wraps one layer, replacing each `<name>_file` key in it with `<name>` = the file's
/// contents. Reports the inner provider's metadata, so errors still name the layer.
struct FileRefs<P>(P);

impl<P: Provider> Provider for FileRefs<P> {
    fn metadata(&self) -> Metadata {
        self.0.metadata()
    }

    fn data(&self) -> figment::Result<Map<Profile, Dict>> {
        let metadata = self.0.metadata();
        let dir = metadata
            .source
            .as_ref()
            .and_then(|s| s.file_path())
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let mut out = Map::new();
        for (profile, dict) in self.0.data()? {
            out.insert(
                profile,
                resolve(dict, dir.as_deref(), "").map_err(figment::Error::from)?,
            );
        }
        Ok(out)
    }

    fn profile(&self) -> Option<Profile> {
        self.0.profile()
    }
}

fn resolve(dict: Dict, dir: Option<&Path>, at: &str) -> Result<Dict, String> {
    let mut out = Dict::new();
    let mut refs = Vec::new();
    for (key, value) in dict {
        match key.strip_suffix(FILE_SUFFIX) {
            Some(name) if !name.is_empty() => refs.push((name.to_string(), key, value)),
            _ => {
                let value = match value {
                    Value::Dict(tag, inner) => {
                        Value::Dict(tag, resolve(inner, dir, &format!("{at}{key}."))?)
                    }
                    other => other,
                };
                out.insert(key, value);
            }
        }
    }
    for (name, key, value) in refs {
        if out.contains_key(&name) {
            return Err(format!("set either `{at}{name}` or `{at}{key}`, not both"));
        }
        let Some(path) = value.as_str() else {
            return Err(format!("`{at}{key}` must be a path"));
        };
        let path = locate(Path::new(path), dir);
        let contents = std::fs::read_to_string(&path)
            .map_err(|e| format!("`{at}{key}`: reading {}: {e}", path.display()))?;
        out.insert(name, Value::from(contents.trim().to_string()));
    }
    Ok(out)
}

fn locate(path: &Path, dir: Option<&Path>) -> PathBuf {
    match dir {
        Some(dir) if path.is_relative() => dir.join(path),
        _ => path.to_path_buf(),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error(transparent)]
    Toml(#[from] toml::ser::Error),
    #[error("`{0}` is not a table")]
    NotATable(String),
}

/// `value` as TOML, with each secret at a dotted `key` written as a file reference,
/// `<key>_file = "<file>"`, in place of its literal, which is dropped since a file may not
/// set both.
pub fn template<T: Serialize>(
    value: &T,
    secrets: &[(&str, &str)],
) -> Result<String, TemplateError> {
    let mut root = toml::Table::try_from(value)?;
    for (key, file) in secrets {
        let mut parts: Vec<&str> = key.split('.').collect();
        let last = parts.pop().unwrap_or_default();
        let mut table = &mut root;
        for (i, part) in parts.iter().enumerate() {
            let entry = table
                .entry(part.to_string())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            table = entry
                .as_table_mut()
                .ok_or_else(|| TemplateError::NotATable(parts[..=i].join(".")))?;
        }
        table.remove(last);
        table.insert(format!("{last}{FILE_SUFFIX}"), toml::Value::from(*file));
    }
    Ok(toml::to_string_pretty(&root)?)
}

/// Secret key files: 32 bytes as lowercase hex and a newline, `0600`, in a `0700` dir.
#[cfg(feature = "keygen")]
pub mod key {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    #[derive(Debug, thiserror::Error)]
    pub enum Error {
        #[error("{0}: {1}")]
        Io(String, std::io::Error),
        #[error("{0}: not 32 bytes of hex")]
        NotAKey(String),
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Outcome {
        Kept,
        Wrote,
    }

    /// The key at `path`, written first as fresh random bytes if there is none.
    pub fn ensure(path: &Path) -> Result<([u8; 32], Outcome), Error> {
        if path.exists() {
            return Ok((read(path)?, Outcome::Kept));
        }
        let key = generate();
        write(path, &key)?;
        Ok((key, Outcome::Wrote))
    }

    pub fn generate() -> [u8; 32] {
        rand::random()
    }

    /// Writes `key` to `path`, which must not exist.
    pub fn write(path: &Path, key: &[u8; 32]) -> Result<(), Error> {
        let io = |e| Error::Io(path.display().to_string(), e);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(io)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(io)?;
        writeln!(file, "{}", hex::encode(key)).map_err(io)
    }

    /// Moves the file at `path` to `backup` (`0600`; must not exist), then writes `key`.
    pub fn replace(path: &Path, key: &[u8; 32], backup: &Path) -> Result<(), Error> {
        let io = |e| Error::Io(backup.display().to_string(), e);
        if backup.exists() {
            return Err(io(std::io::ErrorKind::AlreadyExists.into()));
        }
        std::fs::rename(path, backup).map_err(io)?;
        std::fs::set_permissions(backup, std::fs::Permissions::from_mode(0o600)).map_err(io)?;
        write(path, key)
    }

    /// 32 bytes of hex, as a key file holds them.
    pub fn parse(text: &str) -> Option<[u8; 32]> {
        let mut key = [0; 32];
        hex::decode_to_slice(text.trim(), &mut key).ok()?;
        Some(key)
    }

    pub fn read(path: &Path) -> Result<[u8; 32], Error> {
        let text =
            std::fs::read_to_string(path).map_err(|e| Error::Io(path.display().to_string(), e))?;
        parse(&text).ok_or_else(|| Error::NotAKey(path.display().to_string()))
    }

    #[cfg(test)]
    mod tests {
        use std::os::unix::fs::PermissionsExt;

        use super::*;

        #[test]
        fn replace_backs_up_then_writes() {
            let d = std::env::temp_dir().join(format!("subbit-config-key-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            let (path, backup) = (d.join("secrets/a.key"), d.join("secrets/a.key.old"));
            write(&path, &[1; 32]).unwrap();
            replace(&path, &[2; 32], &backup).unwrap();
            assert_eq!(read(&path).unwrap(), [2; 32]);
            assert_eq!(read(&backup).unwrap(), [1; 32]);
            let mode = std::fs::metadata(&backup).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            assert!(
                replace(&path, &[3; 32], &backup).is_err(),
                "a backup is never overwritten"
            );
            assert_eq!(read(&path).unwrap(), [2; 32]);
        }
    }
}

#[cfg(feature = "clap")]
mod with_clap {
    use std::path::PathBuf;

    use super::Sources;

    /// No baked-in defaults. Consumer decides what "no flag given" resolves to via `into_sources`.
    #[derive(Debug, clap::Args)]
    pub struct ConfigArgs {
        /// TOML config; repeat to layer several, each over the ones before it.
        #[arg(long, global = true)]
        pub config: Vec<PathBuf>,
    }

    impl ConfigArgs {
        /// `default_file` is used only if no `--config` was passed. `env_prefix` is the
        /// binary's own, e.g. `SUBBIT_GATE_`.
        pub fn into_sources<'a>(
            &'a self,
            default_file: &'a std::path::Path,
            env_prefix: &'a str,
        ) -> Sources<'a> {
            let files = match self.config.as_slice() {
                [] => vec![default_file],
                files => files.iter().map(PathBuf::as_path).collect(),
            };
            Sources { files, env_prefix }
        }
    }
}

#[cfg(feature = "clap")]
pub use with_clap::ConfigArgs as Args;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde::Deserialize;

    use super::*;

    /// Set by nothing, so the env layer is empty.
    const ENV: &str = "SUBBIT_CONFIG_TEST_UNSET_";

    #[derive(Debug, Deserialize, PartialEq)]
    struct Cfg {
        key: String,
        #[serde(default)]
        keys: BTreeMap<String, String>,
    }

    /// A fresh dir per test, under the system temp dir.
    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("subbit-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("secrets")).unwrap();
        d
    }

    fn write(path: PathBuf, text: &str) -> PathBuf {
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_file_ref_reads_relative_to_its_toml() {
        let d = dir("relative");
        write(d.join("secrets/a.key"), "  aa\n");
        write(d.join("secrets/p.key"), "pp\n");
        let base = write(
            d.join("base.toml"),
            "key_file = \"secrets/a.key\"\n[keys]\nprovider_file = \"secrets/p.key\"\n",
        );
        let cfg: Cfg = Sources::new(&base, ENV).load().unwrap();
        assert_eq!(cfg.key, "aa");
        assert_eq!(cfg.keys, BTreeMap::from([("provider".into(), "pp".into())]));
    }

    #[test]
    fn a_later_layer_wins_whichever_form() {
        let d = dir("layers");
        write(d.join("secrets/a.key"), "from-file");
        let base = write(d.join("base.toml"), "key = \"literal\"\n");
        let overlay = write(d.join("overlay.toml"), "key_file = \"secrets/a.key\"\n");
        let sources = Sources {
            files: vec![&base, &overlay],
            env_prefix: ENV,
        };
        assert_eq!(sources.load::<Cfg>().unwrap().key, "from-file");

        let sources = Sources {
            files: vec![&overlay, &base],
            env_prefix: ENV,
        };
        assert_eq!(sources.load::<Cfg>().unwrap().key, "literal");
    }

    /// What lets each stack layer add catalog routes over the base's.
    #[test]
    fn layers_merge_a_table_key_by_key() {
        let d = dir("merge");
        let base = write(
            d.join("base.toml"),
            "key = \"k\"\n[keys]\n\"/{*rest}\" = \"base\"\n\"/a\" = \"base\"\n",
        );
        let overlay = write(
            d.join("overlay.toml"),
            "[keys]\n\"/a\" = \"over\"\n\"/b\" = \"over\"\n",
        );
        let sources = Sources {
            files: vec![&base, &overlay],
            env_prefix: ENV,
        };
        let keys = sources.load::<Cfg>().unwrap().keys;
        let want = [("/{*rest}", "base"), ("/a", "over"), ("/b", "over")];
        assert_eq!(keys, want.map(|(k, v)| (k.into(), v.into())).into());
    }

    #[test]
    fn both_forms_in_one_layer_is_an_error() {
        let d = dir("both");
        write(d.join("secrets/a.key"), "x");
        let base = write(
            d.join("base.toml"),
            "key = \"y\"\nkey_file = \"secrets/a.key\"\n",
        );
        let err = Sources::new(&base, ENV)
            .load::<Cfg>()
            .unwrap_err()
            .to_string();
        assert!(err.contains("not both"), "{err}");
    }

    #[test]
    fn a_template_writes_secrets_as_file_refs_that_load() {
        #[derive(serde::Serialize)]
        struct Out {
            key: String,
            keys: BTreeMap<String, String>,
        }
        let d = dir("template");
        write(d.join("secrets/a.key"), "aa");
        write(d.join("secrets/p.key"), "pp");
        let out = Out {
            key: "00".into(),
            keys: BTreeMap::new(),
        };
        let text = template(
            &out,
            &[("key", "secrets/a.key"), ("keys.provider", "secrets/p.key")],
        )
        .unwrap();
        assert!(!text.contains("\"00\""), "{text}");
        let base = write(d.join("base.toml"), &text);
        let cfg: Cfg = Sources::new(&base, ENV).load().unwrap();
        assert_eq!(cfg.key, "aa");
        assert_eq!(cfg.keys, BTreeMap::from([("provider".into(), "pp".into())]));
    }

    #[test]
    fn a_missing_layer_is_empty_and_not_searched_for_in_parents() {
        /// Removes the file it names on drop.
        struct Planted(PathBuf);
        impl Drop for Planted {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let d = dir("missing-layer");
        let base = write(d.join("base.toml"), "key = \"base\"\n");
        let relative = PathBuf::from(format!("subbit-config-test-{}.toml", std::process::id()));
        let cfg: Cfg = files(&[base.clone(), relative.clone()]).extract().unwrap();
        assert_eq!(cfg.key, "base");

        // The same relative name in the cwd's parent: `Toml::file` would load it.
        let cwd = std::env::current_dir().unwrap();
        let planted = Planted(write(
            cwd.parent().unwrap().join(&relative),
            "key = \"parent\"\n",
        ));
        let cfg: Cfg = files(&[base, relative]).extract().unwrap();
        drop(planted);
        assert_eq!(cfg.key, "base");
    }

    #[test]
    fn a_missing_file_names_the_key_and_path() {
        let d = dir("missing");
        let base = write(d.join("base.toml"), "key_file = \"secrets/nope.key\"\n");
        let err = Sources::new(&base, ENV)
            .load::<Cfg>()
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("key_file") && err.contains("nope.key"),
            "{err}"
        );
    }
}
