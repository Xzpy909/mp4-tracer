//! Text in the encodings that MP4 and MOV files have.

/// The upper half of Mac OS Roman, which old MOV files use.
const MAC_ROMAN: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø\
    ¿¡¬√ƒ≈∆«»…\u{a0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄€‹›ﬁﬂ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{f8ff}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";

/// Reads text whose encoding is not known for sure. What the file says about it
/// is often wrong.
pub(crate) fn decode(data: &[u8]) -> String {
    let text = match data {
        [0xfe, 0xff, rest @ ..] => decode_utf16(rest, u16::from_be_bytes),
        [0xff, 0xfe, rest @ ..] => decode_utf16(rest, u16::from_le_bytes),
        _ => match std::str::from_utf8(data) {
            Ok(text) => text.trim_start_matches('\u{feff}').to_string(),
            Err(_) => data.iter().map(|&byte| mac_roman(byte)).collect(),
        },
    };
    // Some programs add the end of a C string.
    match text.trim_end_matches('\0') {
        trimmed if trimmed.len() < text.len() => trimmed.to_string(),
        _ => text,
    }
}

pub(crate) fn decode_utf16(data: &[u8], read: fn([u8; 2]) -> u16) -> String {
    let units = data.chunks_exact(2).map(|unit| read([unit[0], unit[1]]));
    let characters = char::decode_utf16(units);
    characters
        .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn mac_roman(byte: u8) -> char {
    match byte.checked_sub(0x80) {
        None => byte.into(),
        Some(index) => MAC_ROMAN.chars().nth(index.into()).unwrap_or(' '),
    }
}

/// The start of a text, with whole characters and up to a number of bytes.
pub(crate) fn cut(text: &str, max: usize) -> &str {
    let mut size = text.len().min(max);
    while !text.is_char_boundary(size) {
        size -= 1;
    }
    &text[..size]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_between_characters() {
        assert_eq!(cut("aö", 2), "a");
        assert_eq!(cut("aö", 3), "aö");
    }

    #[test]
    fn encodings() {
        assert_eq!(MAC_ROMAN.chars().count(), 128);
        assert_eq!(decode("Mönch".as_bytes()), "Mönch");
        assert_eq!(decode(b"M\x9anch \xa9"), "Mönch ©");
        assert_eq!(decode(b"\xfe\xff\0M\x26\x3a"), "M☺");
        assert_eq!(decode(b"\xff\xfeM\0\x3a\x26"), "M☺");
        assert_eq!(decode(b"Moon\0\0"), "Moon");
        assert_eq!(decode(b"\xff"), "ˇ");
    }
}
