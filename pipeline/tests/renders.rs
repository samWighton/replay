use replay_pipeline::{
    Budget, Decision, Grain, Pair, Plan,
    renders::{Blocked, Pool, Recent},
};

#[test]
fn processor_history_returns_evicted_owners_and_workers_keep_their_input() {
    use std::sync::Arc;
    let a = Grain {
        flow: 3,
        timestamp: 100,
    };
    let b = Grain { flow: 6, ..a };
    let next = Grain {
        timestamp: 101,
        ..a
    };
    let mut history = Recent::new(2);
    assert!(history.remember(a, Arc::new([7])).is_none());
    assert!(history.get(b).is_none());
    assert!(history.get(next).is_none());
    let worker = Arc::clone(history.get(a).unwrap());
    assert!(history.remember(b, Arc::new([8])).is_none());
    let displaced = history.remember(next, Arc::new([9])).unwrap();
    assert!(Arc::ptr_eq(&displaced, &worker));
    assert!(history.get(a).is_none());
    assert_eq!(**history.get(b).unwrap(), [8]);
    assert_eq!(**history.get(next).unwrap(), [9]);
    drop(displaced);
    assert_eq!(*worker, [7]);
    assert_eq!(Recent::new(0).remember(a, 42), Some(42));
}

fn frame(at: u64, revision: u64) -> Plan {
    Budget {
        read: 1,
        process: 1,
        publish: 1,
        eager: 10,
    }
    .plan(
        0,
        Pair {
            source: 1,
            proxy: 2,
            production: 3,
        },
        Decision {
            source: 1,
            timestamp: 0,
            presentation: at,
            transform: revision.into(),
            revision,
        },
    )
    .unwrap()
}

#[test]
fn staged_picture_stays_owned_while_the_next_worker_reuses_the_spare() {
    let mut pool = Pool::new([vec![41]].into_iter());
    let mut staged = vec![7];
    let spare = staged.as_ptr();
    let first = frame(8, 0);
    let worker = pool.start(first, first.production).unwrap();
    assert!(matches!(pool.complete(worker, true), Ok(true)));
    pool.advance_to(7);
    std::mem::swap(&mut staged, pool.handoff_mut(first).unwrap());
    assert!(pool.handoff(first).is_none());
    let next = frame(9, 0);
    let mut worker = pool.start(next, next.production).unwrap();
    assert_eq!(worker.pixels_mut().as_ptr(), spare);
    worker.pixels_mut()[0] = 42;
    assert_eq!(staged, [41]);
    assert!(matches!(pool.complete(worker, true), Ok(true)));
    pool.advance_to(8);
    assert_eq!(pool.handoff(next).unwrap(), &[42]);
}

#[test]
fn recut_keeps_earlier_output_and_does_not_reuse_an_inflight_buffer() {
    let mut pool = Pool::new([vec![0], vec![0]].into_iter());
    let first = frame(8, 0);
    let old = frame(9, 0);
    let new = frame(9, 1);
    let mut a = pool.start(first, first.production).unwrap();
    a.pixels_mut()[0] = 41;
    let b = pool.start(old, old.production).unwrap();
    assert!(matches!(pool.complete(a, true), Ok(true)));
    assert_eq!(pool.invalidate_from(9), 1);
    assert_eq!(pool.start(new, new.production).err(), Some(Blocked::Full));
    assert!(matches!(pool.complete(b, true), Ok(false)));
    let mut c = pool.start(new, new.production).unwrap();
    c.pixels_mut()[0] = 42;
    assert!(matches!(pool.complete(c, true), Ok(true)));
    assert!(pool.handoff(first).is_none());
    pool.advance_to(7);
    assert_eq!(pool.handoff(first).unwrap(), &[41]);
    assert!(pool.handoff(first).is_none());
    pool.advance_to(8);
    assert_eq!(pool.handoff(new).unwrap(), &[42]);
}

#[test]
fn a_foreign_or_late_completion_cannot_fill_a_miss() {
    let mut original = Pool::new([0].into_iter());
    let mut replacement = Pool::new([0].into_iter());
    let p = frame(8, 0);
    let job = original.start(p, p.production).unwrap();
    let own = replacement.start(p, p.production).unwrap();
    let job = replacement.complete(job, true).unwrap_err();
    original.advance_to(7);
    assert!(original.handoff(p).is_none());
    assert!(matches!(original.complete(job, true), Ok(false)));
    replacement.advance_to(8);
    assert!(matches!(replacement.complete(own, true), Ok(false)));
    assert_eq!(replacement.ready(), 0);
}

#[test]
fn proxy_wrong_revision_and_failed_render_never_reach_output() {
    let mut pool = Pool::new([0].into_iter());
    let p = frame(8, 0);
    assert_eq!(pool.start(p, p.proxy).err(), Some(Blocked::WrongGrain));
    let job = pool.start(p, p.production).unwrap();
    assert!(matches!(pool.complete(job, false), Ok(false)));
    let retry = pool.start(p, p.production).unwrap();
    assert!(matches!(pool.complete(retry, true), Ok(true)));
    assert_eq!(
        pool.start(p, p.production).err(),
        Some(Blocked::AlreadyScheduled)
    );
    pool.advance_to(7);
    assert!(pool.handoff(frame(8, 1)).is_none());
    assert!(pool.handoff(p).is_none());
    assert_eq!(pool.ready(), 0);
}
