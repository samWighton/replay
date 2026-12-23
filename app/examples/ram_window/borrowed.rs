//! On a fixture wrap a slow proxy might still be reading the old stamp.
//! Keep the interior immutable and assemble the new two edge rows for
//! the synchronous MXL scatter copy. No full-frame scratch allocation.
use super::{BYTES, Camera};
use replay_processing::v210::ROW_BYTES;

pub(super) fn bands<'a>(
    picture: &'a [u8],
    tick: usize,
    camera: usize,
    edges: &'a mut [u8; 2 * ROW_BYTES],
) -> [&'a [u8]; 3] {
    let middle = ROW_BYTES..BYTES - ROW_BYTES;
    edges[..ROW_BYTES].copy_from_slice(&picture[..middle.start]);
    edges[ROW_BYTES..].copy_from_slice(&picture[middle.end..]);
    Camera::stamp(edges, tick, camera);
    [&edges[..ROW_BYTES], &picture[middle], &edges[ROW_BYTES..]]
}

#[test]
fn restamping_borrowed_fixture_never_alters_earlier_grain() {
    let mut frame = Camera::pattern(7);
    Camera::stamp(&mut frame, 2, 7);
    let mut expected = frame.clone();
    Camera::stamp(&mut expected, 10, 7);
    let mut scratch = [0; 2 * ROW_BYTES];
    let views = bands(&frame, 10, 7, &mut scratch);
    assert_eq!(views[1].as_ptr(), frame[ROW_BYTES..].as_ptr());
    assert_eq!(views.concat(), expected);
    assert!(Camera::matches(&frame, 2, 7, Some(&expected)));
}
