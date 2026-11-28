//! Reading and writing text files without changing what the user didn't change: the encoding, a
//! byte-order mark, the line endings and whether the file ends with a line break all come back out
//! as they went in.

/// How a file's characters are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    /// UTF-8 with the three-byte mark at the start, as Notepad used to write.
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// Windows' Western code page, for older files that aren't valid UTF-8.
    Windows1252,
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 with BOM",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Windows1252 => "Windows-1252",
        }
    }

    pub const ALL: [Encoding; 5] = [Encoding::Utf8, Encoding::Utf8Bom, Encoding::Utf16Le, Encoding::Utf16Be, Encoding::Windows1252];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Crlf,
    Lf,
    Cr,
}

impl LineEnding {
    pub fn name(self) -> &'static str {
        match self {
            LineEnding::Crlf => "CRLF",
            LineEnding::Lf => "LF",
            LineEnding::Cr => "CR",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Crlf => "\r\n",
            LineEnding::Lf => "\n",
            LineEnding::Cr => "\r",
        }
    }

    /// What a new file gets: Windows' own.
    pub const NATIVE: LineEnding = LineEnding::Crlf;
}

/// A file's text, with `\n` between lines, and how to write it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub text: String,
    pub encoding: Encoding,
    pub line_ending: LineEnding,
    /// The file used more than one kind of line ending. Saving writes them all as `line_ending`.
    pub mixed_endings: bool,
    /// Bytes that weren't text: NULs outside UTF-16. Shown, but worth a warning before saving.
    pub looks_binary: bool,
    /// Characters that couldn't be read were replaced, so saving would lose them.
    pub lossy: bool,
}

/// Windows-1252's characters for bytes 0x80 to 0x9F. The rest of the code page is Latin-1.
const CP1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{81}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{8D}', '\u{017D}', '\u{8F}',
    '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{9D}', '\u{017E}', '\u{0178}',
];

fn cp1252_char(byte: u8) -> char {
    match byte {
        0x80..=0x9F => CP1252_HIGH[(byte - 0x80) as usize],
        _ => byte as char,
    }
}

fn cp1252_byte(c: char) -> Option<u8> {
    let code = c as u32;
    if code < 0x80 || (0xA0..=0xFF).contains(&code) {
        return Some(code as u8);
    }
    CP1252_HIGH.iter().position(|&h| h == c).map(|i| 0x80 + i as u8)
}

/// Whether UTF-16 without a mark is likely: many NULs in alternate bytes.
fn guess_utf16(bytes: &[u8]) -> Option<Encoding> {
    let sample = &bytes[..bytes.len().min(4096) & !1];
    if sample.len() < 4 {
        return None;
    }
    let pairs = sample.len() / 2;
    let even_nul = sample.iter().step_by(2).filter(|b| **b == 0).count();
    let odd_nul = sample.iter().skip(1).step_by(2).filter(|b| **b == 0).count();
    if odd_nul * 10 > pairs * 4 && even_nul * 10 < pairs {
        Some(Encoding::Utf16Le)
    } else if even_nul * 10 > pairs * 4 && odd_nul * 10 < pairs {
        Some(Encoding::Utf16Be)
    } else {
        None
    }
}

/// Reads a file's bytes, working out how they're encoded.
pub fn decode(bytes: &[u8]) -> Decoded {
    let (encoding, body) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (Encoding::Utf8Bom, rest)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        (Encoding::Utf16Le, rest)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        (Encoding::Utf16Be, rest)
    } else if let Some(guess) = guess_utf16(bytes) {
        (guess, bytes)
    } else if std::str::from_utf8(bytes).is_ok() {
        (Encoding::Utf8, bytes)
    } else {
        (Encoding::Windows1252, bytes)
    };
    decode_as(body, encoding)
}

/// Reads bytes (without a byte-order mark) as `encoding`.
pub fn decode_as(body: &[u8], encoding: Encoding) -> Decoded {
    let mut lossy = false;
    let raw: String = match encoding {
        Encoding::Utf8 | Encoding::Utf8Bom => {
            let body = if encoding == Encoding::Utf8Bom { body.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(body) } else { body };
            match std::str::from_utf8(body) {
                Ok(text) => text.to_string(),
                Err(_) => {
                    lossy = true;
                    String::from_utf8_lossy(body).into_owned()
                }
            }
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let mark: &[u8] = if encoding == Encoding::Utf16Le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] };
            let body = body.strip_prefix(mark).unwrap_or(body);
            if body.len() % 2 == 1 {
                lossy = true;
            }
            let units: Vec<u16> = body
                .chunks_exact(2)
                .map(|pair| if encoding == Encoding::Utf16Le { u16::from_le_bytes([pair[0], pair[1]]) } else { u16::from_be_bytes([pair[0], pair[1]]) })
                .collect();
            match String::from_utf16(&units) {
                Ok(text) => text,
                Err(_) => {
                    lossy = true;
                    String::from_utf16_lossy(&units)
                }
            }
        }
        Encoding::Windows1252 => body.iter().map(|b| cp1252_char(*b)).collect(),
    };
    let looks_binary = raw.contains('\0');
    let (crlf, lf, cr) = count_endings(&raw);
    let line_ending = if crlf == 0 && lf == 0 && cr == 0 {
        LineEnding::NATIVE
    } else if crlf >= lf && crlf >= cr {
        LineEnding::Crlf
    } else if lf >= cr {
        LineEnding::Lf
    } else {
        LineEnding::Cr
    };
    let kinds = [crlf, lf, cr].iter().filter(|n| **n > 0).count();
    let text = if crlf == 0 && cr == 0 { raw } else { raw.replace("\r\n", "\n").replace('\r', "\n") };
    Decoded { text, encoding, line_ending, mixed_endings: kinds > 1, looks_binary, lossy }
}

fn count_endings(text: &str) -> (usize, usize, usize) {
    let bytes = text.as_bytes();
    let (mut crlf, mut lf, mut cr) = (0, 0, 0);
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => {
                crlf += 1;
                index += 1;
            }
            b'\r' => cr += 1,
            b'\n' => lf += 1,
            _ => {}
        }
        index += 1;
    }
    (crlf, lf, cr)
}

/// A character that `encoding` can't hold, with where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unencodable {
    pub character: char,
    /// The line it's on, counted from 1.
    pub line: usize,
}

/// Writes `text` (with `\n` between lines) as `encoding` with `line_ending`.
pub fn encode(text: &str, encoding: Encoding, line_ending: LineEnding) -> Result<Vec<u8>, Unencodable> {
    let joined = if line_ending == LineEnding::Lf { std::borrow::Cow::Borrowed(text) } else { std::borrow::Cow::Owned(text.replace('\n', line_ending.as_str())) };
    let mut out = Vec::with_capacity(joined.len() + 3);
    match encoding {
        Encoding::Utf8 => out.extend_from_slice(joined.as_bytes()),
        Encoding::Utf8Bom => {
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            out.extend_from_slice(joined.as_bytes());
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let little = encoding == Encoding::Utf16Le;
            out.extend_from_slice(if little { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
            for unit in joined.encode_utf16() {
                out.extend_from_slice(&if little { unit.to_le_bytes() } else { unit.to_be_bytes() });
            }
        }
        Encoding::Windows1252 => {
            for c in joined.chars() {
                match cp1252_byte(c) {
                    Some(byte) => out.push(byte),
                    None => {
                        let line = text.chars().take_while(|x| *x != c).filter(|x| *x == '\n').count() + 1;
                        return Err(Unencodable { character: c, line });
                    }
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(bytes: &[u8]) {
        let decoded = decode(bytes);
        let back = encode(&decoded.text, decoded.encoding, decoded.line_ending).unwrap();
        assert_eq!(back, bytes, "{decoded:?}");
    }

    #[test]
    fn plain_utf8_round_trips_with_each_ending() {
        round_trip(b"one\ntwo\n");
        round_trip(b"one\r\ntwo\r\n");
        round_trip(b"one\rtwo");
        round_trip("caf\u{e9} \u{1F389}\r\n".as_bytes());
        round_trip(b"");
        round_trip(b"no ending at all");
    }

    #[test]
    fn marks_are_kept() {
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(b"x\r\ny");
        assert_eq!(decode(&bom).encoding, Encoding::Utf8Bom);
        round_trip(&bom);
        let mut le = vec![0xFF, 0xFE];
        for unit in "h\u{e9}\r\n".encode_utf16() {
            le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode(&le).text, "h\u{e9}\n");
        round_trip(&le);
        let mut be = vec![0xFE, 0xFF];
        for unit in "ok".encode_utf16() {
            be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode(&be).encoding, Encoding::Utf16Be);
        round_trip(&be);
    }

    #[test]
    fn utf16_without_a_mark_is_recognised() {
        let bytes: Vec<u8> = "plain ascii text".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let decoded = decode(&bytes);
        assert_eq!(decoded.encoding, Encoding::Utf16Le);
        assert_eq!(decoded.text, "plain ascii text");
    }

    #[test]
    fn invalid_utf8_reads_as_windows_1252_and_writes_back() {
        let bytes = b"caf\xe9 \x93quoted\x94 \x80";
        let decoded = decode(bytes);
        assert_eq!(decoded.encoding, Encoding::Windows1252);
        assert_eq!(decoded.text, "caf\u{e9} \u{201C}quoted\u{201D} \u{20AC}");
        round_trip(bytes);
    }

    #[test]
    fn windows_1252_refuses_what_it_cannot_hold() {
        let error = encode("a\nb \u{1F389}", Encoding::Windows1252, LineEnding::Lf).unwrap_err();
        assert_eq!(error, Unencodable { character: '\u{1F389}', line: 2 });
    }

    #[test]
    fn mixed_endings_are_reported_and_the_most_common_wins() {
        let decoded = decode(b"a\r\nb\r\nc\nd");
        assert!(decoded.mixed_endings);
        assert_eq!(decoded.line_ending, LineEnding::Crlf);
        assert_eq!(decoded.text, "a\nb\nc\nd");
    }

    #[test]
    fn nul_bytes_look_binary() {
        assert!(decode(b"\x00\x01\x02\x03abc\x00\x00\x00\x10").looks_binary);
        assert!(!decode(b"text").looks_binary);
    }
}
