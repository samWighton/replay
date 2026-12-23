//! Attribute the slowest available returns to read versus encoding.
//! Rank by the final JPEG offset, never independently by each interval.
use super::super::super::page_faults;
pub(super) use page_faults::Start;

#[derive(serde::Serialize)]
pub(super) struct Read {
    source: usize,
    read_cpu_us: u64,
    read_wait_us: Option<u32>,
    read_faults: Option<[u32; 2]>,
}

#[derive(serde::Serialize)]
pub(super) struct Cost {
    #[serde(flatten)]
    read: Read,
    encode_faults: Option<[u32; 2]>,
    encode_wait_us: Option<u32>,
    encode_cpu_us: u64,
}

pub(super) struct Accounting {
    counters: page_faults::Accounting,
    rows: Vec<Cost>,
}
impl Accounting {
    pub fn new(n: usize) -> Self {
        Self {
            counters: page_faults::Accounting::open(),
            rows: Vec::with_capacity(n),
        }
    }
    pub fn sample(&self) -> Start {
        self.counters.begin()
    }
    pub fn elapsed(&self, source: usize, start: Start) -> Read {
        let (read_cpu_us, read_wait_us, read_faults) = self.counters.finish(start);
        Read {
            source,
            read_cpu_us,
            read_wait_us,
            read_faults,
        }
    }
    pub fn encode(
        &mut self,
        read: Read,
        encode: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let start = self.counters.begin();
        encode()?;
        let (encode_cpu_us, encode_wait_us, encode_faults) = self.counters.finish(start);
        self.rows.push(Cost {
            read,
            encode_faults,
            encode_cpu_us,
            encode_wait_us,
        });
        Ok(())
    }
    pub fn slowest(mut self, turns: &[super::Turn]) -> Vec<Cost> {
        self.rows
            .sort_unstable_by_key(|r| (std::cmp::Reverse(turns[r.read.source].2), r.read.source));
        self.rows.truncate(32);
        self.rows
    }
}
