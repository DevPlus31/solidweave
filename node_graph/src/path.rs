//! Outlines drawn point by point: `[(0, 0), (40, 0, 5), arc(50, 10), (40, 20)]`.
//!
//! - `(x, y)` is a corner.
//! - `(x, y, r)` is a corner rounded with radius r.
//! - `arc(x, y)`, between two corners, makes the side from one to the other a
//!   circular arc through that point.
//! - `smooth(x, y)` is a point that a smooth curve goes through. The curve runs
//!   from the corner before to the corner after, through all smooth points
//!   between; an outline of only smooth points is one closed curve. It is made
//!   of arcs that run into each other without a kink, two from each point to
//!   the next, so that the solids made of it stay exact.
//!
//! The last point joins the first. Every number may be a formula, so an
//! outline follows the Sliders like any other input; `Path<Formula>` is what
//! is written, `Path<f64>` what it comes to.

use crate::formula::Formula;
use mini_brep::{Corner, GEOMETRY_TOLERANCE, Ring, Vec3};
use std::fmt;

const MAX_POINTS: usize = 500;

#[derive(Debug, Clone, PartialEq)]
pub enum PathPoint<T> {
    Corner { x: T, y: T, round: Option<T> },
    Arc { x: T, y: T },
    Smooth { x: T, y: T },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Path<T>(pub Vec<PathPoint<T>>);

impl<T> PathPoint<T> {
    fn numbers(&self) -> impl Iterator<Item = &T> {
        let (x, y, round) = match self {
            PathPoint::Corner { x, y, round } => (x, y, round.as_ref()),
            PathPoint::Arc { x, y } | PathPoint::Smooth { x, y } => (x, y, None),
        };
        [x, y].into_iter().chain(round)
    }
}

impl<T> Path<T> {
    /// Every number in it, in the order it is written.
    pub fn numbers(&self) -> impl Iterator<Item = &T> {
        self.0.iter().flat_map(PathPoint::numbers)
    }

    pub fn map<U>(&self, f: impl Fn(&T) -> U) -> Path<U> {
        let point = |p: &PathPoint<T>| match p {
            PathPoint::Corner { x, y, round } => PathPoint::Corner { x: f(x), y: f(y), round: round.as_ref().map(&f) },
            PathPoint::Arc { x, y } => PathPoint::Arc { x: f(x), y: f(y) },
            PathPoint::Smooth { x, y } => PathPoint::Smooth { x: f(x), y: f(y) },
        };
        Path(self.0.iter().map(point).collect())
    }
}

impl<T: fmt::Display> fmt::Display for Path<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "[")?;
        for (i, p) in self.0.iter().enumerate() {
            let comma = if i > 0 { ", " } else { "" };
            match p {
                PathPoint::Corner { x, y, round: None } => write!(f, "{comma}({x}, {y})")?,
                PathPoint::Corner { x, y, round: Some(r) } => write!(f, "{comma}({x}, {y}, {r})")?,
                PathPoint::Arc { x, y } => write!(f, "{comma}arc({x}, {y})")?,
                PathPoint::Smooth { x, y } => write!(f, "{comma}smooth({x}, {y})")?,
            }
        }
        write!(f, "]")
    }
}

/// The items between the commas that are not inside brackets.
pub(crate) fn items(text: &str) -> impl Iterator<Item = &str> {
    let mut depth = 0;
    text.split(move |c| {
        depth += i32::from(c == '(') - i32::from(c == ')');
        c == ',' && depth == 0
    })
    .map(str::trim)
}

impl Path<Formula> {
    pub fn parse(text: &str) -> Result<Self, String> {
        const FORM: &str = "a path is a list of points such as [(0, 0), (40, 0, 5), arc(50, 10), (40, 20)]";
        let inside = text.trim().strip_prefix('[').and_then(|t| t.strip_suffix(']')).ok_or_else(|| format!("{FORM}, not '{text}'"))?;
        // A comma after the last point does no harm.
        let inside = inside.trim().trim_end_matches(',');
        let points = items(inside)
            .enumerate()
            .map(|(i, item)| {
                let at = |e: String| format!("point {}: {e}", i + 1);
                let word = ["arc", "smooth"].into_iter().find(|w| item.starts_with(w));
                let rest = item[word.map_or(0, str::len)..].trim_start();
                let numbers = rest.strip_prefix('(').and_then(|r| r.strip_suffix(')'));
                let numbers = numbers.ok_or_else(|| at(format!("expected (x, y), (x, y, radius), arc(x, y) or smooth(x, y), not '{item}'")))?;
                let numbers = items(numbers).map(Formula::parse).collect::<Result<Vec<_>, _>>().map_err(at)?;
                let given = numbers.len();
                let mut numbers = numbers.into_iter();
                match (word, numbers.next(), numbers.next(), numbers.next()) {
                    (Some("arc"), Some(x), Some(y), None) => Ok(PathPoint::Arc { x, y }),
                    (Some(_), Some(x), Some(y), None) => Ok(PathPoint::Smooth { x, y }),
                    (None, Some(x), Some(y), round) if given <= 3 => Ok(PathPoint::Corner { x, y, round }),
                    (Some(word), ..) => Err(at(format!("{word} takes 2 numbers, x and y, got {given}"))),
                    _ => Err(at(format!("a corner is (x, y) or (x, y, radius), got {given} numbers"))),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        if points.len() > MAX_POINTS {
            return Err(format!("a path can have at most {MAX_POINTS} points"));
        }
        Ok(Path(points))
    }
}

type P2 = [f64; 2];

/// For each side next to a smooth point, the directions in which the curve
/// leaves its start and arrives at its end. At a smooth point that is the
/// direction of the circle through it and its neighbours. At a corner the
/// curve ends as a single arc would, given how it passes the next point.
fn curve_directions(places: &[(P2, bool)]) -> Vec<Option<(P2, P2)>> {
    let n = places.len();
    let chord = |i: usize| {
        let (a, b) = (places[i].0, places[(i + 1) % n].0);
        [b[0] - a[0], b[1] - a[1]]
    };
    let unit = |v: P2| {
        let long = v[0].hypot(v[1]).max(1e-300);
        [v[0] / long, v[1] / long]
    };
    let through = |i: usize| {
        let (u, v) = (chord((i + n - 1) % n), chord(i));
        let (a, b) = (u[0] * u[0] + u[1] * u[1], v[0] * v[0] + v[1] * v[1]);
        unit([u[0] * b + v[0] * a, u[1] * b + v[1] * a])
    };
    // The direction at the other end of one arc over the chord.
    let mirrored = |d: P2, c: P2| {
        let c = unit(c);
        let along = 2.0 * (d[0] * c[0] + d[1] * c[1]);
        [along * c[0] - d[0], along * c[1] - d[1]]
    };
    (0..n)
        .map(|i| {
            let j = (i + 1) % n;
            match (places[i].1, places[j].1) {
                (true, true) => Some((through(i), through(j))),
                (true, false) => Some((through(i), mirrored(through(i), chord(i)))),
                (false, true) => Some((mirrored(through(j), chord(i)), through(j))),
                (false, false) => None,
            }
        })
        .collect()
}

/// Two arcs from `p`, leaving along `d`, to `q`, arriving along `e`, that run
/// into each other smoothly: the first one's bulge, where they meet, and the
/// second one's bulge. One arc if it does alone.
fn two_arcs(p: P2, d: P2, q: P2, e: P2) -> (f64, Option<P2>, f64) {
    let dot = |a: P2, b: P2| a[0] * b[0] + a[1] * b[1];
    // An arc's bulge from the direction it leaves in: the angle to its chord
    // is half of what it turns through.
    let bulge = |d: P2, v: P2| ((d[0] * v[1] - d[1] * v[0]).atan2(dot(d, v)) / 2.0).tan();
    let v = [q[0] - p[0], q[1] - p[1]];
    let long = dot(v, v).sqrt();
    if dot(v, d) > 0.0 && (dot(v, d) - dot(v, e)).abs() < 1e-9 * long && ((d[0] * v[1] - d[1] * v[0]) + (e[0] * v[1] - e[1] * v[0])).abs() < 1e-9 * long {
        let b = bulge(d, v);
        return (if b.abs() * long / 2.0 <= GEOMETRY_TOLERANCE { 0.0 } else { b }, None, 0.0);
    }
    // As far along d from p as against e from q; the arcs meet halfway.
    let t = [d[0] + e[0], d[1] + e[1]];
    let (vt, bend) = (dot(v, t), 2.0 * (1.0 - dot(d, e)));
    let reach = if bend < 1e-12 { dot(v, v) / (2.0 * vt) } else { ((vt * vt + bend * dot(v, v)).sqrt() - vt) / bend };
    if !(reach.is_finite() && reach > 0.0) {
        return (0.0, None, 0.0);
    }
    let m = [0, 1].map(|k| (p[k] + q[k] + reach * (d[k] - e[k])) / 2.0);
    let (u, w) = ([m[0] - p[0], m[1] - p[1]], [q[0] - m[0], q[1] - m[1]]);
    // The second, looked at from its end backwards.
    let back = bulge([-e[0], -e[1]], [-w[0], -w[1]]);
    (bulge(d, u), Some(m), -back)
}

impl Path<f64> {
    /// The ring it draws, in the plane z = 0. Whether that crosses itself is
    /// for `Profile::validate` to say. Errors count points from 1.
    pub fn ring(&self) -> Result<Ring, String> {
        struct Place {
            number: usize,
            p: [f64; 2],
            round: f64,
            smooth: bool,
            /// The arc's point on the side to the next corner, and its number.
            through: Option<([f64; 2], usize)>,
        }
        let mut places: Vec<Place> = Vec::new();
        let mut leading = None;
        for (i, point) in self.0.iter().enumerate() {
            let number = i + 1;
            match *point {
                PathPoint::Corner { x, y, round } => {
                    let round = round.unwrap_or(0.0);
                    if round < 0.0 {
                        return Err(format!("the radius at point {number} is negative: {round}"));
                    }
                    places.push(Place { number, p: [x, y], round, smooth: false, through: None });
                }
                PathPoint::Smooth { x, y } => places.push(Place { number, p: [x, y], round: 0.0, smooth: true, through: None }),
                PathPoint::Arc { x, y } => {
                    let side = places.last_mut().map_or(&mut leading, |c| &mut c.through);
                    if side.replace(([x, y], number)).is_some() {
                        return Err(format!("point {number}: there must be a corner between two arcs"));
                    }
                }
            }
        }
        let n = places.len();
        if n < 2 || (n == 2 && leading.is_none() && places.iter().all(|c| c.through.is_none())) {
            return Err("an outline needs at least 3 corners, or 2 and an arc".into());
        }
        // A path may start with an arc: it belongs to the last side.
        if let Some((_, number)) = leading
            && places[n - 1].through.replace(leading.expect("just matched")).is_some()
        {
            return Err(format!("point {number}: there must be a corner between two arcs"));
        }

        let minus = |a: [f64; 2], b: [f64; 2]| [a[0] - b[0], a[1] - b[1]];
        let length = |v: [f64; 2]| v[0].hypot(v[1]);
        // The angle turned through from direction u to direction v.
        let turn = |u: [f64; 2], v: [f64; 2]| (u[0] * v[1] - u[1] * v[0]).atan2(u[0] * v[0] + u[1] * v[1]);

        let directions = curve_directions(&places.iter().map(|c| (c.p, c.smooth)).collect::<Vec<_>>());
        // Each side's length, and its bulge if it is an arc. A smooth side is
        // two arcs: the point between them and the second one's bulge.
        let mut halfway: Vec<Option<([f64; 2], f64)>> = vec![None; n];
        let mut sides = Vec::with_capacity(n);
        for (i, c) in places.iter().enumerate() {
            let next = &places[(i + 1) % n];
            let long = length(minus(next.p, c.p));
            if long <= GEOMETRY_TOLERANCE {
                return Err(format!("points {} and {} are in the same place", c.number, next.number));
            }
            let mut bulge = 0.0;
            if c.smooth || next.smooth {
                if let Some((_, number)) = c.through {
                    return Err(format!("point {number}: the sides next to a smooth point are curved already; leave the arc out"));
                }
                let (start, end) = directions[i].expect("next to a smooth point");
                let (first, joint, second) = two_arcs(c.p, start, next.p, end);
                bulge = first;
                halfway[i] = joint.map(|j| (j, second));
            } else if let Some((m, number)) = c.through {
                let (u, v) = (minus(m, c.p), minus(next.p, m));
                if length(u).min(length(v)) <= GEOMETRY_TOLERANCE {
                    return Err(format!("the arc through point {number} needs it apart from both corners"));
                }
                // The directions to and from a point on an arc differ by half
                // the angle the arc turns through.
                let half = turn(u, v);
                if half.abs() > 179.9_f64.to_radians() {
                    return Err(format!("no arc leads from point {} through point {number} to point {}", c.number, next.number));
                }
                bulge = (half / 2.0).tan();
                if bulge.abs() * long / 2.0 <= GEOMETRY_TOLERANCE {
                    bulge = 0.0; // in line with the corners: a straight side
                }
            }
            sides.push((long, bulge));
        }

        // Where each corner's rounding starts and ends along its sides.
        let mut cuts = Vec::with_capacity(n);
        for i in 0..n {
            let (c, before, after) = (&places[i], &places[(i + n - 1) % n], &places[(i + 1) % n]);
            let angle = turn(minus(c.p, before.p), minus(after.p, c.p));
            if c.round == 0.0 || angle.abs() < 1e-9 {
                cuts.push((0.0, 0.0));
                continue;
            }
            let curved = |k: usize| sides[k].1 != 0.0 || halfway[k].is_some();
            if curved((i + n - 1) % n) || curved(i) {
                return Err(format!("point {}: only a corner between two straight sides can be rounded, not one next to an arc or a curve", c.number));
            }
            cuts.push((c.round * (angle.abs() / 2.0).tan(), (angle / 4.0).tan()));
        }
        for i in 0..n {
            let (j, long) = ((i + 1) % n, sides[i].0);
            let needed = cuts[i].0 + cuts[j].0;
            if needed > long + GEOMETRY_TOLERANCE {
                let (a, b) = (places[i].number, places[j].number);
                return Err(format!("the side from point {a} to point {b} is {long:.4} long, but rounding its corners takes {needed:.4}: make the radius smaller"));
            }
        }

        let mut ring = Vec::new();
        for i in 0..n {
            let (c, before, after) = (places[i].p, places[(i + n - 1) % n].p, places[(i + 1) % n].p);
            let (cut, bulge) = cuts[i];
            let towards = |q: [f64; 2], long: f64| Vec3::new(c[0] + (q[0] - c[0]) * cut / long, c[1] + (q[1] - c[1]) * cut / long, 0.0);
            let leaves = towards(after, sides[i].0);
            if cut > 0.0 {
                ring.push(Corner { point: towards(before, sides[(i + n - 1) % n].0), bulge });
            }
            // Two roundings may use up the whole side between them.
            if sides[i].0 - cut - cuts[(i + 1) % n].0 > GEOMETRY_TOLERANCE {
                ring.push(Corner { point: leaves, bulge: sides[i].1 });
            }
            if let Some((p, bulge)) = halfway[i] {
                ring.push(Corner { point: Vec3::new(p[0], p[1], 0.0), bulge });
            }
        }
        Ok(if ring.iter().all(|c| c.bulge == 0.0) { Ring::Polygon(ring.iter().map(|c| c.point).collect()) } else { Ring::Path(ring) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mini_brep::{Brep, Profile};
    use std::f64::consts::PI;

    fn ring(text: &str) -> Result<Ring, String> {
        Path::parse(text)?.map(|f| f.value(&|_, _| panic!("no pins here"))).ring()
    }

    /// Area of the outline, through the kernel.
    fn area(text: &str) -> f64 {
        let profile = Profile::new(ring(text).unwrap_or_else(|e| panic!("{text}: {e}")));
        profile.validate().unwrap_or_else(|e| panic!("{text}: {e}"));
        let b = Brep::extrude(&profile, 1.0);
        assert_eq!(b.validate(), Ok(()), "{text}");
        b.volume()
    }

    #[test]
    fn outlines_have_the_areas_worked_out_by_hand() {
        let root3 = 3.0_f64.sqrt();
        for (text, expected) in [
            ("[(0, 0), (4, 0), (4, 1), (1, 1), (1, 3), (0, 3)]", 6.0),
            // Rounding a right angle leaves out r² (1 − π/4).
            ("[(0, 0, 2), (10, 0, 2), (10, 6, 2), (0, 6, 2)]", 60.0 - 4.0 * 4.0 * (1.0 - PI / 4.0)),
            ("[(0, 0), (6, 0, 1), (6, 4), (0, 4, 0)]", 24.0 - (1.0 - PI / 4.0)),
            // An L: the inner corner is filled by as much as an outer one loses.
            ("[(0, 0), (4, 0), (4, 1), (1, 1, 0.5), (1, 3), (0, 3)]", 6.0 + 0.25 * (1.0 - PI / 4.0)),
            // A triangle's 60° corner loses r² (√3 − π/3).
            ("[(0, 0), (6, 0), (3, 3 * sqrt(3), 1)]", 9.0 * root3 - (root3 - PI / 3.0)),
            // Roundings that use up whole sides: a slot, then a disc.
            ("[(0, 0, 2), (10, 0, 2), (10, 4, 2), (0, 4, 2)]", 24.0 + 4.0 * PI),
            ("[(0, 0, 2), (4, 0, 2), (4, 4, 2), (0, 4, 2)]", 4.0 * PI),
            // Half discs: out, in, and started from the arc.
            ("[(0, 0), (4, 0), arc(2, 2)]", 2.0 * PI),
            ("[arc(2, 2), (0, 0), (4, 0)]", 2.0 * PI),
            ("[(0, 0), (4, 0), (4, 5), arc(2, 3), (0, 5)]", 20.0 - 2.0 * PI),
            // More than half a circle, then a whole one from two arcs.
            ("[(3, 0), arc(-3 * cos(45), 3 * sin(45)), (0, -3), (0, 0)]", 27.0 * PI / 4.0),
            ("[(-3, 0), arc(0, -3), (3, 0), arc(0, 3)]", 9.0 * PI),
            // An arc's point in line with the corners makes a straight side.
            ("[(0, 0), arc(2, 0), (4, 0), (4, 4), (0, 4)]", 16.0),
            // Clockwise is fine too.
            ("[(0, 4, 1), (4, 4, 1), (4, 0, 1), (0, 0, 1)]", 16.0 - 4.0 * (1.0 - PI / 4.0)),
        ] {
            let found = area(text);
            assert!((found - expected).abs() < 1e-6, "{text}: {found}, not {expected}");
        }
    }

    #[test]
    fn smooth_curves_go_through_their_points_without_a_kink() {
        // Points of a circle give the circle.
        let text = "[smooth(5, 0), smooth(5 * cos(50), 5 * sin(50)), smooth(0, 5), smooth(-5, 0), smooth(0, -5)]";
        assert!((area(text) - 25.0 * PI).abs() < 1e-9);
        // One smooth point between corners: one arc.
        assert!((area("[(4, 0), smooth(0, 4), (-4, 0)]") - 8.0 * PI).abs() < 1e-9);
        let Ring::Path(c) = ring("[(0, 0), (40, 0), (40, 10), smooth(30, 14), smooth(18, 9), smooth(8, 16), (0, 12)]").unwrap() else { panic!("has arcs") };
        let Ring::Path(round) = ring("[smooth(0, 0), smooth(30, -3), smooth(36, 12), smooth(10, 20)]").unwrap() else { panic!("has arcs") };
        // The direction a side leaves in, or arrives in.
        let way = |c: &[Corner], i: usize, end: f64| {
            let d = c[(i + 1) % c.len()].point - c[i % c.len()].point;
            d.y.atan2(d.x) - end * 2.0 * c[i % c.len()].bulge.atan()
        };
        let kink = |c: &[Corner], i: usize| ((way(c, i, 1.0) - way(c, i + c.len() - 1, -1.0) + PI).rem_euclid(2.0 * PI) - PI).abs();
        assert_eq!((c.len(), round.len()), (9, 8));
        for p in [(30.0, 14.0), (18.0, 9.0), (8.0, 16.0)] {
            assert!(c.iter().any(|c| (c.point.x - p.0).hypot(c.point.y - p.1) < 1e-12), "through {p:?}");
        }
        // Corners 0, 1, 2 and the last are sharp; the rest run on.
        assert!((3..8).all(|i| kink(&c, i) < 1e-9));
        assert!((0..8).all(|i| kink(&round, i) < 1e-9));
        assert!(Profile::new(Ring::Path(c)).validate().is_ok() && Profile::new(Ring::Path(round)).validate().is_ok());
        // Turned in space it stays exact: a vase.
        let vase = ring("[(0, 0), (12, 0), smooth(16, 12), smooth(9, 26), smooth(11, 34), (14, 38), (0, 38)]").unwrap();
        let b = Brep::revolve_path(&vase.corners().unwrap());
        assert_eq!(b.validate(), Ok(()));
    }

    #[test]
    fn written_paths_read_back() {
        for (text, standard) in [
            ("[(0,0),(n0.N,0,5),arc( 2 , n0.N/2-1 ),(0,9),]", "[(0, 0), (n0.N, 0, 5), arc(2, n0.N / 2 - 1), (0, 9)]"),
            ("[(0,0), smooth(1 , 2),smooth (3,4)]", "[(0, 0), smooth(1, 2), smooth(3, 4)]"),
            ("[(max(n1.N, 2), 0), (-(n0.N + 1), min(1, 2))]", "[(max(n1.N, 2), 0), (-(n0.N + 1), min(1, 2))]"),
        ] {
            let p = Path::parse(text).unwrap();
            assert_eq!(p.to_string(), standard);
            assert_eq!(Path::parse(standard).unwrap(), p);
        }
    }

    #[test]
    fn mistakes_are_explained() {
        for (text, expected) in [
            ("(0, 0), (1, 0)", "a path is a list of points such as"),
            ("[(0, 0), 5, (1, 1)]", "point 2: expected (x, y)"),
            ("[]", "point 1: expected (x, y)"),
            ("[(0, 0), (1), (1, 1)]", "point 2: a corner is (x, y) or (x, y, radius), got 1"),
            ("[(0, 0), (1, 0, 2, 3)]", "got 4 numbers"),
            ("[(0, 0), arc(1, 0, 2)]", "point 2: arc takes 2 numbers, x and y, got 3"),
            ("[(0, 0), (1, 2 +)]", "point 2: the formula stops"),
            ("[(0, 0), (1, 0)]", "at least 3 corners, or 2 and an arc"),
            ("[(0, 0), arc(1, 1), arc(2, 1), (3, 0)]", "point 3: there must be a corner between two arcs"),
            ("[arc(1, 1), (0, 0), (2, 0), arc(1, 3)]", "point 1: there must be a corner between two arcs"),
            ("[(0, 0), (1, 0), (1, 0), (0, 1)]", "points 2 and 3 are in the same place"),
            ("[(0, 0), arc(0, 0), (1, 0), (0, 1)]", "point 2 needs it apart from both corners"),
            ("[(0, 0), arc(5, 0), (1, 0), (0, 1)]", "no arc leads from point 1 through point 2 to point 3"),
            ("[(0, 0), smooth(1), (1, 1)]", "point 2: smooth takes 2 numbers, x and y, got 1"),
            ("[(0, 0), arc(1, 1), smooth(2, 0), (0, 9)]", "point 2: the sides next to a smooth point are curved already"),
            ("[(0, 0), (9, 0, 1), smooth(9, 9)]", "point 2: only a corner between two straight sides"),
            ("[(0, 0), (9, 0, -1), (0, 9)]", "the radius at point 2 is negative"),
            ("[(0, 0), (9, 0, 1), arc(6, 6), (0, 9)]", "point 2: only a corner between two straight sides"),
            ("[(0, 0, 3), (5, 0, 3), (5, 9), (0, 9)]", "the side from point 1 to point 2 is 5.0000 long, but rounding its corners takes 6.0000"),
        ] {
            let e = ring(text).unwrap_err();
            assert!(e.contains(expected), "{text}: got {e:?}");
        }
    }
}
