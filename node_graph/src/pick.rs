//! Picks: which edges or faces of a solid are meant, and routes: points in
//! space to sweep a profile along. Both are written as lists, like an
//! outline's path (see `path`), and every number in them may be a formula.
//!
//! `[top & outer, near(10, 0, 5)]` picks what lies in the top side and sticks
//! out, and also the one nearest to (10, 0, 5). Picks say where something is
//! rather than number it, so they hold when the solid changes.
//!
//! `[(0, 0, 0), (40, 0, 0, 8), (40, 30, 0)]` goes along x, round a bend of
//! radius 8, and on along y.

use crate::formula::Formula;
use crate::path::items;
use mini_brep::{Pick, RoutePoint, Vec3};
use std::fmt;

const X: Vec3 = Vec3::new(1.0, 0.0, 0.0);
const Y: Vec3 = Vec3::new(0.0, 1.0, 0.0);
const Z: Vec3 = Vec3::new(0.0, 0.0, 1.0);

/// The words a pick can be, and what each means.
const WORDS: [(&str, Pick); 16] = [
    ("all", Pick::All),
    ("top", Pick::Side(Z)),
    ("bottom", Pick::Side(Vec3::new(0.0, 0.0, -1.0))),
    ("right", Pick::Side(X)),
    ("left", Pick::Side(Vec3::new(-1.0, 0.0, 0.0))),
    ("back", Pick::Side(Y)),
    ("front", Pick::Side(Vec3::new(0.0, -1.0, 0.0))),
    ("vertical", Pick::Along(Z)),
    ("x", Pick::Along(X)),
    ("y", Pick::Along(Y)),
    ("z", Pick::Along(Z)),
    ("round", Pick::Round),
    ("straight", Pick::Straight),
    ("flat", Pick::Straight),
    ("outer", Pick::Outer),
    ("inner", Pick::Inner),
];

#[derive(Debug, Clone, PartialEq)]
pub enum Term<T> {
    /// One of `WORDS`, by its number.
    Word(usize),
    Near([T; 3]),
}

/// What any of the items picks; an item picks what all its terms do.
#[derive(Debug, Clone, PartialEq)]
pub struct Picks<T>(pub Vec<Vec<Term<T>>>);

impl<T> Picks<T> {
    /// The pick of one word.
    pub fn word(word: &str) -> Picks<T> {
        Picks(vec![vec![Term::Word(WORDS.iter().position(|w| w.0 == word).expect("a known word"))]])
    }

    pub fn numbers(&self) -> impl Iterator<Item = &T> {
        self.0.iter().flatten().flat_map(|t| match t {
            Term::Near(p) => p.as_slice(),
            Term::Word(_) => &[],
        })
    }

    pub fn map<U>(&self, f: impl Fn(&T) -> U) -> Picks<U> {
        let term = |t: &Term<T>| match t {
            Term::Word(w) => Term::Word(*w),
            Term::Near(p) => Term::Near([&p[0], &p[1], &p[2]].map(&f)),
        };
        Picks(self.0.iter().map(|item| item.iter().map(term).collect()).collect())
    }
}

impl<T: fmt::Display> fmt::Display for Picks<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "[")?;
        for (i, item) in self.0.iter().enumerate() {
            for (k, term) in item.iter().enumerate() {
                f.write_str(if k > 0 { " & " } else if i > 0 { ", " } else { "" })?;
                match term {
                    Term::Word(w) => f.write_str(WORDS[*w].0)?,
                    Term::Near([x, y, z]) => write!(f, "near({x}, {y}, {z})")?,
                }
            }
        }
        write!(f, "]")
    }
}

/// What stands between the brackets of a list.
fn listed<'a>(text: &'a str, form: &str) -> Result<&'a str, String> {
    let inside = text.trim().strip_prefix('[').and_then(|t| t.strip_suffix(']')).ok_or_else(|| format!("{form}, not '{text}'"))?;
    // A comma after the last item does no harm.
    Ok(inside.trim().trim_end_matches(','))
}

fn numbers(text: &str) -> Result<Vec<Formula>, String> {
    items(text).map(Formula::parse).collect()
}

impl Picks<Formula> {
    pub fn parse(text: &str) -> Result<Self, String> {
        let inside = listed(text, "picks are a list such as [top & outer, near(10, 0, 5)]")?;
        let term = |t: &str| -> Result<Term<Formula>, String> {
            if let Some(w) = WORDS.iter().position(|w| w.0 == t) {
                return Ok(Term::Word(w));
            }
            let near = t.strip_prefix("near").map(str::trim_start).and_then(|r| r.strip_prefix('(')).and_then(|r| r.strip_suffix(')'));
            let Some(near) = near else {
                let words: Vec<&str> = WORDS.iter().map(|w| w.0).collect();
                return Err(format!("unknown pick '{t}'; there are {} and near(x, y, z)", words.join(", ")));
            };
            let given = numbers(near)?;
            let n = given.len();
            given.try_into().map(Term::Near).map_err(|_| format!("near takes 3 numbers, x, y and z, got {n}"))
        };
        let out = items(inside).map(|item| item.split('&').map(str::trim).map(term).collect()).collect::<Result<Vec<_>, _>>()?;
        Ok(Picks(out))
    }
}

impl Picks<f64> {
    pub fn to_kernel(&self) -> Vec<Pick> {
        let term = |t: &Term<f64>| match *t {
            Term::Word(w) => WORDS[w].1.clone(),
            Term::Near([x, y, z]) => Pick::Near(Vec3::new(x, y, z)),
        };
        self.0.iter().map(|item| if let [one] = &item[..] { term(one) } else { Pick::Both(item.iter().map(term).collect()) }).collect()
    }
}

/// A point of a route, and the radius of the bend there if it has one.
#[derive(Debug, Clone, PartialEq)]
pub struct Stop<T> {
    pub at: [T; 3],
    pub round: Option<T>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Route<T>(pub Vec<Stop<T>>);

impl<T> Route<T> {
    pub fn numbers(&self) -> impl Iterator<Item = &T> {
        self.0.iter().flat_map(|s| s.at.iter().chain(&s.round))
    }

    pub fn map<U>(&self, f: impl Fn(&T) -> U) -> Route<U> {
        Route(self.0.iter().map(|s| Stop { at: [&s.at[0], &s.at[1], &s.at[2]].map(&f), round: s.round.as_ref().map(&f) }).collect())
    }
}

impl<T: fmt::Display> fmt::Display for Route<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "[")?;
        for (i, Stop { at: [x, y, z], round }) in self.0.iter().enumerate() {
            write!(f, "{}({x}, {y}, {z}", if i > 0 { ", " } else { "" })?;
            match round {
                Some(r) => write!(f, ", {r})")?,
                None => write!(f, ")")?,
            }
        }
        write!(f, "]")
    }
}

impl Route<Formula> {
    pub fn parse(text: &str) -> Result<Self, String> {
        let inside = listed(text, "a route is a list of points such as [(0, 0, 0), (40, 0, 0, 8), (40, 30, 0)]")?;
        let stops = items(inside).enumerate().map(|(i, item)| {
            let at = |e: String| format!("point {}: {e}", i + 1);
            let inside = item.strip_prefix('(').and_then(|r| r.strip_suffix(')'));
            let mut given = numbers(inside.ok_or_else(|| at(format!("expected (x, y, z) or (x, y, z, radius), not '{item}'")))?).map_err(at)?;
            let round = if given.len() == 4 { given.pop() } else { None };
            let n = given.len();
            let at = given.try_into().map_err(|_| at(format!("a point is (x, y, z) or (x, y, z, radius), got {n} numbers")))?;
            Ok(Stop { at, round })
        });
        Ok(Route(stops.collect::<Result<_, String>>()?))
    }
}

impl Route<f64> {
    pub fn to_kernel(&self) -> Vec<RoutePoint> {
        self.0.iter().map(|s| RoutePoint { point: Vec3::new(s.at[0], s.at[1], s.at[2]), round: s.round.unwrap_or(0.0) }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_picks_and_routes_read_back() {
        for (text, standard) in [
            ("[all]", "[all]"),
            ("[top&outer , near( n0.N/2,0, 5 ),]", "[top & outer, near(n0.N / 2, 0, 5)]"),
            ("[vertical & left & front, round]", "[vertical & left & front, round]"),
        ] {
            let p = Picks::parse(text).unwrap();
            assert_eq!(p.to_string(), standard);
            assert_eq!(Picks::parse(standard).unwrap(), p);
        }
        let r = Route::parse("[(0,0,0),(n0.N,0,0, 2*4),(40, max(3, n1.N), 0)]").unwrap();
        assert_eq!(r.to_string(), "[(0, 0, 0), (n0.N, 0, 0, 2 * 4), (40, max(3, n1.N), 0)]");
        assert_eq!(Route::parse(&r.to_string()).unwrap(), r);
        assert_eq!(r.numbers().count(), 10);
    }

    #[test]
    fn mistakes_are_explained() {
        for (text, what) in [
            ("top", "a list such as"),
            ("[upper]", "unknown pick 'upper'; there are all, top, bottom"),
            ("[near(1, 2)]", "near takes 3 numbers, x, y and z, got 2"),
            ("[]", "unknown pick ''"),
        ] {
            let e = Picks::parse(text).unwrap_err();
            assert!(e.contains(what), "{text}: {e}");
        }
        for (text, what) in [("(0, 0, 0)", "a route is a list"), ("[(0, 0, 0), (1, 2)]", "point 2: a point is (x, y, z)"), ("[5]", "point 1: expected (x, y, z)")] {
            let e = Route::parse(text).unwrap_err();
            assert!(e.contains(what), "{text}: {e}");
        }
    }
}
