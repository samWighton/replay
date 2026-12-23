//! Observe Linux memory pressure once, after all capture and proxy
//! shards report ready but before choosing the MXL epoch.
use anyhow::{Context, Result, ensure};
use std::fs;

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(super) struct Setup {
    available_kib: Option<u64>,
    rss_kib: Option<u64>,
    anonymous_swap_kib: Option<u64>,
    minimum_available_kib: Option<u64>,
}

fn kib(text: &str, field: &str) -> Option<u64> {
    let mut fields = text
        .lines()
        .find_map(|line| line.strip_prefix(field))?
        .split_ascii_whitespace();
    let n = fields.next()?.parse().ok()?;
    (fields.next() == Some("kB") && fields.next().is_none()).then_some(n)
}

impl Setup {
    pub(super) fn sample() -> Result<Self> {
        let minimum = std::env::var_os("REPLAY_WINDOW_MIN_AVAILABLE_MIB")
            .map(|s| s.to_str()?.parse::<u64>().ok()?.checked_mul(1024))
            .map(|v| v.context("expected minimum available MiB"))
            .transpose()?;
        let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
        let host = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        Self::check(&host, &status, minimum)
    }

    fn check(host: &str, status: &str, minimum_available_kib: Option<u64>) -> Result<Self> {
        let s = Self {
            available_kib: kib(host, "MemAvailable:"),
            rss_kib: kib(status, "VmRSS:"),
            anonymous_swap_kib: kib(status, "VmSwap:"),
            minimum_available_kib,
        };
        if let Some(min) = minimum_available_kib {
            let available = s
                .available_kib
                .context("no MemAvailable before MXL start")?;
            let swapped = s.anonymous_swap_kib.context("no VmSwap before MXL start")?;
            ensure!(
                swapped == 0 && available >= min,
                "MXL start refused: {available} KiB available (need {min}), {swapped} KiB anonymous memory swapped (need zero)"
            );
        }
        Ok(s)
    }
}

#[test]
fn required_headroom_fails_closed_on_missing_or_swapped_pages() {
    let host = "MemFree: 1 kB\nMemAvailable:  512 kB\n";
    let ready = "VmRSS:\t2048 kB\nVmSwap: 0 kB\n";
    let s = Setup::check(host, ready, Some(512)).unwrap();
    assert_eq!(s.rss_kib, Some(2048));
    assert!(Setup::check(host, ready, Some(513)).is_err());
    assert!(Setup::check(host, "VmSwap: 4 kB", Some(0)).is_err());
    assert!(Setup::check(host, "VmSwap: 0 MB", Some(0)).is_err());
    assert!(Setup::check("", ready, Some(0)).is_err());
    assert!(
        Setup::check("", "", None)
            .unwrap()
            .anonymous_swap_kib
            .is_none()
    );
}
