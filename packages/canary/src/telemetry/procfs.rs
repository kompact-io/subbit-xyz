//! Reads a process's CPU time, memory, threads and open fds, and the host's load, from
//! `/proc`. Linux only: elsewhere every read is an error, recorded as such.

use super::derive::ProcSample;

/// `sysconf(_SC_CLK_TCK)`: the unit of `ProcSample::ticks`.
#[cfg(target_os = "linux")]
pub fn clk_tck() -> f64 {
    // SAFETY: `sysconf` reads a constant; no pointers involved.
    let n = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if n > 0 { n as f64 } else { 100.0 }
}

#[cfg(not(target_os = "linux"))]
pub fn clk_tck() -> f64 {
    100.0
}

#[cfg(target_os = "linux")]
pub fn sample(pid: u32) -> Result<ProcSample, String> {
    let read = |what: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/{what}"))
            .map_err(|e| format!("/proc/{pid}/{what}: {e}"))
    };
    let (ticks, threads) = parse_stat(&read("stat")?)?;
    let rss_kb = parse_rss_kb(&read("status")?)?;
    let fds = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .map_err(|e| format!("/proc/{pid}/fd: {e}"))?
        .count() as u64;
    Ok(ProcSample {
        ticks,
        rss_kb,
        threads,
        fds,
    })
}

#[cfg(not(target_os = "linux"))]
pub fn sample(_pid: u32) -> Result<ProcSample, String> {
    Err("process sampling is Linux only".into())
}

#[cfg(target_os = "linux")]
pub fn loadavg() -> Result<[f64; 3], String> {
    let text =
        std::fs::read_to_string("/proc/loadavg").map_err(|e| format!("/proc/loadavg: {e}"))?;
    parse_loadavg(&text)
}

#[cfg(not(target_os = "linux"))]
pub fn loadavg() -> Result<[f64; 3], String> {
    Err("load average is Linux only".into())
}

/// `(utime + stime, num_threads)` from `/proc/<pid>/stat`. The command name (field 2) may
/// hold spaces and parentheses, so fields are counted from after its last `)`.
fn parse_stat(stat: &str) -> Result<(u64, u64), String> {
    let rest = stat
        .rsplit_once(')')
        .map(|(_, r)| r)
        .ok_or("stat: no command name")?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // `rest` starts at field 3 (state): field n is fields[n - 3].
    let field = |n: usize| -> Result<u64, String> {
        fields
            .get(n - 3)
            .ok_or(format!("stat: no field {n}"))?
            .parse()
            .map_err(|e| format!("stat field {n}: {e}"))
    };
    Ok((field(14)? + field(15)?, field(20)?))
}

fn parse_rss_kb(status: &str) -> Result<u64, String> {
    let line = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .ok_or("status: no VmRSS")?;
    line.trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .map_err(|e| format!("VmRSS: {e}"))
}

fn parse_loadavg(text: &str) -> Result<[f64; 3], String> {
    let mut it = text.split_whitespace().map(str::parse::<f64>);
    let mut next = || -> Result<f64, String> {
        it.next()
            .ok_or("loadavg: short")?
            .map_err(|e| format!("loadavg: {e}"))
    };
    Ok([next()?, next()?, next()?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_fields_count_from_after_the_command_name() {
        let stat = "4242 (subbit gate) (x)) S 1 4242 4242 0 -1 4194560 2000 0 0 0 \
                    150 50 0 0 20 0 12 0 12345 100000000 5000 18446744073709551615";
        assert_eq!(parse_stat(stat).unwrap(), (200, 12));
    }

    #[test]
    fn rss_and_loadavg() {
        let status = "Name:\tcanary\nVmPeak:\t  999 kB\nVmRSS:\t   51234 kB\nThreads:\t8\n";
        assert_eq!(parse_rss_kb(status).unwrap(), 51234);
        assert_eq!(
            parse_loadavg("0.52 0.58 0.59 2/1034 99999\n").unwrap(),
            [0.52, 0.58, 0.59]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn samples_this_process() {
        let s = sample(std::process::id()).unwrap();
        assert!(s.rss_kb > 0 && s.threads >= 1 && s.fds >= 1, "{s:?}");
        assert!(clk_tck() > 0.0);
        loadavg().unwrap();
    }
}
