//! Retain three actual programme readbacks, not the grade worker's
//! expectation or an approximation reconstructed from source media.
use super::{BYTES, loopback};
use anyhow::{Result, ensure};

pub(super) struct Proof {
    first: usize,
    spares: [Vec<u8>; 3],
}

pub(super) fn attach(proof: Option<Proof>, report: Option<&mut serde_json::Value>) -> Result<()> {
    if let Some(p) = proof {
        p.attach(report.expect("proof requires programme"))?;
    }
    Ok(())
}

impl Proof {
    pub fn new(source: usize, frames: usize) -> Result<Self> {
        ensure!(cfg!(feature = "bridge"), "programme proof requires bridge");
        ensure!(
            source > 0 && source < frames - 1,
            "proof requires pictures before and after the source"
        );
        Ok(Self {
            first: source - 1,
            spares: std::array::from_fn(|_| vec![0xff; BYTES]),
        })
    }

    pub fn publish(
        &mut self,
        output: &mut loopback::Loopback,
        i: usize,
    ) -> Result<(u64, Option<u64>)> {
        let Some(slot) = i
            .checked_sub(self.first)
            .and_then(|n| self.spares.get_mut(n))
        else {
            return output.publish(i);
        };
        let result = output.publish_retaining(i, Some(slot))?;
        if result.1.is_none() {
            slot.clear();
        }
        Ok(result)
    }

    #[cfg(feature = "bridge")]
    pub fn attach(&self, report: &mut serde_json::Value) -> Result<()> {
        let mut pixels = Vec::new();
        let mut images = Vec::with_capacity(3);
        for frame in &self.spares {
            images.push(if frame.is_empty() {
                None
            } else {
                let jpeg = replay_app::proxy::encode(frame, &mut pixels)?;
                ensure!(
                    jpeg.len() <= replay_processing::proxy::MAX_JPEG,
                    "readback image too large"
                );
                Some(jpeg)
            });
        }
        report["proof"] = serde_json::json!({"source":self.first+1,"flow":report["flow"],
            "grain":report["first"].as_u64().unwrap()+self.first as u64+1,"jpeg":images});
        Ok(())
    }

    #[cfg(not(feature = "bridge"))]
    pub fn attach(&self, _: &mut serde_json::Value) -> Result<()> {
        anyhow::bail!("programme proof requires bridge")
    }
}
