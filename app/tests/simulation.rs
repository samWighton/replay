use replay_app::schedule::{Bus, Clip, Cut, Output, Promotion, Schedule, Speed, Switcher};
use replay_engine::residency::{READS, Request, SLOTS, WRITES};
use std::collections::VecDeque;

#[test]
fn fourth_tick_can_use_one_late_read_without_extending_the_clip() {
    let mut s = Schedule::new(8);
    let w = s.storage.capture(0).unwrap();
    s.storage.complete(w.buffer, true);
    s.book(Clip {
        start: 0,
        end: 1,
        at: 0,
        speed: Speed::Quarter,
    })
    .unwrap();
    let read = s.storage.prefetch().unwrap();
    for _ in 0..3 {
        assert_eq!(s.output(), Output::Miss { source: 0 });
        s.advance();
        assert!(s.storage.prefetch().is_none());
    }
    s.storage.complete(read.buffer, true);
    assert_eq!(
        s.output(),
        Output::Frame {
            source: 0,
            buffer: read.buffer
        }
    );
    s.advance();
    assert_eq!(s.output(), Output::Black);
    assert!(s.storage.ready(0).is_none());
}

#[test]
fn independent_outputs_survive_mid_clip_subscription_updates() {
    let speeds = [(Speed::Normal, 1), (Speed::Half, 2), (Speed::Quarter, 4)];
    for (speed_a, a) in speeds {
        for (speed_b, b) in speeds {
            for offset in 0..12 {
                let mut s = Schedule::dual(20);
                for source in 0..16 {
                    let r = s.storage.capture(source).unwrap();
                    s.storage.complete(r.buffer, true);
                }
                s.book(Clip {
                    start: 0,
                    end: 12,
                    at: 5,
                    speed: speed_a,
                })
                .unwrap();
                let mut contents = [None; SLOTS];
                for tick in 0..66 {
                    if tick == offset + 1 {
                        s.book_on(
                            Bus::Preview,
                            Clip {
                                start: 4,
                                end: 16,
                                at: offset + 5,
                                speed: speed_b,
                            },
                        )
                        .unwrap();
                    }
                    for _ in 0..READS {
                        let Some(r) = s.storage.prefetch() else { break };
                        contents[r.buffer] = Some(r.source);
                        s.storage.complete(r.buffer, true);
                    }
                    for (bus, start, at, span) in
                        [(Bus::Programme, 0, 5, a), (Bus::Preview, 4, offset + 5, b)]
                    {
                        let expected = (at..at + 12 * span)
                            .contains(&tick)
                            .then(|| start + (tick - at) / span);
                        match s.on(bus) {
                            Output::Black => assert_eq!(expected, None),
                            Output::Frame { source, buffer } => {
                                assert_eq!(expected, Some(source));
                                assert_eq!(contents[buffer], expected);
                            }
                            Output::Miss { .. } => {
                                panic!("unexpected miss on {bus:?} tick {tick} offset {offset}")
                            }
                        }
                    }
                    s.advance();
                }
            }
        }
    }
}

// The driver knows actual disk contents, outstanding I/O and the result of
// each completed read. The editorial oracle is a queue of (tick, source)
// pairs, independent of Clip::source and the scheduler's reservation logic.
struct Sim {
    schedule: Schedule,
    disk: Vec<Option<u64>>,
    pending: Vec<Request>,
    held: Vec<(Request, bool)>,
    programme: VecDeque<(u64, u64)>,
    // The earliest use of a continuous residency interval can be in the
    // past. Keep it for dispatch ordering until a new snapshot or a gap.
    deadlines: std::collections::BTreeMap<u64, u64>,
    repeats: std::collections::BTreeMap<u64, u64>,
    ends: Vec<u64>,
    tick: u64,
    evicted: u64,
}

impl Sim {
    fn new(size: usize) -> Self {
        Self {
            schedule: Schedule::new(size),
            disk: vec![None; size],
            pending: vec![],
            held: vec![],
            programme: VecDeque::new(),
            deadlines: Default::default(),
            repeats: Default::default(),
            ends: vec![],
            tick: 0,
            evicted: 0,
        }
    }

    fn check(&self) {
        assert_eq!(self.schedule.next(), self.tick);
        assert_eq!(self.schedule.storage.inflight(), self.pending.len());
        assert_eq!(self.schedule.storage.evicted(), self.evicted);
        assert_eq!(
            self.schedule.storage.stored(),
            self.disk.iter().flatten().count()
        );
        for &source in self.disk.iter().flatten() {
            assert!(
                self.schedule.storage.contains(source),
                "lost {source} at {}",
                self.tick
            );
        }
    }

    fn submit(&mut self, req: Request) {
        assert!(
            !self
                .pending
                .iter()
                .any(|r| r.buffer == req.buffer || r.disk == req.disk)
        );
        assert!(!self.held.iter().any(|(r, _)| r.buffer == req.buffer));
        self.pending.push(req);
    }

    fn capture(&mut self, source: u64) -> Option<Request> {
        let victim = self
            .disk
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.pending.iter().any(|r| r.disk == *i))
            .map(|(_, &content)| content)
            .filter(|content| !self.programme.iter().any(|&(_, s)| Some(s) == *content))
            .min(); // Empty (None) precedes even the oldest eligible recording.
        let writes = self.pending.iter().filter(|r| r.window.is_none()).count();
        let result = self.schedule.storage.capture(source);
        assert_eq!(result.is_some(), writes < WRITES && victim.is_some());
        let req = result?;
        assert!(req.buffer < WRITES);
        assert_eq!((req.source, req.window), (source, None));
        self.submit(req);
        let old = self.disk[req.disk].take();
        assert_eq!(Some(old), victim);
        if let Some(s) = old {
            self.evicted += 1;
            assert!(!self.schedule.storage.contains(s));
        }
        assert!(!self.schedule.storage.contains(source));
        Some(req)
    }

    fn complete(&mut self, index: usize, ok: bool) {
        let req = self.pending.swap_remove(index);
        let completed = self.schedule.storage.complete(req.buffer, ok);
        assert_eq!(
            (completed.buffer, completed.disk, completed.source),
            (req.buffer, req.disk, req.source)
        );
        assert_eq!(
            completed.window.map(|w| w.expiry),
            req.window.map(|w| w.expiry)
        );
        if let Some(window) = req.window {
            assert_eq!(self.disk[req.disk], Some(req.source));
            if window.expiry > self.tick {
                self.held.push((req, ok));
            }
        } else {
            assert_eq!(self.disk[req.disk], None);
            self.disk[req.disk] = ok.then_some(req.source);
            assert_eq!(self.schedule.storage.contains(req.source), ok);
        }
    }

    fn reservations(&self, start: u64, end: u64) -> usize {
        let reads = self
            .pending
            .iter()
            .filter(|r| r.window.is_some())
            .map(|r| r.source);
        self.programme
            .iter()
            .map(|&(_, s)| s)
            .chain(reads)
            .chain(start..end)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    }

    fn book(&mut self, start: u64, end: u64, at: u64, speed: Speed) -> bool {
        let length = end.saturating_sub(start);
        let copies = match speed {
            Speed::Normal => 1,
            Speed::Half => 2,
            Speed::Quarter => 4,
            Speed::Freeze(n) => u64::from(n.get()),
        };
        let valid = self.ends.len() < replay_app::schedule::MAX_CLIPS
            && (1..=(self.disk.len() - WRITES) as u64).contains(&length)
            && at >= self.tick
            && length * copies <= u64::MAX - at
            && (start..end).all(|s| self.disk.contains(&Some(s)))
            && !self
                .programme
                .iter()
                .any(|(t, _)| (at..at + length * copies).contains(t))
            && self.reservations(start, end) <= self.disk.len() - WRITES;
        let clip = Clip {
            start,
            end,
            at,
            speed,
        };
        let result = self.schedule.book(clip);
        assert_eq!(
            result.is_ok(),
            valid,
            "{clip:?} at {}: {result:?}",
            self.tick
        );
        if valid {
            let frames =
                (start..end).flat_map(|s| std::iter::repeat_n(s, copies.try_into().unwrap()));
            self.programme.extend((at..).zip(frames));
            self.programme.make_contiguous().sort_unstable();
            self.deadlines.clear();
            for i in 0..length {
                let first = at + i * copies;
                self.repeats
                    .extend((1..copies).map(|offset| (first + offset, first)));
            }
            if let Some(&first) = self.repeats.get(&self.tick) {
                let &(due, source) = self.programme.front().unwrap();
                assert_eq!(due, self.tick);
                self.deadlines.insert(source, first);
            }
            self.ends.push(at + length * copies);
            for r in self
                .pending
                .iter_mut()
                .chain(self.held.iter_mut().map(|(r, _)| r))
            {
                if let Some(w) = &mut r.window
                    && w.expiry > self.tick
                {
                    w.expiry = last_use(&self.programme, r.source) + 1;
                }
            }
        }
        valid
    }

    fn prefetch(&mut self) {
        loop {
            let reads = self.pending.iter().filter(|r| r.window.is_some()).count();
            let expected = self
                .programme
                .iter()
                .copied()
                .filter(|&(due, source)| {
                    due - self.tick < READS as u64
                        && !self.pending.iter().any(|r| r.source == source)
                        && !self.held.iter().any(|(r, _)| r.source == source)
                })
                .map(|(due, s)| (self.deadlines.get(&s).copied().unwrap_or(due), s))
                .min();
            let result = self.schedule.storage.prefetch();
            assert_eq!(
                result.is_some(),
                expected.is_some() && reads + self.held.len() < READS
            );
            let Some(req) = result else { break };
            assert!((WRITES..SLOTS).contains(&req.buffer));
            let window = req.window.unwrap();
            assert_eq!(
                Some((window.deadline.unwrap(), req.source)),
                expected,
                "tick {}",
                self.tick
            );
            assert_eq!(window.expiry, last_use(&self.programme, req.source) + 1);
            assert_eq!(self.disk[req.disk], Some(req.source));
            self.submit(req);
        }
    }

    fn publish(&mut self) {
        self.schedule.storage.assert_consistent();
        self.check();
        let expected = match self.programme.front().copied() {
            Some((due, source)) if due == self.tick => {
                self.programme.pop_front();
                let remaining = self
                    .programme
                    .iter()
                    .any(|&(t, s)| s == source && t - due <= READS as u64);
                if remaining {
                    self.deadlines.entry(source).or_insert(due);
                } else {
                    self.deadlines.remove(&source);
                }
                match self.held.iter().position(|(r, _)| r.source == source) {
                    Some(i) => match if remaining {
                        self.held[i]
                    } else {
                        self.held.swap_remove(i)
                    } {
                        (r, true) => Output::Frame {
                            source,
                            buffer: r.buffer,
                        },
                        (_, false) => Output::Miss { source },
                    },
                    None => Output::Miss { source },
                }
            }
            _ => Output::Black,
        };
        assert_eq!(self.schedule.output(), expected, "tick {}", self.tick);
        self.schedule.advance();
        self.repeats.remove(&self.tick);
        self.tick += 1;
        self.ends.retain(|&end| end > self.tick);
    }
}

// A copy remains useful while subsequent uses fit within the lookahead
// of their predecessor. Larger gaps require a new transfer.
fn last_use(programme: &VecDeque<(u64, u64)>, source: u64) -> u64 {
    let mut uses = programme
        .iter()
        .filter_map(|&(t, s)| (s == source).then_some(t));
    let mut last = uses.next().unwrap();
    for t in uses {
        if t - last > READS as u64 {
            break;
        }
        last = t;
    }
    last
}

#[test]
fn full_pools_and_late_reads_during_continuous_capture() {
    let size = WRITES + READS;
    let mut sim = Sim::new(size);
    for source in 0..size as u64 {
        sim.capture(source).unwrap();
        sim.complete(0, true);
        sim.publish();
    }
    let at = sim.tick + READS as u64;
    assert!(sim.book(0, READS as u64, at, Speed::Normal));
    while sim.tick < at {
        sim.prefetch();
        sim.capture(sim.tick).unwrap();
        sim.complete(sim.pending.len() - 1, true);
        sim.publish();
    }
    sim.prefetch();
    for _ in 0..WRITES {
        sim.capture(sim.tick).unwrap();
        sim.publish();
    }
    assert_eq!(sim.pending.len(), SLOTS);
    assert!(sim.capture(sim.tick).is_none());
    sim.publish();
    sim.complete(SLOTS - 1, true);
    sim.capture(sim.tick).unwrap();
    // One late success, one timely error, then the last frame first.
    sim.complete(0, true);
    sim.complete(WRITES + 1, false);
    sim.complete(READS - 1, true);
    while !sim.pending.is_empty() {
        sim.complete(sim.pending.len() - 1, true);
    }
    while !sim.programme.is_empty() {
        sim.publish();
        sim.capture(sim.tick).unwrap();
        sim.complete(0, true);
    }
    sim.publish();
    assert!(sim.evicted > size as u64);
}

struct Seed(u64);

impl Seed {
    fn pick(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % n as u64).unwrap()
    }
}

#[test]
fn overdue_dispatch_keeps_original_deadline_across_a_gap_between_uses() {
    // Regression from seed 0x2700004245, 13 slots, tick 8042.
    let mut sim = Sim::new(13);
    sim.capture(0).unwrap();
    sim.complete(0, true);
    assert!(sim.book(0, 1, 0, Speed::Normal));
    sim.prefetch();
    sim.publish(); // The previous reservation still owns the cell.
    assert!(sim.book(0, 1, 1, Speed::Normal));
    assert!(sim.book(0, 1, 7, Speed::Normal));
    sim.publish(); // First use missed; the two windows overlap.
    sim.complete(0, true);
    sim.prefetch();
    assert_eq!(sim.pending[0].window.unwrap().deadline, Some(1));
    sim.complete(0, true);
    for _ in 2..=7 {
        sim.publish()
    }
    assert!(sim.held.is_empty());
}

// Keep gaps outside the 12 pictures marked at the end of each round.
fn missing(camera: usize, source: u64, lag: u64) -> bool {
    lag != 0 && matches!((camera, source % 64), (0, 1..=3) | (1, 9..=13))
}

fn edit_running_highlight(pair: &mut [Schedule; 2], expected: &mut [Pictures; 2], t: u64) {
    if t < 64 {
        return;
    }
    match t % 64 {
        5 => {
            // The preview's first picture has aired. Derive the cut from
            // the expanded list, independently of the scheduler's phase.
            let preview = &mut expected[Bus::Preview as usize];
            let first = t - 5 - pair[0].capture_lag() - 12;
            let camera = preview[0].unwrap().0;
            let offset = preview
                .iter()
                .position(|&p| p == Some((camera, first + 3)))
                .unwrap();
            let cut = t + offset as u64;
            Schedule::angle(pair, Bus::Preview, camera, t - 1, cut).unwrap();
            for (angle, source) in preview.iter_mut().flatten() {
                if (first + 3..first + 6).contains(source) {
                    *angle = 1 - camera
                }
            }
        }
        15 if t % 128 == 15 => {
            let bus = Bus::Programme;
            let programme = &mut expected[bus as usize];
            let count = programme.iter().take_while(|p| p.is_some()).count();
            let end = t + count as u64;
            assert!(Schedule::clear_inserts(pair, bus, Some(end + 1)).is_err());
            let removed = Schedule::clear_inserts(pair, bus, Some(end)).unwrap();
            assert_eq!(removed.count(), 2);
            for picture in programme.iter_mut().take(count) {
                *picture = None;
            }
        }
        _ => {}
    }
}

// Derive edit points from the independent list of expected pictures. The
// second programme shot always has at least four distinct source Grains.
struct PausePlan {
    camera: usize,
    at: u64,
    cut: u64,
    resume: u64,
}

impl PausePlan {
    fn from_pictures(t: u64, pictures: &Pictures) -> Self {
        let first = pictures.iter().flatten().next().unwrap().0;
        let at = pictures
            .iter()
            .position(|p| p.is_some_and(|(c, _)| c != first))
            .unwrap();
        let (camera, source) = pictures[at].unwrap();
        let cut = pictures
            .iter()
            .position(|&p| p == Some((camera, source + 1)))
            .unwrap();
        let after = pictures
            .iter()
            .position(|&p| p == Some((camera, source + 2)))
            .unwrap();
        Self {
            camera,
            at: t + at as u64,
            cut: t + cut as u64,
            resume: t + after as u64 + 4,
        }
    }

    fn edit(
        &self,
        pair: &mut [Schedule; 2],
        pictures: &mut Pictures,
        t: u64,
        media: &mut CameraMedia,
    ) {
        if !(self.cut..=self.cut + 2).contains(&t) {
            return;
        }
        let pending = media.issue(&mut pair[self.camera]);
        let bus = Bus::Programme;
        let last = t / 64 * 64 + 63;
        let original = self.resume - 3;
        if t == self.cut {
            let (_, _, suffix) =
                Schedule::pause(pair, bus, self.camera, self.at, t, original - t, last).unwrap();
            assert_eq!(suffix.unwrap().at, original);
            pictures.push_front(pictures[0]);
        } else if t == self.cut + 1 {
            let extend = |s: &mut [Schedule], end| {
                Schedule::extend_pause(s, bus, self.camera, self.cut, original, self.resume, end)
            };
            // The model's expanded suffix determines the exact last legal tick.
            let finish = t + pictures.len() as u64 + 3;
            assert!(extend(pair, finish - 2).is_err());
            let (_, moved) = extend(pair, finish - 1).unwrap();
            assert_eq!(moved.finish(), Some(finish));
            assert!(finish <= last + 1);
            assert!(extend(pair, last).is_err());
            let frozen = pictures[0];
            for _ in 0..3 {
                pictures.push_front(frozen);
            }
        } else {
            let new = self.resume - 2;
            assert!(
                Schedule::resume(pair, bus, self.camera, self.cut, self.resume + 1, new).is_err()
            );
            if (t / 64).is_multiple_of(2) {
                Schedule::resume(pair, bus, self.camera, self.cut, self.resume, new).unwrap();
                let frozen = pictures[0];
                for _ in 0..2 {
                    assert_eq!(pictures.pop_front(), Some(frozen));
                }
            }
        }
        media.complete(&mut pair[self.camera], pending);
    }
}

fn check_delayed_output(
    pair: &[Schedule; 2],
    switch: &mut Switcher,
    bus: Bus,
    t: u64,
    want: Option<(usize, u64)>,
    media: &[CameraMedia; 2],
) -> bool {
    let lag = pair[0].capture_lag();
    let plan = switch.decision(pair, bus, t).map(|d| (d.camera, d.source));
    assert_eq!(plan, want, "plan lag={lag} tick={t} {bus:?}");
    let (camera, out) = switch.select(pair, bus);
    match (want, out) {
        (None, Output::Black) => false,
        (Some((angle, n)), Output::Frame { source, buffer }) => {
            assert_eq!((camera, source), (angle, n));
            assert!(!missing(angle, n, lag));
            assert_eq!(media[camera].buffers[buffer], Some(n));
            false
        }
        (Some((angle, n)), Output::Miss { source }) if missing(angle, n, lag) => {
            assert_eq!((camera, source), (angle, n));
            true
        }
        _ => panic!(
            "delay={} lag={lag} tick={t} {bus:?} expected={want:?} got {camera}:{out:?}",
            switch.delay()
        ),
    }
}

#[derive(Default)]
struct CameraMedia {
    disk: [Option<u64>; 32],
    buffers: [Option<u64>; SLOTS],
    discarded: usize,
}

impl CameraMedia {
    fn capture(&mut self, s: &mut Schedule, camera: usize, t: u64) {
        s.advance();
        let lag = s.capture_lag();
        let Some(source) = t.checked_sub(lag) else {
            return;
        };
        if !missing(camera, source, lag) {
            let w = s.storage.capture(source).unwrap();
            self.disk[w.disk] = Some(source);
            s.storage.complete(w.buffer, true);
        }
    }

    fn issue(&self, s: &mut Schedule) -> [Option<Request>; READS] {
        let mut pending = [None; READS];
        for slot in &mut pending {
            let Some(read) = s.storage.prefetch() else {
                break;
            };
            assert_eq!(self.disk[read.disk], Some(read.source));
            *slot = Some(read);
        }
        pending
    }

    fn complete(&mut self, s: &mut Schedule, pending: [Option<Request>; READS]) {
        for read in pending.into_iter().rev().flatten() {
            // A revision may update the window but never the issued transfer.
            let owned = s.storage.outstanding(read.buffer).unwrap();
            assert_eq!(
                owned,
                Request {
                    window: owned.window,
                    ..read
                }
            );
            assert_eq!(self.disk[read.disk], Some(read.source));
            self.buffers[read.buffer] = self.disk[read.disk];
            s.storage.complete(read.buffer, true);
            if s.storage.ready(read.source) != Some(read.buffer) {
                self.discarded += 1;
            }
        }
        s.storage.assert_consistent();
    }

    fn deliver(&mut self, s: &mut Schedule) {
        let pending = self.issue(s);
        for &read in pending.iter().flatten() {
            assert_eq!(s.storage.outstanding(read.buffer), Some(read));
        }
        let before = self.discarded;
        self.complete(s, pending);
        assert_eq!(self.discarded, before);
    }
}

// Plan the first half of each block in advance. The oracle stores the
// camera pair at each tick, not an ordered cut queue like the switcher.
#[derive(Default)]
struct RoutePlan {
    expected: [[usize; 2]; 8],
    cut_bus: usize,
}

impl RoutePlan {
    fn step(&mut self, switch: &mut Switcher, rng: &mut Seed, t: u64, routes: &mut [usize; 2]) {
        match t % 16 {
            0 => *self = route_block(switch, rng, t, *routes),
            3 => revise_routes(switch, t, self),
            _ => {}
        }
        if let Some(&selection) = self.expected.get(usize::try_from(t % 16).unwrap()) {
            *routes = selection;
        } else {
            immediate_route(switch, rng, t, routes);
        }
    }
}

fn route_block(switch: &mut Switcher, rng: &mut Seed, t: u64, initial: [usize; 2]) -> RoutePlan {
    let mut expected = [initial; 8];
    let bus = rng.pick(2);
    let camera = 1 - initial[bus];
    let cut = Cut { at: t + 2, camera };
    switch.cut(Bus::ALL[bus], cut, t).unwrap();
    for pair in &mut expected[2..] {
        pair[bus] = camera;
    }
    for offset in [4, 7] {
        switch.take_at(t + offset, t).unwrap();
        for pair in &mut expected[usize::try_from(offset).unwrap()..] {
            pair.swap(0, 1);
        }
    }
    // Retiming the earlier cut must not change either accepted take.
    switch.revise(Bus::ALL[bus], cut, Some(t + 5), t).unwrap();
    expected[2..4].fill(initial);
    for pair in &mut expected[5..7] {
        pair[bus] = camera;
    }
    assert!(switch.take_at(t + 5, t).is_err());
    RoutePlan {
        expected,
        cut_bus: bus,
    }
}

// Revise the first take one tick before it would air. The single cut at
// offset five and the second take at seven retain their original values.
fn revise_routes(switch: &mut Switcher, t: u64, plan: &mut RoutePlan) {
    let expected = &mut plan.expected;
    let first = expected[4];
    let old = t + 1;
    let stale = [first[0], 1 - first[1]];
    let snapshot = |s: &Switcher| Bus::ALL.map(|b| s.cuts(b).collect::<Vec<_>>());
    let before = snapshot(switch);
    for (sources, destination) in [(stale, None), (first, Some(t + 2)), (first, Some(t - 1))] {
        assert!(switch.revise_take(sources, old, destination, t).is_err());
        assert_eq!(snapshot(switch), before);
    }
    let destination = match (t / 16) % 4 {
        0 => return,
        1 => {
            expected[3] = first;
            Some(t)
        }
        mode => {
            let mut selection = expected[3];
            expected[4] = selection;
            selection[plan.cut_bus] = 1 - selection[plan.cut_bus];
            expected[5] = selection;
            if mode == 2 {
                expected[6] = first;
                Some(t + 3)
            } else {
                expected[6] = selection;
                None
            }
        }
    };
    switch.revise_take(first, old, destination, t).unwrap();
    assert!(switch.revise_take(first, old, None, t).is_err());
    for b in Bus::ALL {
        assert!(switch.cuts(b).all(|cut| cut.at != old));
    }
}

fn immediate_route(switch: &mut Switcher, rng: &mut Seed, t: u64, routes: &mut [usize; 2]) {
    match rng.pick(5) {
        0 => {
            switch.take(t).unwrap();
            routes.swap(0, 1);
        }
        1 | 2 => {
            let i = rng.pick(2);
            routes[i] = rng.pick(2);
            switch
                .cut(
                    Bus::ALL[i],
                    Cut {
                        camera: routes[i],
                        at: t,
                    },
                    t,
                )
                .unwrap();
        }
        _ => {}
    }
}

#[test]
fn delayed_edits_against_expanded_picture_identities() {
    for (delay, lag) in [(2, 0), (7, 0), (16, 0), (3, 1), (7, 5), (16, 9)] {
        let mut pair = [0, 1].map(|_| Schedule::delayed(32, delay).unwrap().with_capture_lag(lag));
        let mut misses = 0;
        let mut switch = Switcher::new(delay);
        let mut rng = Seed(0xdeadbeef + delay as u64);
        let mut routes = [0, 1];
        let mut planned = RoutePlan::default();
        let mut media = [CameraMedia::default(), CameraMedia::default()];
        let mut expected = [VecDeque::new(), VecDeque::new()];
        let mut pause = None;
        for t in 0..8192u64 {
            if t >= 64 && t % 64 == 0 {
                assert!(expected.iter().all(VecDeque::is_empty));
                expected = prepare_highlight(&mut pair, &mut rng, t, lag);
                if lag == 0 {
                    pause = Some(PausePlan::from_pictures(t, &expected[0]));
                } else {
                    book_separate_still(&mut pair, &mut expected[0], t, lag);
                }
            }
            if lag != 0 {
                edit_running_highlight(&mut pair, &mut expected, t)
            } else if let Some(plan) = &pause {
                plan.edit(&mut pair, &mut expected[0], t, &mut media[plan.camera]);
            }
            planned.step(&mut switch, &mut rng, t, &mut routes);
            for (s, camera) in pair.iter_mut().zip(&mut media) {
                camera.deliver(s);
            }
            for (i, bus) in Bus::ALL.into_iter().enumerate() {
                check_return(&pair, &switch, bus, t, &expected[i]);
                let insert = expected[i].pop_front().flatten();
                let feed = t.checked_sub(delay as u64).map(|n| (routes[i], n));
                assert_eq!(
                    switch.underlying(bus, t).map(|d| (d.camera, d.source)),
                    feed
                );
                let want = insert.or(feed);
                misses += usize::from(check_delayed_output(
                    &pair,
                    &mut switch,
                    bus,
                    t,
                    want,
                    &media,
                ));
            }
            for (camera, s) in pair.iter_mut().enumerate() {
                media[camera].capture(s, camera, t);
            }
        }
        assert!(expected.iter().all(VecDeque::is_empty));
        assert_eq!(misses > 0, lag != 0);
        assert_eq!(media.iter().any(|m| m.discarded > 0), lag == 0);
    }
}

type Pictures = VecDeque<Option<(usize, u64)>>;

fn replay_elapsed_feed(pair: &mut [Schedule; 2], history: &VecDeque<u64>) -> [Pictures; 2] {
    let mut pictures = [Pictures::new(), Pictures::new()];
    let t = pair[0].next();
    let lag = pair[0].capture_lag();
    let complete = [0, 1].map(|camera| history.iter().all(|&n| !missing(camera, n, lag)));
    let mark = Schedule::mark_feed(pair, 8, 2);
    assert_eq!(mark.is_ok(), complete == [true, true]);
    if let Ok(h) = mark {
        assert_eq!(
            (h.start, h.end, h.until),
            (history[0], history[7] + 1, t + 2)
        );
    } else {
        assert!(pair.iter().all(|s| s.storage.holds().is_empty()));
    }
    for (camera, bus) in Bus::ALL.into_iter().enumerate() {
        let (speed, repeats) = [(Speed::Quarter, 4), (Speed::Half, 2)][camera];
        let result = match mark {
            Ok(h) if camera == 1 => Schedule::recall(pair, bus, camera, h, speed),
            _ => Schedule::instant_feed(pair, bus, camera, 8, speed),
        };
        assert_eq!(result.is_ok(), complete[camera]);
        if complete[camera] {
            pictures[camera].resize(3, None);
            for &source in history {
                pictures[camera].extend(std::iter::repeat_n(Some((camera, source)), repeats));
            }
        }
    }
    pictures
}

struct FeedRoute {
    camera: usize,
    switched: usize,
    rejected: usize,
    avoided: usize,
}

impl FeedRoute {
    fn new(camera: usize) -> Self {
        Self {
            camera,
            switched: 0,
            rejected: 0,
            avoided: 0,
        }
    }

    // Called on the final expanded insert picture. The chosen angle becomes
    // visible on the next tick, even when both buses then use one buffer.
    fn change(&mut self, pair: &[Schedule; 2], switch: &mut Switcher, bus: Bus, t: u64) {
        let at = t + 1;
        let lag = pair[0].capture_lag();
        let source = at - switch.delay() as u64;
        let camera = 1 - self.camera;
        let cut = Cut { at, camera };
        assert!(
            switch
                .return_cut(pair, bus, Cut { at: at + 1, camera })
                .is_err()
        );
        let result = switch.return_cut(pair, bus, cut);
        if missing(camera, source, lag) {
            assert_eq!(result, Err("alternate return grain not available"));
            self.rejected += 1;
            assert!(switch.cuts(bus).next().is_none());
        } else {
            result.unwrap();
            self.switched += 1;
            self.avoided += usize::from(missing(self.camera, source, lag));
            self.camera = camera;
            assert!(switch.return_cut(pair, bus, cut).is_err());
            assert!(switch.cuts(bus).eq([cut]));
        }
        let planned = switch.underlying(bus, at).unwrap();
        assert_eq!((planned.camera, planned.source), (self.camera, source));
        // The two gap patterns never overlap, so either accepting the cut
        // or retaining the original route must yield a complete return.
        assert!(!missing(self.camera, source, lag));
    }
}

#[test]
fn elapsed_feed_replays_survive_mark_expiry_and_recording_wrap() {
    // The 37-tick booking interval visits every phase of the 64-tick gap pattern.
    for (delay, lag) in [(2, 0), (7, 5), (16, 9)] {
        let slots = delay + WRITES + 8;
        let mut pair = [0, 1].map(|_| {
            Schedule::delayed(slots, delay)
                .unwrap()
                .with_capture_lag(lag)
        });
        let mut switch = Switcher::new(delay);
        let mut media = [CameraMedia::default(), CameraMedia::default()];
        let mut history = VecDeque::with_capacity(8);
        let mut expected = [Pictures::new(), Pictures::new()];
        let mut accepted = [0; 2];
        let mut routes = [0, 1].map(FeedRoute::new);
        for t in 0..37 * 65u64 {
            if t > 0 && t % 37 == 0 {
                assert!(expected.iter().all(Pictures::is_empty));
                expected = replay_elapsed_feed(&mut pair, &history);
                for i in 0..2 {
                    accepted[i] += usize::from(!expected[i].is_empty());
                }
            }
            if t % 37 == 3 {
                assert!(pair.iter().all(|s| s.storage.holds().is_empty()));
            }
            let feed = t.checked_sub(delay as u64);
            for i in 0..2 {
                media[i].deliver(&mut pair[i]);
            }
            for (i, bus) in Bus::ALL.into_iter().enumerate() {
                check_return(&pair, &switch, bus, t, &expected[i]);
                let insert = expected[i].pop_front().flatten();
                if insert.is_some() && expected[i].is_empty() {
                    routes[i].change(&pair, &mut switch, bus, t);
                }
                let want = insert.or_else(|| feed.map(|source| (routes[i].camera, source)));
                check_delayed_output(&pair, &mut switch, bus, t, want, &media);
            }
            if let Some(source) = feed {
                if history.len() == 8 {
                    history.pop_front();
                }
                history.push_back(source);
            }
            for i in 0..2 {
                media[i].capture(&mut pair[i], i, t);
            }
        }
        // Eight-frame windows intersect a run of N gaps in N + 7 phases.
        assert_eq!(accepted, if lag == 0 { [64, 64] } else { [54, 52] });
        for (route, total) in routes.iter().zip(accepted) {
            assert_eq!(route.switched + route.rejected, total);
            assert!(route.switched > 0);
            assert_eq!(route.rejected > 0, lag != 0);
            assert_eq!(route.avoided > 0, lag != 0);
        }
        assert!(expected.iter().all(Pictures::is_empty));
    }
}

fn check_return(pair: &[Schedule; 2], switch: &Switcher, bus: Bus, tick: u64, pictures: &Pictures) {
    let remaining = pictures.iter().take_while(|p| p.is_some()).count();
    let current = switch.decision(pair, bus, tick).and_then(|d| d.insert);
    assert_eq!(current.is_some(), remaining != 0);
    if let Some(clip) = current {
        assert_eq!(
            Schedule::block_finish(pair, bus, clip),
            tick + remaining as u64
        );
    }
}

fn book_separate_still(pair: &mut [Schedule; 2], programme: &mut Pictures, t: u64, lag: u64) {
    // The longest moving sequence ends at offset 60. Leave at least
    // one tick of delayed feed so this booking is a separate block.
    assert!(programme.len() <= 60);
    let camera = usize::from((t / 128).is_multiple_of(2));
    let source = t - lag - 1;
    let still = Clip::freeze(source, t + 61, 3).unwrap();
    Schedule::sequence(pair, Bus::Programme, &[(camera, still)]).unwrap();
    programme.resize(61, None);
    programme.resize(64, Some((camera, source)));
}

fn prepare_highlight(pair: &mut [Schedule; 2], rng: &mut Seed, t: u64, lag: u64) -> [Pictures; 2] {
    // Each 64-tick round inserts 12 source frames into two outputs at
    // different times. Delay 16 fills the entire admission budget.
    let h = Schedule::mark(pair, 12, 20).unwrap();
    let edge = t - lag;
    assert_eq!((h.start, h.end), (edge - 12, edge));
    let camera = rng.pick(2);
    let rates = [(Speed::Normal, 1), (Speed::Half, 2), (Speed::Quarter, 4)];
    let (left, a) = rates[rng.pick(3)];
    let (right, b) = rates[rng.pick(3)];
    let start = t + 4;
    let cut = start + 6 * a;
    let end = cut + 6 * b;
    let shots = [
        (
            camera,
            Clip {
                start: edge - 12,
                end: edge - 6,
                at: start,
                speed: left,
            },
        ),
        (
            1 - camera,
            Clip {
                start: edge - 6,
                end: edge,
                at: cut,
                speed: right,
            },
        ),
    ];
    Schedule::sequence(pair, Bus::Preview, &shots).unwrap();
    let (mode, head, tail) = if rng.pick(2) == 0 {
        (Promotion::WholeShots, 0, 0)
    } else {
        (
            Promotion::Range,
            1 + rng.pick(2) as u64,
            1 + rng.pick(2) as u64,
        )
    };
    let promoted =
        Schedule::copy_preview(pair, start + head * a, end - tail * b, t + 12, mode).unwrap();
    assert_eq!(promoted.count(), 2);
    assert!(Schedule::promote(pair, start, end, t + 13).is_err());
    let mut preview = Pictures::from([None; 4]);
    let mut programme = Pictures::from([None; 12]);
    for source in edge - 12..edge {
        let (angle, copies) = if source < edge - 6 {
            (camera, a)
        } else {
            (1 - camera, b)
        };
        for _ in 0..copies {
            if (edge - 12 + head..edge - tail).contains(&source) {
                programme.push_back(Some((angle, source)));
            }
            preview.push_back(Some((angle, source)));
        }
    }
    if rng.pick(2) == 0 {
        pair[1 - camera].cancel(Bus::Preview, cut).unwrap();
        preview.truncate(usize::try_from(cut - t).unwrap());
    }
    [programme, preview]
}

#[test]
fn seeded_live_programmes() {
    for (seed, size) in [(17, WRITES + 1), (0xcafe, 13), (0x51de, 31)] {
        simulate(seed, size, 3000);
    }
}

#[test]
#[ignore = "extended deterministic CPU-only simulation"]
fn million_tick_programmes() {
    for seed in 1..=64 {
        let size = WRITES + 1 + usize::try_from(seed % 31).unwrap();
        simulate(seed * 0x1_0000_01b3, size, 16_384);
    }
}

fn simulate(seed: u64, size: usize, ticks: u64) {
    eprintln!("seed={seed:#x}, disk={size}");
    let mut rng = Seed(seed);
    let mut sim = Sim::new(size);
    let mut accepted = 0;
    for source in 0..ticks {
        sim.capture(source);
        if rng.pick(3) == 0 {
            let start = sim.disk[rng.pick(size)].unwrap_or(source);
            let end = match rng.pick(12) {
                0 => start.saturating_sub(1),
                1 => start,
                2 => start + size as u64,
                3..=6 => start + 1,
                _ => start + 1 + rng.pick(size - WRITES) as u64,
            };
            let at = match rng.pick(16) {
                0 => u64::MAX,
                1 => source.saturating_sub(1),
                _ => source + rng.pick(READS + 4) as u64,
            };
            let speed = [Speed::Half, Speed::Normal, Speed::Quarter][rng.pick(3)];
            accepted += usize::from(sim.book(start, end, at, speed));
        }
        sim.prefetch();
        for _ in 0..rng.pick(4) {
            if sim.pending.is_empty() {
                break;
            }
            sim.complete(rng.pick(sim.pending.len()), rng.pick(9) != 0);
        }
        sim.prefetch();
        sim.publish();
    }
    assert!(accepted > 30);
    while !sim.pending.is_empty() {
        sim.complete(0, true);
    }
    while !sim.programme.is_empty() {
        sim.publish();
    }
    sim.publish();
    assert!(sim.held.is_empty());
}

#[test]
fn rebook_after_miss_while_previous_read_is_still_pending() {
    let mut schedule = Schedule::new(WRITES + 1);
    let write = schedule.storage.capture(0).unwrap();
    schedule.storage.complete(write.buffer, true);
    let clip = Clip {
        start: 0,
        end: 1,
        at: 0,
        speed: Speed::Normal,
    };
    schedule.book(clip).unwrap();
    let late = schedule.storage.prefetch().unwrap();
    assert_eq!(schedule.output(), Output::Miss { source: 0 });
    schedule.advance();

    let next = Clip { at: 1, ..clip };
    let accepted = schedule.book(next).is_ok();
    let early = schedule.storage.prefetch();
    schedule.storage.complete(late.buffer, true);
    if !accepted {
        assert!(early.is_none());
        schedule.book(next).unwrap();
    }
    assert_eq!(schedule.output(), Output::Miss { source: 0 });
    let fresh = early.or_else(|| schedule.storage.prefetch()).unwrap();
    assert_eq!(fresh.window.unwrap().deadline, Some(1));
    schedule.storage.complete(fresh.buffer, true);
    assert_eq!(
        schedule.output(),
        Output::Frame {
            source: 0,
            buffer: fresh.buffer
        }
    );
}

#[test]
fn delayed_dispatch_after_rebooking_still_serves_the_second_tick() {
    let mut sim = Sim::new(WRITES + 1);
    sim.capture(0).unwrap();
    sim.complete(0, true);
    assert!(sim.book(0, 1, 0, Speed::Normal));
    sim.prefetch();
    sim.publish(); // The first booking expires while the kernel owns the cell.
    assert!(sim.book(0, 1, 1, Speed::Half));
    sim.prefetch();
    sim.publish(); // No new read possible for the first half-speed tick.
    sim.complete(0, true);
    sim.prefetch();
    sim.complete(0, true);
    sim.publish();
    assert!(sim.held.is_empty());
    assert_eq!(sim.schedule.output(), Output::Black);
}

#[test]
fn second_presentation_can_still_use_a_late_read() {
    let mut s = Schedule::new(WRITES + 1);
    let write = s.storage.capture(0).unwrap();
    s.storage.complete(write.buffer, true);
    let clip = Clip {
        start: 0,
        end: 1,
        at: 0,
        speed: Speed::Half,
    };
    assert!(
        s.book(Clip {
            at: u64::MAX - 1,
            ..clip
        })
        .is_err()
    );
    s.book(clip).unwrap();
    let read = s.storage.prefetch().unwrap();
    assert!(s.storage.prefetch().is_none());
    assert_eq!(s.output(), Output::Miss { source: 0 });
    s.advance();
    s.storage.complete(read.buffer, true);
    assert_eq!(
        s.output(),
        Output::Frame {
            source: 0,
            buffer: read.buffer
        }
    );
    s.advance();
    assert_eq!(s.output(), Output::Black);
}
