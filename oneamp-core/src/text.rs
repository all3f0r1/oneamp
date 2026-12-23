//! Text of unknown encoding: old tags, playlists, skins, radio titles.

use std::borrow::Cow;

/// UTF-8 when it is, else Windows-1252: what Western software wrote before,
/// and a superset of Latin-1.
pub(crate) fn decode(bytes: &[u8]) -> Cow<'_, str> {
    /// 0x80..=0x9F, the only bytes that are not their own code point.
    const C1: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];
    match std::str::from_utf8(bytes) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => bytes
            .iter()
            .map(|&b| match b {
                0x80..=0x9f => C1[usize::from(b) - 0x80],
                _ => char::from(b),
            })
            .collect::<String>()
            .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn what_is_not_utf8_is_windows_1252() {
        assert_eq!(decode("Été".as_bytes()), "Été");
        assert_eq!(decode(b"\xc9t\xe9 \x96 C\x9cur"), "Été – Cœur");
    }
}
