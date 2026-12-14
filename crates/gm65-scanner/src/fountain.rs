//! The fountain behind a UR in parts (`ur:<type>/<seq>-<len>/<fragment>`).
//!
//! The fountain cuts a message in `len` fragments of one length and makes a
//! part for every number of the sequence: the first `len` numbers give the
//! fragments themselves, and each number after them the XOR of a few fragments
//! the number and the message's checksum choose. A decoder that holds enough
//! parts solves the fragments from them, and the message from the fragments.
//!
//! This is the fountain the legacy firmware reads: the choice of fragments is
//! a `xoshiro256**` generator seeded with the SHA-256 of the sequence number
//! and the checksum, the checksum is the CRC-32 of the message, and the part
//! is CBOR: an array of five, four unsigned integers and a byte string. It is
//! taken as the decoder of the reference (`ur` 0.5.2, which the Rust port of
//! the legacy holds against the legacy's frames) takes it, so that a frame the
//! legacy shows decodes here to the bytes it decodes to there.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;

use crate::bytewords::crc32;
use crate::sha256::sha256;

/// The most frames of one fountain a decoder holds before it takes no more.
pub(crate) const MAX_FRAMES: usize = 1024;

/// A part of the fountain: what one frame says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Part {
    /// The number of the part in the sequence, from one: it counts past `sequence_count`.
    pub sequence: u32,
    /// How many fragments the message is cut in.
    pub sequence_count: u32,
    /// The length of the message: the fragments are padded behind it with zeros.
    pub message_length: u32,
    /// The CRC-32 of the message.
    pub checksum: u32,
    /// A fragment, or the XOR of a few.
    pub data: Vec<u8>,
}

/// Reads an unsigned integer where the reference reads a `u32`: a CBOR unsigned
/// integer of up to four bytes. One of eight bytes is refused there, however
/// small, as are all the other types.
fn read_uint(cbor: &[u8], at: &mut usize) -> Option<u32> {
    let head = *cbor.get(*at)?;
    let (value, width) = match head {
        0x00..=0x17 => (u32::from(head), 0),
        0x18 => (u32::from(*cbor.get(*at + 1)?), 1),
        0x19 => (
            u32::from(u16::from_be_bytes(
                cbor.get(*at + 1..*at + 3)?.try_into().ok()?,
            )),
            2,
        ),
        0x1A => (
            u32::from_be_bytes(cbor.get(*at + 1..*at + 5)?.try_into().ok()?),
            4,
        ),
        _ => return None,
    };
    *at += 1 + width;
    Some(value)
}

/// Reads a byte string of definite length, and only if it ends with the input.
pub(crate) fn read_bytes<'a>(cbor: &'a [u8], at: &mut usize) -> Option<&'a [u8]> {
    let head = *cbor.get(*at)?;
    let (len, width): (usize, usize) = match head {
        0x40..=0x57 => (usize::from(head & 0x1F), 0),
        0x58 => (usize::from(*cbor.get(*at + 1)?), 1),
        0x59 => (
            usize::from(u16::from_be_bytes(
                cbor.get(*at + 1..*at + 3)?.try_into().ok()?,
            )),
            2,
        ),
        0x5A => (
            u32::from_be_bytes(cbor.get(*at + 1..*at + 5)?.try_into().ok()?) as usize,
            4,
        ),
        _ => return None,
    };
    let start = *at + 1 + width;
    let end = start.checked_add(len)?;
    let bytes = cbor.get(start..end)?;
    if end != cbor.len() {
        return None;
    }
    *at = end;
    Some(bytes)
}

impl Part {
    /// The part its CBOR says: an array of five, four unsigned integers and a
    /// byte string, and nothing behind it.
    pub(crate) fn from_cbor(cbor: &[u8]) -> Option<Self> {
        if cbor.first() != Some(&0x85) {
            return None;
        }
        let mut at = 1;
        let part = Self {
            sequence: read_uint(cbor, &mut at)?,
            sequence_count: read_uint(cbor, &mut at)?,
            message_length: read_uint(cbor, &mut at)?,
            checksum: read_uint(cbor, &mut at)?,
            data: read_bytes(cbor, &mut at)?.to_vec(),
        };
        (at == cbor.len()).then_some(part)
    }
}

/// `xoshiro256**`, seeded as the reference seeds it: the seed is read as four
/// words, the first the highest.
struct Xoshiro256 {
    state: [u64; 4],
}

impl Xoshiro256 {
    fn new(seed: &[u8; 32]) -> Self {
        let mut state = [0u64; 4];
        for (i, word) in state.iter_mut().enumerate() {
            *word = u64::from_be_bytes(seed[i * 8..i * 8 + 8].try_into().expect("eight bytes"));
        }
        Self { state }
    }

    fn next_u64(&mut self) -> u64 {
        let result = self.state[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.state[1] << 17;
        self.state[2] ^= self.state[0];
        self.state[3] ^= self.state[1];
        self.state[1] ^= self.state[2];
        self.state[0] ^= self.state[3];
        self.state[2] ^= t;
        self.state[3] = self.state[3].rotate_left(45);
        result
    }

    /// A fraction in `[0, 1)`, as the reference draws one.
    fn next_fraction(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64))
    }

    fn next_below(&mut self, count: u64) -> u64 {
        (self.next_fraction() * (count as f64)) as u64
    }
}

/// A draw from `1..=length` with weights `1/1 .. 1/length`: the alias method,
/// built and drawn as the reference builds and draws it, so that the degree
/// chosen is the same to the last bit.
struct Degrees {
    probabilities: Vec<f64>,
    aliases: Vec<u32>,
}

impl Degrees {
    fn new(length: usize) -> Self {
        let mut weights: Vec<f64> = (1..=length).map(|x| 1.0 / x as f64).collect();
        let summed = weights.iter().fold(0.0, |sum, &weight| sum + weight);
        for weight in &mut weights {
            *weight *= length as f64 / summed;
        }
        let (mut small, mut large): (Vec<usize>, Vec<usize>) = (1..=length)
            .map(|j| length - j)
            .partition(|&j| weights[j] < 1.0);

        let mut probabilities = vec![0.0; length];
        let mut aliases = vec![0u32; length];
        while let (Some(a), Some(g)) = (small.pop(), large.pop()) {
            probabilities[a] = weights[a];
            aliases[a] = g as u32;
            weights[g] += weights[a] - 1.0;
            if weights[g] < 1.0 {
                small.push(g);
            } else {
                large.push(g);
            }
        }
        for g in large {
            probabilities[g] = 1.0;
        }
        for a in small {
            probabilities[a] = 1.0;
        }
        Self {
            probabilities,
            aliases,
        }
    }

    fn draw(&self, rng: &mut Xoshiro256) -> Option<u32> {
        let first = rng.next_fraction();
        let second = rng.next_fraction();
        let index = (self.probabilities.len() as f64 * first) as usize;
        let probability = *self.probabilities.get(index)?;
        Some(if second < probability {
            index as u32
        } else {
            self.aliases[index]
        })
    }
}

/// The fragments the part of number `sequence` holds, in the order the fountain
/// chose them. The first `fragment_count` numbers hold one fragment each, the
/// one before them.
pub(crate) fn choose_fragments(sequence: u32, fragment_count: usize, checksum: u32) -> Vec<usize> {
    if sequence as usize <= fragment_count {
        return vec![sequence as usize - 1];
    }
    let mut seed = [0u8; 8];
    seed[..4].copy_from_slice(&sequence.to_be_bytes());
    seed[4..].copy_from_slice(&checksum.to_be_bytes());
    let mut rng = Xoshiro256::new(&sha256(&seed));
    let degree = Degrees::new(fragment_count).draw(&mut rng).unwrap_or(0) as usize + 1;

    let mut items: Vec<usize> = (0..fragment_count).collect();
    let mut chosen = Vec::with_capacity(degree);
    while chosen.len() < degree && !items.is_empty() {
        let index = rng.next_below(items.len() as u64) as usize;
        chosen.push(items.remove(index));
    }
    chosen
}

/// The decoder of the fountain: the parts it holds, and the message once it
/// has all the fragments.
///
/// A part that agrees with those held (same count of fragments, length and
/// checksum) is taken; one that does not is refused, and so is one that names
/// nothing. A part held again changes nothing.
#[derive(Debug, Default)]
pub(crate) struct Fountain {
    /// The fragments solved so far, by number.
    decoded: BTreeMap<usize, Vec<u8>>,
    /// The sets of fragments the parts held name.
    received: BTreeSet<Vec<usize>>,
    /// Parts naming more than one fragment that is not solved yet.
    buffer: BTreeMap<Vec<usize>, Vec<u8>>,
    queue: Vec<(usize, Vec<u8>)>,
    sequence_count: usize,
    message_length: usize,
    checksum: u32,
    fragment_length: usize,
}

fn xor(data: &mut [u8], other: &[u8]) {
    for (byte, &other) in data.iter_mut().zip(other) {
        *byte ^= other;
    }
}

impl Fountain {
    /// Takes a part. `None` for one the decoder refuses; `Some(false)` for one
    /// it holds already or that brings nothing, as a part behind a complete
    /// fountain.
    pub(crate) fn receive(&mut self, part: Part) -> Option<bool> {
        if self.complete() || self.received.len() >= MAX_FRAMES {
            return Some(false);
        }
        if part.sequence_count == 0 || part.data.is_empty() || part.message_length == 0 {
            return None;
        }
        if part.sequence == 0 {
            return None;
        }
        if self.received.is_empty() {
            self.sequence_count = part.sequence_count as usize;
            self.message_length = part.message_length as usize;
            self.checksum = part.checksum;
            self.fragment_length = part.data.len();
        } else if part.sequence_count as usize != self.sequence_count
            || part.message_length as usize != self.message_length
            || part.checksum != self.checksum
            || part.data.len() != self.fragment_length
        {
            return None;
        }

        let indexes = choose_fragments(part.sequence, self.sequence_count, self.checksum);
        if !self.received.insert(indexes.clone()) {
            return Some(false);
        }
        let data = part.data;
        match indexes.as_slice() {
            // a fragment itself
            [index] => {
                self.decoded.insert(*index, data.clone());
                self.queue.push((*index, data));
                self.reduce();
            }
            // the XOR of a few: less the fragments solved, one may remain
            _ => {
                let (mut indexes, mut data) = (indexes, data);
                indexes.retain(|&index| match self.decoded.get(&index) {
                    Some(known) => {
                        xor(&mut data, known);
                        false
                    }
                    None => true,
                });
                match indexes.as_slice() {
                    [] => {}
                    [index] => {
                        self.decoded.insert(*index, data.clone());
                        self.queue.push((*index, data));
                        self.reduce();
                    }
                    _ => {
                        self.buffer.insert(indexes, data);
                    }
                }
            }
        }
        Some(true)
    }

    /// Every part in the buffer that names a fragment solved is reduced by it,
    /// and one fragment that remains of it is solved in turn.
    fn reduce(&mut self) {
        while let Some((solved, known)) = self.queue.pop() {
            let naming: Vec<Vec<usize>> = self
                .buffer
                .iter()
                .filter(|(indexes, _)| indexes.contains(&solved))
                .map(|(indexes, _)| indexes.clone())
                .collect();
            for mut indexes in naming {
                let mut data = self.buffer.remove(&indexes).expect("a buffered part");
                xor(&mut data, &known);
                indexes.retain(|&index| index != solved);
                match indexes.as_slice() {
                    [index] => {
                        self.decoded.insert(*index, data.clone());
                        self.queue.push((*index, data));
                    }
                    _ => {
                        self.buffer.insert(indexes, data);
                    }
                }
            }
        }
    }

    /// Whether every fragment is solved.
    pub(crate) fn complete(&self) -> bool {
        self.message_length != 0 && self.decoded.len() == self.sequence_count
    }

    /// How many fragments are solved, and how many there are.
    pub(crate) fn progress(&self) -> (usize, usize) {
        (self.decoded.len(), self.sequence_count)
    }

    /// The message, when every fragment is solved and they make one: the
    /// padding behind its length is zeros and its CRC-32 is the checksum.
    pub(crate) fn message(&self) -> Option<Vec<u8>> {
        if !self.complete() {
            return None;
        }
        let mut combined = Vec::with_capacity(self.sequence_count * self.fragment_length);
        for index in 0..self.sequence_count {
            combined.extend_from_slice(self.decoded.get(&index)?);
        }
        let padding = combined.get(self.message_length..)?;
        if !padding.iter().all(|&byte| byte == 0) {
            return None;
        }
        combined.truncate(self.message_length);
        (crc32(&combined) == self.checksum).then_some(combined)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The generator of the reference, seeded from the SHA-256 of the word
    /// `Wolf`, gives 42, 81, 85, 8, ... as the remainders of its first outputs
    /// by 100 (the test of the reference).
    #[test]
    fn test_xoshiro256_as_the_reference_seeds_and_steps_it() {
        let mut rng = Xoshiro256::new(&sha256(b"Wolf"));
        for expected in [42, 81, 85, 8, 82, 84, 76, 73, 70, 88, 2, 74] {
            assert_eq!(rng.next_u64() % 100, expected);
        }
        // a fraction is in [0, 1)
        let mut below = rng.next_below(1000);
        assert!(below < 1000);
        below = rng.next_below(2);
        assert!(below < 2);
    }

    /// Of two fragments the numbers 1 and 2 are the fragments themselves, and
    /// the number after them names both, in the order the generator chose.
    #[test]
    fn test_choose_fragments() {
        assert_eq!(choose_fragments(1, 2, 0), vec![0]);
        assert_eq!(choose_fragments(2, 2, 0), vec![1]);
        let mixed = choose_fragments(3, 2, 0);
        assert!((1..=2).contains(&mixed.len()));
        assert!(mixed.iter().all(|&index| index < 2));
        let distinct: BTreeSet<usize> = mixed.iter().copied().collect();
        assert_eq!(distinct.len(), mixed.len());
    }

    #[test]
    fn test_part_from_cbor() {
        // [1, 2, 97, 0x011D62E3, bytes(59 00 61 70)]
        let part = Part::from_cbor(&[
            0x85, 0x01, 0x02, 0x18, 0x61, 0x1A, 0x01, 0x1D, 0x62, 0xE3, 0x58, 0x04, 0x59, 0x00,
            0x61, 0x70,
        ])
        .expect("a part");
        assert_eq!(
            part,
            Part {
                sequence: 1,
                sequence_count: 2,
                message_length: 97,
                checksum: 0x011D_62E3,
                data: vec![0x59, 0x00, 0x61, 0x70],
            }
        );
        // an unsigned integer of two bytes, and one of four
        Part::from_cbor(&[0x85, 0x19, 0x00, 0x01, 0x02, 0x03, 0x04, 0x41, 0x05]).expect("u16");
        Part::from_cbor(&[0x85, 0x1A, 0, 0, 0, 1, 0x02, 0x03, 0x04, 0x41, 0x05]).expect("u32");
        for refused in [
            &[][..],
            &[0x85][..],
            &[0x84, 0x01, 0x02, 0x03, 0x04][..],
            &[0x86, 0x01, 0x02, 0x03, 0x04, 0x41, 0x05][..],
            // eight bytes: refused as the reference refuses them
            &[
                0x85, 0x1B, 0, 0, 0, 0, 0, 0, 0, 1, 0x02, 0x03, 0x04, 0x41, 0x05,
            ][..],
            // an integer where a byte string should be
            &[0x85, 0x01, 0x02, 0x03, 0x04, 0x05][..],
            // a byte string where an integer should be
            &[0x85, 0x01, 0x02, 0x03, 0x41, 0x05, 0x41, 0x05][..],
            // bytes behind the byte string
            &[0x85, 0x01, 0x02, 0x03, 0x04, 0x41, 0x05, 0x00][..],
            // a byte string cut
            &[0x85, 0x01, 0x02, 0x03, 0x04, 0x42, 0x05][..],
            // a negative integer, a tag, a float
            &[0x85, 0x20, 0x02, 0x03, 0x04, 0x41, 0x05][..],
            &[0x85, 0xC0, 0x02, 0x03, 0x04, 0x41, 0x05][..],
            &[0x85, 0xF5, 0x02, 0x03, 0x04, 0x41, 0x05][..],
        ] {
            assert_eq!(Part::from_cbor(refused), None, "{refused:x?}");
        }
    }
}
