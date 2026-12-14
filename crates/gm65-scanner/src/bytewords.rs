//! Bytewords in the minimal style, as the frames a Specter-DIY shows carry
//! their bytes: two letters for a byte, and behind the bytes of the data the
//! four bytes of the CRC-32 of the data, each behind two letters too.
//!
//! The letters are those of the word of each byte in the list the legacy
//! firmware reads (`able`, `acid`, `also`, …), first and last. In the frame
//! they stand in either case.

/// The word of each byte in its minimal form, the first and the last letter.
#[rustfmt::skip]
use alloc::vec::Vec;

const MINIMALS: [&str; 256] = [
    "ae", "ad", "ao", "ax", "aa", "ah", "am", "at", "ay", "as", "bk", "bd", "bn", "bt", "ba", "bs",
    "be", "by", "bg", "bw", "bb", "bz", "cm", "ch", "cs", "cf", "cy", "cw", "ce", "ca", "ck", "ct",
    "cx", "cl", "cp", "cn", "dk", "da", "ds", "di", "de", "dt", "dr", "dn", "dw", "dp", "dm", "dl",
    "dy", "eh", "ey", "eo", "ee", "ec", "en", "em", "et", "es", "ft", "fr", "fn", "fs", "fm", "fh",
    "fz", "fp", "fw", "fx", "fy", "fe", "fg", "fl", "fd", "ga", "ge", "gr", "gs", "gt", "gl", "gw",
    "gd", "gy", "gm", "gu", "gh", "go", "hf", "hg", "hd", "hk", "ht", "hp", "hh", "hl", "hy", "he",
    "hn", "hs", "id", "ia", "ie", "ih", "iy", "io", "is", "in", "im", "je", "jz", "jn", "jt", "jl",
    "jo", "js", "jp", "jk", "jy", "kp", "ko", "kt", "ks", "kk", "kn", "kg", "ke", "ki", "kb", "lb",
    "la", "ly", "lf", "ls", "lr", "lp", "ln", "lt", "lo", "ld", "le", "lu", "lk", "lg", "mn", "my",
    "mh", "me", "mo", "mu", "mw", "md", "mt", "ms", "mk", "nl", "ny", "nd", "ns", "nt", "nn", "ne",
    "nb", "oy", "oe", "ot", "ox", "on", "ol", "os", "pd", "pt", "pk", "py", "ps", "pm", "pl", "pe",
    "pf", "pa", "pr", "qd", "qz", "re", "rp", "rl", "ro", "rh", "rd", "rk", "rf", "ry", "rn", "rs",
    "rt", "se", "sa", "sr", "ss", "sk", "sw", "st", "sp", "so", "sg", "sb", "sf", "sn", "to", "tk",
    "ti", "tt", "td", "te", "ty", "tl", "tb", "ts", "tp", "ta", "tn", "uy", "uo", "ut", "ue", "ur",
    "vt", "vy", "vo", "vl", "ve", "vw", "va", "vd", "vs", "wl", "wd", "wm", "wp", "we", "wy", "ws",
    "wt", "wn", "wz", "wf", "wk", "yk", "yn", "yl", "ya", "yt", "zs", "zo", "zt", "zc", "ze", "zm",
];

/// The CRC-32 of `data` (the one of ISO 3309 and of PNG: `0xEDB88320`
/// reflected, both ends inverted).
pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// The data behind a string in Bytewords, minimal style: the last four bytes
/// are the CRC-32 of what is before them, and must be it. `None` for a string
/// that is not one: an odd length, a pair of letters that is no word, a
/// checksum that is not the data's.
pub(crate) fn decode_minimal(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut data = Vec::with_capacity(text.len() / 2);
    for pair in text.as_chunks::<2>().0 {
        let pair = [pair[0].to_ascii_lowercase(), pair[1].to_ascii_lowercase()];
        let (byte, _) = MINIMALS
            .iter()
            .enumerate()
            .find(|(_, word)| word.as_bytes() == pair)?;
        data.push(byte as u8);
    }
    let split = data.len().checked_sub(4)?;
    let checksum = crc32(&data[..split]).to_be_bytes();
    if data[split..] != checksum {
        return None;
    }
    data.truncate(split);
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn test_crc32() {
        assert_eq!(crc32(b"Hello, world!"), 0xEBE6_C6E6);
        assert_eq!(crc32(b"Wolf"), 0x598C_84DC);
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    /// `0 1 2 128 255` in minimal Bytewords is `aeadaolazmjendeoti`, as the
    /// decoder of the reference reads it; the case of the letters is nothing.
    #[test]
    fn test_decode_minimal() {
        assert_eq!(
            decode_minimal("aeadaolazmjendeoti"),
            Some(vec![0, 1, 2, 128, 255])
        );
        assert_eq!(
            decode_minimal("AEADAOLAZMJENDEOTI"),
            Some(vec![0, 1, 2, 128, 255])
        );
        assert_eq!(
            decode_minimal("AeAdAolAzMjEnDeOtI"),
            Some(vec![0, 1, 2, 128, 255])
        );
        for refused in [
            "",
            "ae",
            "aeadaolazmjendeot",
            "aeadaolazmjendeotii",
            "aeadaolazmjendeoti1",
            "aeadaolazmjendeotj",
            "zzadaolazmjendeoti",
            "a\0adaolazmjendeoti",
        ] {
            assert_eq!(decode_minimal(refused), None, "{refused:?}");
        }
    }
}
