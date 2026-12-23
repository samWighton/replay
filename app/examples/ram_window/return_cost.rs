//! Attribute the slowest available returns to read versus encoding.
//! Rank by the final JPEG offset, never independently by each interval.
use super::super::super::{RunQueue, thread_us};

#[derive(serde::Serialize)]
pub(super) struct Cost {
    pub source: usize,
    read_wait_us: Option<u32>,
    encode_wait_us: Option<u32>,
    encode_cpu_us: u64,
}

pub(super) struct Accounting {
    queue: RunQueue,
    rows: Vec<Cost>,
}
impl Accounting {
    pub fn new(n: usize) -> Self {
        Self {
            queue: RunQueue::open(),
            rows: Vec::with_capacity(n),
        }
    }
    pub fn sample(&self) -> Option<u64> {
        self.queue.sample()
    }
    pub fn elapsed(&self, start: Option<u64>) -> Option<u32> {
        self.queue.elapsed_us(start)
    }
    pub fn encode(
        &mut self,
        source: usize,
        read_wait_us: Option<u32>,
        encode: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let start = self.queue.sample();
        let cpu = thread_us();
        encode()?;
        let encode_cpu_us = thread_us().saturating_sub(cpu);
        self.rows.push(Cost {
            source,
            read_wait_us,
            encode_cpu_us,
            encode_wait_us: self.queue.elapsed_us(start),
        });
        Ok(())
    }
    pub fn slowest(mut self, turns: &[super::Turn]) -> Vec<Cost> {
        self.rows
            .sort_unstable_by_key(|r| (std::cmp::Reverse(turns[r.source].2), r.source));
        self.rows.truncate(32);
        self.rows
    }
}
