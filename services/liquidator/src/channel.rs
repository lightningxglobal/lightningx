//! Term sizing for the OMS–liquidator channels.

pub fn with_term_length(channel: &str) -> anyhow::Result<String> {
    Ok(term_channel(channel)?.0)
}

pub fn term_channel(channel: &str) -> anyhow::Result<(String, usize)> {
    anyhow::ensure!(!channel.trim().is_empty(), "liquidator Aeron channel is empty");
    let params = channel.split_once('?').map(|(_, params)| params);
    let mut terms = params.unwrap_or_default().split('|')
        .filter_map(|param| param.strip_prefix("term-length="));
    if let Some(term) = terms.next() {
        anyhow::ensure!(terms.next().is_none(), "duplicate liquidator Aeron term-length");
        let (value, multiplier) = match term.as_bytes().last() {
            Some(b'k' | b'K') => (&term[..term.len() - 1], 1 << 10),
            Some(b'm' | b'M') => (&term[..term.len() - 1], 1 << 20),
            Some(b'g' | b'G') => (&term[..term.len() - 1], 1 << 30),
            _ => (term, 1),
        };
        let size = value.parse::<usize>().ok().and_then(|value| value.checked_mul(multiplier))
            .filter(|size| size.is_power_of_two() && (1 << 26..=1 << 30).contains(size))
            .ok_or_else(|| anyhow::anyhow!("liquidator Aeron term-length must be a power of two between 64 MiB and 1 GiB"))?;
        return Ok((channel.to_owned(), size));
    }
    let separator = match params {
        None => "?",
        Some("") => "",
        Some(_) => "|",
    };
    Ok((format!("{channel}{separator}term-length=64m"), 64 << 20))
}

pub const fn aligned_frame_bytes(payload: usize) -> usize {
    // Aeron has a 32-byte data header and aligns the whole frame to 32 bytes.
    (payload + 32).next_multiple_of(32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_64_mib_without_changing_other_uri_params() {
        for (input, expected) in [
            ("aeron:ipc", "aeron:ipc?term-length=64m"),
            ("aeron:ipc?", "aeron:ipc?term-length=64m"),
            (
                "aeron:udp?endpoint=10.0.0.88:5000|mtu=1408",
                "aeron:udp?endpoint=10.0.0.88:5000|mtu=1408|term-length=64m",
            ),
        ] {
            assert_eq!(with_term_length(input).unwrap(), expected);
        }
    }

    #[test]
    fn accepts_explicit_aeron_sizes_from_64_mib_to_1_gib() {
        for input in [
            "aeron:ipc?term-length=64m",
            "aeron:ipc?term-length=65536k",
            "aeron:ipc?term-length=67108864",
            "aeron:udp?endpoint=10.0.0.88:5000|term-length=128M|mtu=1408",
            "aeron:ipc?term-length=1g",
        ] {
            assert_eq!(with_term_length(input).unwrap(), input);
        }
    }

    #[test]
    fn rejects_undersized_invalid_or_ambiguous_terms() {
        assert!(with_term_length("").is_err());
        for value in ["1m", "63m", "65m", "2g", "", "64mb", "18446744073709551615g"] {
            assert!(with_term_length(&format!("aeron:ipc?term-length={value}")).is_err(), "{value}");
        }
        assert!(with_term_length("aeron:ipc?term-length=64m|term-length=128m").is_err());
    }

    #[test]
    fn normalizes_the_uri_and_returns_its_effective_term_bytes() {
        assert_eq!(term_channel("aeron:ipc").unwrap().1, 64 << 20);
        assert_eq!(term_channel("aeron:ipc?term-length=128M").unwrap().1, 128 << 20);
        assert_eq!(aligned_frame_bytes(50), 96);
        assert_eq!(aligned_frame_bytes(77), 128);
    }
}
