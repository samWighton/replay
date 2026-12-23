//! Synthetic 24 Mbit/s cross traffic. At a tie the competing packet
//! enters the FIFO before all JPEG replies at that timestamp.
#[derive(Clone, Copy)]
pub(super) enum Traffic {
    Alone,
    Burst,
    Paced,
}

impl Traffic {
    pub(super) fn advance(self, tail: u64, next: &mut u64, through: u64, mbps: u64) -> u64 {
        let spacing = match self {
            Self::Alone => return tail,
            Self::Burst => 20_000,
            Self::Paced => 400,
        };
        if *next > through {
            return tail;
        }
        let packets = (through - *next) / spacing + 1;
        let bits = 24 * spacing;
        let first = *next;
        *next += packets * spacing;
        // Repeated max(tail, release * rate) + bits. At constant
        // spacing, either the first or last release dominates.
        let busy = tail.max(first * mbps) + packets * bits;
        let idle = (*next - spacing) * mbps + bits;
        busy.max(idle)
    }
}

#[test]
fn jumping_over_periodic_traffic_matches_each_packet_including_ties() {
    for (traffic, step) in [(Traffic::Burst, 20_000), (Traffic::Paced, 400)] {
        for rate in [1, 23, 24, 25, 75, 1000] {
            let (mut tail, mut next, mut expected, mut packet) = (0, 0, 0, 0);
            for now in [0, 0, 399, 400, 19_999, 20_000, 20_001, 1_000_000] {
                while packet <= now {
                    expected = expected.max(packet * rate) + 24 * step;
                    packet += step;
                }
                tail = traffic.advance(tail, &mut next, now, rate);
                assert_eq!((tail, next), (expected, packet));
                expected += 93_728;
                tail += 93_728;
            }
        }
    }
}
