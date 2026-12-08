//! When the periodic journal snapshot may be taken, and what it is tagged
//! with. Pure: safe on the matching thread.

/// What the periodic snapshot does in one loop iteration.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SnapshotStep {
    /// Not due yet, or due while delivered frames still wait in the inbound
    /// ring (no applied position): try again next iteration.
    Wait,
    /// Due, but this many publishers feed the order stream: one tag cannot
    /// describe their input; skip this interval.
    SkipPublishers(i64),
    /// Take it, tagged with the end of the last applied frame.
    Take { session: i32, position: i64 },
}

/// `due`: the interval has passed. `applied`: (session, end position) of
/// the last applied frame, `None` while frames wait in the ring.
/// `live_images`: publishers currently on the order stream.
pub(crate) fn snapshot_step(
    due: bool,
    applied: Option<(i32, i64)>,
    live_images: i64,
) -> SnapshotStep {
    match applied {
        Some(_) if !due => SnapshotStep::Wait,
        None => SnapshotStep::Wait,
        Some(_) if live_images > 1 => SnapshotStep::SkipPublishers(live_images),
        Some((session, position)) => SnapshotStep::Take { session, position },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Due while frames still wait in the inbound ring (the subscriber
    /// reports no applied position): nothing this iteration. The next
    /// iteration that finds the ring empty takes it.
    #[test]
    fn a_due_snapshot_waits_for_an_empty_inbound_ring() {
        assert_eq!(snapshot_step(true, None, 1), SnapshotStep::Wait);
        assert_eq!(
            snapshot_step(true, Some((7, 4_096)), 1),
            SnapshotStep::Take {
                session: 7,
                position: 4_096
            }
        );
    }

    #[test]
    fn nothing_before_the_interval_is_due() {
        assert_eq!(
            snapshot_step(false, Some((7, 4_096)), 1),
            SnapshotStep::Wait
        );
    }

    /// Two concurrent publishers: one (recording, position) tag cannot
    /// describe their input, so the interval is skipped (with a warning).
    #[test]
    fn a_second_concurrent_publisher_skips_the_snapshot() {
        assert_eq!(
            snapshot_step(true, Some((7, 4_096)), 2),
            SnapshotStep::SkipPublishers(2)
        );
        // Still waits for the ring first; skipping is decided on a tag.
        assert_eq!(snapshot_step(true, None, 2), SnapshotStep::Wait);
    }
}
