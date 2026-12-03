use aeron_wrapper::{AeronClient, Error, ExclusivePublisher, LocalSubscriber, Pub};

use super::oms_link::Frame;

fn channel() -> String {
    let term = std::env::var("OMS_IPC_TERM_LENGTH").unwrap_or_else(|_| "8m".to_owned());
    format!("aeron:ipc?term-length={term}")
}
pub(crate) const FRAGMENT_LIMIT: usize = 64;

/// Create an exclusive publication on the calling worker. Separate publication
/// sessions keep one stalled gateway from blocking another gateway's commit.
pub struct OmsPublication {
    publication: ExclusivePublisher,
}

impl OmsPublication {
    pub fn new(client: &AeronClient, stream: i32) -> Result<Self, Error> {
        let publication = client.add_exclusive_publication(&channel(), stream)?;
        Ok(Self { publication })
    }

    pub fn is_connected(&self) -> bool {
        self.publication.is_connected()
    }

    pub fn send(&self, frame: &Frame<'_>) -> Result<(), Error> {
        if frame.encoded_len() > self.publication.max_payload_length() {
            return self.publication.send(&frame.encode());
        }
        let mut claim = self.publication.try_claim(frame.encoded_len())?;
        frame.encode_into(claim.as_mut_slice());
        claim.commit()
    }
}

pub fn subscribe<F: FnMut(&[u8])>(
    client: &AeronClient,
    stream: i32,
    on_packet: F,
) -> Result<Box<LocalSubscriber<F>>, Error> {
    client.add_local_subscription(&channel(), stream, FRAGMENT_LIMIT, on_packet)
}

pub struct IpcIdle {
    spinning: bool,
    spins: u16,
    sleep_us: u64,
}

impl IpcIdle {
    pub fn new(config_key: &str) -> Self {
        let value = std::env::var(config_key).or_else(|_| std::env::var("DESK_SPIN"));
        Self {
            spinning: !matches!(value.as_deref(), Ok("0" | "false")),
            spins: 0,
            sleep_us: 1,
        }
    }

    pub fn idle(&mut self, did_work: bool) {
        if did_work {
            self.spins = 0;
            self.sleep_us = 1;
        } else if self.spinning || self.spins < 64 {
            self.spins = self.spins.saturating_add(1);
            std::hint::spin_loop();
        } else {
            std::thread::park_timeout(std::time::Duration::from_micros(self.sleep_us));
            self.sleep_us = (self.sleep_us * 2).min(100);
        }
    }
}
