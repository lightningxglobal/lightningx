use aeron_wrapper::{AeronClient, Error, ExclusivePublisher, LifecycleCallbacks, PollCallback, Pub, Subscriber};
use aeron_wrapper::bindings::aeron::{aeron_image_constants, aeron_image_constants_t, aeron_image_t};
use parking_lot::Mutex;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

use super::oms_link::{Frame, HEADER_LEN};

const SEGMENT_TAG: u8 = 0xA3;
const SEGMENT_HEADER_LEN: usize = 21;

pub fn channel() -> String {
    let term = std::env::var("OMS_IPC_TERM_LENGTH").unwrap_or_else(|_| "8m".to_owned());
    format!("aeron:ipc?term-length={term}")
}
pub const FRAGMENT_LIMIT: usize = 64;

/// Create an exclusive publication on the calling worker. Separate publication
/// sessions keep one stalled gateway from blocking another gateway's commit.
pub struct OmsPublication {
    publication: ExclusivePublisher,
    transfer: Cell<SegmentedSend>,
}

impl OmsPublication {
    pub fn new(client: &AeronClient, stream: i32) -> Result<Self, Error> {
        let publication = client.add_exclusive_publication(&channel(), stream)?;
        if publication.max_payload_length() < SEGMENT_HEADER_LEN + HEADER_LEN {
            return Err(Error::Fatal("Gateway–OMS claim cannot fit the frame headers".into()));
        }
        Ok(Self { publication, transfer: Cell::default() })
    }

    /// Abandon a segmented frame when its destination has been fenced.
    pub fn discard_partial(&self) {
        let mut transfer = self.transfer.get();
        transfer.pending_offset = None;
        self.transfer.set(transfer);
    }

    pub fn is_connected(&self) -> bool {
        self.publication.is_connected()
    }

    /// Retry the same queue head after `BackPressured` before publishing the next frame.
    pub fn publish(&self, frame: &Frame<'_>) -> Result<(), Error> {
        let limit = self.publication.max_payload_length();
        if frame.encoded_len() <= limit {
            return self.publication.claim_and_write(frame.encoded_len(), |bytes| frame.encode_into(bytes));
        }
        let mut transfer = self.transfer.get();
        let result = transfer.publish(frame, limit, self.publication.session_id(), |header, first, body| {
            self.publication.claim_and_write(header.len() + first.len() + body.len(), |bytes| {
                let (prefix, bytes) = bytes.split_at_mut(header.len());
                prefix.copy_from_slice(header);
                let (frame_header, payload) = bytes.split_at_mut(first.len());
                frame_header.copy_from_slice(first);
                payload.copy_from_slice(body);
            })
        });
        self.transfer.set(transfer);
        result
    }
}

#[derive(Clone, Copy, Default)]
struct SegmentedSend {
    last_message: u64,
    pending_offset: Option<usize>,
}

impl SegmentedSend {
    fn publish(
        &mut self, frame: &Frame<'_>, limit: usize, session: i32,
        mut claim: impl FnMut(&[u8], &[u8], &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut offset = self.pending_offset.unwrap_or_else(|| {
            self.last_message += 1;
            0
        });
        let total = frame.encoded_len();
        let mut frame_header = [0; HEADER_LEN];
        if offset == 0 {
            frame.encode_header(&mut frame_header);
        }
        while offset < total {
            let end = (offset + limit - SEGMENT_HEADER_LEN).min(total);
            let segment = Segment {
                session, message: self.last_message, total, offset,
            }.encode();
            let first = if offset == 0 { &frame_header[..] } else { &[] };
            let payload = &frame.payload()[offset.saturating_sub(HEADER_LEN)..end - HEADER_LEN];
            match claim(&segment, first, payload) {
                Ok(()) => offset = end,
                Err(error) => {
                    self.pending_offset = matches!(error, Error::BackPressured).then_some(offset);
                    return Err(error);
                }
            }
        }
        self.pending_offset = None;
        Ok(())
    }
}

struct Segment {
    session: i32,
    message: u64,
    total: usize,
    offset: usize,
}

impl Segment {
    fn encode(&self) -> [u8; SEGMENT_HEADER_LEN] {
        let mut header = [0; SEGMENT_HEADER_LEN];
        header[0] = SEGMENT_TAG;
        header[1..5].copy_from_slice(&self.session.to_le_bytes());
        header[5..13].copy_from_slice(&self.message.to_le_bytes());
        header[13..17].copy_from_slice(&(self.total as u32).to_le_bytes());
        header[17..21].copy_from_slice(&(self.offset as u32).to_le_bytes());
        header
    }

    fn decode(bytes: &[u8; SEGMENT_HEADER_LEN]) -> Self {
        Self {
            session: i32::from_le_bytes(bytes[1..5].try_into().unwrap()),
            message: u64::from_le_bytes(bytes[5..13].try_into().unwrap()),
            total: u32::from_le_bytes(bytes[13..17].try_into().unwrap()) as usize,
            offset: u32::from_le_bytes(bytes[17..21].try_into().unwrap()) as usize,
        }
    }
}

struct PartialFrame {
    message: u64,
    total: usize,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Assemblies {
    by_session: HashMap<i32, PartialFrame>,
}

impl Assemblies {
    fn receive(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        let (header, body) = bytes.split_first_chunk::<SEGMENT_HEADER_LEN>()?;
        let segment = Segment::decode(header);
        if body.is_empty() || segment.offset.saturating_add(body.len()) > segment.total {
            return None;
        }
        if segment.offset == 0 {
            if Frame::length_from_header(body) != Some(segment.total) {
                return None;
            }
            self.by_session.insert(segment.session, PartialFrame {
                message: segment.message, total: segment.total, bytes: Vec::new(),
            });
        }
        let partial = self.by_session.get_mut(&segment.session)?;
        if partial.message != segment.message
            || partial.total != segment.total || partial.bytes.len() != segment.offset {
            return None;
        }
        partial.bytes.extend_from_slice(body);
        if partial.bytes.len() == partial.total {
            return self.by_session.remove(&segment.session).map(|frame| frame.bytes);
        }
        None
    }

    fn remove_session(&mut self, session: i32) {
        self.by_session.remove(&session);
    }
}

struct FrameCallback<F> {
    on_packet: F,
    assemblies: Arc<Mutex<Assemblies>>,
}

impl<F: FnMut(&[u8]) + Send + 'static> PollCallback for FrameCallback<F> {
    fn on_data(&mut self, bytes: &[u8]) {
        if bytes.first() != Some(&SEGMENT_TAG) {
            (self.on_packet)(bytes);
            return;
        }
        let frame = self.assemblies.lock().receive(bytes);
        if let Some(frame) = frame {
            (self.on_packet)(&frame);
        }
    }
}

struct DiscardPartialImage(Arc<Mutex<Assemblies>>);

impl LifecycleCallbacks for DiscardPartialImage {
    fn on_image_unavailable(&mut self, image: *mut aeron_image_t) {
        let mut constants = std::mem::MaybeUninit::<aeron_image_constants_t>::uninit();
        // Aeron keeps the image valid for the duration of the lifecycle callback.
        unsafe {
            if aeron_image_constants(image, constants.as_mut_ptr()) == 0 {
                self.0.lock().remove_session(constants.assume_init().session_id);
            }
        }
    }
}

pub fn subscribe<F: FnMut(&[u8]) + Send + 'static>(
    client: &AeronClient,
    stream: i32,
    on_packet: F,
) -> Result<Box<Subscriber<impl PollCallback, impl LifecycleCallbacks>>, Error> {
    let assemblies = Arc::new(Mutex::new(Assemblies::default()));
    client.add_subscription(
        &channel(), stream, FRAGMENT_LIMIT,
        FrameCallback { on_packet, assemblies: Arc::clone(&assemblies) },
        DiscardPartialImage(assemblies),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway_link::oms_link::{FrameKind, MAX_PAYLOAD, MAX_REST_PAYLOAD, RequestRoute};
    use std::cell::RefCell;
    use std::time::{Duration, Instant};

    fn collect(header: &[u8], frame_header: &[u8], body: &[u8]) -> Vec<u8> {
        [header, frame_header, body].concat()
    }

    #[test]
    fn segmented_send_resumes_at_the_first_uncommitted_offset() {
        let route = RequestRoute::new(7, 3, 5, 9, 5).unwrap();
        let payload: Vec<_> = (0..255).collect();
        let frame = Frame::new(FrameKind::OrderCommand, route, &payload).unwrap();
        let mut send = SegmentedSend::default();
        let mut committed = Vec::new();
        let mut blocked = Vec::new();
        let first_attempt = send.publish(&frame, 128, 3, |header, first, body| {
            let part = collect(header, first, body);
            if committed.is_empty() {
                committed.push(part);
                Ok(())
            } else {
                blocked = part;
                Err(Error::BackPressured)
            }
        });
        assert!(matches!(first_attempt, Err(Error::BackPressured)));

        send.publish(&frame, 128, 3, |header, first, body| {
            committed.push(collect(header, first, body));
            Ok(())
        }).unwrap();
        assert_eq!(committed[1], blocked);

        let mut received = Vec::new();
        let mut assemblies = Assemblies::default();
        received.extend(committed.iter().filter_map(|chunk| assemblies.receive(chunk)));
        assert_eq!(received, [frame.encode()]);
    }

    #[test]
    fn missing_first_segment_cannot_append_to_an_equal_length_frame() {
        let route = RequestRoute::new(7, 3, 5, 9, 5).unwrap();
        let frames = [1, 2, 3, 4].map(|byte| vec![byte; 256]);
        let mut send = SegmentedSend::default();
        let mut assemblies = Assemblies::default();
        let mut received = Vec::new();
        for (index, payload) in frames.iter().enumerate() {
            let frame = Frame::new(FrameKind::OrderCommand, route, payload).unwrap();
            let mut parts = Vec::new();
            let session = if index == 2 { 9 } else { 3 };
            send.publish(&frame, 128, session, |header, first, body| {
                parts.push(collect(header, first, body));
                Ok(())
            }).unwrap();
            let arrivals = match index {
                0 => &parts[..1],
                1 => &parts[1..],
                _ => &parts[..],
            };
            received.extend(arrivals.iter().filter_map(|chunk| assemblies.receive(chunk)));
            assert_eq!(received.len(), index.saturating_sub(1));
        }
        assert_eq!(Frame::decode(&received[0]).unwrap().payload(), frames[2]);
        assert_eq!(Frame::decode(&received[1]).unwrap().payload(), frames[3]);
    }

    #[test]
    fn an_old_image_cannot_displace_a_restarted_publishers_frame() {
        let route = RequestRoute::new(7, 3, 5, 9, 5).unwrap();
        let encode_segments = |session, byte| {
            let payload = [byte; 256];
            let frame = Frame::new(FrameKind::OrderCommand, route, &payload).unwrap();
            let mut parts = Vec::new();
            SegmentedSend::default().publish(&frame, 128, session, |header, first, body| {
                parts.push(collect(header, first, body));
                Ok(())
            }).unwrap();
            parts
        };
        let old = encode_segments(3, 1);
        let new = encode_segments(4, 2);
        let mut assemblies = Assemblies::default();
        assert!(assemblies.receive(&new[0]).is_none());
        assert!(assemblies.receive(&old[0]).is_none());
        assemblies.remove_session(3);
        assert!(old[1..].iter().all(|chunk| assemblies.receive(chunk).is_none()));
        let received: Vec<_> = new[1..].iter().filter_map(|chunk| assemblies.receive(chunk)).collect();
        assert_eq!(received.len(), 1);
        assert_eq!(Frame::decode(&received[0]).unwrap().payload(), &[2; 256]);
    }

    #[test]
    fn disconnect_restarts_the_message_with_a_different_id() {
        let route = RequestRoute::new(7, 3, 5, 9, 5).unwrap();
        let frame = Frame::new(FrameKind::OrderCommand, route, &[1; 256]).unwrap();
        let mut send = SegmentedSend::default();
        let mut first = None;
        let result = send.publish(&frame, 128, 3, |header, _, _| {
            if first.is_none() {
                first = Some(Segment::decode(header.first_chunk().unwrap()));
                Ok(())
            } else {
                Err(Error::NotConnected)
            }
        });
        assert!(matches!(result, Err(Error::NotConnected)));
        let mut restarted = None;
        send.publish(&frame, 128, 3, |header, _, _| {
            restarted.get_or_insert_with(|| Segment::decode(header.first_chunk().unwrap()));
            Ok(())
        }).unwrap();
        let (first, restarted) = (first.unwrap(), restarted.unwrap());
        assert_eq!(first.offset, 0);
        assert_eq!(restarted.offset, 0);
        assert_ne!(first.message, restarted.message);
    }

    #[test]
    #[ignore = "requires a native Aeron driver with an isolated AERON_DIR"]
    fn large_gateway_frames_are_published_as_individual_claims() {
        let client = AeronClient::new(&std::env::var("AERON_DIR").unwrap()).unwrap();
        let stream = 703245;
        let lengths = RefCell::new(Vec::new());
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let mut raw = client.add_local_subscription(&channel(), stream, FRAGMENT_LIMIT, |bytes| {
            lengths.borrow_mut().push(bytes.len());
        }).unwrap();
        let inbox = Arc::clone(&delivered);
        let mut frames = subscribe(&client, stream, move |bytes| inbox.lock().push(bytes.to_vec())).unwrap();
        let publication = OmsPublication::new(&client, stream).unwrap();
        let mtu_payload = publication.publication.max_payload_length();
        let route = RequestRoute::new(7, 3, 5, 9, 5).unwrap();
        let frames_to_send = [
            (FrameKind::OrderCommand, vec![7; mtu_payload - HEADER_LEN]),
            (FrameKind::OrderCommand, vec![9; mtu_payload - HEADER_LEN + 1]),
            (FrameKind::OrderCommand, vec![11; MAX_PAYLOAD]),
            (FrameKind::RestRequest, vec![13; MAX_REST_PAYLOAD]),
        ];
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut backpressure = 0;
        for (kind, payload) in &frames_to_send {
            let frame = Frame::new(*kind, route, payload).unwrap();
            loop {
                client.do_work();
                match publication.publish(&frame) {
                    Ok(()) => break,
                    Err(Error::BackPressured) if Instant::now() < deadline => {
                        backpressure += 1;
                        raw.poll();
                        frames.poll();
                    }
                    Err(Error::NotConnected) if Instant::now() < deadline => {},
                    Err(error) => panic!("cannot publish gateway test frame: {error}"),
                }
            }
        }
        while delivered.lock().len() < frames_to_send.len() && Instant::now() < deadline {
            client.do_work();
            raw.poll();
            frames.poll();
        }
        let packets = delivered.lock();
        assert_eq!(packets.len(), frames_to_send.len());
        for (packet, (kind, expected)) in packets.iter().zip(frames_to_send) {
            let decoded = Frame::decode(packet).unwrap();
            assert_eq!(decoded.kind(), kind);
            assert_eq!(decoded.route(), route);
            assert_eq!(decoded.payload(), expected);
        }
        let lengths = lengths.borrow();
        assert_eq!(lengths[0], mtu_payload);
        assert!(lengths.len() > packets.len() && lengths.iter().all(|&length| length <= mtu_payload),
            "the raw subscriber must see multiple claim-sized messages: {lengths:?}");
        if std::env::var("AERON_IPC_PUBLICATION_TERM_WINDOW_LENGTH").as_deref() == Ok("64k") {
            assert!(backpressure > 0, "the REST frame should fill the 64 KiB IPC window");
        }
    }
}
