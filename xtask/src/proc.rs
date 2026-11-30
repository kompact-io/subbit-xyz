//! Processes: the one way xtask runs a command ([`Run`]), and the `/proc` lookups and signals
//! `cargo xtask run` needs for processes it did not start in this invocation.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result};
pub use rustix::process::Signal;

/// Every command xtask runs goes through one of these: echoed first, failures name the
/// command line.
pub trait Run {
    /// Runs to completion; fails on a non-zero exit.
    fn run(&mut self) -> Result<()>;
    /// Runs to completion with stderr passed through; the trimmed stdout. Fails on a non-zero
    /// exit.
    fn output_text(&mut self) -> Result<String>;
    /// Runs to completion, echoing stdout and stderr as they come; whether it succeeded, and
    /// both streams.
    fn tee(&mut self) -> Result<(bool, String)>;
    /// Starts it in its own process group, so terminal signals and closing the terminal do not
    /// reach it, with stdin closed and stdout and stderr appended to `log`.
    fn detach(&mut self, log: &Path) -> Result<Child>;
    /// Replaces this process with it; returns only if that fails.
    fn replace(&mut self) -> Result<()>;
}

impl Run for Command {
    fn run(&mut self) -> Result<()> {
        echo(self);
        let status = self.status().with_context(|| failed(self))?;
        anyhow::ensure!(status.success(), "{} ({status})", failed(self));
        Ok(())
    }

    fn output_text(&mut self) -> Result<String> {
        echo(self);
        let out = self
            .stderr(Stdio::inherit())
            .output()
            .with_context(|| failed(self))?;
        anyhow::ensure!(out.status.success(), "{} ({})", failed(self), out.status);
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn tee(&mut self) -> Result<(bool, String)> {
        echo(self);
        let mut child = self
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| failed(self))?;
        let stderr = child.stderr.take().expect("piped");
        let err_thread = std::thread::spawn(move || echo_lines(stderr, true));
        let mut out = echo_lines(child.stdout.take().expect("piped"), false);
        out.push_str(&err_thread.join().expect("stderr reader panicked"));
        Ok((child.wait()?.success(), out))
    }

    fn detach(&mut self, log: &Path) -> Result<Child> {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .with_context(|| format!("opening {}", log.display()))?;
        echo(self);
        self.process_group(0)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .with_context(|| failed(self))
    }

    fn replace(&mut self) -> Result<()> {
        echo(self);
        Err(self.exec()).with_context(|| failed(self))
    }
}

/// Sends `signal` to `pid`.
pub fn signal(pid: u32, signal: Signal) -> Result<()> {
    let raw = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    let pid = raw.with_context(|| format!("{pid} is not a pid"))?;
    rustix::process::kill_process(pid, signal).with_context(|| format!("signalling pid {pid:?}"))
}

/// Whether `pid` is alive and its executable is called `name`.
pub fn is_named(pid: u32, name: &str) -> bool {
    fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim_end() == name)
}

/// Whether `pid` is alive and its command line contains `needle`.
pub fn cmdline_contains(pid: u32, needle: &str) -> bool {
    fs::read(format!("/proc/{pid}/cmdline"))
        .is_ok_and(|c| String::from_utf8_lossy(&c).contains(needle))
}

/// Live processes whose executable is called `name`.
pub fn pids_named(name: &str) -> Result<Vec<u32>> {
    let mut pids = Vec::new();
    for entry in fs::read_dir("/proc").context("reading /proc")? {
        let pid = entry?.file_name().to_str().and_then(|s| s.parse().ok());
        if let Some(pid) = pid
            && is_named(pid, name)
        {
            pids.push(pid);
        }
    }
    Ok(pids)
}

/// A command line for humans: arguments with spaces or quotes are quoted.
pub fn render(cmd: &Command) -> String {
    let mut parts = vec![cmd.get_program().to_string_lossy().into_owned()];
    parts.extend(cmd.get_args().map(|arg| {
        let arg = arg.to_string_lossy();
        if arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
            format!("{arg:?}")
        } else {
            arg.into_owned()
        }
    }));
    parts.join(" ")
}

fn echo(cmd: &Command) {
    println!("cargo xtask: running `{}`", render(cmd));
}

fn failed(cmd: &Command) -> String {
    format!("`{}` failed", render(cmd))
}

fn echo_lines(stream: impl Read, to_stderr: bool) -> String {
    let mut reader = BufReader::new(stream);
    let mut all = String::new();
    let mut buf = Vec::new();
    while let Ok(n) = reader.read_until(b'\n', &mut buf) {
        if n == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf);
        if to_stderr {
            eprint!("{line}");
        } else {
            print!("{line}");
        }
        all.push_str(&line);
        buf.clear();
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detach_find_and_signal() {
        let log = std::env::temp_dir().join(format!("xtask-proc-{}.log", std::process::id()));
        let mut child = Command::new("sleep").arg("30").detach(&log).unwrap();
        let pid = child.id();
        assert!(is_named(pid, "sleep"));
        assert!(pids_named("sleep").unwrap().contains(&pid));
        assert!(cmdline_contains(pid, "30"));
        signal(pid, Signal::TERM).unwrap();
        assert!(!child.wait().unwrap().success());
        fs::remove_file(&log).unwrap();
    }
}
