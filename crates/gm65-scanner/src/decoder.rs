//! QR payload decoder.
//!
//! Generic payload classification for scanned QR data.
//! Includes UR (Uniform Resources) multi-fragment decoding.

extern crate alloc;

use alloc::string::String;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use crate::bytewords;
use crate::fountain::{read_bytes as read_cbor_bytes, Fountain, Part};

const CASHU_V4_PREFIX: &[u8] = b"cashuB";
const CASHU_V3_PREFIX: &[u8] = b"cashuA";
const UR_PREFIX: &[u8] = b"ur:";

/// The most fragments a fountain cuts its message in.
const MAX_UR_FRAGMENTS: usize = 256;
/// The most bytes a fountain's message holds: a payload of 256 KiB behind the
/// longest head CBOR gives a byte string.
const MAX_UR_MESSAGE_BYTES: usize = 256 * 1024 + 5;
/// The most bytes a code in Legacy BC-UR holds.
const MAX_LEGACY_BYTES: usize = 256 * 1024;

const BECH32_CHARSET: &[u8; 32] = b"QPZRY9X8GF2TVDW0S3JN54KHCE6MUA7L";
const BECH32_GENERATORS: [u32; 5] = [
    0x3B6A_57B2,
    0x2650_8E6D,
    0x1EA1_19FA,
    0x3D42_33DD,
    0x2A14_62B3,
];
const BECH32_CHECKSUM: u32 = 0x3FFF_FFFF;

/// Classification of a scanned QR payload.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[must_use = "ignoring payload classification is likely a bug"]
pub enum PayloadType {
    /// Cashu V4 token (starts with `cashuB`).
    CashuV4,
    /// Cashu V3 token (starts with `cashuA`).
    CashuV3,
    /// UR (Uniform Resources) multi-part fragment (starts with `ur:`, in either case).
    UrFragment,
    /// HTTP/HTTPS URL.
    Url,
    /// UTF-8 text that is not a URL or known token format.
    PlainText,
    /// Non-UTF-8 binary data.
    Binary,
}

impl fmt::Display for PayloadType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PayloadType::CashuV4 => write!(f, "Cashu V4 Token"),
            PayloadType::CashuV3 => write!(f, "Cashu V3 Token"),
            PayloadType::UrFragment => write!(f, "UR Fragment"),
            PayloadType::Url => write!(f, "URL"),
            PayloadType::PlainText => write!(f, "Plain Text"),
            PayloadType::Binary => write!(f, "Binary Data"),
        }
    }
}

/// Returns `true` if `data` starts with `prefix`, the case of ASCII letters aside.
fn starts_with_ignore_ascii_case(data: &[u8], prefix: &[u8]) -> bool {
    data.len() >= prefix.len() && data[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Classify a scanned payload by its byte prefix.
///
/// Checks for Cashu tokens, UR fragments, URLs, UTF-8 text, and binary data
/// in priority order.
pub fn classify_payload(data: &[u8]) -> PayloadType {
    if data.starts_with(CASHU_V4_PREFIX) {
        return PayloadType::CashuV4;
    }
    if data.starts_with(CASHU_V3_PREFIX) {
        return PayloadType::CashuV3;
    }
    if starts_with_ignore_ascii_case(data, UR_PREFIX) {
        return PayloadType::UrFragment;
    }
    if let Ok(text) = core::str::from_utf8(data) {
        if text.starts_with("http://") || text.starts_with("https://") {
            return PayloadType::Url;
        }
        return PayloadType::PlainText;
    }
    PayloadType::Binary
}

/// Decode a raw scan payload into a classified result.
pub fn decode_payload(data: &[u8]) -> DecodedPayload {
    let payload_type = classify_payload(data);
    DecodedPayload {
        raw: data.to_vec(),
        payload_type,
    }
}

/// A decoded scan payload with classification metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "ignoring decoded payload is likely a bug"]
pub struct DecodedPayload {
    /// Raw bytes from the scanner.
    pub raw: Vec<u8>,
    /// Detected payload type.
    pub payload_type: PayloadType,
}

impl DecodedPayload {
    /// Interpret the raw bytes as UTF-8 text.
    ///
    /// Returns `None` if the payload contains invalid UTF-8.
    pub fn as_str(&self) -> Option<&str> {
        core::str::from_utf8(&self.raw).ok()
    }
}

impl fmt::Display for DecodedPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({} bytes)", self.payload_type, self.raw.len())
    }
}

/// A parsed UR (Uniform Resources) fragment.
///
/// Three forms of frame are read, with `ur:` in either case:
///
/// - `ur:<type>/<index>-<total>/<hash>/<data>`: a part that names its place.
/// - `ur:<type>/<seq>-<len>/<fragment>`: a part of a fountain, in Bytewords.
///   `index` is the number of the frame in the fountain and `total` the length
///   of its sequence; the fountain counts on past it, so `index` may be greater
///   than `total`. The frame carries no hash, and `data` is the Bytewords.
/// - `ur:bytes/<code>`: a code in Legacy BC-UR in one frame, in Bech32: one
///   fragment of one, no hash, and the code as `data`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "ignoring a parsed UR fragment is likely a bug"]
pub struct ParsedUrFragment {
    /// Fragment data type (e.g., "bytes", "crypto-psbt"), in lower case.
    pub ur_type: String,
    /// 1-based fragment index.
    pub index: u32,
    /// Total number of fragments in the sequence.
    pub total: u32,
    /// Hash identifying this multi-part sequence; empty where the frame carries none.
    pub hash: String,
    /// Fragment payload bytes, as the frame carries them.
    pub data: Vec<u8>,
}

/// A frame of a UR, read as far as its form lets it be read while it is read:
/// [`parse_ur_fragment`] shows it as a [`ParsedUrFragment`], and [`UrDecoder`]
/// decodes from what was read of it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UrFrame {
    /// `ur:<type>/<index>-<total>/<hash>/<data>`
    Parts(ParsedUrFragment),
    /// `ur:<type>/<seq>-<len>/<fragment>`: the part its Bytewords say, checked
    /// against the `seq` and `len` of the frame.
    Fountain {
        ur_type: String,
        fragment: Vec<u8>,
        part: Part,
    },
    /// `ur:bytes/<code>`: the code, and the bytes behind its Bech32, a CBOR
    /// byte string.
    LegacyBytes { code: Vec<u8>, cbor: Vec<u8> },
}

/// The bytes a CBOR byte string holds, as the legacy writes its head: `0x40`
/// to `0x57`, `0x58`, `0x59`, and `0x60` over four bytes where CBOR writes
/// `0x5A`. The whole of `cbor` must be the string.
fn legacy_cbor_bytes(cbor: &[u8]) -> Option<&[u8]> {
    let (len, offset): (usize, usize) = match cbor.first()? {
        head @ 0x40..=0x57 => (usize::from(head & 0x1F), 1),
        0x58 => (usize::from(*cbor.get(1)?), 2),
        0x59 => (
            usize::from(u16::from_be_bytes(cbor.get(1..3)?.try_into().ok()?)),
            3,
        ),
        0x60 => (
            u32::from_be_bytes(cbor.get(1..5)?.try_into().ok()?) as usize,
            5,
        ),
        _ => return None,
    };
    let end = offset.checked_add(len)?;
    if end != cbor.len() {
        return None;
    }
    Some(&cbor[offset..end])
}

/// The value of a character of Bech32, in either case.
fn bech32_value(byte: u8) -> Option<u8> {
    let upper = byte.to_ascii_uppercase();
    BECH32_CHARSET
        .iter()
        .position(|&c| c == upper)
        .map(|position| position as u8)
}

/// One turn of the checksum of Bech32.
fn bech32_step(value: u8, checksum: u32) -> u32 {
    let top = checksum >> 25;
    let mut checksum = ((checksum & 0x01FF_FFFF) << 5) ^ u32::from(value);
    for (i, &generator) in BECH32_GENERATORS.iter().enumerate() {
        if (top >> i) & 1 == 1 {
            checksum ^= generator;
        }
    }
    checksum
}

/// The bytes behind a code in Bech32 that carries no human-readable part: the
/// data, then six characters of checksum; a line end inside is passed over. The
/// bits the last byte does not need must be zero.
fn decode_bech32(code: &[u8]) -> Option<Vec<u8>> {
    // as the legacy starts it: one turn with nothing before the first character
    let mut checksum = bech32_step(0, 1);
    let mut values = Vec::with_capacity(code.len());
    for &byte in code {
        if byte == b'\r' || byte == b'\n' {
            continue;
        }
        let value = bech32_value(byte)?;
        checksum = bech32_step(value, checksum);
        values.push(value);
    }
    let data = values.len().checked_sub(6)?;
    if checksum != BECH32_CHECKSUM {
        return None;
    }

    let mut bytes = Vec::with_capacity(values.len() * 5 / 8);
    let mut accumulator = 0u32;
    let mut bits = 0u32;
    for &value in &values[..data] {
        accumulator = ((accumulator << 5) | u32::from(value)) & 0x0FFF;
        bits += 5;
        while bits >= 8 {
            bits -= 8;
            bytes.push((accumulator >> bits) as u8);
        }
    }
    if bits >= 5 || (accumulator << (8 - bits)) & 0xFF != 0 {
        return None;
    }
    Some(bytes)
}

impl UrFrame {
    /// Reads a frame. `None` for what is no frame of a form taken: a frame
    /// whose letters are not of its form, whose checksum or CRC is not the
    /// data's, or that says of itself what its data says otherwise.
    fn parse(data: &[u8]) -> Option<Self> {
        let text = core::str::from_utf8(data).ok()?;
        if !starts_with_ignore_ascii_case(data, UR_PREFIX) {
            return None;
        }
        let mut path = text[UR_PREFIX.len()..].split('/');
        let ur_type = path.next()?;
        let second = path.next()?;
        match (path.next(), path.next()) {
            // `ur:bytes/<code>`
            (None, _) if ur_type.eq_ignore_ascii_case("bytes") => {
                let cbor = decode_bech32(second.as_bytes())?;
                let payload = legacy_cbor_bytes(&cbor)?;
                if payload.len() > MAX_LEGACY_BYTES {
                    return None;
                }
                Some(UrFrame::LegacyBytes {
                    code: second.as_bytes().to_vec(),
                    cbor,
                })
            }
            // `ur:<type>/<seq>-<len>/<fragment>`
            (Some(fragment), None) => Self::parse_fountain(ur_type, second, fragment),
            _ => Self::parse_parts(text),
        }
    }

    /// `ur:<type>/<seq>-<len>/<fragment>`: the type is not empty and is made of
    /// ASCII letters, digits and dashes, the fragment is Bytewords whose CRC is
    /// the data's, the data is the CBOR of a part, and the part says of itself
    /// the `seq` and `len` of the frame.
    fn parse_fountain(ur_type: &str, position: &str, fragment: &str) -> Option<Self> {
        if ur_type.is_empty()
            || !ur_type
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
        let (sequence, length) = position.split_once('-')?;
        let sequence = sequence.parse::<u32>().ok()?;
        let length = length.parse::<u32>().ok()?;
        if sequence == 0 || length == 0 || length as usize > MAX_UR_FRAGMENTS {
            return None;
        }
        let part = Part::from_cbor(&bytewords::decode_minimal(fragment)?)?;
        if part.sequence != sequence || part.sequence_count != length {
            return None;
        }
        if part.message_length as usize > MAX_UR_MESSAGE_BYTES {
            return None;
        }
        Some(UrFrame::Fountain {
            ur_type: ur_type.to_lowercase(),
            fragment: fragment.as_bytes().to_vec(),
            part,
        })
    }

    /// `ur:<type>/<index>-<total>/<hash>/<data>`, with a data that may hold
    /// slashes itself.
    fn parse_parts(text: &str) -> Option<Self> {
        let parts: Vec<&str> = text.split('/').collect();
        if parts.len() < 4 {
            return None;
        }

        let ur_type = parts.first()?[UR_PREFIX.len()..].to_lowercase();

        let index_total: Vec<&str> = parts[1].split('-').collect();
        if index_total.len() != 2 {
            return None;
        }

        let index = index_total[0].parse::<u32>().ok()?;
        let total = index_total[1].parse::<u32>().ok()?;

        if index == 0 || total == 0 || index > total {
            return None;
        }
        let hash = parts[2].to_string();
        let data_str = parts[3..].join("/");
        let data = data_str.as_bytes().to_vec();

        Some(UrFrame::Parts(ParsedUrFragment {
            ur_type,
            index,
            total,
            hash,
            data,
        }))
    }
}

/// Parse a UR fragment from raw bytes.
///
/// Returns `None` if the data is not a valid UR fragment string: not one of the
/// three forms of [`ParsedUrFragment`], or one whose data does not check out.
/// Fragment index must be >= 1 (index 0 is rejected as invalid).
pub fn parse_ur_fragment(data: &[u8]) -> Option<ParsedUrFragment> {
    Some(match UrFrame::parse(data)? {
        UrFrame::Parts(fragment) => fragment,
        UrFrame::Fountain {
            ur_type,
            fragment,
            part,
            ..
        } => ParsedUrFragment {
            ur_type,
            index: part.sequence,
            total: part.sequence_count,
            hash: String::new(),
            data: fragment,
        },
        UrFrame::LegacyBytes { code, .. } => ParsedUrFragment {
            ur_type: "bytes".to_string(),
            index: 1,
            total: 1,
            hash: String::new(),
            data: code,
        },
    })
}

/// The sequence a decoder holds the frames of.
#[derive(Debug)]
enum Sequence {
    /// `ur:<type>/<index>-<total>/<hash>/<data>`: the parts in their places.
    Parts {
        total: u32,
        hash: String,
        fragments: Vec<Option<Vec<u8>>>,
        received: u32,
    },
    /// The fountain of one type.
    Fountain { ur_type: String, fountain: Fountain },
    /// A code read whole, and its bytes.
    Whole(Vec<u8>),
}

/// Reassembles multi-part UR fragment sequences into a single payload.
///
/// Feed fragments in any order. When all fragments are received, returns
/// the assembled payload bytes.
///
/// Three forms are taken, and one decoder holds one sequence at a time: the
/// first frame kept says which, and a frame of another form or of another
/// sequence changes nothing.
///
/// - `ur:<type>/<index>-<total>/<hash>/<data>`: the data of the parts, joined.
/// - `ur:<type>/<seq>-<len>/<fragment>`, a fountain: the message of the
///   fountain, the bytes its CBOR byte string holds. Enough frames make the
///   message whole, and a frame past that is not needed. Every frame is
///   checked: its Bytewords, the part they say, and the CRC-32 and the zero
///   padding of the message; a message that does not check out is forgotten.
/// - `ur:bytes/<code>`, Legacy BC-UR in one frame: the bytes behind its Bech32.
///
/// A code read whole answers its bytes again to every frame of it that follows.
///
/// # Examples
///
/// ```rust,ignore
/// let mut decoder = UrDecoder::new();
/// if let Some(data) = decoder.feed(fragment_bytes) {
///     // all fragments received, data is the complete payload
/// }
/// ```
#[derive(Debug)]
pub struct UrDecoder {
    sequence: Option<Sequence>,
}

impl UrDecoder {
    /// Create a new decoder with no fragments received.
    pub fn new() -> Self {
        Self { sequence: None }
    }

    /// Reset the decoder, discarding all received fragments.
    pub fn reset(&mut self) {
        self.sequence = None;
    }

    /// Feed a UR fragment. Returns the assembled payload when complete.
    ///
    /// Fragment index 0 is rejected. Duplicate fragments are ignored.
    /// Hash mismatches against the first fragment are rejected.
    pub fn feed(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        match UrFrame::parse(data)? {
            UrFrame::Parts(fragment) => self.feed_parts(fragment),
            UrFrame::Fountain { ur_type, part, .. } => self.feed_fountain(&ur_type, part),
            UrFrame::LegacyBytes { cbor, .. } => self.feed_legacy_bytes(&cbor),
        }
    }

    /// A part that names its place: kept if the sequence held is its own.
    fn feed_parts(&mut self, fragment: ParsedUrFragment) -> Option<Vec<u8>> {
        if fragment.index == 0 {
            return None;
        }
        match &mut self.sequence {
            None => {
                self.sequence = Some(Sequence::Parts {
                    total: fragment.total,
                    hash: fragment.hash.clone(),
                    fragments: vec![None; fragment.total as usize],
                    received: 0,
                });
            }
            Some(Sequence::Parts { hash, .. }) if *hash == fragment.hash => {}
            _ => return None,
        }
        let Some(Sequence::Parts {
            total,
            fragments,
            received,
            ..
        }) = &mut self.sequence
        else {
            return None;
        };

        let idx = (fragment.index - 1) as usize;
        if idx < fragments.len() && fragments[idx].is_none() {
            fragments[idx] = Some(fragment.data);
            *received += 1;
        }

        if *received == *total {
            let mut result = Vec::new();
            for frag in &*fragments {
                result.extend_from_slice(frag.as_deref()?);
            }
            return Some(result);
        }

        None
    }

    /// A frame of a fountain: of the type of the fountain held, and a part the
    /// fountain takes. The message is answered once the fountain is complete.
    fn feed_fountain(&mut self, ur_type: &str, part: Part) -> Option<Vec<u8>> {
        if self.sequence.is_none() {
            self.sequence = Some(Sequence::Fountain {
                ur_type: ur_type.to_string(),
                fountain: Fountain::default(),
            });
        }
        let Some(Sequence::Fountain {
            ur_type: held,
            fountain,
        }) = &mut self.sequence
        else {
            return None;
        };
        if held != ur_type {
            return None;
        }
        if !fountain.complete() && fountain.receive(part).is_none() {
            return None;
        }

        if fountain.complete() {
            let message = fountain.message().and_then(|message| {
                let mut at = 0;
                read_cbor_bytes(&message, &mut at).map(<[u8]>::to_vec)
            });
            match message {
                Some(payload) => return Some(payload),
                // the parts are all there and make no message: forgotten
                None => self.reset(),
            }
        }
        None
    }

    /// A code in Legacy BC-UR in one frame: its bytes, the first time; the
    /// same bytes again for the same code, nothing for any other frame.
    fn feed_legacy_bytes(&mut self, cbor: &[u8]) -> Option<Vec<u8>> {
        let payload = legacy_cbor_bytes(cbor)?.to_vec();
        match &mut self.sequence {
            None => {
                self.sequence = Some(Sequence::Whole(payload.clone()));
                Some(payload)
            }
            Some(Sequence::Whole(held)) if *held == payload => Some(payload),
            _ => None,
        }
    }

    /// Return `(received, total)` fragment progress.
    ///
    /// Of a fountain: the fragments solved, and how many there are.
    #[must_use]
    pub fn progress(&self) -> (u32, u32) {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        match &self.sequence {
            None => (0, 0),
            Some(Sequence::Parts {
                received, total, ..
            }) => (*received, *total),
            Some(Sequence::Fountain { fountain, .. }) => {
                let (solved, fragments) = fountain.progress();
                (count(solved), count(fragments))
            }
            Some(Sequence::Whole(_)) => (1, 1),
        }
    }

    /// Return `true` if at least one fragment has been fed.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.sequence.is_some()
    }

    /// Return `true` if all fragments have been received and assembled.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        match &self.sequence {
            None => false,
            Some(Sequence::Parts {
                received, total, ..
            }) => received == total,
            Some(Sequence::Fountain { fountain, .. }) => fountain.complete(),
            Some(Sequence::Whole(_)) => true,
        }
    }
}

impl Default for UrDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    #[test]
    fn test_classify_cashu_v4() {
        let data = b"cashuA...";
        assert_eq!(classify_payload(data), PayloadType::CashuV3);
    }

    #[test]
    fn test_classify_cashu_v3() {
        let data = b"cashuB...";
        assert_eq!(classify_payload(data), PayloadType::CashuV4);
    }

    #[test]
    fn test_classify_cashu_priority() {
        let data = b"cashuA...";
        assert_eq!(classify_payload(data), PayloadType::CashuV3);
    }

    #[test]
    fn test_classify_ur_fragment() {
        let data = b"ur:bytes/1-3/abc123/data";
        assert_eq!(classify_payload(data), PayloadType::UrFragment);
    }

    #[test]
    fn test_classify_url_http() {
        let data = b"http://example.com";
        assert_eq!(classify_payload(data), PayloadType::Url);
    }

    #[test]
    fn test_classify_url_https() {
        let data = b"https://example.com/path";
        assert_eq!(classify_payload(data), PayloadType::Url);
    }

    #[test]
    fn test_classify_plain_text() {
        let data = b"hello world";
        assert_eq!(classify_payload(data), PayloadType::PlainText);
    }

    #[test]
    fn test_classify_binary() {
        let data: &[u8] = &[0xFF, 0xFE, 0x00, 0x01];
        assert_eq!(classify_payload(data), PayloadType::Binary);
    }

    #[test]
    fn test_classify_empty() {
        let data: &[u8] = b"";
        assert_eq!(classify_payload(data), PayloadType::PlainText);
    }

    #[test]
    fn test_decode_payload() {
        let data = b"https://example.com";
        let payload = decode_payload(data);
        assert_eq!(payload.payload_type, PayloadType::Url);
        assert_eq!(payload.raw, data.to_vec());
    }

    #[test]
    fn test_decoded_payload_as_str() {
        let payload = decode_payload(b"hello");
        assert_eq!(payload.as_str(), Some("hello"));
    }

    #[test]
    fn test_decoded_payload_as_str_binary() {
        let payload = decode_payload(&[0xFF, 0xFE]);
        assert_eq!(payload.as_str(), None);
    }

    #[test]
    fn test_payload_type_display() {
        assert_eq!(format!("{}", PayloadType::CashuV4), "Cashu V4 Token");
        assert_eq!(format!("{}", PayloadType::CashuV3), "Cashu V3 Token");
        assert_eq!(format!("{}", PayloadType::UrFragment), "UR Fragment");
        assert_eq!(format!("{}", PayloadType::Url), "URL");
        assert_eq!(format!("{}", PayloadType::PlainText), "Plain Text");
        assert_eq!(format!("{}", PayloadType::Binary), "Binary Data");
    }

    #[test]
    fn test_parse_ur_fragment_valid() {
        let data = b"ur:bytes/1-3/abc123/payload-data";
        let frag = parse_ur_fragment(data).unwrap();
        assert_eq!(frag.ur_type, "bytes");
        assert_eq!(frag.index, 1);
        assert_eq!(frag.total, 3);
        assert_eq!(frag.hash, "abc123");
        assert_eq!(frag.data, b"payload-data");
    }

    #[test]
    fn test_parse_ur_fragment_no_prefix() {
        let data = b"bytes/1-3/abc123/data";
        assert!(parse_ur_fragment(data).is_none());
    }

    #[test]
    fn test_parse_ur_fragment_too_few_parts() {
        let data = b"ur:bytes/1-3";
        assert!(parse_ur_fragment(data).is_none());
    }

    #[test]
    fn test_parse_ur_fragment_invalid_index() {
        let data = b"ur:bytes/abc-3/hash/data";
        assert!(parse_ur_fragment(data).is_none());
    }

    #[test]
    fn test_parse_ur_fragment_case_insensitive_type() {
        let data = b"ur:BYTES/1-3/hash/data";
        let frag = parse_ur_fragment(data).unwrap();
        assert_eq!(frag.ur_type, "bytes");
    }

    #[test]
    fn test_ur_decoder_single_fragment() {
        let mut decoder = UrDecoder::new();
        let data = b"ur:crypto-psbt/1-1/hash/psbt-data";
        let result = decoder.feed(data);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), b"psbt-data");
        assert!(decoder.is_complete());
    }

    #[test]
    fn test_ur_decoder_multi_fragment() {
        let mut decoder = UrDecoder::new();

        let result = decoder.feed(b"ur:bytes/1-3/hash1/part-a");
        assert!(result.is_none());
        assert!(decoder.is_active());
        assert!(!decoder.is_complete());
        assert_eq!(decoder.progress(), (1, 3));

        let result = decoder.feed(b"ur:bytes/2-3/hash1/part-b");
        assert!(result.is_none());
        assert_eq!(decoder.progress(), (2, 3));

        let result = decoder.feed(b"ur:bytes/3-3/hash1/part-c");
        assert!(result.is_some());
        let assembled = result.unwrap();
        assert_eq!(assembled, b"part-apart-bpart-c");
        assert!(decoder.is_complete());
        assert_eq!(decoder.progress(), (3, 3));
    }

    #[test]
    fn test_ur_decoder_hash_mismatch() {
        let mut decoder = UrDecoder::new();
        decoder.feed(b"ur:bytes/1-2/hash1/part-a");
        let result = decoder.feed(b"ur:bytes/2-2/hash2/part-b");
        assert!(result.is_none());
    }

    #[test]
    fn test_ur_decoder_reset() {
        let mut decoder = UrDecoder::new();
        decoder.feed(b"ur:bytes/1-3/hash1/part-a");
        assert!(decoder.is_active());
        decoder.reset();
        assert!(!decoder.is_active());
        assert_eq!(decoder.progress(), (0, 0));
    }

    #[test]
    fn test_ur_decoder_duplicate_fragment() {
        let mut decoder = UrDecoder::new();
        decoder.feed(b"ur:bytes/1-2/hash1/part-a");
        let result = decoder.feed(b"ur:bytes/1-2/hash1/part-a");
        assert!(result.is_none());
        assert_eq!(decoder.progress(), (1, 2));
    }

    #[test]
    fn test_ur_decoder_index_zero_rejected() {
        let mut decoder = UrDecoder::new();
        let result = decoder.feed(b"ur:bytes/0-3/hash1/part-a");
        assert!(result.is_none());
        assert!(!decoder.is_active());
    }

    #[test]
    fn test_ur_decoder_mismatched_total_ignored() {
        let mut decoder = UrDecoder::new();
        decoder.feed(b"ur:bytes/1-3/hash1/part-a");
        let result = decoder.feed(b"ur:bytes/2-5/hash1/part-b");
        assert!(result.is_none());
        assert_eq!(decoder.progress(), (2, 3));
    }

    #[test]
    fn test_classify_cashu_v4_prefix() {
        let data = b"cashuB123abc";
        assert_eq!(classify_payload(data), PayloadType::CashuV4);
    }

    #[test]
    fn test_ur_decoder_index_exceeds_total() {
        let mut decoder = UrDecoder::new();
        decoder.feed(b"ur:bytes/1-2/hash1/part-a");
        let result = decoder.feed(b"ur:bytes/5-2/hash1/part-b");
        assert!(result.is_none());
        assert_eq!(decoder.progress(), (1, 2));
    }

    /// The bytes of their hex.
    fn unhex(text: &str) -> Vec<u8> {
        text.as_bytes()
            .chunks(2)
            .map(|pair| {
                u8::from_str_radix(core::str::from_utf8(pair).expect("hex"), 16).expect("a byte")
            })
            .collect()
    }

    /// The eleven frames of #118: what a Specter-DIY showed for a PSBT signed
    /// from its card host, read from its screen, as the issue gives them whole.
    /// Ten frames of one fountain in Crypto-psbt, numbers `1-2` to `13-2` of a
    /// sequence of two, then one code in Legacy BC-UR. The fountain says one
    /// PSBT and the code another.
    #[rustfmt::skip]
    const ISSUE_118: [&str; 11] = [
    "UR:CRYPTO-PSBT/1-2/LPADAOCFADBTCYVTDRJPMUHDLTHKADBKJOJKIDJYZMADAEJSAOAEAEAEADEORLYNROSRFZJOROSECWRYFXDTKKVEKKFRVLDNPTSOMUQDKTNDTASNWERKHSATGEAEAEAEAEAEZCZMZMZMAOLAMTMKAEAEAEAEAECMAEBBKNSKRDONMNTOCANSINKNFTSKEMWNGYADBWJZPSBTJKHKIDAOAEAEAEAECMAEBBRTDTJOSKFTTALPTIPALOAHTSSOSTNEZETTDKTEWTAEAEAEAEAEADADCTLAWTZSAOAEAEAEBNBBGDCP",
    "UR:CRYPTO-PSBT/2-2/LPAOAOCFADBTCYVTDRJPMUHDLTAECMAEBBTISSOTWSASWLMSRPWLNNESKBGYMYVLVECYBYLKOYCPAOAOVDPYDAEMRETYNNMSAXASPKVTJTNNGAWFJZVYSOZERKTYGLSPVTTTSFNBQZYTSRCFFLDYFYAOCXFSGRSSWDCFUENSWKJEDTNNDEVAEYPRDIMKZOTDNLWPCSSBTDBTTDWETPRTAHMSKOAOCXKSTYWSGSGSLTFTWYRHBBIARPBKKPDSWYTEFXECBADWYLMYPMUOGAVDNEUEEYOLHPADAEAEAEAEBDGDGTIM",
    "UR:CRYPTO-PSBT/4-2/LPAAAOCFADBTCYVTDRJPMUHDLTAECMAEBBTISSOTWSASWLMSRPWLNNESKBGYMYVLVECYBYLKOYCPAOAOVDPYDAEMRETYNNMSAXASPKVTJTNNGAWFJZVYSOZERKTYGLSPVTTTSFNBQZYTSRCFFLDYFYAOCXFSGRSSWDCFUENSWKJEDTNNDEVAEYPRDIMKZOTDNLWPCSSBTDBTTDWETPRTAHMSKOAOCXKSTYWSGSGSLTFTWYRHBBIARPBKKPDSWYTEFXECBADWYLMYPMUOGAVDNEUEEYOLHPADAEAEAEAEMKSOATFS",
    "UR:CRYPTO-PSBT/5-2/LPAHAOCFADBTCYVTDRJPMUHDLTAECMAEBBTISSOTWSASWLMSRPWLNNESKBGYMYVLVECYBYLKOYCPAOAOVDPYDAEMRETYNNMSAXASPKVTJTNNGAWFJZVYSOZERKTYGLSPVTTTSFNBQZYTSRCFFLDYFYAOCXFSGRSSWDCFUENSWKJEDTNNDEVAEYPRDIMKZOTDNLWPCSSBTDBTTDWETPRTAHMSKOAOCXKSTYWSGSGSLTFTWYRHBBIARPBKKPDSWYTEFXECBADWYLMYPMUOGAVDNEUEEYOLHPADAEAEAEAEGTSGCSZO",
    "UR:CRYPTO-PSBT/6-2/LPAMAOCFADBTCYVTDRJPMUHDLTHKCHBKIEOTOLTSBEAYWLVAQZWLNNESLBIDETBZHHTAGYZTCFVLCFRSOXLFHHTESFWSKIRFPKRTESGUCFAHMHFMLYHTPDYTWNTYGLSPVTTTEHHEGRAMSENLTTPDFYAOCXFSGRTDWDBTOXHKGLTOOSGDECKNHPSPCAHLSFCNSPWEBDOSKBAEOYQZRDSAAHMSKOAOENKSRTDLIHFNFWAEEMFNSSTDFMBSOEWSDTGSRYVEDRZMATMYPMUOGAVDNNURDPDSPYZOAOAEAEAEBDBEFLOL",
    "UR:CRYPTO-PSBT/8-2/LPAYAOCFADBTCYVTDRJPMUHDLTAECMAEBBTISSOTWSASWLMSRPWLNNESKBGYMYVLVECYBYLKOYCPAOAOVDPYDAEMRETYNNMSAXASPKVTJTNNGAWFJZVYSOZERKTYGLSPVTTTSFNBQZYTSRCFFLDYFYAOCXFSGRSSWDCFUENSWKJEDTNNDEVAEYPRDIMKZOTDNLWPCSSBTDBTTDWETPRTAHMSKOAOCXKSTYWSGSGSLTFTWYRHBBIARPBKKPDSWYTEFXECBADWYLMYPMUOGAVDNEUEEYOLHPADAEAEAEAEIELEMDTD",
    "UR:CRYPTO-PSBT/9-2/LPASAOCFADBTCYVTDRJPMUHDLTAECMAEBBTISSOTWSASWLMSRPWLNNESKBGYMYVLVECYBYLKOYCPAOAOVDPYDAEMRETYNNMSAXASPKVTJTNNGAWFJZVYSOZERKTYGLSPVTTTSFNBQZYTSRCFFLDYFYAOCXFSGRSSWDCFUENSWKJEDTNNDEVAEYPRDIMKZOTDNLWPCSSBTDBTTDWETPRTAHMSKOAOCXKSTYWSGSGSLTFTWYRHBBIARPBKKPDSWYTEFXECBADWYLMYPMUOGAVDNEUEEYOLHPADAEAEAEAEPALDLEBB",
    "UR:CRYPTO-PSBT/10-2/LPBKAOCFADBTCYVTDRJPMUHDLTHKCHBKIEOTOLTSBEAYWLVAQZWLNNESLBIDETBZHHTAGYZTCFVLCFRSOXLFHHTESFWSKIRFPKRTESGUCFAHMHFMLYHTPDYTWNTYGLSPVTTTEHHEGRAMSENLTTPDFYAOCXFSGRTDWDBTOXHKGLTOOSGDECKNHPSPCAHLSFCNSPWEBDOSKBAEOYQZRDSAAHMSKOAOENKSRTDLIHFNFWAEEMFNSSTDFMBSOEWSDTGSRYVEDRZMATMYPMUOGAVDNNURDPDSPYZOAOAEAEAEYLGUTLGA",
    "UR:CRYPTO-PSBT/12-2/LPBNAOCFADBTCYVTDRJPMUHDLTHKADBKJOJKIDJYZMADAEJSAOAEAEAEADEORLYNROSRFZJOROSECWRYFXDTKKVEKKFRVLDNPTSOMUQDKTNDTASNWERKHSATGEAEAEAEAEAEZCZMZMZMAOLAMTMKAEAEAEAEAECMAEBBKNSKRDONMNTOCANSINKNFTSKEMWNGYADBWJZPSBTJKHKIDAOAEAEAEAECMAEBBRTDTJOSKFTTALPTIPALOAHTSSOSTNEZETTDKTEWTAEAEAEAEAEADADCTLAWTZSAOAEAEAEDAGHUTBD",
    "UR:CRYPTO-PSBT/13-2/LPBTAOCFADBTCYVTDRJPMUHDLTAECMAEBBTISSOTWSASWLMSRPWLNNESKBGYMYVLVECYBYLKOYCPAOAOVDPYDAEMRETYNNMSAXASPKVTJTNNGAWFJZVYSOZERKTYGLSPVTTTSFNBQZYTSRCFFLDYFYAOCXFSGRSSWDCFUENSWKJEDTNNDEVAEYPRDIMKZOTDNLWPCSSBTDBTTDWETPRTAHMSKOAOCXKSTYWSGSGSLTFTWYRHBBIARPBKKPDSWYTEFXECBADWYLMYPMUOGAVDNEUEEYOLHPADAEAEAEAEGUIOYTMN",
    "UR:BYTES/TYQS5URNVF607QGQWYPQQQQQQYC59NQ5ZCJRZVRKSQ56GS3FHWZ70GTUGT3XANQ9G9Z80N24LUVNVQQQQQQQPL0LLLLSYU6EVGPQQQQQQQTQQ9ZGGWHHXT5XVJCKQS67TD3SXJAPWNL9HCUQJ6VQQQQQQQQPVQQ54VL57ZVXJ3SV0SF5KCG59G269CHCYWEFQQQQQQQQQYQ3LQ8SLGPQQQQQQQTQQ9XSCJ377Z0FJ7MWN83E0EGCLCLYRGGCEGFZQGPW02E9X76AF85HQVY64CRWNEYLXM8PE8LTH4ZWERSDRN9QKNUUXX28XPZQYGPGJVMTZA2ML0439YFCAJ928VYKMGJLREZREUR3XPMLHQH77D7HG5PZQCZ5VZ29XG8WJQNMTV7S2Z7TXFDGDC0RC6CJW9URKNZL9RF4RMXMQYQQQQQYLPTTT",
    ];

    /// The numbers of the ten frames in the fountain.
    const ISSUE_118_NUMBERS: [u32; 10] = [1, 2, 4, 5, 6, 8, 9, 10, 12, 13];

    /// The PSBT the fountain says: what the decoder of the reference decodes
    /// the same frames to (the tests of specte-rs, `CRYPTO_PSBT_HEX`), in hex.
    const ISSUE_118_FOUNTAIN_PSBT: &str = "70736274ff010071020000000133b7f6b8c34070b8c11bbd432979e4793be32ba9c993b3779bd9cdedbb61074a0000000000fdffffff0280969800000000001600147ac5baa58ece1d9c697a3ac537f15101136cac0d7359620200000000160014c02970c53ad985d0b18805d7c9c79ffed124d3f0000000000001011f80f0fa0200000000160014d0c4a3ef09e997b6e99e397e518fe3e41a118ca1220202e7ab2537b5d49e970309aae06e9e49f36ce1c9febbd44ec8e0d1cca0b4f9c31947304402203d4bc4ea19de9cf46b299e28e632b22798fbd299ec18cbd20dd2edd8c0059776022078d4ef4c4c873aeeb91463b60a7526eed343350e2cf78faddc49e79fde32a65b01000000";

    /// The PSBT the code in Legacy BC-UR says (`BCUR_PSBT_HEX` there), in hex.
    const ISSUE_118_LEGACY_PSBT: &str = "70736274ff01007102000000013142cc1416243130768029a44229bb85e7a17c42e26ecc05414477cd55ff19360000000000fdffffff0273596202000000001600144843af732e8664b160435e5b63034ba174fe5be38096980000000000160014ab3f4f09869460c7c134b61142a15a2e2f823b29000000000001011f80f0fa0200000000160014d0c4a3ef09e997b6e99e397e518fe3e41a118ca1220202e7ab2537b5d49e970309aae06e9e49f36ce1c9febbd44ec8e0d1cca0b4f9c3194730440220289336b1755bfbeb129138ec8aa3b096da25f1e443cf0713077fb82fef37d7450220605460945320ee9027b5b3d050bcb325a86e1e3c6b1271783b4c5f28d351ecdb01000000";

    /// `frame` with its last letter changed to the one after it in the alphabet.
    fn last_letter_moved(frame: &str) -> String {
        let mut changed = frame.to_string();
        let last = changed.pop().expect("a frame is not empty");
        let moved = char::from_u32(u32::from(last as u8) + 1).unwrap_or('A');
        changed.push(moved);
        changed
    }

    #[test]
    fn test_issue_118_frames_are_classed_as_ur_fragments() {
        for frame in ISSUE_118 {
            assert_eq!(
                classify_payload(frame.as_bytes()),
                PayloadType::UrFragment,
                "{frame}"
            );
            assert_eq!(
                classify_payload(frame.to_ascii_lowercase().as_bytes()),
                PayloadType::UrFragment,
                "{frame}"
            );
        }
    }

    #[test]
    fn test_issue_118_fountain_frames_parse() {
        for (frame, &number) in ISSUE_118[..10].iter().zip(&ISSUE_118_NUMBERS) {
            let fragment = parse_ur_fragment(frame.as_bytes())
                .unwrap_or_else(|| panic!("a fountain frame: {frame}"));
            assert_eq!(fragment.ur_type, "crypto-psbt");
            assert_eq!(fragment.index, number, "{frame}");
            assert_eq!(fragment.total, 2, "{frame}");
            assert_eq!(fragment.hash, "");
            // the Bytewords as the frame carries them
            let (_, bytewords) = frame.rsplit_once('/').expect("a slash");
            assert_eq!(fragment.data, bytewords.as_bytes(), "{frame}");
            // the case of the letters is nothing
            let lower = parse_ur_fragment(frame.to_ascii_lowercase().as_bytes())
                .unwrap_or_else(|| panic!("a fountain frame: {frame}"));
            assert_eq!(lower.ur_type, fragment.ur_type);
            assert_eq!(lower.index, fragment.index);
            assert_eq!(lower.total, fragment.total);
            assert_eq!(lower.hash, fragment.hash);
            assert!(lower.data.eq_ignore_ascii_case(&fragment.data));
        }
    }

    #[test]
    fn test_issue_118_legacy_code_parses() {
        let frame = ISSUE_118[10];
        let fragment = parse_ur_fragment(frame.as_bytes()).expect("a code in Legacy BC-UR");
        assert_eq!(fragment.ur_type, "bytes");
        assert_eq!(fragment.index, 1);
        assert_eq!(fragment.total, 1);
        assert_eq!(fragment.hash, "");
        // the code as the frame carries it, without `UR:BYTES/`
        let (_, code) = frame.split_once('/').expect("a slash");
        assert_eq!(fragment.data, code.as_bytes());
        // the case of the letters is nothing
        let lower = parse_ur_fragment(frame.to_ascii_lowercase().as_bytes())
            .expect("a code in Legacy BC-UR");
        assert_eq!(lower.ur_type, fragment.ur_type);
        assert_eq!(lower.index, fragment.index);
        assert_eq!(lower.total, fragment.total);
        assert_eq!(lower.hash, fragment.hash);
        assert!(lower.data.eq_ignore_ascii_case(&fragment.data));
    }

    #[test]
    fn test_issue_118_fountain_joins_to_the_psbt() {
        let psbt = unhex(ISSUE_118_FOUNTAIN_PSBT);
        assert_eq!(&psbt[..5], b"psbt\xff", "a PSBT");
        assert_ne!(psbt, unhex(ISSUE_118_LEGACY_PSBT), "another PSBT");

        // in the order of the issue: the first two frames are the two fragments
        let mut decoder = UrDecoder::new();
        assert_eq!(decoder.feed(ISSUE_118[0].as_bytes()), None);
        assert!(decoder.is_active());
        assert!(!decoder.is_complete());
        assert_eq!(decoder.progress(), (1, 2));
        assert_eq!(
            decoder.feed(ISSUE_118[1].as_bytes()),
            Some(psbt.clone()),
            "the second fragment completes the fountain"
        );
        assert!(decoder.is_complete());
        assert_eq!(decoder.progress(), (2, 2));
        // the fountain counts on: every frame after answers the bytes again
        for frame in &ISSUE_118[2..10] {
            assert_eq!(
                decoder.feed(frame.as_bytes()),
                Some(psbt.clone()),
                "{frame}"
            );
            assert!(decoder.is_complete());
        }

        // the same in lower case
        let mut decoder = UrDecoder::new();
        assert_eq!(
            decoder.feed(ISSUE_118[0].to_ascii_lowercase().as_bytes()),
            None
        );
        assert_eq!(
            decoder.feed(ISSUE_118[1].to_ascii_lowercase().as_bytes()),
            Some(psbt.clone())
        );
    }

    /// Without the first two frames the fountain is still made whole: a frame
    /// that is the XOR of both fragments is kept until one fragment is read,
    /// and the other is solved from the two.
    #[test]
    fn test_issue_118_fountain_joins_without_its_first_two_frames() {
        let psbt = unhex(ISSUE_118_FOUNTAIN_PSBT);
        let mut decoder = UrDecoder::new();
        // the first of them alone names more than it solves
        assert_eq!(decoder.feed(ISSUE_118[2].as_bytes()), None);
        assert!(decoder.is_active());
        assert!(!decoder.is_complete());
        let mut joined = 0;
        for frame in &ISSUE_118[3..10] {
            if decoder.feed(frame.as_bytes()).is_some() {
                joined += 1;
            }
        }
        assert!(decoder.is_complete());
        assert!(joined >= 1, "the rest of the frames complete it");
        assert_eq!(
            decoder.feed(ISSUE_118[2].as_bytes()),
            Some(psbt),
            "and it answers its bytes again"
        );
    }

    #[test]
    fn test_issue_118_legacy_code_decodes_whole() {
        let psbt = unhex(ISSUE_118_LEGACY_PSBT);
        assert_eq!(&psbt[..5], b"psbt\xff", "a PSBT");
        let mut decoder = UrDecoder::new();
        assert_eq!(decoder.feed(ISSUE_118[10].as_bytes()), Some(psbt.clone()));
        assert!(decoder.is_active());
        assert!(decoder.is_complete());
        assert_eq!(decoder.progress(), (1, 1));
        // the code again answers its bytes again
        assert_eq!(
            decoder.feed(ISSUE_118[10].to_ascii_lowercase().as_bytes()),
            Some(psbt.clone())
        );
        // and a frame of the fountain, another form, changes nothing
        assert_eq!(decoder.feed(ISSUE_118[0].as_bytes()), None);
        assert_eq!(decoder.progress(), (1, 1));
        assert!(decoder.is_complete());

        decoder.reset();
        assert!(!decoder.is_active());
        assert_eq!(decoder.progress(), (0, 0));
    }

    /// The frames of the fountain and the code in Legacy BC-UR are two codes:
    /// a decoder that holds one is not moved by a frame of the other.
    #[test]
    fn test_issue_118_a_frame_of_another_code_changes_nothing() {
        let psbt = unhex(ISSUE_118_FOUNTAIN_PSBT);
        let mut decoder = UrDecoder::new();
        assert_eq!(decoder.feed(ISSUE_118[0].as_bytes()), None);
        assert_eq!(decoder.feed(ISSUE_118[10].as_bytes()), None);
        assert_eq!(decoder.progress(), (1, 2));
        assert!(!decoder.is_complete());
        assert_eq!(decoder.feed(ISSUE_118[1].as_bytes()), Some(psbt));
    }

    /// A frame changed in one letter is refused by all three: the Bytewords
    /// carry a CRC and the code a checksum, so a letter moved is seen.
    #[test]
    fn test_issue_118_a_letter_moved_is_refused() {
        for frame in ISSUE_118 {
            let moved = last_letter_moved(frame);
            assert_eq!(
                classify_payload(moved.as_bytes()),
                PayloadType::UrFragment,
                "classed by its scheme still: {moved}"
            );
            assert!(parse_ur_fragment(moved.as_bytes()).is_none(), "{moved}");
            let mut decoder = UrDecoder::new();
            assert!(decoder.feed(moved.as_bytes()).is_none(), "{moved}");
            assert!(!decoder.is_active(), "{moved}");
        }
    }

    /// A fountain frame that says of itself what its Bytewords say otherwise,
    /// or that names nothing, is refused; and so is a type that is not one.
    #[test]
    fn test_issue_118_a_frame_that_disagrees_with_itself_is_refused() {
        let frame = ISSUE_118[0];
        let with = |from: &str, to: &str| frame.replacen(from, to, 1);
        for refused in [
            with("/1-2/", "/3-2/"),
            with("/1-2/", "/1-3/"),
            with("/1-2/", "/1-0/"),
            with("/1-2/", "/0-2/"),
            with("/1-2/", "/x-2/"),
            with("/1-2/", "/1-2-2/"),
            with("/1-2/", "//"),
            with("CRYPTO-PSBT", "CRYPTO_PSBT"),
            frame[..frame.len() - 2].to_string(),
            format!("{frame}AE"),
        ] {
            assert!(parse_ur_fragment(refused.as_bytes()).is_none(), "{refused}");
            let mut decoder = UrDecoder::new();
            assert!(decoder.feed(refused.as_bytes()).is_none(), "{refused}");
            assert!(!decoder.is_active(), "{refused}");
        }
        // the last letter of the code cut, or one more
        let code = ISSUE_118[10];
        for refused in [
            code[..code.len() - 1].to_string(),
            format!("{code}Q"),
            format!("{code}\n{code}"),
        ] {
            assert!(parse_ur_fragment(refused.as_bytes()).is_none(), "{refused}");
        }
    }

    /// The codes of the legacy in parts (`UR:BYTES/<i>OF<n>/<hash>/<fragment>`,
    /// `UR:BYTES/<hash>/<code>`), a UR in one frame that is not Legacy BC-UR,
    /// and the inputs refused before are refused still.
    #[test]
    fn test_what_was_refused_is_refused_still() {
        let code = ISSUE_118[10].split_once('/').expect("a slash").1;
        let digest = "HDAEKDAMCZCNBSDGHAXCPH";
        for refused in [
            "ur:bytes/1-3",
            "ur:bytes",
            "ur:",
            "UR:",
            "bytes/1-3/abc123/data",
            "ur:bytes/abc-3/hash/data",
            "ur:bytes/0-3/hash1/part-a",
            "ur:bytes/4-3/hash1/part-a",
            "ur:crypto-psbt/1-2/not-bytewords-data",
            "UR:CRYPTO-PSBT/1-2",
            "UR:CRYPTO-PSBT/1-2/",
            "UR:BYTES/1OF6",
            "UR:BYTES/1OF6/HDAEKDAMCZCNBSDGHAXCPH",
            &format!("UR:BYTES/1OF6/{digest}/{code}"),
            &format!("UR:BYTES/2OF6/{digest}/{code}"),
            &format!("UR:BYTES/{digest}/{code}"),
            &format!("ur:bytes/{digest}/{code}"),
            "UR:CRYPTO-PSBT/LPADAOCFAD",
            "UR:CRYPTO-PSBT/lpadaocfad",
        ] {
            assert!(parse_ur_fragment(refused.as_bytes()).is_none(), "{refused}");
            let mut decoder = UrDecoder::new();
            assert!(decoder.feed(refused.as_bytes()).is_none(), "{refused}");
            assert!(!decoder.is_active(), "{refused}");
            assert_eq!(decoder.progress(), (0, 0), "{refused}");
        }
        // classed by its scheme, as every `ur:` is, parsed by none
        assert_eq!(
            classify_payload(b"UR:BYTES/1OF6/x/y"),
            PayloadType::UrFragment
        );
    }
}
