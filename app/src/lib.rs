pub mod continuity;
pub mod fixture;
#[cfg(feature = "bridge")]
pub mod proxy;
pub mod schedule;
pub mod shm;

/// Both cameras share this much time from the source boundary. Even
/// after the cutoff, make one immediate check of the original Grain.
pub const CURRENT_WAIT_US: u64 = 12_000;

pub fn current_proxy(
    reader: &mut replay_mxl::ProxyReader,
    index: u64,
    frame: &mut [u8],
) -> anyhow::Result<bool> {
    let left = CURRENT_WAIT_US.saturating_sub(replay_mxl::publication_offset_us(index)?);
    reader.read_for(index, frame, std::time::Duration::from_micros(left))
}

pub const SOURCE: &str = "ed180445-195c-4205-a442-f69c93ab277e";
pub const SOURCE_B: &str = "508e5b21-824c-4eda-9601-84be40958302";
