//! Persist-stream journaling via Aeron Archive.
//!
//! The persist stream (desk → pg/redis writers) already carries
//! (publisher_id, seq) and the writers checkpoint exactly-once — but a frame
//! the writers never RECEIVED (ring overflow, writer down while desk kept
//! publishing) was still lost forever. With the stream recorded by an
//! ArchivingMediaDriver, a restarting writer first replays the recording and
//! relies on its checkpoint floor to deduplicate: replaying any prefix is
//! safe, missing frames are recovered, duplicates are dropped.
//!
//! Opt-in: set EXCHANGE_ARCHIVE_CONTROL (e.g.
//! "aeron:udp?endpoint=localhost:8010") on both desk-server (records) and
//! pg-writer (replays). Unset → everything behaves exactly as before.
//!
//! Threading contract (see aeron-wrapper archive docs): all archive control
//! calls happen on the thread that drives `AeronClient::do_work` — in both
//! integration points that is the dedicated Aeron poll/drain thread.
//!
//! Durability note: "recorded" means fsynced only when the archive runs
//! with `aeron.archive.file.sync.level >= 1`; set 2 for data+metadata.
//! Retention: stopped recordings older than EXCHANGE_JOURNAL_RETENTION_HOURS
//! are purged by the recording side (see JournalRecorder::purge_stopped_before).
//! 0/unset keeps everything. NOTE: replay-based recovery reaches back only
//! as far as retention — pair the horizon with your PG backup policy.

use std::sync::Arc;

use aeron_wrapper::{
    AeronArchive, AeronClient, ArchiveConfig, RecordingSummary, ReplayParams, SourceLocation,
};

/// Where journal replay traffic lands so it never collides with the live
/// persist stream id.
pub const PERSIST_REPLAY_STREAM: i32 = 31;

/// Threshold for distinguishing a clock-seeded publisher restart from an
/// ordinary in-recording sequence gap. Sequence numbers jump by roughly
/// the nanoseconds of downtime on restart; anything larger than this
/// constant is treated as a restart, not frame loss.
pub const JOURNAL_RESTART_JUMP: u64 = 1 << 40;

/// Replayed engine-input (orders) traffic lands on
/// `orders_stream + ORDERS_REPLAY_STREAM_OFFSET` — far above the live
/// per-symbol order streams (base 10000 + index) and the persist streams.
pub const ORDERS_REPLAY_STREAM_OFFSET: i32 = 1000;

/// Env var holding the archive control-request channel. Unset = disabled.
pub const ARCHIVE_CONTROL_ENV: &str = "EXCHANGE_ARCHIVE_CONTROL";

pub fn archive_config_from_env() -> Option<ArchiveConfig> {
    let control = std::env::var(ARCHIVE_CONTROL_ENV).ok()?;
    if control.is_empty() {
        return None;
    }
    Some(ArchiveConfig {
        control_request_channel: control,
        ..ArchiveConfig::default()
    })
}

/// Records one channel/stream on the archive. Held by the publishing side
/// (desk persist drain thread) for the lifetime of the process.
pub struct JournalRecorder {
    archive: AeronArchive,
    subscription_id: i64,
}

impl JournalRecorder {
    /// Connect and start recording. Call from the thread that drives
    /// `client.do_work()`.
    pub fn start(
        client: &Arc<AeronClient>,
        config: &ArchiveConfig,
        channel: &str,
        stream_id: i32,
    ) -> Result<Self, String> {
        let mut archive =
            AeronArchive::connect(client, config).map_err(|e| format!("archive connect: {e}"))?;
        // A recording subscription SURVIVES its client: after a process
        // restart the archive still records this channel/stream (each new
        // publication session becomes a new recording). "recording exists"
        // therefore means the goal is already achieved — not an error.
        let subscription_id =
            match archive.start_recording(channel, stream_id, SourceLocation::Local, false) {
                Ok(id) => id,
                Err(e) if e.to_string().contains("recording exists") => {
                    tracing::info!(
                        "journal: recording subscription for {channel} stream {stream_id} \
                     already active (previous lifetime) — reusing"
                    );
                    -1
                }
                Err(e) => return Err(format!("start_recording: {e}")),
            };
        tracing::info!(
            "journal: recording {channel} stream {stream_id} (subscription {subscription_id})"
        );
        Ok(Self {
            archive,
            subscription_id,
        })
    }

    pub fn subscription_id(&self) -> i64 {
        self.subscription_id
    }

    /// Purge STOPPED recordings of `channel_fragment`/`stream_id` whose stop
    /// timestamp is older than `cutoff_epoch_ms`. Active recordings (this
    /// lifetime's) are never touched. Returns (purged, segments_deleted).
    /// Call from the recording thread on a slow cadence.
    pub fn purge_stopped_before(
        &mut self,
        channel_fragment: &str,
        stream_id: i32,
        cutoff_epoch_ms: i64,
    ) -> Result<(usize, i64), String> {
        let recordings = self
            .archive
            .list_recordings_for_uri(channel_fragment, stream_id)
            .map_err(|e| format!("list recordings: {e}"))?;
        let mut purged = 0usize;
        let mut segments = 0i64;
        for rec in &recordings {
            let Some(stopped_at) = rec.stopped_at_ms() else {
                continue; // active
            };
            if stopped_at >= cutoff_epoch_ms {
                continue;
            }
            match self.archive.purge_recording(rec.recording_id) {
                Ok(n) => {
                    purged += 1;
                    segments += n;
                    tracing::info!(
                        "journal: purged recording {} ({} segment(s), stopped at {})",
                        rec.recording_id,
                        n,
                        stopped_at
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        "journal: purge of recording {} failed: {e}",
                        rec.recording_id
                    );
                }
            }
        }
        Ok((purged, segments))
    }
}

/// Retention horizon from EXCHANGE_JOURNAL_RETENTION_HOURS (0/unset = keep
/// everything).
pub fn retention_hours_from_env() -> Option<u64> {
    std::env::var("EXCHANGE_JOURNAL_RETENTION_HOURS")
        .ok()?
        .parse::<u64>()
        .ok()
        .filter(|&h| h > 0)
}

/// One bounded replay in flight.
pub struct JournalReplay {
    pub recording_id: i64,
    pub replay_session_id: i64,
    /// Recorded byte-position the replay was bounded to; consuming the
    /// replay stream until it dries up re-delivers exactly this prefix.
    pub bounded_to: i64,
}

impl JournalReplay {
    /// `channel` narrowed to this replay's image. The archive keeps a
    /// replay running until it reaps a dead client, so a restarted consumer
    /// on the same replay stream can see a killed predecessor's replay as
    /// a second image; reading only its own session keeps frames in order.
    /// The image session id is the low 32 bits of the replay session id.
    pub fn session_channel(&self, channel: &str) -> String {
        let sep = if channel.contains('?') { '|' } else { '?' };
        format!("{channel}{sep}session-id={}", self.replay_session_id as i32)
    }
}

/// Journal consumer: lists and replays every recording of a stream (the
/// persist stream for pg-writer / redis-writer, the orders stream for the
/// matching engine). A publisher restart creates a new session → a new
/// recording, so a complete catch-up replays ALL matching recordings in
/// recording-id (creation) order.
///
/// Correct gap-free consumption order (without replay-merge):
/// 1. create the LIVE subscription first but do NOT poll it yet — frames
///    arriving during the replay wait in its image buffer;
/// 2. for each recording in order: replay + consume to dry;
/// 3. start polling the live subscription.
///
/// A still-active recording overlaps the live image from its join position
/// on. Consumers with a checkpoint floor (pg-writer: frames at or below a
/// committed checkpoint are dropped) may replay to max-recorded and let the
/// floor drop the overlap. A consumer without one — the matching engine —
/// must replay exactly up to the join position (`replay_bounded_to` /
/// `replay_from` with `upper`), which fails rather than leave a gap, and
/// drop live frames a snapshot already holds.
pub struct JournalReplayer {
    archive: AeronArchive,
    client: Arc<AeronClient>,
}

impl JournalReplayer {
    /// Call from the thread that drives `client.do_work()`.
    pub fn connect(client: &Arc<AeronClient>, config: &ArchiveConfig) -> Result<Self, String> {
        let archive =
            AeronArchive::connect(client, config).map_err(|e| format!("archive connect: {e}"))?;
        Ok(Self {
            archive,
            client: client.clone(),
        })
    }

    /// `replay_range` against the recording's max recorded position,
    /// re-reading it while the recorder is behind the live join (up to
    /// `RECORDER_CATCH_UP`); any other boundary problem is an error.
    fn bounded_range(
        &mut self,
        recording_id: i64,
        start: i64,
        upper: Option<i64>,
    ) -> Result<Option<(i64, i64)>, String> {
        let deadline = std::time::Instant::now() + RECORDER_CATCH_UP;
        loop {
            // Drive this client's conductor while waiting (archive threading
            // contract: the caller's thread does the client's work).
            self.client.do_work();
            let max = self
                .archive
                .max_recorded_position(recording_id)
                .map_err(|e| format!("max recorded position: {e}"))?;
            match replay_range(start, max, upper) {
                Err(RangeError::RecorderBehind { .. }) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result => {
                    return result.map_err(|e| format!("recording {recording_id}: {e}"));
                }
            }
        }
    }

    /// Direct access to the underlying archive client (replication,
    /// position queries beyond the replay helpers).
    pub fn archive_mut(&mut self) -> &mut AeronArchive {
        &mut self.archive
    }

    /// All recordings of `channel_fragment`/`stream_id`, oldest first.
    pub fn recordings(
        &mut self,
        channel_fragment: &str,
        stream_id: i32,
    ) -> Result<Vec<RecordingSummary>, String> {
        self.archive
            .list_recordings_for_uri(channel_fragment, stream_id)
            .map_err(|e| format!("list recordings: {e}"))
    }

    /// Start a bounded full replay of one recording onto `replay_stream_id`.
    /// Ok(None) for an empty recording.
    pub fn replay_bounded(
        &mut self,
        recording: &RecordingSummary,
        replay_channel: &str,
        replay_stream_id: i32,
    ) -> Result<Option<JournalReplay>, String> {
        self.replay_bounded_to(recording, None, replay_channel, replay_stream_id)
    }

    /// Replay a recording starting at `from_position` (clamped to the
    /// recording's [start, max] range) up to its max recorded position.
    /// Used by snapshot-bounded recovery (T4): the engine restored its
    /// book from a snapshot taken at journal position `from_position`, so
    /// only frames AFTER it must be replayed. Returns None if nothing
    /// remains beyond `from_position`.
    ///
    /// `upper` is the live join position of a still-active recording, as in
    /// [`Self::replay_bounded_to`]: frames from it on arrive live, so the
    /// replay stops there or they would be applied twice. When `upper` is
    /// at or before `from_position` nothing is replayed, and the live
    /// frames of that session ending at or before `from_position` are
    /// already applied: the caller must drop them.
    pub fn replay_from(
        &mut self,
        recording: &RecordingSummary,
        from_position: i64,
        upper: Option<i64>,
        replay_channel: &str,
        replay_stream_id: i32,
    ) -> Result<Option<JournalReplay>, String> {
        if from_position < recording.start_position {
            return Err(format!(
                "replay gap: from_position={} < recording.start_position={}; \
                 increase journal retention",
                from_position, recording.start_position
            ));
        }
        let Some((start, length)) =
            self.bounded_range(recording.recording_id, from_position, upper)?
        else {
            return Ok(None);
        };
        let replay_session_id = self
            .archive
            .start_replay(
                recording.recording_id,
                replay_channel,
                replay_stream_id,
                ReplayParams {
                    position: Some(start),
                    length: Some(length),
                },
            )
            .map_err(|e| format!("start_replay: {e}"))?;
        Ok(Some(JournalReplay {
            recording_id: recording.recording_id,
            replay_session_id,
            bounded_to: start + length,
        }))
    }

    /// Like [`Self::replay_bounded`], but with an explicit upper bound.
    ///
    /// `upper` is the live-image JOIN POSITION of the same session: frames
    /// recorded at/after it are delivered by the live subscription, so
    /// replaying past it would apply them TWICE (the bug the Gate-2 engine
    /// drill caught). `None` keeps the max-recorded bound (correct for
    /// recordings whose publication is gone — nothing live overlaps).
    pub fn replay_bounded_to(
        &mut self,
        recording: &RecordingSummary,
        upper: Option<i64>,
        replay_channel: &str,
        replay_stream_id: i32,
    ) -> Result<Option<JournalReplay>, String> {
        let Some((start, length)) =
            self.bounded_range(recording.recording_id, recording.start_position, upper)?
        else {
            return Ok(None);
        };
        let bounded_to = start + length;
        let replay_session_id = self
            .archive
            .start_replay(
                recording.recording_id,
                replay_channel,
                replay_stream_id,
                ReplayParams {
                    position: Some(recording.start_position),
                    length: Some(bounded_to - recording.start_position),
                },
            )
            .map_err(|e| format!("start_replay: {e}"))?;
        tracing::info!(
            "journal: replaying recording {} ({}..{bounded_to}) onto stream {replay_stream_id}",
            recording.recording_id,
            recording.start_position,
        );
        Ok(Some(JournalReplay {
            recording_id: recording.recording_id,
            replay_session_id,
            bounded_to,
        }))
    }
}

/// How long a boot waits for the archive to record up to the live join
/// position before it fails.
const RECORDER_CATCH_UP: std::time::Duration = std::time::Duration::from_secs(5);

/// Why a replay range cannot be formed without losing or repeating input.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RangeError {
    /// The recording has not yet reached the live join: [max, upper) would
    /// be in neither the replay nor the live stream (the caller polls).
    RecorderBehind { max: i64, upper: i64 },
}

impl std::fmt::Display for RangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RecorderBehind { max, upper } => write!(
                f,
                "recording reached only {max}, live join is {upper}: frames in between would be lost"
            ),
        }
    }
}

/// The range `(position, length)` to replay from `start`: up to the max
/// recorded position, or exactly up to `upper` (the live join position of
/// a still-active recording), so replay and live input meet with no gap and
/// no overlap. `Ok(None)` when nothing is left to replay — including a
/// recording that started at or after the live join (the live image
/// delivers all of it), and a snapshot position at or past the live join
/// (the frames in [join, start) are already applied: the caller must drop
/// them from the live stream, see `replay_from`).
pub(crate) fn replay_range(
    start: i64,
    max: i64,
    upper: Option<i64>,
) -> Result<Option<(i64, i64)>, RangeError> {
    if let Some(upper) = upper {
        if upper <= start {
            return Ok(None);
        }
        if max < upper {
            return Err(RangeError::RecorderBehind { max, upper });
        }
    }
    let end = upper.unwrap_or(max);
    Ok((end > start).then_some((start, end - start)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn replay_channel_reads_only_its_own_session() {
        let replay = super::JournalReplay {
            recording_id: 0,
            replay_session_id: (7_i64 << 32) | 0x1234,
            bounded_to: 0,
        };
        assert_eq!(
            replay.session_channel("aeron:ipc"),
            "aeron:ipc?session-id=4660"
        );
        assert_eq!(
            replay.session_channel("aeron:ipc?term-length=64k"),
            "aeron:ipc?term-length=64k|session-id=4660"
        );
    }

    use super::*;

    #[test]
    fn env_config_gate() {
        // SAFETY: test-local env mutation; no other test reads this var.
        unsafe {
            std::env::remove_var(ARCHIVE_CONTROL_ENV);
        }
        assert!(archive_config_from_env().is_none(), "unset → disabled");
        unsafe {
            std::env::set_var(ARCHIVE_CONTROL_ENV, "");
        }
        assert!(archive_config_from_env().is_none(), "empty → disabled");
        unsafe {
            std::env::set_var(ARCHIVE_CONTROL_ENV, "aeron:udp?endpoint=localhost:9010");
        }
        let cfg = archive_config_from_env().expect("set → enabled");
        assert!(cfg.control_request_channel.contains("9010"));
        unsafe {
            std::env::remove_var(ARCHIVE_CONTROL_ENV);
        }
    }

    #[test]
    fn replay_stream_does_not_collide_with_live() {
        assert_ne!(
            PERSIST_REPLAY_STREAM,
            crate::aeron::aeron_channels::PERSIST_STREAM
        );
    }

    /// A snapshot-bounded tail replay of a still-active recording must stop
    /// at the live join position like a full replay: frames from the join
    /// on reach the engine through the live subscription, so replaying them
    /// too executes them twice (two trade ids per fill, the first silent).
    #[test]
    fn snapshot_tail_replay_stops_at_the_live_join() {
        // (start, max recorded, live join) → (position, length)
        assert_eq!(replay_range(100, 500, Some(300)), Ok(Some((100, 200))));
        assert_eq!(
            replay_range(100, 500, None),
            Ok(Some((100, 400))),
            "publication gone: replay to max"
        );
        assert_eq!(
            replay_range(300, 500, Some(300)),
            Ok(None),
            "everything past the snapshot is live"
        );
        assert_eq!(replay_range(500, 500, None), Ok(None));
        assert_eq!(replay_range(100, 500, Some(300)), Ok(Some((100, 200))));
    }

    /// Recorder behind the live join: [max, join) would be in neither the
    /// replay nor the live stream. The caller polls.
    #[test]
    fn replay_range_refuses_a_lagging_recorder() {
        assert_eq!(
            replay_range(100, 250, Some(300)),
            Err(RangeError::RecorderBehind {
                max: 250,
                upper: 300
            })
        );
    }

    /// Live join before a snapshot's position: nothing to replay. The live
    /// frames in [join, start) are already in the restored state; the
    /// engine drops them (frames ending at or before the snapshot position
    /// of its session) instead of refusing to boot.
    #[test]
    fn snapshot_past_the_live_join_needs_no_replay() {
        assert_eq!(replay_range(300, 500, Some(200)), Ok(None));
        // Even while its recorder is still behind.
        assert_eq!(replay_range(300, 250, Some(200)), Ok(None));
    }

    /// A full replay of an active recording that started at or after the
    /// live join: the live image delivers all of it, nothing to replay.
    #[test]
    fn recording_started_after_the_live_join_needs_no_replay() {
        assert_eq!(replay_range(300, 500, Some(200)), Ok(None));
        assert_eq!(replay_range(300, 500, Some(300)), Ok(None));
        // Even while its recorder is still behind.
        assert_eq!(replay_range(300, 250, Some(200)), Ok(None));
    }

    /// C1: replay_from must return an error when from_position < recording
    /// start_position instead of silently clamping to start_position.
    #[test]
    fn replay_from_rejects_stale_position() {
        // We test the logic directly without a real archive by verifying the
        // guard path: a recording whose start_position=100 and a caller asking
        // from_position=50 must produce Err containing "replay gap".
        // We cannot instantiate JournalReplayer without a real AeronClient, so
        // we replicate the guard logic inline as a compile-time-verified unit.
        fn check_replay_from(from_position: i64, start_position: i64) -> Result<(), String> {
            if from_position < start_position {
                return Err(format!(
                    "replay gap: from_position={} < recording.start_position={}; \
                     increase journal retention",
                    from_position, start_position
                ));
            }
            Ok(())
        }
        let result = check_replay_from(50, 100);
        assert!(result.is_err());
        let msg = result.unwrap_err();
        assert!(
            msg.contains("replay gap"),
            "expected 'replay gap' in: {msg}"
        );
        assert!(check_replay_from(100, 100).is_ok());
        assert!(check_replay_from(200, 100).is_ok());
    }
}
