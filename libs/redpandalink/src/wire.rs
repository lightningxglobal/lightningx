use crate::PartitionErrorKind;
use rdkafka::bindings::{rd_kafka_header_get, rd_kafka_message_headers, rd_kafka_resp_err_t};
use rdkafka::message::{BorrowedMessage, Message};
use std::ptr;

pub(crate) const KIND: &str = "rp-kind";
pub(crate) const CRC: &str = "rp-crc";

pub(crate) struct Frame {
    pub key: [u8; 2],
    pub kind: [u8; 1],
    pub crc: [u8; 4],
}

pub(crate) fn encode(stream: u16, kind: u8, value: &[u8]) -> Frame {
    Frame {
        key: stream.to_be_bytes(),
        kind: [kind],
        crc: crc32c::crc32c(value).to_be_bytes(),
    }
}

pub(crate) fn decode<'a>(
    key: Option<&[u8]>,
    value: &[u8],
    headers: impl IntoIterator<Item = (&'a str, Option<&'a [u8]>)>,
) -> Result<(u16, u8), PartitionErrorKind> {
    let stream = key
        .and_then(|key| key.try_into().ok())
        .map(u16::from_be_bytes)
        .ok_or(PartitionErrorKind::Framing)?;
    let mut kind = None;
    let mut crc = None;
    for (name, value) in headers {
        match name {
            KIND => {
                let Some([byte]) = value else {
                    return Err(PartitionErrorKind::Framing);
                };
                kind = Some(*byte);
            }
            CRC => {
                let bytes = value
                    .and_then(|value| value.try_into().ok())
                    .ok_or(PartitionErrorKind::Framing)?;
                crc = Some(u32::from_be_bytes(bytes));
            }
            _ => {}
        }
    }
    let kind = kind.ok_or(PartitionErrorKind::Framing)?;
    if crc.ok_or(PartitionErrorKind::Framing)? != crc32c::crc32c(value) {
        return Err(PartitionErrorKind::Checksum);
    }
    Ok((stream, kind))
}

pub(crate) fn decode_record(record: &BorrowedMessage<'_>) -> Result<(u16, u8), PartitionErrorKind> {
    let mut headers = ptr::null_mut();
    // SAFETY: the message owns its headers and outlives iteration over them.
    if unsafe { rd_kafka_message_headers(record.ptr(), &mut headers) }
        != rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_NO_ERROR
    {
        return Err(PartitionErrorKind::Framing);
    }

    // Look up the two exact wire names without decoding unrelated header keys as UTF-8.
    let wire_headers = [(KIND, c"rp-kind"), (CRC, c"rp-crc")];
    let matched = wire_headers.into_iter().flat_map(|(name, c_name)| {
        (0..).map_while(move |index| {
            let mut value = ptr::null();
            let mut len = 0;
            // SAFETY: all pointers are valid for the call. A non-null success
            // value refers to len bytes in the borrowed message's headers.
            let value = unsafe {
                if rd_kafka_header_get(headers, index, c_name.as_ptr(), &mut value, &mut len)
                    != rd_kafka_resp_err_t::RD_KAFKA_RESP_ERR_NO_ERROR
                {
                    return None;
                }
                (!value.is_null()).then(|| std::slice::from_raw_parts(value.cast::<u8>(), len))
            };
            Some((name, value))
        })
    });
    decode(record.key(), record.payload().unwrap_or_default(), matched)
}
