//! UUID parsing and canonical formatting shared by SQL, binlog and replication.

/// Decode compact hex or canonical 8-4-4-4-12 text; callers own UUID bit policies.
pub(crate) fn parse(value: &str) -> Option<[u8; 16]> {
    let raw = value.as_bytes();
    if raw.len() != 32 && raw.len() != 36 {
        return None;
    }
    let canonical = raw.len() == 36;
    let mut result = [0; 16];
    let mut cursor = 0;
    for (index, byte) in result.iter_mut().enumerate() {
        if canonical && matches!(index, 4 | 6 | 8 | 10) {
            if raw[cursor] != b'-' {
                return None;
            }
            cursor += 1;
        }
        *byte = (nibble(raw[cursor])? << 4) | nibble(raw[cursor + 1])?;
        cursor += 2;
    }
    Some(result)
}

use crate::util::hex::digit as nibble;

pub(crate) fn format(bytes: &[u8; 16]) -> String {
    let mut out = String::with_capacity(36);
    for range in [0..4, 4..6, 6..8, 8..10, 10..16] {
        if !out.is_empty() {
            out.push('-');
        }
        crate::util::hex::append_lower(&mut out, &bytes[range]);
    }
    out
}

/// Append canonical ASCII directly to an owning SQL column buffer.
pub(crate) fn append_ascii(bytes: &[u8; 16], out: &mut Vec<u8>) {
    for (index, byte) in bytes.iter().copied().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            out.push(b'-');
        }
        out.push(b"0123456789abcdef"[(byte >> 4) as usize]);
        out.push(b"0123456789abcdef"[(byte & 15) as usize]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_format_preserves_every_byte_and_group_boundary() {
        for position in 0..16 {
            for byte in 0..=255 {
                let mut bytes = [0x5a; 16];
                bytes[position] = byte;
                let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                let expected = format!(
                    "{}-{}-{}-{}-{}",
                    &hex[..8],
                    &hex[8..12],
                    &hex[12..16],
                    &hex[16..20],
                    &hex[20..]
                );
                let actual = format(&bytes);
                let mut appended = b"prefix".to_vec();
                append_ascii(&bytes, &mut appended);
                assert_eq!(&appended[6..], expected.as_bytes());
                assert_eq!(actual, expected);
                assert_eq!(parse(&actual), Some(bytes));
            }
        }
    }

    #[test]
    fn accepts_hex_and_rejects_trailing_or_non_ascii_data() {
        let canonical = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let bytes = parse(canonical).unwrap();
        assert_eq!(format(&bytes), canonical);
        assert_eq!(parse(&canonical.to_uppercase()), Some(bytes));
        assert_eq!(parse(&canonical.replace('-', "")), Some(bytes));
        for invalid in [
            format!("{canonical}ff"),
            format!("{canonical}x"),
            "é1234567890123456789012345678901".into(),
            "abc".into(),
        ] {
            assert_eq!(parse(&invalid), None, "{invalid}");
        }
    }

    #[test]
    fn accepts_compact_and_canonical_hex_without_restricting_uuid_bits() {
        for bytes in [[0; 16], [0xff; 16], std::array::from_fn(|i| i as u8 * 17)] {
            let canonical = format(&bytes);
            for valid in [
                canonical.clone(),
                canonical.to_uppercase(),
                canonical.replace('-', ""),
                canonical.to_uppercase().replace('-', ""),
                canonical
                    .chars()
                    .enumerate()
                    .map(|(i, c)| {
                        if i % 2 == 0 {
                            c.to_ascii_uppercase()
                        } else {
                            c
                        }
                    })
                    .collect(),
            ] {
                assert_eq!(parse(&valid), Some(bytes), "{valid}");
            }
        }
    }

    #[test]
    fn rejects_misplaced_or_extra_hyphens() {
        let canonical = "00112233-4455-6677-8899-aabbccddeeff";
        let compact = canonical.replace('-', "");
        for position in 0..=compact.len() {
            let mut invalid = compact.clone();
            invalid.insert(position, '-');
            assert_eq!(parse(&invalid), None, "{invalid}");
        }
        for position in 0..=canonical.len() {
            let mut invalid = canonical.to_string();
            invalid.insert(position, '-');
            assert_eq!(parse(&invalid), None, "{invalid}");
        }
        // Moving one separator keeps the total length and hex digits valid.
        for separator in [8, 13, 18, 23] {
            let mut missing = canonical.to_string();
            missing.remove(separator);
            assert_eq!(parse(&missing), None, "{missing}");
            for position in 0..=missing.len() {
                let mut moved = missing.clone();
                moved.insert(position, '-');
                if moved != canonical {
                    assert_eq!(parse(&moved), None, "{moved}");
                }
            }
        }
        for invalid in [
            format!("----{compact}----"),
            format!("{{{canonical}}}"),
            format!(" {canonical}"),
            format!("{canonical} "),
        ] {
            assert_eq!(parse(&invalid), None, "{invalid}");
        }
    }
}
