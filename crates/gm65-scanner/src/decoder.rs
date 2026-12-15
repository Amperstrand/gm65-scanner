//! QR payload decoder.
//!
//! Generic payload classification for scanned QR data, and the reading of the
//! frames a wallet shows in UR (Uniform Resources). Bytewords, the fountain, CBOR
//! and Bech32 are the `ur`, `minicbor` and `bech32` crates': what is this
//! crate's own is the classification, the reading of a frame's header for
//! [`ParsedUrFragment`], the progress of a sequence, and the limits a frame is
//! held to ([`UrLimits`]).

extern crate alloc;

use alloc::string::String;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use bech32::primitives::checksum::{Checksum, Engine};
use bech32::primitives::iter::Fe32IterExt;
use bech32::{Fe1024, Fe32};
use ur::ur::Kind;

const CASHU_V4_PREFIX: &[u8] = b"cashuB";
const CASHU_V3_PREFIX: &[u8] = b"cashuA";
const UR_PREFIX: &[u8] = b"ur:";

/// The most bytes a frame holds that a decoder reads by default: the
/// `max_frame_bytes` of [`UrLimits::DEFAULT`].
///
/// The frames come from a QR code. A QR code holds fewer than 3000 bytes
/// (version 40, level L: 2953), and the Specter-DIY, whose frames #118 shows,
/// reads one in 4096 bytes (`READ_BUFFER_LEN`). Every buffer the decoder and
/// `ur` make for a frame is as long as the frame or shorter, and no more than
/// [`MAX_UR_FRAMES`] of them are held: this bounds each of them, and a frame
/// that says more is refused before anything is made for it.
pub const MAX_UR_FRAME_BYTES: usize = 4096;

/// The most fragments a fountain cuts its message in, by default: the
/// `max_fragments` of [`UrLimits::DEFAULT`]. The fountain alone: a sequence
/// that names its place is held to [`MAX_UR_PARTS`].
///
/// The fountain of `ur` makes a list of the indexes of the fragments, as long
/// as the count the frame names, for every frame that mixes fragments, before
/// it tells a frame read again, and keeps a part for each fragment it reads: a
/// frame that says `1-4294967295` asks it for a list of four milliards at
/// once. A PSBT that needs more than 256 fragments does not fit a wallet's
/// screen in the time of a scan; this is also the most fragments the decoder
/// of the reference takes (specte-rs, `DEFAULT_MAX_PARTS`).
pub const MAX_UR_FRAGMENTS: usize = 256;

/// The most parts a sequence that names its place (`<index>-<total>`) says it
/// has, by default: the `max_parts` of [`UrLimits::DEFAULT`].
///
/// The sequence keeps a place for each part it names and the data of the parts
/// it receives, which [`MAX_UR_MESSAGE_BYTES`] holds: the count costs little,
/// and a token shown in frames of a few dozen characters needs many parts. The
/// count was held to [`MAX_UR_FRAGMENTS`] as long as the fountain's count was
/// not told apart from it; the number is the same.
pub const MAX_UR_PARTS: usize = 256;

/// The most bytes a message holds, by default: the `max_message_bytes` of
/// [`UrLimits::DEFAULT`].
///
/// The PSBT of a wallet's request is a few kilobytes; 256 KiB is the longest
/// PSBT the decoder of the reference decodes (`DEFAULT_MAX_PAYLOAD_BYTES`).
/// The five bytes more are the longest head CBOR gives a byte string of that
/// length, which the message carries before the payload. The count the part
/// says is held to this before the fountain is given the frame.
pub const MAX_UR_MESSAGE_BYTES: usize = 256 * 1024 + 5;

/// The most frames of one fountain a decoder reads before the fountain is
/// whole, by default: the `max_frames` of [`UrLimits::DEFAULT`].
///
/// The fountain of `ur` keeps the list of indexes of every frame it reads and
/// a frame that mixes fragments until it is solved, and keeps them until the
/// fountain is whole or the decoder is reset: a stream of frames that never
/// makes the message whole would grow without end. A fountain is whole with a
/// few frames more than it
/// has fragments; four for each of the most leaves room for every frame lost.
/// A frame read again is counted with the rest, as it costs the fountain what
/// a new one does.
pub const MAX_UR_FRAMES: usize = 4 * MAX_UR_FRAGMENTS;

/// What a decoder holds a frame to, before anything is kept of it.
///
/// A decoder made with [`UrDecoder::new`] holds to [`UrLimits::DEFAULT`], the
/// five constants `MAX_UR_*`; one made with [`UrDecoder::with_limits`] holds to
/// what it is given. [`parse_ur_fragment`] reads on its own, and holds to the
/// defaults.
///
/// # What a hostile stream can hold
///
/// One decoder holds one sequence at a time, so the most a stream holds is
/// the most of one form. In bytes on a 32-bit target, about:
///
/// ```text
///   fountain:  max_frames    x (8 x max_fragments + max_frame_bytes / 2 + 96)
///            + max_fragments x (max_frame_bytes / 2 + 48)
///            + 2 x max_message_bytes
///   parts:     max_message_bytes + max_parts x 20
///   one part:  3 x min(max_message_bytes, max_frame_bytes / 2)
/// ```
///
/// - The fountain of `ur` keeps something of every frame it reads until the
///   decoder is reset. For a frame that mixes fragments: two lists of the
///   indexes of the fragments it mixes, of at most `max_fragments` entries of
///   four bytes each (eight on a 64-bit target), and the part itself, at most
///   `max_frame_bytes / 2` bytes, Bytewords writing two characters for a byte.
///   For each fragment it reads: the part again. The last line of the fountain
///   is the message and the payload copied out of it at the moment the
///   fountain is whole, when the frames are let go of and the payload alone
///   is held; the lists and the parts are counted with what their headers
///   take.
/// - A sequence that names its place keeps the data of the parts received,
///   which `max_message_bytes` holds, and for each part it names a place of
///   three words (a pointer, a length and a capacity: 12 bytes), with about
///   8 bytes the allocator keeps with the buffer of each part received.
/// - A part in one frame is answered with its bytes and keeps a copy: the copy
///   held and the copy answered are each at most the lesser of
///   `max_message_bytes` and half the frame, Bytewords writing two characters
///   for a byte, and both are there at once.
///
/// To all of them comes the frame itself, about three times over, while it is
/// read. [`UrLimits::DEFAULT`] comes to about 5 MiB for a fountain, 261 KiB
/// for a sequence of parts, and 6 KiB for one part.
///
/// # A firmware with a 64 KiB heap
///
/// The PSBTs of #118 are frames of 323 to 446 bytes, a fountain of two
/// fragments and a message of 269 bytes. They decode under limits that come
/// to about 34 KiB:
///
/// ```
/// # use gm65_scanner::{UrDecoder, UrLimits};
/// let decoder = UrDecoder::with_limits(UrLimits {
///     max_frame_bytes: 1024,
///     max_fragments: 16,
///     max_parts: 256,
///     max_message_bytes: 4096,
///     max_frames: 24,
/// });
/// # let _ = decoder;
/// ```
///
/// What that costs:
///
/// - A frame longer than 1 KiB is refused. A QR code of version 40 holds
///   2953 bytes, so a wallet that shows a PSBT in frames longer than that is
///   not read.
/// - A fountain of more than 16 fragments is refused, and a message longer
///   than 4 KiB: a PSBT of at most 4 KiB, cut by the wallet into fragments of
///   at least about 256 bytes, which is what a wallet cuts for a QR code of a
///   few hundred bytes.
/// - A fountain not made whole within 24 frames read stays not whole until
///   the decoder is reset. A fountain needs about as many distinct frames as
///   it has fragments, and a scanner reads a frame again while it is on the
///   screen: in practice these limits are for a PSBT of a few fragments, as
///   the two of #118.
/// - A sequence that names its place, as a Cashu token is shown, is held to
///   256 parts and to 4 KiB of data, which is about 9 KiB at the most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UrLimits {
    /// The most bytes a frame holds that the decoder reads: [`MAX_UR_FRAME_BYTES`] by default.
    pub max_frame_bytes: usize,
    /// The most fragments a fountain says it cuts its message in: the fountain
    /// alone. [`MAX_UR_FRAGMENTS`] by default.
    pub max_fragments: usize,
    /// The most parts a sequence that names its place says it has, the form
    /// alone: its count costs little, as only the data of the parts received
    /// is kept. [`MAX_UR_PARTS`] by default.
    pub max_parts: usize,
    /// The most bytes a message of a fountain holds, a payload in one part,
    /// and the data of the parts of a sequence received: [`MAX_UR_MESSAGE_BYTES`]
    /// by default.
    pub max_message_bytes: usize,
    /// The most frames of one fountain the decoder reads before the fountain
    /// is whole: [`MAX_UR_FRAMES`] by default.
    pub max_frames: usize,
}

impl UrLimits {
    /// The limits of a decoder made with [`UrDecoder::new`]: the five constants.
    pub const DEFAULT: Self = Self {
        max_frame_bytes: MAX_UR_FRAME_BYTES,
        max_fragments: MAX_UR_FRAGMENTS,
        max_parts: MAX_UR_PARTS,
        max_message_bytes: MAX_UR_MESSAGE_BYTES,
        max_frames: MAX_UR_FRAMES,
    };
}

impl Default for UrLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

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
/// Four forms of frame are read, with `ur:` in either case:
///
/// - `ur:<type>/<index>-<total>/<hash>/<data>`: a part that names its place.
/// - `ur:<type>/<seq>-<len>/<fragment>`: a part of a fountain, in Bytewords.
///   `index` is the number of the frame in the fountain and `total` the length
///   of its sequence; the fountain counts on past it, so `index` may be greater
///   than `total`. The frame carries no hash, and `data` is the Bytewords.
/// - `ur:<type>/<fragment>`: one part of any type, in Bytewords: one fragment
///   of one, no hash, and the Bytewords as `data`.
/// - `ur:bytes/<code>`: a code in Legacy BC-UR in one frame, in Bech32, read
///   as the one part it is: one fragment of one, no hash, and the code as
///   `data`.
///
/// A frame is held to [`UrLimits::DEFAULT`].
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

/// The checksum of a code in Legacy BC-UR: the code of Bech32, closed on
/// another residue. `bech32` has the two of BIP-173, Bech32 (`1`) and Bech32m
/// (`0x2bc8_30a3`); the legacy closes on `0x3fff_ffff`. The generator and the
/// rest are those of Bech32 in `bech32`, and the arithmetic of the checksum is
/// the crate's ([`Engine`]).
struct LegacyChecksum;

impl Checksum for LegacyChecksum {
    type MidstateRepr = u32;
    type CorrectionField = Fe1024;
    const ROOT_GENERATOR: Self::CorrectionField = Fe1024::new([Fe32::P, Fe32::X]);
    const ROOT_EXPONENTS: core::ops::RangeInclusive<usize> = 24..=26;
    const CODE_LENGTH: usize = 1023;
    const CHECKSUM_LENGTH: usize = 6;
    const GENERATOR_SH: [u32; 5] = [
        0x3b6a_57b2,
        0x2650_8e6d,
        0x1ea1_19fa,
        0x3d42_33dd,
        0x2a14_62b3,
    ];
    const TARGET_RESIDUE: u32 = 0x3fff_ffff;
}

/// The bytes behind a code in Legacy BC-UR: the data, then six characters of
/// checksum, in Bech32 with no human-readable part, which is one turn of
/// nothing before the first character. A line end inside is passed over, as
/// the legacy passes over it. The bits the last byte does not need must be
/// zero.
fn decode_legacy_code(code: &str) -> Option<Vec<u8>> {
    let mut checksum = Engine::<LegacyChecksum>::new();
    // as the legacy starts it: one turn with nothing before the first character
    checksum.input_fe(Fe32::Q);
    let mut values = Vec::with_capacity(code.len());
    for byte in code.bytes() {
        if byte == b'\r' || byte == b'\n' {
            continue;
        }
        let value = Fe32::from_char(char::from(byte.to_ascii_lowercase())).ok()?;
        checksum.input_fe(value);
        values.push(value);
    }
    let data = values.len().checked_sub(6)?;
    let last = *values.get(data.checked_sub(1)?)?;
    if *checksum.residue() != LegacyChecksum::TARGET_RESIDUE {
        return None;
    }
    // fewer than five bits are left over in the last value, and they are zero
    let leftover = data * 5 % 8;
    if leftover >= 5 || last.to_u8() & ((1 << leftover) - 1) != 0 {
        return None;
    }
    Some(values[..data].iter().copied().fes_to_bytes().collect())
}

/// The bytes a CBOR byte string holds that is the whole of `cbor`.
fn cbor_bytes(cbor: &[u8]) -> Option<&[u8]> {
    let mut decoder = minicbor::Decoder::new(cbor);
    let bytes = decoder.bytes().ok()?;
    (decoder.position() == cbor.len()).then_some(bytes)
}

/// The payload of a code in Legacy BC-UR: the bytes its CBOR byte string
/// holds. The legacy writes the head as CBOR does up to 65535 bytes (`0x40` to
/// `0x57`, `0x58`, `0x59`), and `0x60` over four bytes beyond, where CBOR
/// writes `0x5A`: a code within [`MAX_UR_FRAME_BYTES`] says fewer than 65536
/// bytes, so only the heads of CBOR it writes are read, and a `0x5A` is refused
/// as the legacy refuses it.
fn legacy_payload(cbor: &[u8]) -> Option<&[u8]> {
    if !matches!(cbor.first(), Some(0x40..=0x59)) {
        return None;
    }
    cbor_bytes(cbor)
}

/// What the CBOR of a fountain frame says of itself: the first four of its
/// numbers, the place of the frame in the fountain, how many fragments the
/// message is cut in, how many bytes of message there are, and the checksum of
/// the message. The frame was read whole by `ur`, so they are there.
fn part_header(cbor: &[u8]) -> Option<(u32, u32, u32, u32)> {
    let mut decoder = minicbor::Decoder::new(cbor);
    decoder.array().ok()?;
    let sequence = decoder.u32().ok()?;
    let count = decoder.u32().ok()?;
    let length = decoder.u32().ok()?;
    let checksum = decoder.u32().ok()?;
    Some((sequence, count, length, checksum))
}

/// `seq-len` in the path of a fountain frame: two numbers, each from one. The
/// length is held to the most fragments here, before anything is made for the
/// frame.
fn read_position(position: &str, max_fragments: usize) -> Option<(u32, u32)> {
    let (sequence, length) = position.split_once('-')?;
    let sequence = sequence.parse::<u32>().ok()?;
    let length = length.parse::<u32>().ok()?;
    (sequence != 0 && length != 0 && length as usize <= max_fragments).then_some((sequence, length))
}

/// What every frame of one fountain says of it alike: its type, the count of
/// the fragments its message is cut in, the length of that message and its
/// checksum. It is what `ur` holds a frame to while it reads the fountain,
/// and what tells a frame of the fountain held from one of another once the
/// fountain is whole and `ur` is given no frame more.
struct FountainId {
    ur_type: String,
    fragments: u32,
    message_length: u32,
    checksum: u32,
}

impl FountainId {
    /// Whether a frame is of the fountain.
    fn is_of(&self, of_frame: &Self) -> bool {
        self.ur_type == of_frame.ur_type
            && self.fragments == of_frame.fragments
            && self.message_length == of_frame.message_length
            && self.checksum == of_frame.checksum
    }
}

/// A frame of a UR, read as far as its form lets it be read while it is read:
/// [`parse_ur_fragment`] shows it as a [`ParsedUrFragment`], and [`UrDecoder`]
/// decodes from what was read of it.
enum UrFrame<'a> {
    /// `ur:<type>/<index>-<total>/<hash>/<data>`
    Parts(ParsedUrFragment),
    /// `ur:<type>/<seq>-<len>/<fragment>`: the fountain it is of, its place
    /// in the fountain, and the Bytewords as the frame carries them.
    Fountain {
        fountain: FountainId,
        sequence: u32,
        fragment: &'a str,
    },
    /// `ur:<type>/<fragment>`: one part, whose bytes are the message. The
    /// fragment as the frame carries it, and the bytes behind it.
    Single {
        ur_type: String,
        fragment: &'a str,
        payload: Vec<u8>,
    },
}

/// A frame held to the most bytes a frame holds, as text.
fn frame_text<'a>(data: &'a [u8], limits: &UrLimits) -> Option<&'a str> {
    if data.len() > limits.max_frame_bytes {
        return None;
    }
    core::str::from_utf8(data).ok()
}

impl<'a> UrFrame<'a> {
    /// Reads a frame. `None` for what is no frame of a form taken: a frame
    /// whose letters are not of its form, whose checksum or CRC is not the
    /// data's, that says of itself what its data says otherwise, or that is
    /// beyond a limit.
    fn parse(text: &'a str, limits: &UrLimits) -> Option<Self> {
        if !starts_with_ignore_ascii_case(text.as_bytes(), UR_PREFIX) {
            return None;
        }
        let mut path = text[UR_PREFIX.len()..].split('/');
        let ur_type = path.next()?;
        let second = path.next()?;
        match (path.next(), path.next()) {
            // `ur:<type>/<fragment>`
            (None, _) => Self::parse_single(text, ur_type, second, limits),
            // `ur:<type>/<seq>-<len>/<fragment>`
            (Some(fragment), None) => Self::parse_fountain(text, ur_type, second, fragment, limits),
            _ => Self::parse_parts(text, limits),
        }
    }

    /// `ur:<type>/<fragment>`: one part, whose bytes are the message. `ur`
    /// reads it where the fragment is Bytewords, as the standard writes a UR
    /// in one part of any type, and the message is the CBOR byte string they
    /// say. Legacy BC-UR writes the type `bytes` in Bech32 instead, which `ur`
    /// does not read: a fragment `ur` refuses is a code in it then, for `bytes`
    /// and for no other type. The payload is held to the most bytes a message
    /// holds.
    fn parse_single(
        text: &str,
        ur_type: &str,
        fragment: &'a str,
        limits: &UrLimits,
    ) -> Option<Self> {
        let standard = ur::decode(text)
            .ok()
            .and_then(|(kind, cbor)| (kind == Kind::SinglePart).then_some(cbor))
            .and_then(|cbor| cbor_bytes(&cbor).map(<[u8]>::to_vec));
        let payload = match standard {
            Some(payload) => payload,
            None if ur_type.eq_ignore_ascii_case("bytes") => {
                legacy_payload(&decode_legacy_code(fragment)?)?.to_vec()
            }
            None => return None,
        };
        (payload.len() <= limits.max_message_bytes).then_some(UrFrame::Single {
            ur_type: ur_type.to_lowercase(),
            fragment,
            payload,
        })
    }

    /// `ur:<type>/<seq>-<len>/<fragment>`: `ur` reads the frame whole, the
    /// scheme, the type, the Bytewords and their CRC, and the CBOR of the
    /// part; and the part says of itself the `seq` and `len` of the path.
    fn parse_fountain(
        text: &str,
        ur_type: &str,
        position: &str,
        fragment: &'a str,
        limits: &UrLimits,
    ) -> Option<Self> {
        let (sequence, length) = read_position(position, limits.max_fragments)?;
        let (kind, cbor) = ur::decode(text).ok()?;
        if kind != Kind::MultiPart {
            return None;
        }
        let (part_sequence, part_count, part_length, checksum) = part_header(&cbor)?;
        if part_sequence != sequence || part_count != length {
            return None;
        }
        // the fountain of `ur` follows what the part says: held to the limit of
        // a message before the fountain is given the frame
        if part_length as usize > limits.max_message_bytes {
            return None;
        }
        Some(UrFrame::Fountain {
            fountain: FountainId {
                ur_type: ur_type.to_lowercase(),
                fragments: length,
                message_length: part_length,
                checksum,
            },
            sequence,
            fragment,
        })
    }

    /// `ur:<type>/<index>-<total>/<hash>/<data>`, with a data that may hold
    /// slashes itself. The total is held to the most parts, for the decoder
    /// makes a place for each part it names.
    fn parse_parts(text: &str, limits: &UrLimits) -> Option<Self> {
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

        if index == 0 || total == 0 || index > total || total as usize > limits.max_parts {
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
/// four forms of [`ParsedUrFragment`], or one whose data does not check out.
/// Fragment index must be >= 1 (index 0 is rejected as invalid).
pub fn parse_ur_fragment(data: &[u8]) -> Option<ParsedUrFragment> {
    let limits = UrLimits::DEFAULT;
    Some(match UrFrame::parse(frame_text(data, &limits)?, &limits)? {
        UrFrame::Parts(fragment) => fragment,
        UrFrame::Fountain {
            fountain,
            sequence,
            fragment,
        } => ParsedUrFragment {
            ur_type: fountain.ur_type,
            index: sequence,
            total: fountain.fragments,
            hash: String::new(),
            data: fragment.as_bytes().to_vec(),
        },
        UrFrame::Single {
            ur_type, fragment, ..
        } => ParsedUrFragment {
            ur_type,
            index: 1,
            total: 1,
            hash: String::new(),
            data: fragment.as_bytes().to_vec(),
        },
    })
}

/// The sequence a decoder holds the frames of.
enum Sequence {
    /// `ur:<type>/<index>-<total>/<hash>/<data>`: the parts in their places,
    /// and how many bytes they hold.
    Parts {
        total: u32,
        hash: String,
        fragments: Vec<Option<Vec<u8>>>,
        received: u32,
        received_bytes: usize,
    },
    /// The fountain of one type.
    Fountain(Fountain),
    /// A UR in one part, read whole, and its bytes.
    Whole(Vec<u8>),
}

/// The fountain a decoder holds.
enum Fountain {
    /// Not whole yet: the fountain of `ur`, which keeps something of every
    /// frame it reads and takes a frame only of the fountain it started with.
    Reading(ur::Decoder),
    /// Whole, and its message a byte string: its bytes, answered again to a
    /// frame of the fountain. The frames of `ur` are let go of.
    Bytes { id: FountainId, payload: Vec<u8> },
    /// Whole, with no message to give: not a byte string, or not the message
    /// its checksum says. The decoder latches: nothing is answered until it is
    /// reset, and the fountain is not assembled again.
    Latched(FountainId),
}

/// Reassembles multi-part UR fragment sequences into a single payload.
///
/// Feed fragments in any order. When all fragments are received, returns
/// the assembled payload bytes.
///
/// Four forms are taken, and one decoder holds one sequence at a time: the
/// first frame kept says which, and a frame of another form or of another
/// sequence changes nothing.
///
/// - `ur:<type>/<index>-<total>/<hash>/<data>`: the data of the parts, joined.
/// - `ur:<type>/<seq>-<len>/<fragment>`, a fountain: the message of the
///   fountain, the bytes its CBOR byte string holds. Enough frames make the
///   message whole; a frame of the fountain after that is answered with the
///   same bytes and is given to `ur` no more. Every frame is read by `ur`:
///   its Bytewords, the part they say, and the CRC-32 and the zero padding of
///   the message; a frame that does not check out is refused. A fountain
///   whose message is not a byte string, or is not the message its checksum
///   says, latches the decoder: see [`UrDecoder::feed`].
/// - `ur:<type>/<fragment>`, one part of any type: the bytes its CBOR byte
///   string holds. `ur:bytes/<code>`, Legacy BC-UR, is read the same way,
///   from its Bech32 code.
///
/// A UR in one part answers its bytes again to every repeat of it that follows.
///
/// A frame is held to the limits of the decoder ([`UrLimits`]) before anything
/// is kept of it: a fountain reads no more than `max_frames` frames before it
/// is whole, and one that is not whole is let go of by [`UrDecoder::reset`]; a
/// sequence that names its place holds no more than `max_message_bytes` of
/// data, a part that would take it past that refused and the sequence left as
/// it was.
///
/// # Examples
///
/// ```rust,ignore
/// let mut decoder = UrDecoder::new();
/// if let Some(data) = decoder.feed(fragment_bytes) {
///     // all fragments received, data is the complete payload
/// }
/// ```
pub struct UrDecoder {
    sequence: Option<Sequence>,
    /// The frames the fountain held has read: the fountain of `ur` keeps
    /// something of each until the fountain is whole or the decoder is reset.
    frames: usize,
    limits: UrLimits,
    /// The frames given to the fountain of `ur`, for the tests: it keeps
    /// something of every frame it reads.
    #[cfg(test)]
    ur_frames: core::cell::Cell<u32>,
}

impl UrDecoder {
    /// Create a new decoder with no fragments received, holding a frame to
    /// [`UrLimits::DEFAULT`].
    pub fn new() -> Self {
        Self::with_limits(UrLimits::DEFAULT)
    }

    /// Create a new decoder with no fragments received, holding a frame to
    /// `limits`: see [`UrLimits`] for what a small heap should choose.
    pub fn with_limits(limits: UrLimits) -> Self {
        Self {
            sequence: None,
            frames: 0,
            limits,
            #[cfg(test)]
            ur_frames: core::cell::Cell::new(0),
        }
    }

    /// Reset the decoder, discarding all received fragments.
    pub fn reset(&mut self) {
        self.sequence = None;
        self.frames = 0;
    }

    /// Feed a frame of a UR. Returns the bytes of the message when a sequence
    /// becomes whole and its message is a byte string's: the data of the parts
    /// joined, or the bytes the CBOR byte string of a fountain or of one part
    /// holds.
    ///
    /// A part that names its place is refused if its index is 0, and taken
    /// only if the hash and the total it names are those of the sequence held;
    /// a part already held changes nothing. Any other frame answers `None`
    /// and changes nothing.
    ///
    /// A fountain that is whole is given to `ur` no frame more. If its message
    /// is a byte string, its bytes are answered, and answered again to every
    /// later frame of that fountain until [`UrDecoder::reset`]. If its message
    /// is not a byte string (a UR whose type has a structure of its own: a
    /// `crypto-hdkey` map, for instance), it is not this crate's to give, and
    /// the decoder latches instead of starting over: it keeps the fountain,
    /// answers `None` for every frame until [`UrDecoder::reset`],
    /// [`UrDecoder::is_complete`] stays `false`, and [`UrDecoder::progress`]
    /// shows the fragments solved. A fountain that is whole but is not the
    /// message its checksum says latches the decoder the same way. A host that
    /// has nothing to show for a code that stays on screen resets the decoder
    /// before it reads the next.
    pub fn feed(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        let text = frame_text(data, &self.limits)?;
        match UrFrame::parse(text, &self.limits)? {
            UrFrame::Parts(fragment) => self.feed_parts(fragment),
            UrFrame::Fountain { fountain, .. } => self.feed_fountain(fountain, text),
            UrFrame::Single { payload, .. } => self.feed_whole(&payload),
        }
    }

    /// A part that names its place: kept if the sequence held is its own, and
    /// if its data fits what the sequence may hold.
    fn feed_parts(&mut self, fragment: ParsedUrFragment) -> Option<Vec<u8>> {
        if fragment.index == 0 {
            return None;
        }
        // the bytes the sequence holds, if the part is of one: a part of
        // another total is of another sequence, whatever its hash
        let (held, of_a_sequence) = match &self.sequence {
            None => (0, true),
            Some(Sequence::Parts {
                total,
                hash,
                received_bytes,
                ..
            }) => (
                *received_bytes,
                *total == fragment.total && *hash == fragment.hash,
            ),
            Some(_) => (0, false),
        };
        if !of_a_sequence {
            return None;
        }
        // the data of the parts received is held to the most bytes a message
        // holds: a part that would take the sequence past it is refused, and the
        // decoder is left as it was
        let fits = held + fragment.data.len() <= self.limits.max_message_bytes;
        if self.sequence.is_none() {
            if !fits {
                return None;
            }
            self.sequence = Some(Sequence::Parts {
                total: fragment.total,
                hash: fragment.hash.clone(),
                fragments: vec![None; fragment.total as usize],
                received: 0,
                received_bytes: 0,
            });
        }
        let Some(Sequence::Parts {
            total,
            fragments,
            received,
            received_bytes,
            ..
        }) = &mut self.sequence
        else {
            return None;
        };

        let idx = (fragment.index - 1) as usize;
        if fits && idx < fragments.len() && fragments[idx].is_none() {
            *received_bytes += fragment.data.len();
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

    /// A frame of a fountain, read whole by [`UrFrame::parse`]: given to the
    /// fountain of `ur` until the fountain is whole, which takes a frame only
    /// of the fountain it started with. Once the fountain is whole, `ur` is
    /// given no frame more: the message was read when it became whole, and a
    /// frame of that fountain is answered from the bytes held, or with nothing
    /// if the decoder latched.
    fn feed_fountain(&mut self, of_frame: FountainId, text: &str) -> Option<Vec<u8>> {
        // one decoder holds one sequence, and the first frame kept makes it
        match &self.sequence {
            None => {}
            // whole, and its message a byte string: the bytes again, to a frame
            // of the fountain held; a frame of another fountain changes nothing
            Some(Sequence::Fountain(Fountain::Bytes { id, payload })) => {
                return id.is_of(&of_frame).then(|| payload.clone());
            }
            // whole, and its message not a byte string: latched
            Some(Sequence::Fountain(Fountain::Latched(_))) => return None,
            Some(Sequence::Fountain(Fountain::Reading(_))) => {}
            Some(_) => return None,
        }
        // the fountain of `ur` keeps something of every frame it reads: no more
        // than the most frames are read before the fountain is whole
        if self.frames >= self.limits.max_frames {
            return None;
        }
        // the frame is read on a fountain of its own first, so that a frame the
        // fountain refuses leaves the decoder as it was
        let mut fresh = ur::Decoder::default();
        let (decoder, held) = match &mut self.sequence {
            Some(Sequence::Fountain(Fountain::Reading(decoder))) => (decoder, true),
            None => (&mut fresh, false),
            _ => return None,
        };
        #[cfg(test)]
        {
            self.ur_frames.set(self.ur_frames.get() + 1);
        }
        decoder.receive(text).ok()?;
        if decoder.complete() {
            // whole: the message is read once, as a byte string or as none of
            // it: not a byte string, or not the message its checksum says
            let payload = decoder
                .message()
                .ok()
                .flatten()
                .and_then(|cbor| cbor_bytes(&cbor).map(<[u8]>::to_vec));
            let Some(payload) = payload else {
                // no message to give: the decoder latches
                self.sequence = Some(Sequence::Fountain(Fountain::Latched(of_frame)));
                return None;
            };
            // the bytes are kept, and answered
            let answered = payload.clone();
            self.sequence = Some(Sequence::Fountain(Fountain::Bytes {
                id: of_frame,
                payload,
            }));
            return Some(answered);
        }
        if held {
            self.frames += 1;
        } else {
            self.sequence = Some(Sequence::Fountain(Fountain::Reading(fresh)));
            self.frames = 1;
        }
        None
    }

    /// A UR in one part, read whole by [`UrFrame::parse`]: its bytes, the
    /// first time; the same bytes again for the same part, nothing for any
    /// other frame.
    fn feed_whole(&mut self, payload: &[u8]) -> Option<Vec<u8>> {
        match &mut self.sequence {
            None => {
                self.sequence = Some(Sequence::Whole(payload.to_vec()));
                Some(payload.to_vec())
            }
            Some(Sequence::Whole(held)) if *held == payload => Some(held.clone()),
            _ => None,
        }
    }

    /// Return `(received, total)` fragment progress.
    ///
    /// Of a fountain: the fragments solved, and how many there are, which is
    /// at most the `max_fragments` of the decoder's limits. Of a fountain that
    /// is whole, latched or not, every fragment is solved.
    #[must_use]
    pub fn progress(&self) -> (u32, u32) {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        match &self.sequence {
            None => (0, 0),
            Some(Sequence::Parts {
                received, total, ..
            }) => (*received, *total),
            Some(Sequence::Fountain(Fountain::Reading(decoder))) => (
                decoder.resolved_fragment_count().map_or(0, count),
                count(decoder.fragment_count()),
            ),
            Some(Sequence::Fountain(Fountain::Bytes { id, .. } | Fountain::Latched(id))) => {
                (id.fragments, id.fragments)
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
    ///
    /// A fountain that is whole but whose message is not a byte string is not
    /// complete: the decoder is latched, see [`UrDecoder::feed`].
    #[must_use]
    pub fn is_complete(&self) -> bool {
        match &self.sequence {
            None => false,
            Some(Sequence::Parts {
                received, total, ..
            }) => received == total,
            Some(Sequence::Fountain(Fountain::Reading(decoder))) => decoder.complete(),
            Some(Sequence::Fountain(Fountain::Bytes { .. })) => true,
            Some(Sequence::Fountain(Fountain::Latched(_))) => false,
            Some(Sequence::Whole(_)) => true,
        }
    }
}

impl fmt::Debug for UrDecoder {
    /// The limits, the form of the sequence held, how far it is, and whether
    /// it is whole: a part is a payload in the making, and is not shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let form = match &self.sequence {
            None => "none",
            Some(Sequence::Parts { .. }) => "parts",
            Some(Sequence::Fountain(Fountain::Reading(_))) => "fountain",
            Some(Sequence::Fountain(Fountain::Bytes { .. })) => "fountain, whole",
            Some(Sequence::Fountain(Fountain::Latched(_))) => {
                "fountain, latched: its message is not a byte string"
            }
            Some(Sequence::Whole(_)) => "whole",
        };
        f.debug_struct("UrDecoder")
            .field("limits", &self.limits)
            .field("sequence", &form)
            .field("progress", &self.progress())
            .field("complete", &self.is_complete())
            .finish()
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
    fn test_classify_cashu_v3() {
        let data = b"cashuA...";
        assert_eq!(classify_payload(data), PayloadType::CashuV3);
    }

    #[test]
    fn test_classify_cashu_v4() {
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

    /// The frames `ur` writes for a fountain of `message`, with the checksum
    /// of the message changed in every part: a fountain that is whole and is
    /// not the message it says.
    fn frames_of_a_forged_fountain(
        message: &[u8],
        fragment_length: usize,
        ur_type: &str,
    ) -> Vec<String> {
        fn forged(
            out: &mut Vec<u8>,
            cbor: &[u8],
        ) -> Result<(), minicbor::encode::Error<core::convert::Infallible>> {
            let mut read = minicbor::Decoder::new(cbor);
            read.array().expect("an array");
            let mut numbers = [0; 4];
            for number in &mut numbers {
                *number = read.u32().expect("a number");
            }
            // the place of the frame, the count of fragments, the length of the
            // message, and its checksum
            numbers[3] ^= 1;
            let data = read.bytes().expect("the data");
            let mut write = minicbor::Encoder::new(out);
            write.array(5)?;
            for number in numbers {
                write.u32(number)?;
            }
            write.bytes(data)?;
            Ok(())
        }
        let mut encoder = ur::Encoder::new(message, fragment_length, ur_type).expect("a fountain");
        (0..8)
            .map(|_| {
                let frame = encoder.next_part().expect("a frame");
                let (head, _) = frame.rsplit_once('/').expect("a frame of a fountain");
                let (_, cbor) = ur::decode(&frame).expect("a part");
                let mut part = Vec::new();
                forged(&mut part, &cbor).expect("a Vec takes what is written to it");
                format!(
                    "{head}/{}",
                    ur::bytewords::encode(&part, ur::bytewords::Style::Minimal)
                )
            })
            .collect()
    }

    /// A fountain that is whole but is not the message its checksum says
    /// latches the decoder the same way: nothing is answered, and it is not
    /// assembled again.
    #[test]
    fn test_a_fountain_that_is_not_the_message_its_checksum_says_latches_too() {
        let frames = frames_of_a_forged_fountain(&[7; 13], 4, "crypto-psbt");
        let mut decoder = UrDecoder::new();
        for frame in &frames[..3] {
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
        }
        assert_eq!(decoder.progress(), (3, 4));
        assert_eq!(decoder.feed(frames[3].as_bytes()), None);
        assert_eq!(decoder.progress(), (4, 4), "the fragments solved");
        assert!(!decoder.is_complete());
        assert!(format!("{decoder:?}").contains("latched"));
        let given = decoder.ur_frames.get();
        assert_eq!(given, 4);

        // the frames again, and the rest: nothing is answered, and `ur` is
        // given none of them
        for frame in &frames {
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
        }
        assert_eq!(decoder.ur_frames.get(), given);
        assert_eq!(decoder.progress(), (4, 4));
        assert!(!decoder.is_complete());
    }

    /// A part whose hash is the sequence's but whose total is another is
    /// refused, and the sequence is left as it was. Before, only the size of
    /// the sequence stood between such a part and a place in it.
    #[test]
    fn test_ur_decoder_mismatched_total_refused() {
        let mut decoder = UrDecoder::new();
        assert_eq!(decoder.feed(b"ur:bytes/1-4/hash/aaaa"), None);
        assert_eq!(decoder.feed(b"ur:bytes/2-4/hash/bbbb"), None);
        let held = format!("{decoder:?}");

        // the same hash: a total of two would have this part past the sequence,
        // and a total of eight would have it take a place in it
        assert_eq!(decoder.feed(b"ur:bytes/3-2/hash/xxxxxxxx"), None);
        assert_eq!(decoder.feed(b"ur:bytes/3-8/hash/xxxxxxxx"), None);
        assert_eq!(format!("{decoder:?}"), held);
        assert_eq!(decoder.progress(), (2, 4));

        // the sequence is as it was: its two last parts make it whole, without
        // the strangers
        assert_eq!(decoder.feed(b"ur:bytes/3-4/hash/cccc"), None);
        assert_eq!(
            decoder.feed(b"ur:bytes/4-4/hash/dddd"),
            Some(b"aaaabbbbccccdddd".to_vec())
        );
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

    /// The eleven frames through the four entry points: classed, parsed, and
    /// decoded to the bytes the references give, and `decode_payload` keeps
    /// each whole as a UR fragment.
    #[test]
    fn test_issue_118_frames_through_the_entry_points_to_the_bytes_of_the_references() {
        let fountain = unhex(ISSUE_118_FOUNTAIN_PSBT);
        let legacy = unhex(ISSUE_118_LEGACY_PSBT);
        for frame in ISSUE_118 {
            assert_eq!(classify_payload(frame.as_bytes()), PayloadType::UrFragment);
            let decoded = decode_payload(frame.as_bytes());
            assert_eq!(decoded.payload_type, PayloadType::UrFragment, "{frame}");
            assert_eq!(decoded.raw, frame.as_bytes(), "{frame}");
            assert_eq!(decoded.as_str(), Some(frame), "{frame}");
            assert!(
                parse_ur_fragment(frame.as_bytes()).is_some(),
                "parsed: {frame}"
            );
            // one frame alone decodes only the code: a fountain is made of its frames
            let mut decoder = UrDecoder::new();
            let expected = (frame == ISSUE_118[10]).then(|| legacy.clone());
            assert_eq!(decoder.feed(frame.as_bytes()), expected, "{frame}");
        }
        // the fountain in the order of the issue, to the bytes of the reference
        let mut decoder = UrDecoder::new();
        assert_eq!(decoder.feed(ISSUE_118[0].as_bytes()), None);
        for frame in &ISSUE_118[1..10] {
            assert_eq!(
                decoder.feed(frame.as_bytes()),
                Some(fountain.clone()),
                "{frame}"
            );
        }
        assert_eq!(decoder.progress(), (2, 2));
        assert!(decoder.is_complete());
        // and the code, in a decoder of its own
        assert_eq!(
            UrDecoder::new().feed(ISSUE_118[10].as_bytes()),
            Some(legacy)
        );
    }

    /// The frames of the fountain in another order than the issue's, each read
    /// again and in either case, make the same PSBT whole; the progress is
    /// that of the fragments solved, and never more than there are.
    #[test]
    fn test_issue_118_fountain_frames_in_another_order_with_repeats() {
        let psbt = unhex(ISSUE_118_FOUNTAIN_PSBT);
        let order = [9, 9, 7, 5, 5, 4, 2, 1, 1, 0, 3];
        let mut decoder = UrDecoder::new();
        let mut answered = 0;
        for (at, &number) in order.iter().enumerate() {
            let frame = if at % 2 == 0 {
                ISSUE_118[number].to_string()
            } else {
                ISSUE_118[number].to_ascii_lowercase()
            };
            let (solved, fragments) = decoder.progress();
            if decoder.is_active() {
                assert_eq!(fragments, 2, "{frame}");
                assert!(solved <= fragments, "{frame}");
            }
            if let Some(bytes) = decoder.feed(frame.as_bytes()) {
                assert_eq!(bytes, psbt, "{frame}");
                answered += 1;
            }
        }
        assert!(decoder.is_complete(), "the frames make the fountain whole");
        assert!(answered >= 1);
        assert_eq!(decoder.progress(), (2, 2));
    }

    /// The checksum of the legacy is one the `bech32` crate finds consistent
    /// in itself, and it is the one the legacy closes on.
    #[test]
    fn test_the_checksum_of_the_legacy_is_consistent() {
        LegacyChecksum::sanity_check();
        assert_ne!(
            LegacyChecksum::TARGET_RESIDUE,
            bech32::Bech32::TARGET_RESIDUE
        );
        assert_ne!(
            LegacyChecksum::TARGET_RESIDUE,
            bech32::Bech32m::TARGET_RESIDUE
        );
        assert_eq!(LegacyChecksum::GENERATOR_SH, bech32::Bech32::GENERATOR_SH);
        // the code of #118 checks out with it, and does not with Bech32's
        let code = ISSUE_118[10].split_once('/').expect("a slash").1;
        assert!(decode_legacy_code(code).is_some());
        let mut bech32_checksum = Engine::<bech32::Bech32>::new();
        bech32_checksum.input_fe(Fe32::Q);
        for byte in code.bytes() {
            bech32_checksum.input_fe(
                Fe32::from_char(char::from(byte.to_ascii_lowercase()))
                    .expect("a character of Bech32"),
            );
        }
        assert_ne!(*bech32_checksum.residue(), bech32::Bech32::TARGET_RESIDUE);
    }

    /// A frame is held to the limits before anything is kept of it: the bytes
    /// of a frame, and the fragments a sequence says it has, in a part that
    /// names its place and in a fountain alike.
    #[test]
    fn test_beyond_the_limits_is_refused() {
        const HEAD: &str = "ur:bytes/1-1/hash/";
        // a frame longer than the most a frame holds
        let long = format!("{HEAD}{}", "x".repeat(MAX_UR_FRAME_BYTES));
        assert!(parse_ur_fragment(long.as_bytes()).is_none());
        let mut decoder = UrDecoder::new();
        assert!(decoder.feed(long.as_bytes()).is_none());
        assert!(!decoder.is_active());
        // a frame of exactly the most is a frame still
        let at_limit = format!("{HEAD}{}", "x".repeat(MAX_UR_FRAME_BYTES - HEAD.len()));
        assert_eq!(at_limit.len(), MAX_UR_FRAME_BYTES);
        assert!(parse_ur_fragment(at_limit.as_bytes()).is_some());
        assert_eq!(
            UrDecoder::new().feed(at_limit.as_bytes()),
            Some(vec![b'x'; MAX_UR_FRAME_BYTES - HEAD.len()])
        );

        // a part that names more fragments than a sequence has
        let most = MAX_UR_FRAGMENTS.to_string();
        let over = (MAX_UR_FRAGMENTS + 1).to_string();
        for refused in [
            format!("ur:bytes/1-{over}/hash/data"),
            format!("ur:bytes/{over}-{most}/hash/data"),
            "ur:bytes/1-4294967295/hash/data".to_string(),
        ] {
            assert!(parse_ur_fragment(refused.as_bytes()).is_none(), "{refused}");
            let mut decoder = UrDecoder::new();
            assert!(decoder.feed(refused.as_bytes()).is_none(), "{refused}");
            assert!(!decoder.is_active(), "{refused}");
            assert_eq!(decoder.progress(), (0, 0), "{refused}");
        }
        // the most itself is taken, a place for each part
        let at_most = format!("ur:bytes/1-{most}/hash/data");
        assert_eq!(
            parse_ur_fragment(at_most.as_bytes()).map(|fragment| fragment.total),
            Some(MAX_UR_FRAGMENTS as u32)
        );
        let mut decoder = UrDecoder::new();
        assert_eq!(decoder.feed(at_most.as_bytes()), None);
        assert_eq!(decoder.progress(), (1, MAX_UR_FRAGMENTS as u32));

        // a fountain frame that names more fragments than a sequence has
        let frame = ISSUE_118[0];
        let with = |from: &str, to: &str| frame.replacen(from, to, 1);
        for refused in [
            with("/1-2/", &format!("/1-{over}/")),
            with("/1-2/", "/1-4294967295/"),
        ] {
            assert!(parse_ur_fragment(refused.as_bytes()).is_none(), "{refused}");
            let mut decoder = UrDecoder::new();
            assert!(decoder.feed(refused.as_bytes()).is_none(), "{refused}");
            assert!(!decoder.is_active(), "{refused}");
        }
    }

    /// Frames of a fountain that mixes its fragments and never gives one
    /// whole: a stream `ur` reads frame by frame, that makes the message whole
    /// never. Each is made as the encoder of `ur` makes it.
    fn mixing_frames(count: usize) -> Vec<String> {
        let message: Vec<u8> = (0..512u32).map(|i| i as u8).collect();
        let mut encoder = ur::fountain::Encoder::new(&message, 2).expect("a fountain");
        assert_eq!(encoder.fragment_count(), MAX_UR_FRAGMENTS);
        let mut frames = Vec::new();
        while frames.len() < count {
            let part = encoder.next_part();
            if part.is_simple() {
                continue;
            }
            let mut cbor = Vec::new();
            minicbor::encode(part, &mut cbor).expect("the CBOR of a part");
            frames.push(format!(
                "ur:crypto-psbt/{}-{}/{}",
                encoder.current_sequence(),
                encoder.fragment_count(),
                ur::bytewords::encode(&cbor, ur::bytewords::Style::Minimal),
            ));
        }
        frames
    }

    /// The fountain of `ur` keeps something of every frame it reads until the
    /// decoder is reset: a stream that never makes the message whole is read
    /// up to [`MAX_UR_FRAMES`] frames, and changes nothing after.
    #[test]
    fn test_a_fountain_that_never_becomes_whole_reads_max_ur_frames() {
        let frames = mixing_frames(MAX_UR_FRAMES + 3);
        let fragments = MAX_UR_FRAGMENTS as u32;
        let mut decoder = UrDecoder::new();
        for frame in &frames[..MAX_UR_FRAMES] {
            assert_eq!(decoder.feed(frame.as_bytes()), None);
            assert!(decoder.is_active());
            assert!(!decoder.is_complete());
            assert_eq!(decoder.progress(), (0, fragments));
        }
        for frame in &frames[MAX_UR_FRAMES..] {
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
            assert!(!decoder.is_complete());
            assert_eq!(decoder.progress(), (0, fragments));
        }
        // let go of by a reset, which reads the frames again
        decoder.reset();
        assert!(!decoder.is_active());
        assert_eq!(decoder.progress(), (0, 0));
        assert_eq!(decoder.feed(frames[MAX_UR_FRAMES].as_bytes()), None);
        assert_eq!(decoder.progress(), (0, fragments));
        // in a decoder of its own the frames past the most are frames still
        let mut other = UrDecoder::new();
        assert_eq!(other.feed(frames[MAX_UR_FRAMES].as_bytes()), None);
        assert_eq!(other.progress(), (0, fragments));
    }

    /// A frame of another fountain of the same type changes nothing.
    #[test]
    fn test_a_frame_of_another_fountain_changes_nothing() {
        let psbt = unhex(ISSUE_118_FOUNTAIN_PSBT);
        let message: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
        let mut encoder = ur::Encoder::new(&message, 40, "crypto-psbt").expect("a fountain");
        let mut decoder = UrDecoder::new();
        assert_eq!(decoder.feed(ISSUE_118[0].as_bytes()), None);
        assert_eq!(decoder.progress(), (1, 2));
        for _ in 0..5 {
            let frame = encoder.next_part().expect("a frame");
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
            assert_eq!(decoder.progress(), (1, 2));
        }
        assert_eq!(decoder.feed(ISSUE_118[1].as_bytes()), Some(psbt));
    }

    /// The CBOR byte string a part carries its payload in.
    fn cbor_of(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = minicbor::Encoder::new(Vec::new());
        encoder
            .bytes(bytes)
            .expect("a Vec takes what is written to it");
        encoder.into_writer()
    }

    /// A UR in one part, as `ur` writes it and a wallet shows it for a short
    /// PSBT: the CBOR byte string of `bytes`, in Bytewords.
    fn single_part(bytes: &[u8], ur_type: &str) -> String {
        ur::encode(&cbor_of(bytes), &ur::Type::Custom(ur_type))
    }

    /// A UR in one part is taken whatever its type: `ur` reads its Bytewords,
    /// the payload is the bytes of the CBOR byte string they say, and it is
    /// one fragment of one. A code in Legacy BC-UR is the same part, read from
    /// its Bech32 for the type `bytes`.
    #[test]
    fn test_a_ur_in_one_part_is_taken_whatever_its_type() {
        let fountain = unhex(ISSUE_118_FOUNTAIN_PSBT);
        let legacy = unhex(ISSUE_118_LEGACY_PSBT);
        let unknown = b"a payload of a type the crate does not know".to_vec();
        let taken = [
            (
                single_part(&fountain, "crypto-psbt"),
                "crypto-psbt",
                fountain.clone(),
            ),
            (
                single_part(&fountain, "CRYPTO-PSBT"),
                "crypto-psbt",
                fountain.clone(),
            ),
            (single_part(&legacy, "bytes"), "bytes", legacy.clone()),
            (
                single_part(&legacy, "bytes").to_ascii_uppercase(),
                "bytes",
                legacy.clone(),
            ),
            (
                single_part(&unknown, "a-type-the-crate-does-not-know"),
                "a-type-the-crate-does-not-know",
                unknown.clone(),
            ),
            (
                single_part(&unknown, "CRYPTO-HDKEY"),
                "crypto-hdkey",
                unknown.clone(),
            ),
        ];
        for (frame, ur_type, bytes) in taken {
            assert_eq!(
                classify_payload(frame.as_bytes()),
                PayloadType::UrFragment,
                "{frame}"
            );
            let decoded = decode_payload(frame.as_bytes());
            assert_eq!(decoded.payload_type, PayloadType::UrFragment, "{frame}");
            assert_eq!(decoded.raw, frame.as_bytes(), "{frame}");
            let fragment =
                parse_ur_fragment(frame.as_bytes()).unwrap_or_else(|| panic!("one part: {frame}"));
            assert_eq!(fragment.ur_type, ur_type, "{frame}");
            assert_eq!((fragment.index, fragment.total), (1, 1), "{frame}");
            assert_eq!(fragment.hash, "", "{frame}");
            // the Bytewords as the frame carries them
            let (_, bytewords) = frame.rsplit_once('/').expect("a slash");
            assert_eq!(fragment.data, bytewords.as_bytes(), "{frame}");
            // the bytes, the first time; again on a repeat, in either case
            let mut decoder = UrDecoder::new();
            assert_eq!(
                decoder.feed(frame.as_bytes()),
                Some(bytes.clone()),
                "{frame}"
            );
            assert!(decoder.is_complete());
            assert_eq!(decoder.progress(), (1, 1));
            for again in [frame.to_ascii_lowercase(), frame.to_ascii_uppercase()] {
                assert_eq!(
                    decoder.feed(again.as_bytes()),
                    Some(bytes.clone()),
                    "{again}"
                );
            }
        }
        // the PSBT of the code of the issue, said the way the standard writes one
        // part: the same bytes, from a decoder that read the code
        let mut decoder = UrDecoder::new();
        assert_eq!(decoder.feed(ISSUE_118[10].as_bytes()), Some(legacy.clone()));
        assert_eq!(
            decoder.feed(single_part(&legacy, "bytes").as_bytes()),
            Some(legacy.clone())
        );
        // another part in one frame changes nothing, and nor does a fountain
        let mut decoder = UrDecoder::new();
        assert_eq!(
            decoder.feed(single_part(&legacy, "bytes").as_bytes()),
            Some(legacy.clone())
        );
        assert_eq!(
            decoder.feed(single_part(&fountain, "crypto-psbt").as_bytes()),
            None
        );
        assert_eq!(decoder.feed(ISSUE_118[0].as_bytes()), None);
        assert_eq!(decoder.progress(), (1, 1));

        // refused: what is not the CBOR byte string the standard wraps a part in
        let code = ISSUE_118[10].trim_start_matches("UR:BYTES/");
        for refused in [
            // the bytes bare, as `ur::encode` writes them with `Type::Bytes`
            ur::encode(b"data", &ur::Type::Bytes),
            // a CBOR map, as a `crypto-hdkey` is: not a byte string
            ur::encode(&[0xA1, 0x01, 0x02], &ur::Type::Custom("crypto-hdkey")),
            // a byte string, and a byte after it
            ur::encode(&[0x41, 0x00, 0x00], &ur::Type::Bytes),
            // a letter moved
            last_letter_moved(&single_part(&fountain, "crypto-psbt")),
            // cut short
            format!("{}/", single_part(&fountain, "crypto-psbt")),
            // the code of the legacy behind another type
            format!("ur:crypto-psbt/{code}"),
        ] {
            assert!(parse_ur_fragment(refused.as_bytes()).is_none(), "{refused}");
            let mut decoder = UrDecoder::new();
            assert!(decoder.feed(refused.as_bytes()).is_none(), "{refused}");
            assert!(!decoder.is_active(), "{refused}");
            assert_eq!(decoder.progress(), (0, 0), "{refused}");
        }
    }

    /// The limits can be set for one decoder. A decoder that reads no more
    /// than `max_frames` frames of a fountain takes that many of the frames of
    /// the issue and refuses the next by the count; the decoder of the
    /// defaults takes all eleven.
    #[test]
    fn test_the_limits_can_be_set_for_one_decoder() {
        // after the frames 2, 4 and 5 of the issue the fountain is not whole,
        // and the frame 6 after them moves it
        const TAKEN: [usize; 3] = [1, 2, 3];
        const NEXT: usize = 4;
        let psbt = unhex(ISSUE_118_FOUNTAIN_PSBT);

        let mut limited = UrDecoder::with_limits(UrLimits {
            max_frames: 3,
            ..UrLimits::DEFAULT
        });
        for &at in &TAKEN {
            assert_eq!(
                limited.feed(ISSUE_118[at].as_bytes()),
                None,
                "{}",
                ISSUE_118[at]
            );
            assert!(limited.is_active());
            assert!(!limited.is_complete());
        }
        let progress = limited.progress();
        assert_eq!(progress.1, 2);
        assert_eq!(
            limited.feed(ISSUE_118[NEXT].as_bytes()),
            None,
            "refused by the count"
        );
        assert_eq!(limited.progress(), progress);
        assert!(!limited.is_complete());
        // a reset lets the fountain go, and the frame is read then
        limited.reset();
        assert_eq!(limited.feed(ISSUE_118[NEXT].as_bytes()), None);
        assert_eq!(limited.progress(), (0, 2));

        // the same frames in a decoder of the defaults: the next one moves the fountain
        let mut defaults = UrDecoder::new();
        for &at in &TAKEN {
            assert_eq!(defaults.feed(ISSUE_118[at].as_bytes()), None);
        }
        let before = defaults.progress();
        let fourth = defaults.feed(ISSUE_118[NEXT].as_bytes());
        assert!(
            fourth.is_some() || defaults.progress() != before,
            "the frame moves the fountain"
        );

        // the defaults take all eleven: classed, parsed, and the fountain whole
        // from its second frame
        let mut decoder = UrDecoder::new();
        for (at, frame) in ISSUE_118.iter().enumerate() {
            assert_eq!(classify_payload(frame.as_bytes()), PayloadType::UrFragment);
            assert!(parse_ur_fragment(frame.as_bytes()).is_some(), "{frame}");
            let bytes = decoder.feed(frame.as_bytes());
            match at {
                0 | 10 => assert_eq!(bytes, None, "{frame}"),
                _ => assert_eq!(bytes, Some(psbt.clone()), "{frame}"),
            }
        }
    }

    /// The defaults are the constants, a decoder made with `new` holds to
    /// them, and each limit does its part in a decoder given a smaller one.
    #[test]
    fn test_the_defaults_are_the_constants() {
        assert_eq!(UrLimits::default(), UrLimits::DEFAULT);
        assert_eq!(
            UrLimits::DEFAULT,
            UrLimits {
                max_frame_bytes: MAX_UR_FRAME_BYTES,
                max_fragments: MAX_UR_FRAGMENTS,
                max_parts: MAX_UR_PARTS,
                max_message_bytes: MAX_UR_MESSAGE_BYTES,
                max_frames: MAX_UR_FRAMES,
            }
        );
        assert_eq!(
            UrLimits::DEFAULT,
            UrLimits {
                max_frame_bytes: 4096,
                max_fragments: 256,
                max_parts: 256,
                max_message_bytes: 256 * 1024 + 5,
                max_frames: 1024,
            }
        );
        assert_eq!(
            format!("{:?}", UrDecoder::new()),
            "UrDecoder { limits: UrLimits { max_frame_bytes: 4096, max_fragments: 256, \
             max_parts: 256, max_message_bytes: 262149, max_frames: 1024 }, sequence: \"none\", \
             progress: (0, 0), complete: false }"
        );

        // each frame of the issue names 269 bytes of message, in 323 bytes; the
        // short frame is of the form that names its place
        let frame = ISSUE_118[0].as_bytes();
        let short = b"ur:bytes/1-1/hash/data";

        // the frame
        let mut decoder = UrDecoder::with_limits(UrLimits {
            max_frame_bytes: 100,
            ..UrLimits::DEFAULT
        });
        assert_eq!(decoder.feed(frame), None);
        assert!(!decoder.is_active());
        assert_eq!(decoder.feed(short), Some(b"data".to_vec()));

        // the fragments of the fountain alone: a sequence of two parts is taken
        let mut decoder = UrDecoder::with_limits(UrLimits {
            max_fragments: 1,
            ..UrLimits::DEFAULT
        });
        assert_eq!(decoder.feed(frame), None, "a fountain of two fragments");
        assert!(!decoder.is_active());
        assert_eq!(decoder.feed(b"ur:bytes/1-2/hash/data"), None);
        assert_eq!(decoder.progress(), (1, 2), "a sequence of two parts");

        // the parts alone: a fountain is not held to their count
        let mut decoder = UrDecoder::with_limits(UrLimits {
            max_parts: 1,
            ..UrLimits::DEFAULT
        });
        assert_eq!(
            decoder.feed(b"ur:bytes/1-2/hash/data"),
            None,
            "a sequence of two parts"
        );
        assert!(!decoder.is_active());
        assert_eq!(decoder.feed(short), Some(b"data".to_vec()));
        let mut decoder = UrDecoder::with_limits(UrLimits {
            max_parts: 1,
            ..UrLimits::DEFAULT
        });
        assert_eq!(decoder.feed(frame), None);
        assert_eq!(decoder.progress(), (1, 2), "a fountain of two fragments");

        // the message, in a fountain and in one part alike
        let mut decoder = UrDecoder::with_limits(UrLimits {
            max_message_bytes: 100,
            ..UrLimits::DEFAULT
        });
        assert_eq!(decoder.feed(frame), None, "a message of 269 bytes");
        assert_eq!(
            decoder.feed(single_part(&[7; 101], "bytes").as_bytes()),
            None,
            "a payload of 101 bytes in one part"
        );
        assert!(!decoder.is_active());
        assert_eq!(
            decoder.feed(single_part(&[7; 100], "bytes").as_bytes()),
            Some(vec![7; 100])
        );
    }

    /// The limits the doc of [`UrLimits`] gives a firmware with a 64 KiB heap
    /// decode the PSBTs of the issue, in each of their forms, and cost what it
    /// says they cost.
    #[test]
    fn test_the_limits_of_a_small_heap_still_decode_the_issue() {
        let limits = UrLimits {
            max_frame_bytes: 1024,
            max_fragments: 16,
            max_parts: 256,
            max_message_bytes: 4096,
            max_frames: 24,
        };
        let fountain = unhex(ISSUE_118_FOUNTAIN_PSBT);
        let legacy = unhex(ISSUE_118_LEGACY_PSBT);
        let feed = |frame: &str| UrDecoder::with_limits(limits).feed(frame.as_bytes());

        // the fountain of the issue, in the order of the issue...
        let mut decoder = UrDecoder::with_limits(limits);
        assert_eq!(decoder.feed(ISSUE_118[0].as_bytes()), None);
        for frame in &ISSUE_118[1..10] {
            assert_eq!(
                decoder.feed(frame.as_bytes()),
                Some(fountain.clone()),
                "{frame}"
            );
        }
        // ...and without its first two frames
        let mut decoder = UrDecoder::with_limits(limits);
        let mut joined = 0;
        for frame in &ISSUE_118[2..10] {
            if decoder.feed(frame.as_bytes()).is_some() {
                joined += 1;
            }
        }
        assert!(decoder.is_complete());
        assert!(joined >= 1);

        // the code in Legacy BC-UR, and both PSBTs in one part of the standard
        assert_eq!(feed(ISSUE_118[10]), Some(legacy.clone()));
        assert_eq!(feed(&single_part(&legacy, "bytes")), Some(legacy.clone()));
        assert_eq!(
            feed(&single_part(&fountain, "crypto-psbt")),
            Some(fountain.clone())
        );

        // what it costs: read by the defaults, refused here
        let long = format!("ur:bytes/1-1/hash/{}", "x".repeat(1024));
        assert!(parse_ur_fragment(long.as_bytes()).is_some());
        assert_eq!(feed(&long), None, "a frame longer than 1 KiB");

        let mut encoder = ur::Encoder::new(&[0u8; 34], 2, "crypto-psbt").expect("a fountain");
        assert_eq!(encoder.fragment_count(), 17);
        let frame = encoder.next_part().expect("a frame");
        assert_eq!(
            parse_ur_fragment(frame.as_bytes()).map(|f| f.total),
            Some(17)
        );
        assert_eq!(feed(&frame), None, "a fountain of 17 fragments");

        let mut encoder = ur::Encoder::new(&[0u8; 4096], 256, "crypto-psbt").expect("a fountain");
        let frame = encoder.next_part().expect("a frame");
        assert!(parse_ur_fragment(frame.as_bytes()).is_some());
        assert_eq!(feed(&frame), None, "a message longer than 4 KiB");
    }

    /// A sequence that names its place, as a token is shown in frames of a
    /// few dozen characters: `count` parts of `data` under one hash.
    fn parts_sequence(count: usize, hash: &str, data: &str) -> Vec<String> {
        (1..=count)
            .map(|index| format!("ur:bytes/{index}-{count}/{hash}/{data}"))
            .collect()
    }

    /// The frames of a fountain that cuts the CBOR byte string of `payload`
    /// in fragments of at most `fragment_length` bytes, the simple frames
    /// first: as many as it has fragments make it whole.
    fn fountain_frames(payload: &[u8], fragment_length: usize) -> Vec<String> {
        let mut encoder = ur::Encoder::new(&cbor_of(payload), fragment_length, "crypto-psbt")
            .expect("a fountain");
        let count = encoder.fragment_count();
        (0..count)
            .map(|_| encoder.next_part().expect("a frame"))
            .collect()
    }

    /// The count of the fountain and the count of a sequence that names its
    /// place are told apart: a decoder of `max_fragments` 4 takes a sequence
    /// of 200 parts and no fountain of more than 4 fragments, and one of
    /// `max_parts` 4 the other way round.
    #[test]
    fn test_the_count_of_the_fountain_and_of_the_parts_are_told_apart() {
        const HASH: &str = "0123456789abcdef0123456789abcdef";
        const DATA: &str = "cashutokenpartdata";
        assert_eq!(DATA.len(), 18);
        let parts = parts_sequence(200, HASH, DATA);
        assert_eq!(parts[199].len(), 68, "{}", parts[199]);
        let token = DATA.as_bytes().repeat(200);
        // a fountain of four fragments, and one of five
        let four = fountain_frames(&[7; 13], 4);
        assert_eq!(four.len(), 4);
        let five = fountain_frames(&[7; 13], 3);
        assert_eq!(five.len(), 5);

        let small_fountain = UrLimits {
            max_fragments: 4,
            max_parts: 256,
            ..UrLimits::DEFAULT
        };
        let fresh = || UrDecoder::with_limits(small_fountain);

        // the sequence of 200 parts, from its end
        let mut decoder = fresh();
        for frame in parts.iter().rev().skip(1) {
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
        }
        assert_eq!(decoder.progress(), (199, 200));
        assert_eq!(decoder.feed(parts[199].as_bytes()), Some(token.clone()));
        assert!(decoder.is_complete());
        // a fountain of four fragments
        let mut decoder = fresh();
        for frame in &four[..3] {
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
        }
        assert_eq!(decoder.feed(four[3].as_bytes()), Some(vec![7; 13]));
        // a fountain of five
        let mut decoder = fresh();
        for frame in &five {
            assert!(parse_ur_fragment(frame.as_bytes()).is_some(), "{frame}");
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
            assert!(!decoder.is_active());
        }

        let small_parts = UrLimits {
            max_fragments: 256,
            max_parts: 4,
            ..UrLimits::DEFAULT
        };
        let fresh = || UrDecoder::with_limits(small_parts);

        // the sequence of 200 parts: no frame of it makes a sequence
        let mut decoder = fresh();
        for frame in &parts {
            assert!(parse_ur_fragment(frame.as_bytes()).is_some(), "{frame}");
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
            assert!(!decoder.is_active());
        }
        // a fountain of five fragments
        let mut decoder = fresh();
        for frame in &five[..4] {
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
        }
        assert_eq!(decoder.feed(five[4].as_bytes()), Some(vec![7; 13]));
        // a sequence of four parts, and one of five
        let mut decoder = fresh();
        for frame in &parts_sequence(4, HASH, "part")[..3] {
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
        }
        assert_eq!(
            decoder.feed(parts_sequence(4, HASH, "part")[3].as_bytes()),
            Some(b"part".repeat(4))
        );
        let mut decoder = fresh();
        for frame in parts_sequence(5, HASH, "part") {
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
            assert!(!decoder.is_active());
        }
    }

    /// The data of the parts received is held to `max_message_bytes`: the part
    /// that would take the sequence past it is refused and the sequence is
    /// left as it was, a part in range is still taken after it, and a first
    /// part alone past it makes no sequence.
    #[test]
    fn test_the_data_of_the_parts_is_held_to_the_message() {
        let part =
            |index: usize, bytes: usize| format!("ur:bytes/{index}-4/hash/{}", "x".repeat(bytes));
        let limited = UrLimits {
            max_message_bytes: 100,
            ..UrLimits::DEFAULT
        };

        let mut decoder = UrDecoder::with_limits(limited);
        assert_eq!(decoder.feed(part(1, 40).as_bytes()), None);
        assert_eq!(decoder.feed(part(2, 40).as_bytes()), None);
        assert_eq!(decoder.progress(), (2, 4));
        // 80 held and 40 more is past 100: refused, and the sequence is as it was
        assert_eq!(decoder.feed(part(3, 40).as_bytes()), None);
        assert_eq!(decoder.progress(), (2, 4));
        assert!(!decoder.is_complete());
        // a part in range after it, to the limit exactly; then one byte more is past it
        assert_eq!(decoder.feed(part(4, 20).as_bytes()), None);
        assert_eq!(decoder.progress(), (3, 4));
        assert_eq!(decoder.feed(part(3, 1).as_bytes()), None);
        assert_eq!(decoder.progress(), (3, 4));

        // the first part, alone past ten bytes: no sequence
        let mut decoder = UrDecoder::with_limits(UrLimits {
            max_message_bytes: 10,
            ..UrLimits::DEFAULT
        });
        assert_eq!(
            decoder.feed("ur:bytes/1-2/hash/xxxxxxxxxxx".as_bytes()),
            None
        );
        assert!(!decoder.is_active());
        assert_eq!(decoder.progress(), (0, 0));

        // the defaults take the sequence whole, and a place of a part is three
        // words, as the doc of the limits counts them
        let mut decoder = UrDecoder::new();
        for bytes in [40, 40, 40] {
            let index = decoder.progress().0 as usize + 1;
            assert_eq!(decoder.feed(part(index, bytes).as_bytes()), None);
        }
        assert_eq!(decoder.feed(part(4, 20).as_bytes()), Some(vec![b'x'; 140]));
        assert_eq!(
            core::mem::size_of::<Option<Vec<u8>>>(),
            3 * core::mem::size_of::<usize>()
        );
    }

    /// The CBOR a UR of a type with a structure of its own holds: a map, as a
    /// `crypto-hdkey` is. Not a byte string.
    fn hdkey_message() -> Vec<u8> {
        fn cbor(
            out: &mut Vec<u8>,
        ) -> Result<(), minicbor::encode::Error<core::convert::Infallible>> {
            let mut encoder = minicbor::Encoder::new(out);
            encoder.map(2)?.u8(2)?.bytes(&[7; 16])?.u8(1)?.bool(true)?;
            Ok(())
        }
        let mut message = Vec::new();
        cbor(&mut message).expect("a Vec takes what is written to it");
        message
    }

    /// A fountain that becomes whole and whose message is not a byte string
    /// latches the decoder: the message is not this crate's to give, so nothing
    /// is answered and it is not complete; and the fountain is not let go of,
    /// so the same code on screen is not assembled again and again. The frames
    /// past the one that makes the fountain whole, and the same frames fed a
    /// second time, are given to `ur` none of them.
    ///
    /// What the public API shows is that nothing is answered, that `progress()`
    /// and `Debug` are the same before and after the second pass, and that the
    /// decoder is not complete. Whether a frame was handed to `ur` at all is
    /// not visible there, as `ur` changes nothing on a whole fountain: that is
    /// what `ur_frames` counts, in the tests only.
    #[test]
    fn test_a_whole_fountain_whose_message_is_not_a_byte_string_latches_the_decoder() {
        let mut encoder =
            ur::Encoder::new(&hdkey_message(), 5, "crypto-hdkey").expect("a fountain");
        assert_eq!(encoder.fragment_count(), 5);
        let frames: Vec<String> = (0..10)
            .map(|_| encoder.next_part().expect("a frame"))
            .collect();

        // the first pass: whole at the fifth frame, and nothing is answered
        let mut decoder = UrDecoder::new();
        let mut answered = 0;
        for frame in &frames {
            answered += decoder.feed(frame.as_bytes()).is_some() as usize;
        }
        assert_eq!(answered, 0);
        assert_eq!(
            decoder.ur_frames.get(),
            5,
            "the frames after the fifth are given to `ur` none of them"
        );
        assert_eq!(decoder.progress(), (5, 5), "the fragments solved");
        assert!(decoder.is_active());
        assert!(!decoder.is_complete());
        let latched = format!("{decoder:?}");
        assert!(
            latched.ends_with(
                "sequence: \"fountain, latched: its message is not a byte string\", \
                 progress: (5, 5), complete: false }"
            ),
            "{latched}"
        );

        // the second pass: nothing is answered, `ur` is given no frame, and the
        // state is as it was
        for frame in &frames {
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
        }
        assert_eq!(
            decoder.ur_frames.get(),
            5,
            "the second pass gives `ur` no frame"
        );
        assert_eq!(format!("{decoder:?}"), latched);
        assert_eq!(decoder.progress(), (5, 5));
        assert!(!decoder.is_complete());
        // nor does a frame of another form change anything
        assert_eq!(
            decoder.feed(single_part(b"a PSBT in one part", "crypto-psbt").as_bytes()),
            None
        );
        assert_eq!(format!("{decoder:?}"), latched);

        // until the decoder is reset: then it reads again
        decoder.reset();
        assert_eq!(decoder.progress(), (0, 0));
        assert!(!decoder.is_active());
        let four = fountain_frames(&[7; 13], 4);
        for frame in &four[..3] {
            assert_eq!(decoder.feed(frame.as_bytes()), None, "{frame}");
        }
        assert_eq!(decoder.feed(four[3].as_bytes()), Some(vec![7; 13]));
        assert!(decoder.is_complete());
    }

    /// A fountain that is whole is given to `ur` no frame more: a frame of it
    /// is answered with the bytes held, again and again, and a frame of another
    /// fountain changes nothing, be it of the same type, in as many fragments,
    /// and of as many bytes of message. The decoder reads again after a reset.
    #[test]
    fn test_a_whole_fountain_is_given_to_ur_no_frame_more() {
        let psbt = unhex(ISSUE_118_FOUNTAIN_PSBT);
        let mut decoder = UrDecoder::new();
        assert_eq!(decoder.feed(ISSUE_118[0].as_bytes()), None);
        assert_eq!(decoder.feed(ISSUE_118[1].as_bytes()), Some(psbt.clone()));
        assert_eq!(decoder.ur_frames.get(), 2);

        // the frames of the fountain again: the bytes again, and no frame to `ur`
        for frame in &ISSUE_118[..10] {
            assert_eq!(
                decoder.feed(frame.as_bytes()),
                Some(psbt.clone()),
                "{frame}"
            );
        }
        assert_eq!(
            decoder.ur_frames.get(),
            2,
            "a whole fountain is given to `ur` no frame more"
        );
        assert_eq!(decoder.progress(), (2, 2));
        assert!(decoder.is_complete());
        let whole = format!("{decoder:?}");

        // another fountain: of the same type, in two fragments, of 269 bytes of
        // message, as the one held, and another of another type
        let mut twin =
            ur::Encoder::new(&cbor_of(&[9; 266]), 135, "crypto-psbt").expect("a fountain");
        assert_eq!(twin.fragment_count(), 2);
        let twin = twin.next_part().expect("a frame");
        assert!(parse_ur_fragment(twin.as_bytes()).is_some());
        assert_eq!(
            decoder.feed(twin.as_bytes()),
            None,
            "another fountain of the same type"
        );
        let mut other = ur::Encoder::new(&[0; 60], 20, "crypto-hdkey").expect("a fountain");
        let other = other.next_part().expect("a frame");
        assert!(parse_ur_fragment(other.as_bytes()).is_some());
        assert_eq!(decoder.feed(other.as_bytes()), None, "another type");
        assert_eq!(decoder.ur_frames.get(), 2);
        assert_eq!(format!("{decoder:?}"), whole);

        // the fountain held still answers after them
        assert_eq!(decoder.feed(ISSUE_118[5].as_bytes()), Some(psbt.clone()));

        // and the decoder reads again after a reset
        decoder.reset();
        assert_eq!(decoder.feed(ISSUE_118[0].as_bytes()), None);
        assert_eq!(decoder.ur_frames.get(), 3);
        assert_eq!(decoder.progress(), (1, 2));
    }

    /// A generator of numbers from a seed, for streams that are the same at
    /// every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        fn byte(&mut self) -> u8 {
            self.next() as u8
        }
    }

    /// A frame changed at random: a byte changed, dropped or put in, the case
    /// of its letters changed, or the numbers of its path changed.
    fn mutated(frame: &str, rng: &mut Rng) -> String {
        let mut text = frame.to_string();
        match rng.below(5) {
            0 => {
                let at = rng.below(text.len());
                text.replace_range(at..at + 1, &(rng.byte() as char).to_string());
            }
            1 => {
                let at = rng.below(text.len());
                text.remove(at);
            }
            2 => {
                let at = rng.below(text.len() + 1);
                text.insert(at, rng.byte() as char);
            }
            3 => {
                text = text
                    .bytes()
                    .map(|byte| {
                        char::from(if rng.below(2) == 0 {
                            byte.to_ascii_lowercase()
                        } else {
                            byte.to_ascii_uppercase()
                        })
                    })
                    .collect();
            }
            _ => {
                let path: Vec<&str> = text.splitn(3, '/').collect();
                if let [head, _, tail] = path[..] {
                    const NUMBERS: [&str; 12] = [
                        "0",
                        "1",
                        "2",
                        "3",
                        "13",
                        "256",
                        "257",
                        "4294967295",
                        "99999999999",
                        "-1",
                        "+1",
                        "01",
                    ];
                    text = format!(
                        "{head}/{}-{}/{tail}",
                        NUMBERS[rng.below(NUMBERS.len())],
                        NUMBERS[rng.below(NUMBERS.len())]
                    );
                }
            }
        }
        text
    }

    /// Arbitrary strings, the frames of #118 and of URs in one part changed at
    /// random, parts that name a place, and URs in one part made or reduced to
    /// letters, from fixed seeds, through the four entry points and a decoder
    /// that is never made new: no panic, nothing whole from what is not a
    /// frame, and the limits held, as `progress` and `is_complete` show them.
    #[test]
    fn test_random_streams_never_panic_and_hold_the_limits() {
        const FRAMES: [&str; 3] = ["ur:", "UR:BYTES/", "UR:CRYPTO-PSBT/"];
        const TYPES: [&str; 5] = [
            "bytes",
            "crypto-psbt",
            "CRYPTO-PSBT",
            "crypto-hdkey",
            "a-type-the-crate-does-not-know",
        ];
        let fountain = unhex(ISSUE_118_FOUNTAIN_PSBT);
        let legacy = unhex(ISSUE_118_LEGACY_PSBT);
        let most = MAX_UR_FRAGMENTS as u32;
        for seed in [0x118, 7, 0xDEAD_BEEF, 0x1234_5678_9ABC_DEF0] {
            let mut rng = Rng(seed);
            let mut decoder = UrDecoder::new();
            // the frames to change at random, and the URs in one part the
            // stream makes or holds, with the bytes each says
            let mut singles: Vec<(String, Vec<u8>)> = [
                (single_part(&fountain, "crypto-psbt"), fountain.clone()),
                (single_part(&legacy, "bytes"), legacy.clone()),
            ]
            .into_iter()
            .collect();
            let mut pool: Vec<String> = ISSUE_118.iter().map(|frame| frame.to_string()).collect();
            pool.push(singles[0].0.to_ascii_uppercase());
            pool.push(singles[1].0.clone());
            let mut whole = 0;
            let mut parsed_count = 0;
            let mut active = 0;
            for _ in 0..1500 {
                let text = match rng.below(4) {
                    0 => {
                        let len = rng.below(600);
                        let bytes: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
                        let bytes = if rng.below(2) == 0 {
                            bytes
                        } else {
                            [FRAMES[rng.below(3)].as_bytes(), bytes.as_slice()].concat()
                        };
                        String::from_utf8_lossy(&bytes).into_owned()
                    }
                    1 => mutated(&pool[rng.below(pool.len())], &mut rng),
                    2 => {
                        let data = "data";
                        format!(
                            "{}bytes/{}-{}/hash/{data}",
                            FRAMES[rng.below(3)],
                            rng.below(1000),
                            rng.below(1000)
                        )
                    }
                    _ => {
                        let ur_type = TYPES[rng.below(TYPES.len())];
                        if rng.below(2) == 0 {
                            // a UR in one part that says what it says
                            let len = rng.below(200);
                            let bytes: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
                            let frame = single_part(&bytes, ur_type);
                            singles.push((frame.clone(), bytes));
                            frame
                        } else {
                            let len = rng.below(600);
                            let letters: String = (0..len)
                                .map(|_| char::from(b'a' + rng.below(26) as u8))
                                .collect();
                            format!("{}{ur_type}/{letters}", FRAMES[rng.below(3)])
                        }
                    }
                };
                assert!(text.len() <= MAX_UR_FRAME_BYTES + 20);
                let _ = classify_payload(text.as_bytes());
                let _ = decode_payload(text.as_bytes());
                let parsed = parse_ur_fragment(text.as_bytes());
                if let Some(fragment) = &parsed {
                    assert!(fragment.index >= 1 && fragment.total <= most, "{text}");
                    assert!(fragment.data.len() <= MAX_UR_FRAME_BYTES, "{text}");
                }
                let (solved, fragments) = decoder.progress();
                assert!(solved <= fragments && fragments <= most, "{text}");
                let bytes = decoder.feed(text.as_bytes());
                if parsed.is_some() {
                    parsed_count += 1;
                }
                if decoder.is_active() {
                    active += 1;
                }
                let (solved, fragments) = decoder.progress();
                assert!(solved <= fragments && fragments <= most, "{text}");
                if let Some(bytes) = bytes {
                    // whole only from a frame: to the bytes of a reference, to
                    // the data of the parts the stream fed, or to what a UR in
                    // one part the stream made says
                    let parts = parsed
                        .as_ref()
                        .filter(|fragment| !fragment.hash.is_empty())
                        .is_some_and(|fragment| bytes == b"data".repeat(fragment.total as usize));
                    let single = singles
                        .iter()
                        .any(|(frame, payload)| frame == &text && *payload == bytes);
                    assert!(parsed.is_some(), "{text}");
                    assert!(
                        bytes == fountain || bytes == legacy || parts || single,
                        "{text}"
                    );
                    assert!(decoder.is_complete());
                    whole += 1;
                }
                if decoder.is_active() && rng.below(16) == 0 {
                    decoder.reset();
                    assert_eq!(decoder.progress(), (0, 0));
                }
            }
            // the stream reached the decoder: frames parsed and sequences held,
            // and made whole from frames only
            assert!(
                parsed_count >= 50 && active >= 100 && whole >= 1 && singles.len() >= 100,
                "seed {seed:#x}: parsed {parsed_count}, active {active}, whole {whole},                  in one part {}",
                singles.len()
            );
            assert!(whole < 1500, "not everything is whole");
        }
    }
}
