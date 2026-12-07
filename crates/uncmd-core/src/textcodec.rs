//! Character encodings for the built-in viewer: detection (BOM, UTF-16,
//! UTF-8) and decoding with the Windows code pages, ISO-8859, KOI8, the
//! East Asian multi-byte encodings (via encoding_rs) and the DOS code pages
//! (via oem_cp).

use encoding_rs::Encoding;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Utf8,
    Utf16Le,
    Utf16Be,
    /// One of the encodings of the WHATWG Encoding Standard.
    Web(&'static Encoding),
    /// A DOS (OEM) code page: the characters of bytes 0x80..=0xFF.
    Oem(u16, &'static [char; 128]),
}

impl Codec {
    pub fn name(self) -> String {
        match self {
            Codec::Utf8 => "UTF-8".into(),
            Codec::Utf16Le => "UTF-16 LE".into(),
            Codec::Utf16Be => "UTF-16 BE".into(),
            Codec::Web(e) => e.name().into(),
            Codec::Oem(cp, _) => format!("DOS {cp}"),
        }
    }

    /// One byte per character (Binary and Hex views can show it per byte).
    pub fn single_byte(self) -> bool {
        match self {
            Codec::Oem(..) => true,
            Codec::Web(e) => e.is_single_byte(),
            _ => false,
        }
    }
}

/// The encodings offered in the viewer's menu, with a description.
pub fn choices() -> Vec<(&'static str, Codec)> {
    use encoding_rs::*;
    vec![
        ("UTF-8", Codec::Utf8),
        ("UTF-16 little endian (Windows \"Unicode\")", Codec::Utf16Le),
        ("UTF-16 big endian", Codec::Utf16Be),
        ("Central / Eastern Europe (Windows-1250)", Codec::Web(WINDOWS_1250)),
        ("Cyrillic (Windows-1251)", Codec::Web(WINDOWS_1251)),
        ("Western Latin 1 (Windows-1252)", Codec::Web(WINDOWS_1252)),
        ("Greek (Windows-1253)", Codec::Web(WINDOWS_1253)),
        ("Turkish (Windows-1254)", Codec::Web(WINDOWS_1254)),
        ("Hebrew (Windows-1255)", Codec::Web(WINDOWS_1255)),
        ("Arabic (Windows-1256)", Codec::Web(WINDOWS_1256)),
        ("Baltic (Windows-1257)", Codec::Web(WINDOWS_1257)),
        ("Vietnamese (Windows-1258)", Codec::Web(WINDOWS_1258)),
        ("Thai (Windows-874)", Codec::Web(WINDOWS_874)),
        ("Central Europe (ISO-8859-2)", Codec::Web(ISO_8859_2)),
        ("Latin 9 (ISO-8859-15)", Codec::Web(ISO_8859_15)),
        ("Cyrillic (KOI8-R)", Codec::Web(KOI8_R)),
        ("Cyrillic (KOI8-U)", Codec::Web(KOI8_U)),
        ("Japanese (Shift_JIS, 932)", Codec::Web(SHIFT_JIS)),
        ("Japanese (EUC-JP)", Codec::Web(EUC_JP)),
        ("Chinese simplified (GBK, 936)", Codec::Web(GBK)),
        ("Chinese simplified (GB18030)", Codec::Web(GB18030)),
        ("Chinese traditional (Big5, 950)", Codec::Web(BIG5)),
        ("Korean (EUC-KR, 949)", Codec::Web(EUC_KR)),
        ("Mac OS Roman", Codec::Web(MACINTOSH)),
        ("DOS US (437)", oem(437)),
        ("DOS Latin 1 (850)", oem(850)),
        ("DOS Central Europe (852)", oem(852)),
        ("DOS Cyrillic (866)", oem(866)),
    ]
}

fn oem(cp: u16) -> Codec {
    use oem_cp::code_table::*;
    match cp {
        850 => Codec::Oem(850, &DECODING_TABLE_CP850),
        852 => Codec::Oem(852, &DECODING_TABLE_CP852),
        866 => Codec::Oem(866, &DECODING_TABLE_CP866),
        _ => Codec::Oem(437, &DECODING_TABLE_CP437),
    }
}

/// The Windows code page `cp` (as from GetACP), if known.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_code_page(cp: u32) -> Option<Codec> {
    use encoding_rs::*;
    Some(Codec::Web(match cp {
        874 => WINDOWS_874,
        932 => SHIFT_JIS,
        936 => GBK,
        949 => EUC_KR,
        950 => BIG5,
        1250 => WINDOWS_1250,
        1251 => WINDOWS_1251,
        1252 => WINDOWS_1252,
        1253 => WINDOWS_1253,
        1254 => WINDOWS_1254,
        1255 => WINDOWS_1255,
        1256 => WINDOWS_1256,
        1257 => WINDOWS_1257,
        1258 => WINDOWS_1258,
        20866 => KOI8_R,
        65001 => return Some(Codec::Utf8),
        _ => return None,
    }))
}

/// The system's "ANSI" code page (Windows); Windows-1252 elsewhere.
pub fn ansi() -> Codec {
    #[cfg(windows)]
    // SAFETY: plain query without arguments.
    if let Some(c) = windows_code_page(unsafe { windows::Win32::Globalization::GetACP() }) {
        return c;
    }
    Codec::Web(encoding_rs::WINDOWS_1252)
}

/// The system's DOS (OEM) code page (Windows); 437 elsewhere.
pub fn dos() -> Codec {
    #[cfg(windows)]
    {
        // SAFETY: plain query without arguments.
        let cp = unsafe { windows::Win32::Globalization::GetOEMCP() };
        if [437, 850, 852, 866].contains(&cp) {
            return oem(cp as u16);
        }
        if let Some(c) = windows_code_page(cp) {
            return c;
        }
    }
    oem(437)
}

/// Guess the encoding: a byte order mark, UTF-16 without one (many zero
/// bytes at odd or even positions), valid UTF-8, else the ANSI code page.
pub fn detect(bytes: &[u8]) -> Codec {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Codec::Utf8;
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Codec::Utf16Le;
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Codec::Utf16Be;
    }
    let head = &bytes[..bytes.len().min(64 * 1024)];
    if head.len() >= 16 {
        let zeros = |odd: usize| head.iter().skip(odd).step_by(2).filter(|b| **b == 0).count();
        let pairs = head.len() / 2;
        let (even, odd) = (zeros(0), zeros(1));
        if odd * 10 > pairs * 4 && even * 20 < pairs {
            return Codec::Utf16Le;
        }
        if even * 10 > pairs * 4 && odd * 20 < pairs {
            return Codec::Utf16Be;
        }
    }
    match std::str::from_utf8(head) {
        Ok(_) => Codec::Utf8,
        // Cut in the middle of a character at the end of the sample: still UTF-8.
        Err(e) if e.error_len().is_none() && head.len() < bytes.len() => Codec::Utf8,
        Err(_) => ansi(),
    }
}

/// Does this look like a binary (not text) file? (NUL bytes, not UTF-16.)
pub fn looks_binary(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(8 * 1024)];
    !matches!(detect(bytes), Codec::Utf16Le | Codec::Utf16Be) && head.contains(&0)
}

/// Decode the whole text (a byte order mark of the chosen encoding is dropped).
pub fn decode(bytes: &[u8], codec: Codec) -> String {
    match codec {
        Codec::Utf8 => encoding_rs::UTF_8.decode_with_bom_removal(bytes).0.into_owned(),
        Codec::Utf16Le => encoding_rs::UTF_16LE.decode_with_bom_removal(bytes).0.into_owned(),
        Codec::Utf16Be => encoding_rs::UTF_16BE.decode_with_bom_removal(bytes).0.into_owned(),
        Codec::Web(e) => e.decode_without_bom_handling(bytes).0.into_owned(),
        Codec::Oem(_, table) => bytes.iter().map(|&b| if b < 0x80 { b as char } else { table[b as usize - 0x80] }).collect(),
    }
}

/// One byte as a character for the Binary and Hex views: printable ASCII as
/// is, other bytes through a single-byte encoding, else '.'.
pub fn byte_char(b: u8, codec: Codec) -> char {
    match b {
        0x20..=0x7E => b as char,
        0x80..=0xFF => {
            let c = match codec {
                Codec::Oem(_, table) => table[b as usize - 0x80],
                Codec::Web(e) if e.is_single_byte() => {
                    e.decode_without_bom_handling(&[b]).0.chars().next().unwrap_or('.')
                }
                _ => '.',
            };
            if c.is_control() || c == '\u{FFFD}' {
                '.'
            } else {
                c
            }
        }
        _ => '.',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_and_decodes() {
        assert_eq!(detect(b"\xEF\xBB\xBFhi"), Codec::Utf8);
        assert_eq!(decode(b"\xEF\xBB\xBFhi", Codec::Utf8), "hi");
        let wide: Vec<u8> = "héllo wörld".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(detect(&wide), Codec::Utf16Le, "UTF-16 without a BOM");
        assert_eq!(decode(&wide, Codec::Utf16Le), "héllo wörld");
        assert_eq!(detect("árvíztűrő".as_bytes()), Codec::Utf8);
        assert_ne!(detect(b"\xE1rv\xEDzt\xFBr\xF5"), Codec::Utf8, "Latin-2 bytes are not UTF-8");
        assert_eq!(decode(b"\xE1rv\xEDzt\xFBr\xF5", Codec::Web(encoding_rs::WINDOWS_1250)), "árvíztűrő");
        assert_eq!(decode(b"\xC9\xCD\xBB", oem(437)), "╔═╗");
        assert_eq!(decode(b"\xF0\xD2\xC9", Codec::Web(encoding_rs::KOI8_R)), "При");
        assert!(looks_binary(b"MZ\x90\x00\x03"));
        assert!(!looks_binary(&wide));
        assert_eq!(byte_char(0x41, Codec::Utf8), 'A');
        assert_eq!(byte_char(0x00, Codec::Utf8), '.');
        assert_eq!(byte_char(0xE9, Codec::Web(encoding_rs::WINDOWS_1252)), 'é');
        assert_eq!(byte_char(0xE9, Codec::Utf8), '.');
        assert!(choices().len() > 20);
    }
}
