//! Publishing helper for one claimed Aeron message.
use aeron_wrapper::{Error, Pub};

pub fn claim_bytes(publication: &impl Pub, bytes: &[u8]) -> Result<(), Error> {
    publication.claim_and_write(bytes.len(), |buffer| buffer.copy_from_slice(bytes))
}
