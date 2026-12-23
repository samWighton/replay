//! Volatile slots only. The protected trial uses the recorder's admission,
//! eviction and delivery rules with synchronous memory completions.
use anyhow::{Context, Result, ensure};
use replay_engine::residency::{Hold, Requirement, Residency, Window};

pub(super) const MARK: usize = 2;
pub(super) const CLIP: usize = 25;
pub(crate) const MAX_CLIP: usize = 50;

pub(super) enum Index {
    Circular(Vec<Option<usize>>),
    Protected(Box<Residency>, Hold, usize),
}

impl Index {
    pub fn select_now(&mut self, tick: usize) {
        let Self::Protected(_, hold, decision) = self else {
            unreachable!("mark command without a replay")
        };
        assert!(tick <= *decision && tick as u64 >= hold.end);
        *decision = tick;
    }

    pub fn new(slots: usize, mark: std::ops::Range<usize>, after: usize) -> Self {
        if !mark.is_empty() {
            let decision = mark.end - 1 + after;
            Self::Protected(
                Box::new(Residency::new(slots)),
                Hold {
                    start: mark.start as u64,
                    end: mark.end as u64,
                    until: u64::MAX,
                },
                decision,
            )
        } else {
            Self::Circular(vec![None; slots])
        }
    }

    pub fn capture(
        &mut self,
        tick: usize,
        write: impl FnOnce(usize) -> Result<bool>,
    ) -> Result<bool> {
        let (flow, hold, decision) = match self {
            Self::Protected(flow, hold, decision) => (flow, *hold, *decision),
            Self::Circular(owners) => {
                let slot = tick % owners.len();
                let ok = write(slot)?;
                owners[slot] = ok.then_some(tick);
                return Ok(ok);
            }
        };
        flow.advance_to(tick as u64);
        let req = flow
            .capture(tick as u64)
            .context("no capture slot during protected replay")?;
        let result = write(req.disk);
        flow.complete(req.buffer, matches!(result, Ok(true)));
        if tick == decision && flow.recorded(hold.start..hold.end) {
            flow.hold(hold).map_err(anyhow::Error::msg)?;
        }
        result
    }

    // Access the physical cell only inside this read. A worker can keep
    // its immutable Arc after completion because a spare replaces it.
    pub fn read(
        &mut self,
        source: usize,
        now: usize,
        consume: impl FnOnce(usize) -> Result<()>,
    ) -> Result<bool> {
        let flow = match self {
            Self::Protected(flow, ..) => flow,
            Self::Circular(owners) => {
                let slot = source % owners.len();
                if owners[slot] != Some(source) {
                    return Ok(false);
                }
                consume(slot)?;
                return Ok(true);
            }
        };
        let now = now as u64;
        flow.advance_to(now);
        let source = source as u64;
        if !flow.contains(source) {
            return Ok(false);
        }
        flow.replace(&[Requirement {
            source,
            window: Window {
                earliest: now,
                deadline: Some(now),
                expiry: now + 1,
            },
        }])
        .map_err(anyhow::Error::msg)?;
        let request = flow.prefetch().context("missing protected read");
        let result = request.and_then(|req| {
            let result = if req.source == source {
                consume(req.disk)
            } else {
                Err(anyhow::anyhow!("wrong retained request"))
            };
            flow.complete(req.buffer, result.is_ok());
            result?;
            ensure!(
                flow.ready(source) == Some(req.buffer),
                "read did not complete"
            );
            Ok(true)
        });
        // A successful loan or copy has independent ownership. A failed
        // delivery must also release its window before a same-turn retry.
        flow.replace(&[]).map_err(anyhow::Error::msg)?;
        result
    }

    pub fn marked(&self) -> bool {
        matches!(self, Self::Protected(flow,hold,_) if flow.holds() == [*hold])
    }

    // After drain, reconstruct every surviving original from capture
    // outcomes independently of the physical slot order. Replacement
    // evicts before completion. A failed last write leaves one vacancy;
    // preceding failures reused that vacancy before evicting again.
    pub fn survivors<'a>(
        &self,
        gaps: &'a [u8],
        id: usize,
        slots: usize,
        mark: std::ops::Range<usize>,
    ) -> impl Iterator<Item = usize> + use<'a> {
        let bit = 1 << id;
        let protected = matches!(self, Self::Protected(..));
        let mark = if self.marked() { mark } else { 0..0 };
        let limit = slots - mark.len() - usize::from(gaps[gaps.len() - 1] & bit != 0);
        let first = if protected { 0 } else { gaps.len() - slots };
        mark.clone().chain(
            (first..gaps.len())
                .rev()
                .filter(move |&i| !mark.contains(&i) && gaps[i] & bit == 0)
                .take(limit),
        )
    }

    pub fn stored(&self) -> usize {
        match self {
            Self::Protected(flow, ..) => flow.stored(),
            Self::Circular(owners) => owners.iter().flatten().count(),
        }
    }

    pub fn finish(&mut self) -> Result<()> {
        if let Self::Protected(flow, hold, _) = self {
            if flow.holds() == [*hold] {
                flow.release(*hold).map_err(anyhow::Error::msg)?;
            }
            ensure!(
                flow.holds().is_empty() && flow.inflight() == 0,
                "retained work still outstanding"
            );
            flow.assert_consistent();
        }
        Ok(())
    }
}

#[test]
fn protected_pair_survives_wrap_and_a_failed_replacement_cannot_resurrect_bytes() {
    let mut index = Index::new(8, 0..MARK, 0);
    let mut bytes = [usize::MAX; 8];
    for i in 0..100 {
        let ok = index
            .capture(i, |slot| {
                bytes[slot] = i;
                Ok(i != 40)
            })
            .unwrap();
        assert_eq!(ok, i != 40);
        if i >= 4 {
            let source = i - 4;
            assert_eq!(
                index
                    .read(source, i, |slot| {
                        assert_eq!(bytes[slot], source);
                        Ok(())
                    })
                    .unwrap(),
                source != 40
            );
        }
    }
    assert!(index.marked());
    for i in [0, 1, 94, 95, 96, 97, 98, 99] {
        assert!(
            index
                .read(i, 100, |slot| {
                    assert_eq!(bytes[slot], i);
                    Ok(())
                })
                .unwrap()
        );
    }
    assert!(!index.read(93, 100, |_| panic!("stale cell")).unwrap());
    index.finish().unwrap();
    assert!(!index.marked());
}

#[test]
fn every_surviving_original_matches_capture_outcomes_including_failed_wraps() {
    for (mark, after) in [(0..0, 0), (1..3, 0), (1..3, 4)] {
        for omissions in 0..1024 {
            let mut index = Index::new(6, mark.clone(), after);
            let mut owners = [None; 6];
            let gaps: [u8; 10] =
                std::array::from_fn(|i| if omissions & (1 << i) != 0 { 4 } else { 128 });
            for (tick, gap) in gaps.iter().enumerate() {
                index
                    .capture(tick, |slot| {
                        owners[slot] = (gap & 4 == 0).then_some(tick);
                        Ok(owners[slot].is_some())
                    })
                    .unwrap();
            }
            let mut expected: Vec<_> = index.survivors(&gaps, 2, 6, mark.clone()).collect();
            assert_eq!(expected.len(), index.stored());
            expected.sort_unstable();
            owners.sort_unstable();
            assert!(
                expected.iter().eq(owners.iter().flatten()),
                "{mark:?} {after} {omissions}"
            );
            index.finish().unwrap();
        }
    }
}

#[test]
fn failed_consumer_releases_the_read_without_releasing_the_mark() {
    let mut index = Index::new(8, 0..MARK, 0);
    let mut original = None;
    for tick in 0..24 {
        index
            .capture(tick, |slot| {
                if tick == 0 {
                    original = Some(slot);
                }
                Ok(true)
            })
            .unwrap();
    }
    let err = index
        .read(0, 24, |_| anyhow::bail!("handoff failed"))
        .unwrap_err();
    assert_eq!(err.to_string(), "handoff failed");
    assert!(index.marked());
    assert!(
        index
            .read(0, 24, |slot| {
                assert_eq!(Some(slot), original);
                Ok(())
            })
            .unwrap()
    );
    index.finish().unwrap();
}

#[test]
fn incomplete_mark_never_pins_a_partial_range() {
    for gap in 0..MARK {
        let mut index = Index::new(8, 0..MARK, 0);
        for i in 0..32 {
            index.capture(i, |_| Ok(i != gap)).unwrap();
        }
        assert!(!index.marked());
        assert!(!index.read(1 - gap, 32, |_| panic!("partial hold")).unwrap());
        index.finish().unwrap();
    }
}

#[test]
fn later_mark_crosses_wrap_without_pinning_earlier_laps() {
    for gap in [0, 127, 128, 151, 152] {
        let mut index = Index::new(64, 127..152, 0);
        let mut owners = [usize::MAX; 64];
        for i in 0..800 {
            index
                .capture(i, |slot| {
                    owners[slot] = i;
                    Ok(i != gap)
                })
                .unwrap();
            assert_eq!(index.marked(), i >= 151 && !(127..152).contains(&gap));
        }
        for i in (127..152).chain(761..800) {
            assert_eq!(
                index
                    .read(i, 800, |slot| {
                        assert_eq!(owners[slot], i);
                        Ok(())
                    })
                    .unwrap(),
                i >= 761 || index.marked()
            );
        }
        index.finish().unwrap();
    }
}

#[test]
fn retrospective_mark_checks_the_last_surviving_turn_before_wrap() {
    for (delay, gap, expected) in [
        (39, None, true),
        (40, None, false),
        (39, Some(147), false),
        (39, Some(190), true),
    ] {
        let mut index = Index::new(64, 127..152, delay);
        let mut owners = [usize::MAX; 64];
        for i in 0..800 {
            index
                .capture(i, |slot| {
                    owners[slot] = i;
                    Ok(Some(i) != gap)
                })
                .unwrap();
            assert_eq!(index.marked(), expected && i >= 151 + delay);
        }
        for i in 127..152 {
            assert_eq!(
                index
                    .read(i, 800, |slot| {
                        assert_eq!(owners[slot], i);
                        Ok(())
                    })
                    .unwrap(),
                expected
            );
        }
        index.finish().unwrap();
    }
}
