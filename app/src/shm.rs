//! Startup budgets for local MXL domains. No space is reserved by the query.
use anyhow::{Context, Result, ensure};
use replay_engine::store::available_space;
use serde::Serialize;
use std::fs::File;
use std::path::{Path, PathBuf};

pub fn external_domain(path: &Path) -> Result<PathBuf> {
    let domain = path.canonicalize().context("open external MXL domain")?;
    ensure!(
        domain.is_dir() && domain.starts_with("/dev/shm") && domain != Path::new("/dev/shm"),
        "use an existing MXL domain under /dev/shm"
    );
    Ok(domain)
}

const MIB: u64 = 1024 * 1024;
const SESSION: u64 = 512 * MIB;
// Two paired producer histories of up to 17 v210 Grains, plus metadata.
const PRACTICE: u64 = 256 * MIB;
const _: () = assert!(2 * 17 * ((replay_mxl::BYTES + replay_mxl::PROXY_BYTES) as u64) < PRACTICE);

#[derive(Serialize)]
pub struct Budget {
    available_bytes: u64,
    required_bytes: u64,
    shortfall_bytes: u64,
}

impl Budget {
    pub fn session(directory: &File) -> Result<Self> {
        Ok(Self::new(available_space(directory)?, SESSION))
    }

    pub fn practice(directory: &File) -> Result<Self> {
        Ok(Self::new(available_space(directory)?, SESSION + PRACTICE))
    }

    fn new(available_bytes: u64, required_bytes: u64) -> Self {
        Self {
            available_bytes,
            required_bytes,
            shortfall_bytes: required_bytes.saturating_sub(available_bytes),
        }
    }

    pub fn check(&self) -> Result<()> {
        ensure!(
            self.shortfall_bytes == 0,
            "need {} MiB free in /dev/shm ({} bytes short)",
            self.required_bytes / MIB,
            self.shortfall_bytes
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn producer_leaves_room_for_a_receiver_at_the_exact_threshold() {
        let combined = SESSION + PRACTICE;
        assert!(Budget::new(combined, combined).check().is_ok());
        assert!(Budget::new(combined - PRACTICE, SESSION).check().is_ok());
        let short = Budget::new(combined - 1, combined);
        assert_eq!(short.shortfall_bytes, 1);
        assert!(short.check().is_err());
        assert!(Budget::new(SESSION - 1, SESSION).check().is_err());
    }
}
