//! uPlot for canary's dashboard: fetched once into `<workspace>/.cache/uplot-<ver>/` (not
//! tracked), checked against pinned hashes, and copied beside the binaries on every build.

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::proc::Run;

const VERSION: &str = "1.6.32";
const FILES: [(&str, &str); 2] = [
    (
        "uPlot.iife.min.js",
        "19c8d4c6ad88929a79f4ae49d6f7161566dfd0ba3d15cc495e974f787eb78f1f",
    ),
    (
        "uPlot.min.css",
        "df630c6a8d6f8eeaff264b50f73ce5b114f646ffd9a0bb74f049b0a00135fa04",
    ),
];
/// Beside the canary binary; canary serves it under `/vendor/`.
const DASHBOARD_VENDOR: &str = "dashboard-vendor";

/// Ensures the pinned uPlot is cached, then copies it to `<bin_dir>/dashboard-vendor/`.
pub fn vendor(root: &Path, bin_dir: &Path) -> Result<()> {
    let cache = root.join(".cache").join(format!("uplot-{VERSION}"));
    let cached = FILES.iter().all(|(name, _)| cache.join(name).is_file());
    if cached {
        for (name, sha) in FILES {
            let path = cache.join(name);
            if sha256(&path)? != sha {
                bail!("{} does not match the pinned sha256 {sha}", path.display());
            }
        }
    } else {
        fetch(&cache)?;
    }
    let out = bin_dir.join(DASHBOARD_VENDOR);
    fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
    for (name, _) in FILES {
        let tmp = out.join(format!(".{name}.tmp"));
        fs::copy(cache.join(name), &tmp)
            .with_context(|| format!("copying {name} to {}", out.display()))?;
        fs::rename(&tmp, out.join(name))
            .with_context(|| format!("moving {name} into {}", out.display()))?;
    }
    println!("cargo xtask: uPlot {VERSION} in {}", out.display());
    Ok(())
}

/// Downloads the npm tarball into an empty temp dir, extracts only the two files (nothing in
/// it is ever run), checks both hashes, and only then moves them into `cache`.
fn fetch(cache: &Path) -> Result<()> {
    let parent = cache.parent().expect("cache dir has a parent");
    let tmp = parent.join(format!(".uplot-{VERSION}-{}", std::process::id()));
    if tmp.exists() {
        fs::remove_dir_all(&tmp).with_context(|| format!("removing {}", tmp.display()))?;
    }
    fs::create_dir_all(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    let fetched = fetch_into(&tmp, cache);
    let _ = fs::remove_dir_all(&tmp);
    fetched
}

fn fetch_into(tmp: &Path, cache: &Path) -> Result<()> {
    let url = format!("https://registry.npmjs.org/uplot/-/uplot-{VERSION}.tgz");
    let tgz = tmp.join("uplot.tgz");
    println!("cargo xtask: downloading {url}");
    Command::new("curl")
        .args(["-sSfL", "--proto", "=https", "--max-time", "60", "-o"])
        .arg(&tgz)
        .arg(&url)
        .run()?;
    let mut tar = Command::new("tar");
    tar.arg("-xzf")
        .arg(&tgz)
        .arg("-C")
        .arg(tmp)
        .args(["--no-same-owner", "--no-same-permissions"]);
    for (name, _) in FILES {
        tar.arg(format!("package/dist/{name}"));
    }
    tar.run()?;
    let dist = tmp.join("package").join("dist");
    for (name, sha) in FILES {
        let path = dist.join(name);
        anyhow::ensure!(
            path.is_file() && !path.is_symlink(),
            "{url} has no regular file package/dist/{name}"
        );
        let got = sha256(&path)?;
        if got != sha {
            bail!("uPlot {VERSION} {name} from {url} has sha256 {got}, pinned {sha}");
        }
    }
    fs::create_dir_all(cache).with_context(|| format!("creating {}", cache.display()))?;
    for (name, _) in FILES {
        fs::rename(dist.join(name), cache.join(name))
            .with_context(|| format!("moving {name} into {}", cache.display()))?;
    }
    println!("cargo xtask: cached uPlot {VERSION} in {}", cache.display());
    Ok(())
}

/// Lowercase hex sha256 of the file at `path`.
fn sha256(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let digest = cryptoxide::hashing::sha256(&bytes);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}
