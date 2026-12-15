//! The two compressions crate files use: LZ4 blocks, and integers as
//! differences of as few bytes as each needs (then LZ4 over that).

use super::{Result, bad};
use std::collections::HashMap;

/// LZ4 input limit per chunk.
const CHUNK: usize = 0x7E00_0000;
const MIN_MATCH: usize = 4;

fn get<const N: usize>(data: &[u8], at: usize) -> Result<[u8; N]> {
    match at.checked_add(N).and_then(|end| data.get(at..end)) {
        Some(s) => Ok(s.try_into().unwrap()),
        None => bad("compressed data ends early"),
    }
}

/// Undo LZ4. The data starts with a number of chunks: 0 for one block without
/// its length, otherwise that many blocks, each after its length.
pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let Some((&chunks, mut rest)) = data.split_first() else { return Ok(out) };
    if chunks == 0 {
        decompress_block(rest, &mut out)?;
    }
    for _ in 0..chunks {
        let n = u32::from_le_bytes(get(rest, 0)?) as usize;
        let Some(block) = rest[4..].get(..n) else { return bad("compressed data ends early") };
        decompress_block(block, &mut out)?;
        rest = &rest[4 + n..];
    }
    Ok(out)
}

fn decompress_block(data: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let start = out.len();
    let mut i = 0;
    // A length of 15 goes on in the following bytes, up to one below 255.
    let length = |nibble: u8, i: &mut usize| -> Result<usize> {
        let mut n = nibble as usize;
        if nibble == 15 {
            loop {
                let [more] = get(data, *i)?;
                *i += 1;
                n += more as usize;
                if more != 255 {
                    break;
                }
            }
        }
        Ok(n)
    };
    while i < data.len() {
        let token = data[i];
        i += 1;
        let literals = length(token >> 4, &mut i)?;
        let Some(bytes) = data[i..].get(..literals) else { return bad("compressed data ends early") };
        out.extend_from_slice(bytes);
        i += literals;
        if i == data.len() {
            break; // the last sequence has no match
        }
        let back = u16::from_le_bytes(get(data, i)?) as usize;
        i += 2;
        let n = length(token & 15, &mut i)? + MIN_MATCH;
        if back == 0 || back > out.len() - start {
            return bad("compressed data refers to bytes before its start");
        }
        for _ in 0..n {
            out.push(out[out.len() - back]); // may overlap what it writes
        }
    }
    Ok(())
}

pub fn compress(data: &[u8]) -> Vec<u8> {
    if data.len() <= CHUNK {
        let mut out = vec![0];
        compress_block(data, &mut out);
        return out;
    }
    let chunks = data.chunks(CHUNK);
    let mut out = vec![u8::try_from(chunks.len()).expect("less than 500 GB")];
    for chunk in chunks {
        let at = out.len();
        out.extend([0; 4]);
        compress_block(chunk, &mut out);
        let n = (out.len() - at - 4) as u32;
        out[at..at + 4].copy_from_slice(&n.to_le_bytes());
    }
    out
}

/// Greedy LZ4: at each place, repeat the last text that began with the same
/// four bytes.
fn compress_block(data: &[u8], out: &mut Vec<u8>) {
    // The format wants the last 5 bytes as literals and no match starting in
    // the last 12.
    let last_start = data.len().saturating_sub(12);
    let last_end = data.len().saturating_sub(5);
    let mut seen: HashMap<[u8; 4], usize> = HashMap::new();
    let (mut i, mut literals_from) = (0, 0);

    let extra = |out: &mut Vec<u8>, n: usize| {
        if n >= 15 {
            out.extend(std::iter::repeat_n(255, (n - 15) / 255));
            out.push(((n - 15) % 255) as u8);
        }
    };
    while i < last_start {
        let key: [u8; 4] = data[i..i + 4].try_into().unwrap();
        let Some(from) = seen.insert(key, i).filter(|from| i - from <= 0xffff) else {
            i += 1;
            continue;
        };
        let mut n = MIN_MATCH;
        while i + n < last_end && data[from + n] == data[i + n] {
            n += 1;
        }
        let literals = &data[literals_from..i];
        out.push(((literals.len().min(15) << 4) | (n - MIN_MATCH).min(15)) as u8);
        extra(out, literals.len());
        out.extend_from_slice(literals);
        out.extend(((i - from) as u16).to_le_bytes());
        extra(out, n - MIN_MATCH);
        i += n;
        literals_from = i;
    }
    let literals = &data[literals_from..];
    out.push((literals.len().min(15) << 4) as u8);
    extra(out, literals.len());
    out.extend_from_slice(literals);
}

/// Integers of 4 or 8 bytes. Stored are the most common difference between
/// neighbours, two bits for each integer, and the other differences: code 1,
/// 2 or 3 says how many bytes one takes, code 0 is the common one.
pub trait Packed: Copy {
    const WIDTH: usize;
    /// Bytes for codes 1, 2 and 3.
    const SIZES: [usize; 3];
    fn from_i64(v: i64) -> Self;
    fn to_i64(self) -> i64;
}

macro_rules! packed {
    ($($t:ty: $signed:ty, $width:literal, $sizes:expr;)*) => {$(
        impl Packed for $t {
            const WIDTH: usize = $width;
            const SIZES: [usize; 3] = $sizes;
            fn from_i64(v: i64) -> Self { v as $t }
            fn to_i64(self) -> i64 { self as $signed as i64 }
        }
    )*};
}
packed! {
    i32: i32, 4, [1, 2, 4];
    u32: i32, 4, [1, 2, 4];
    i64: i64, 8, [2, 4, 8];
    u64: i64, 8, [2, 4, 8];
}

fn signed(bytes: &[u8]) -> i64 {
    let mut wide = [if bytes[bytes.len() - 1] & 0x80 != 0 { 0xff } else { 0 }; 8];
    wide[..bytes.len()].copy_from_slice(bytes);
    i64::from_le_bytes(wide)
}

pub fn unpack<T: Packed>(data: &[u8], count: usize) -> Result<Vec<T>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let raw = decompress(data)?;
    let codes_end = count.checked_mul(2).map(|bits| T::WIDTH + bits.div_ceil(8));
    let Some(codes_end) = codes_end.filter(|&end| end <= raw.len()) else { return bad("packed integers end early") };
    let common = signed(&raw[..T::WIDTH]);
    let (codes, mut rest) = (&raw[T::WIDTH..codes_end], &raw[codes_end..]);
    let mut value = 0i64;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let code = (codes[i / 4] >> (2 * (i % 4))) & 3;
        let step = if code == 0 {
            common
        } else {
            let n = T::SIZES[code as usize - 1];
            let Some((bytes, after)) = rest.split_at_checked(n) else { return bad("packed integers end early") };
            rest = after;
            signed(bytes)
        };
        value = value.wrapping_add(step);
        out.push(T::from_i64(value));
    }
    Ok(out)
}

pub fn pack<T: Packed>(values: &[T]) -> Vec<u8> {
    // Differences wrap around in the width of the type.
    let narrow = |v: i64| T::from_i64(v).to_i64();
    let steps: Vec<i64> = (0..values.len())
        .map(|i| narrow(values[i].to_i64().wrapping_sub(if i == 0 { 0 } else { values[i - 1].to_i64() })))
        .collect();
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for &s in &steps {
        *counts.entry(s).or_default() += 1;
    }
    let common = counts.into_iter().max_by_key(|&(step, n)| (n, step)).map_or(0, |(step, _)| step);

    let mut raw = common.to_le_bytes()[..T::WIDTH].to_vec();
    let mut codes = vec![0u8; (2 * steps.len()).div_ceil(8)];
    let mut rest = Vec::new();
    for (i, &step) in steps.iter().enumerate() {
        if step != common {
            let code = (0..3).find(|&c| signed(&step.to_le_bytes()[..T::SIZES[c]]) == step).unwrap();
            codes[i / 4] |= (code as u8 + 1) << (2 * (i % 4));
            rest.extend_from_slice(&step.to_le_bytes()[..T::SIZES[code]]);
        }
    }
    raw.extend(codes);
    raw.extend(rest);
    compress(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small repeatable generator (xorshift).
    fn numbers(seed: u64, n: usize) -> Vec<u64> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            })
            .collect()
    }

    #[test]
    fn compression_is_undone_exactly() {
        for n in (0..40).chain([254, 255, 270, 271, 1000, 70_000, 200_000]) {
            let random: Vec<u8> = numbers(7, n).iter().map(|v| *v as u8).collect();
            let repeating: Vec<u8> = numbers(9, n).iter().map(|v| b"abcab"[(*v % 5) as usize]).collect();
            for data in [random, repeating, vec![3; n]] {
                assert_eq!(decompress(&compress(&data)).unwrap(), data, "{n}");
            }
        }
        assert!(compress(&vec![3; 100_000]).len() < 500);
    }

    #[test]
    fn packed_integers_are_undone_exactly() {
        for n in [0, 1, 3, 4, 5, 100] {
            for shift in [0, 20, 40, 50, 60] {
                let v: Vec<u64> = numbers(5, n).iter().map(|v| v >> shift).collect();
                assert_eq!(unpack::<u64>(&pack(&v), n).unwrap(), v);
                let v: Vec<i64> = v.iter().map(|&v| v as i64).collect();
                assert_eq!(unpack::<i64>(&pack(&v), n).unwrap(), v);
                let v: Vec<u32> = v.iter().map(|&v| v as u32).collect();
                assert_eq!(unpack::<u32>(&pack(&v), n).unwrap(), v);
                let v: Vec<i32> = v.iter().map(|&v| v as i32).collect();
                assert_eq!(unpack::<i32>(&pack(&v), n).unwrap(), v);
            }
        }
        assert!(unpack::<u32>(&pack(&[1u32, 2]), 1 << 40).is_err());
    }
}
