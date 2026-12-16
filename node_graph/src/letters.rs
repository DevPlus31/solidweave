//! Lettering: the outlines of a text's letters, as profiles.
//!
//! The letters come from the typeface Hack, whose licence stands beside it in
//! `fonts/`. This reads just what that TrueType file needs: the character map
//! (`cmap`, format 4), where each letter's outline is (`loca`, `glyf`) and how
//! far it moves the next one on (`hmtx`). Its curves are followed by short
//! straight sides, so that letters are made of flat faces only.

use mini_brep::{Profile, Ring, Vec3};
use std::sync::LazyLock;

/// Sides stray from the true curve by at most this part of the letter height.
const CLOSE: f64 = 0.004;
const MAX_LETTERS: usize = 200;

type P2 = [f64; 2];

struct Font {
    data: &'static [u8],
    glyf: usize,
    loca: usize,
    long_loca: bool,
    cmap: usize,
    hmtx: usize,
    wide: usize,
    /// The height of a capital letter, in the font's units.
    capital: f64,
}

static FONT: LazyLock<Font> = LazyLock::new(|| Font::new(include_bytes!("../fonts/Hack-Regular.ttf")).expect("the font is tested"));

fn u16_at(d: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?).into())
}
fn i16_at(d: &[u8], at: usize) -> Option<f64> {
    Some(i16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?).into())
}
fn u32_at(d: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?)).ok()
}

impl Font {
    fn new(data: &'static [u8]) -> Option<Font> {
        let table = |tag: &[u8; 4]| {
            let k = (0..u16_at(data, 4)?).find(|k| data.get(12 + 16 * k..16 + 16 * k) == Some(tag))?;
            u32_at(data, 12 + 16 * k + 8)
        };
        let (head, maps) = (table(b"head")?, table(b"cmap")?);
        // The Windows Unicode map.
        let k = (0..u16_at(data, maps + 2)?).find(|k| u32_at(data, maps + 4 + 8 * k) == Some(3 << 16 | 1))?;
        let cmap = maps + u32_at(data, maps + 4 + 8 * k + 4)?;
        let mut font = Font {
            data,
            glyf: table(b"glyf")?,
            loca: table(b"loca")?,
            long_loca: u16_at(data, head + 50)? == 1,
            cmap: (u16_at(data, cmap)? == 4).then_some(cmap)?,
            hmtx: table(b"hmtx")?,
            wide: u16_at(data, table(b"hhea")? + 34)?,
            capital: 0.0,
        };
        let h = font.outline(font.glyph('H')?, 0)?;
        font.capital = h.iter().flatten().map(|p| p.0[1]).fold(0.0, f64::max);
        Some(font)
    }

    /// The number of a character's letter form.
    fn glyph(&self, c: char) -> Option<usize> {
        let (d, code) = (self.data, c as usize);
        let twice = u16_at(d, self.cmap + 6)?;
        let ends = self.cmap + 14;
        let k = (0..twice / 2).find(|k| u16_at(d, ends + 2 * k).is_some_and(|end| end >= code))?;
        let (starts, deltas) = (ends + twice + 2, ends + 2 * twice + 2);
        let offsets = deltas + twice;
        let start = u16_at(d, starts + 2 * k)?;
        if start > code {
            return None;
        }
        let (delta, offset) = (u16_at(d, deltas + 2 * k)?, u16_at(d, offsets + 2 * k)?);
        let g = if offset == 0 { code + delta } else { u16_at(d, offsets + 2 * k + offset + 2 * (code - start)).filter(|g| *g != 0)? + delta };
        Some(g % 65536).filter(|g| *g != 0)
    }

    fn advance(&self, glyph: usize) -> Option<f64> {
        Some(u16_at(self.data, self.hmtx + 4 * glyph.min(self.wide - 1))? as f64)
    }

    /// A glyph's closed outlines: points, and whether the outline passes
    /// through each or it only pulls the curve towards itself.
    fn outline(&self, glyph: usize, depth: usize) -> Option<Vec<Vec<(P2, bool)>>> {
        let d = self.data;
        let place = |g: usize| if self.long_loca { u32_at(d, self.loca + 4 * g) } else { u16_at(d, self.loca + 2 * g).map(|x| 2 * x) };
        let (from, to) = (place(glyph)?, place(glyph + 1)?);
        if from == to {
            return Some(Vec::new()); // a space
        }
        let g = self.glyf + from;
        let count = i16_at(d, g)?;
        let mut at = g + 10;
        if count < 0.0 {
            // Made of others, such as a letter and its accent.
            let mut out = Vec::new();
            loop {
                let (flags, part) = (u16_at(d, at)?, u16_at(d, at + 2)?);
                at += 4;
                let byte = |at: usize| d.get(at).map(|b| f64::from(*b as i8));
                let by = if flags & 1 != 0 { [i16_at(d, at)?, i16_at(d, at + 2)?] } else { [byte(at)?, byte(at + 1)?] };
                at += if flags & 1 != 0 { 4 } else { 2 };
                let scale = |at: usize| i16_at(d, at).map(|x| x / 16384.0);
                let m = if flags & 8 != 0 {
                    at += 2;
                    [scale(at - 2)?, 0.0, 0.0, scale(at - 2)?]
                } else if flags & 0x40 != 0 {
                    at += 4;
                    [scale(at - 4)?, 0.0, 0.0, scale(at - 2)?]
                } else if flags & 0x80 != 0 {
                    at += 8;
                    [scale(at - 8)?, scale(at - 6)?, scale(at - 4)?, scale(at - 2)?]
                } else {
                    [1.0, 0.0, 0.0, 1.0]
                };
                if depth > 4 || flags & 2 == 0 {
                    return None;
                }
                let moved = |(p, on): (P2, bool)| ([p[0] * m[0] + p[1] * m[2] + by[0], p[0] * m[1] + p[1] * m[3] + by[1]], on);
                out.extend(self.outline(part, depth + 1)?.into_iter().map(|ring| ring.into_iter().map(moved).collect()));
                if flags & 0x20 == 0 {
                    return Some(out);
                }
            }
        }
        let ends: Vec<usize> = (0..count as usize).map(|k| u16_at(d, at + 2 * k)).collect::<Option<_>>()?;
        let points = ends.last()? + 1;
        at += 2 * ends.len();
        at += 2 + u16_at(d, at)?;
        let mut flags = Vec::with_capacity(points);
        while flags.len() < points {
            let f = *d.get(at)?;
            at += 1;
            let again = if f & 8 != 0 {
                at += 1;
                *d.get(at - 1)?
            } else {
                0
            };
            flags.extend(std::iter::repeat_n(f, usize::from(again) + 1));
        }
        let mut axis = |short: u8, same: u8| -> Option<Vec<f64>> {
            let mut x = 0.0;
            flags[..points]
                .iter()
                .map(|f| {
                    if f & short != 0 {
                        let by = f64::from(*d.get(at)?);
                        at += 1;
                        x += if f & same != 0 { by } else { -by };
                    } else if f & same == 0 {
                        x += i16_at(d, at)?;
                        at += 2;
                    }
                    Some(x)
                })
                .collect()
        };
        let (x, y) = (axis(2, 16)?, axis(4, 32)?);
        let mut start = 0;
        let rings = ends.iter().map(|&end| {
            let ring = (start..=end).map(|i| ([x[i], y[i]], flags[i] & 1 != 0)).collect();
            start = end + 1;
            ring
        });
        Some(rings.collect())
    }
}

/// An outline as a polygon: each pulling point bends the curve, a parabola,
/// between its neighbours or the points halfway to them.
fn polygon(ring: &[(P2, bool)], close: f64) -> Vec<P2> {
    let half = |a: P2, b: P2| [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
    let n = ring.len();
    let mut out: Vec<P2> = Vec::new();
    for (i, &(p, on)) in ring.iter().enumerate() {
        if on {
            out.push(p);
            continue;
        }
        let (before, after) = (ring[(i + n - 1) % n], ring[(i + 1) % n]);
        let a = if before.1 { before.0 } else { half(before.0, p) };
        let b = if after.1 { after.0 } else { half(p, after.0) };
        if !before.1 {
            out.push(a);
        }
        // Cut into k pieces it strays from them by |a − 2p + b| / 4k².
        let bend = (a[0] - 2.0 * p[0] + b[0]).hypot(a[1] - 2.0 * p[1] + b[1]);
        let k = (bend / (4.0 * close)).sqrt().ceil().max(1.0) as usize;
        for j in 1..k {
            let t = j as f64 / k as f64;
            let w = [(1.0 - t) * (1.0 - t), 2.0 * t * (1.0 - t), t * t];
            out.push([0, 1].map(|c| w[0] * a[c] + w[1] * p[c] + w[2] * b[c]));
        }
    }
    // Points in the same place, or in line, add nothing.
    out.dedup_by(|a, b| (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6);
    while out.len() > 1 && (out[0][0] - out[out.len() - 1][0]).hypot(out[0][1] - out[out.len() - 1][1]) < 1e-6 {
        out.pop();
    }
    out
}

fn area(p: &[P2]) -> f64 {
    (0..p.len()).map(|i| (p[i], p[(i + 1) % p.len()])).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum::<f64>() / 2.0
}

fn holds(ring: &[P2], p: P2) -> bool {
    (0..ring.len()).fold(false, |inside, i| {
        let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
        inside != ((a[1] > p[1]) != (b[1] > p[1]) && p[0] < a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]))
    })
}

/// The letters of a line of text as profiles, one for each separate part (an
/// i has two). Capitals are `size` high and stand on y = 0; the line starts
/// at x = 0.
pub fn letters(text: &str, size: f64) -> Result<Vec<Profile>, String> {
    if !(size > 1e-3 && size.is_finite()) {
        return Err(format!("the size must be more than 0, got {size}"));
    }
    if text.chars().count() > MAX_LETTERS {
        return Err(format!("a text can have at most {MAX_LETTERS} letters"));
    }
    let scale = size / FONT.capital;
    let mut out = Vec::new();
    let mut x = 0.0;
    for c in text.chars() {
        let missing = || format!("there is no letter for '{c}'");
        let glyph = FONT.glyph(c).ok_or_else(missing)?;
        let rings: Vec<Vec<P2>> = FONT.outline(glyph, 0).ok_or_else(missing)?.iter().map(|r| polygon(r, CLOSE * FONT.capital)).collect();
        // TrueType outlines run clockwise, holes the other way.
        let (outer, holes): (Vec<_>, Vec<_>) = rings.into_iter().filter(|r| r.len() > 2).partition(|r| area(r) < 0.0);
        let ring = |r: &[P2]| Ring::Polygon(r.iter().map(|p| Vec3::new((x + p[0]) * scale, p[1] * scale, 0.0)).collect());
        let mut parts: Vec<(Vec<P2>, Profile)> = outer.into_iter().map(|r| (r.clone(), Profile::new(ring(&r)))).collect();
        for h in &holes {
            let home = parts.iter_mut().filter(|p| holds(&p.0, h[0])).min_by(|a, b| area(&b.0).total_cmp(&area(&a.0)));
            home.ok_or_else(missing)?.1.holes.push(ring(h));
        }
        for (_, p) in parts {
            p.validate().map_err(|e| format!("the letter '{c}' cannot be drawn: {e}"))?;
            out.push(p);
        }
        x += FONT.advance(glyph).ok_or_else(missing)?;
    }
    if out.is_empty() { Err("the text has no letters".into()) } else { Ok(out) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mini_brep::Brep;

    #[test]
    fn every_common_letter_makes_a_solid() {
        let mut all: String = (' '..='~').collect();
        all.push_str("ÄÖÜäöüßéèçñ°±×µØ€");
        for c in all.chars().filter(|c| *c != ' ') {
            for p in letters(&c.to_string(), 10.0).unwrap_or_else(|e| panic!("{e}")) {
                let b = Brep::extrude(&p, 2.0);
                assert!(b.validate().is_ok() && b.volume() > 0.0, "{c}");
            }
        }
    }

    #[test]
    fn letters_have_their_size_parts_and_holes() {
        let h = &letters("H", 7.0).unwrap()[0];
        let (lo, hi) = h.outer.bounds();
        assert!(lo[1].abs() < 1e-9 && (hi[1] - 7.0).abs() < 1e-9);
        let shape = |t: &str| letters(t, 7.0).unwrap().iter().map(|p| p.holes.len()).collect::<Vec<_>>();
        assert_eq!((shape("B"), shape("i"), shape("l"), shape("a b")), (vec![2], vec![0, 0], vec![0], vec![1, 1]));
        // All letters are as wide: the third starts two widths on.
        let three = letters("HHH", 7.0).unwrap();
        let start = |k: usize| three[k].outer.bounds().0[0];
        assert!((start(2) - start(1) - (start(1) - start(0))).abs() < 1e-9 && start(1) > 5.0 && start(1) < 8.0);
        assert!(letters(" ", 7.0).unwrap_err().contains("no letters") && letters("漢", 7.0).unwrap_err().contains("no letter for '漢'"));
    }
}
