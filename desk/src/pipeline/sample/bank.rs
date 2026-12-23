//! Local unstamped loops, not media recovered from the timing report.
//! Only the caller supplies paths. A portable test identifies the camera
//! pair, source phase and ordered ProcessList, never a file to open.
use super::{Fixture, Order, clf, v210};
use crate::pipeline::Setup;
use crate::pipeline::combined::WindowCut;
use anyhow::{Context as _, Result, ensure};
use std::{fs::File, path::Path, sync::Arc};

const LENGTH: usize = 8;

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::pipeline) struct Loop {
    pub(super) cameras: [char; 2],
    start: usize,
}

impl Loop {
    pub(in crate::pipeline) fn new(cut: WindowCut) -> Self {
        Self {
            cameras: cut.cameras,
            start: cut.source - cut.frame,
        }
    }

    pub(super) fn index(self, frame: usize) -> usize {
        (self.start + frame) % LENGTH
    }
}

pub(in crate::pipeline) struct Bank {
    files: Vec<Arc<File>>,
    transform: Arc<clf::Transform>,
    alternate: Option<Arc<clf::Transform>>,
}

impl Bank {
    pub(in crate::pipeline) fn load(
        dir: &Path,
        path: &Path,
        alternate: Option<&Path>,
    ) -> Result<Self> {
        let transform = Arc::new(clf::load(path)?);
        let mut files = Vec::with_capacity(8);
        for camera in 'A'..='H' {
            let path = dir.join(format!("{camera}.v210"));
            ensure!(path.is_file(), "Expected regular {camera}.v210 in bank");
            let file = File::open(path).with_context(|| format!("Opening camera {camera}"))?;
            let meta = file.metadata()?;
            ensure!(
                meta.is_file() && meta.len() == (LENGTH * v210::FRAME_BYTES) as u64,
                "Expected eight packed 1080p v210 pictures for camera {camera}"
            );
            files.push(Arc::new(file));
        }
        Ok(Self {
            files,
            transform,
            alternate: alternate.map(clf::load).transpose()?.map(Arc::new),
        })
    }

    pub(in crate::pipeline) fn id(&self) -> &str {
        &self.transform.id
    }

    pub(in crate::pipeline) fn alternate_id(&self) -> Option<&str> {
        self.alternate.as_ref().map(|t| t.id.as_str())
    }

    pub(in crate::pipeline) fn attach(&self, setup: &mut Setup) -> Result<Fixture> {
        let cut = setup
            .probe
            .and_then(|p| p.rotation)
            .context("Local bank needs a rotation cut")?;
        if !cut.same_angle {
            setup.draft.change = replay_pipeline::rehearsal::Change::GradedCut;
        }
        Ok(self.pair(cut))
    }

    // The originating report or portable test has validated the rotation.
    pub(in crate::pipeline) fn pair(&self, cut: WindowCut) -> Fixture {
        let [a, b] = cut
            .cameras
            .map(|c| self.files[c as usize - 'A' as usize].clone());
        Fixture {
            a,
            b,
            clips: true,
            bank: Some(Loop::new(cut)),
            // Copied tests can also be reopened with the selected CLF alone.
            transform: if cut.alternate {
                self.alternate.as_ref().unwrap_or(&self.transform)
            } else {
                &self.transform
            }
            .clone(),
            second: None,
            names: Default::default(),
            initial: Order::First,
        }
    }
}
