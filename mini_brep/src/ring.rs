//! Rings seen from above, as lines and arcs: does one cross itself, touch
//! another, or lie inside another? `Profile::validate` asks.

use crate::trim::P2;
use crate::{Corner, GEOMETRY_TOLERANCE, Ring, TOLERANCE, Vec3, cross2};
use std::f64::consts::TAU;

/// The circle of the arc a side follows from `a` to `b`: its centre and
/// radius. `bulge` is not 0; see [`Corner`].
pub(crate) fn arc_circle(a: Vec3, b: Vec3, bulge: f64) -> (Vec3, f64) {
    let (chord, middle) = (b - a, (a + b) * 0.5);
    let left = Vec3::new(-chord.y, chord.x, 0.0);
    let center = middle + left * ((1.0 - bulge * bulge) / (4.0 * bulge));
    (center, chord.length() * (1.0 + bulge * bulge) / (4.0 * bulge.abs()))
}

/// Twice the area inside corners, positive if they run counter-clockwise.
pub(crate) fn signed_area(corners: &[Corner]) -> f64 {
    let n = corners.len();
    (0..n)
        .map(|i| {
            let (Corner { point: a, bulge }, b) = (corners[i], corners[(i + 1) % n].point);
            let chord = a.x * b.y - b.x * a.y;
            if bulge == 0.0 {
                return chord;
            }
            // What lies between the arc and its chord.
            let (turn, radius) = (4.0 * bulge.atan(), arc_circle(a, b, bulge).1);
            chord + radius * radius * (turn - turn.sin())
        })
        .sum()
}

#[derive(Debug, Clone, Copy)]
struct Arc {
    center: P2,
    radius: f64,
    /// The angle it starts at, and how far it turns, positive counter-clockwise.
    from: f64,
    turn: f64,
}

/// One side of a ring, from `a` to `b`: straight unless it has an arc.
#[derive(Debug, Clone, Copy)]
struct Side {
    a: P2,
    b: P2,
    arc: Option<Arc>,
}

fn xy(p: Vec3) -> P2 {
    [p.x, p.y]
}

pub(crate) fn dist_2d(a: P2, b: P2) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Is `p` to the left of the line from `a` to `b`? A point on the line counts
/// as a little higher, and if that is still on the line, further right, so
/// that every side of a ring gets the same answer for it.
fn is_left(a: P2, b: P2, p: P2) -> bool {
    let c = cross2(a, b, p);
    if c != 0.0 {
        c > 0.0
    } else if a[0] != b[0] {
        b[0] > a[0]
    } else {
        b[1] < a[1]
    }
}

/// Do segments ab and cd cross or touch?
fn segments_touch(a: P2, b: P2, c: P2, d: P2) -> bool {
    let (d1, d2, d3, d4) = (cross2(c, d, a), cross2(c, d, b), cross2(a, b, c), cross2(a, b, d));
    if d1 * d2 < 0.0 && d3 * d4 < 0.0 {
        return true;
    }
    // p lies on segment qr.
    let on = |q: P2, r: P2, p: P2, side: f64| {
        side.abs() <= TOLERANCE
            && p[0] >= q[0].min(r[0]) - TOLERANCE && p[0] <= q[0].max(r[0]) + TOLERANCE
            && p[1] >= q[1].min(r[1]) - TOLERANCE && p[1] <= q[1].max(r[1]) + TOLERANCE
    };
    on(c, d, a, d1) || on(c, d, b, d2) || on(a, b, c, d3) || on(a, b, d, d4)
}

impl Side {
    /// Is `p` on it, ends included?
    fn has(&self, p: P2) -> bool {
        let Some(Arc { center, radius, from, turn }) = self.arc else {
            let ab = [self.b[0] - self.a[0], self.b[1] - self.a[1]];
            let along = (p[0] - self.a[0]) * ab[0] + (p[1] - self.a[1]) * ab[1];
            let t = (along / (ab[0] * ab[0] + ab[1] * ab[1])).clamp(0.0, 1.0);
            return dist_2d(p, [self.a[0] + t * ab[0], self.a[1] + t * ab[1]]) <= TOLERANCE;
        };
        if (dist_2d(p, center) - radius).abs() > TOLERANCE {
            return false;
        }
        let angle = (p[1] - center[1]).atan2(p[0] - center[0]);
        let gone = ((angle - from) * turn.signum()).rem_euclid(TAU);
        let slack = TOLERANCE / radius;
        gone <= turn.abs() + slack || gone >= TAU - slack
    }

    /// The whole lines or circles that two sides are parts of, at least one
    /// of them a circle, meet in two places that are mirror images of each
    /// other. This gives one such circle, the point halfway between the two
    /// places, and the direction from one to the other. None for two straight
    /// sides and for circles with the same centre.
    fn mirror(&self, other: &Side) -> Option<(Arc, P2, P2)> {
        let (c, line) = match (self.arc, other.arc) {
            (None, None) => return None,
            (Some(c), None) => (c, other),
            (None, Some(c)) => (c, self),
            (Some(c), Some(d)) => {
                let apart = dist_2d(c.center, d.center);
                if apart <= TOLERANCE {
                    return None;
                }
                let u = [(d.center[0] - c.center[0]) / apart, (d.center[1] - c.center[1]) / apart];
                // Circles that miss each other are nearest on the line
                // through their centres.
                let t = ((apart * apart + c.radius * c.radius - d.radius * d.radius) / (2.0 * apart)).clamp(-c.radius, c.radius);
                return Some((c, [c.center[0] + t * u[0], c.center[1] + t * u[1]], [-u[1], u[0]]));
            }
        };
        let length = dist_2d(line.a, line.b);
        let d = [(line.b[0] - line.a[0]) / length, (line.b[1] - line.a[1]) / length];
        let t = (c.center[0] - line.a[0]) * d[0] + (c.center[1] - line.a[1]) * d[1];
        Some((c, [line.a[0] + t * d[0], line.a[1] + t * d[1]], d))
    }

    /// Do two sides that are not neighbours cross or touch?
    fn touches(&self, other: &Side) -> bool {
        if self.arc.is_none() && other.arc.is_none() {
            return segments_touch(self.a, self.b, other.a, other.b);
        }
        let crossings = self.mirror(other).map(|(c, middle, along)| {
            let off = dist_2d(middle, c.center);
            let half = (c.radius * c.radius - off * off).max(0.0).sqrt();
            [-half, half].map(|h| [middle[0] + h * along[0], middle[1] + h * along[1]])
        });
        let ends = [self.a, self.b, other.a, other.b];
        ends.into_iter().chain(crossings.into_iter().flatten()).any(|p| self.has(p) && other.has(p))
    }

    /// Do two neighbours meet anywhere but at `shared`, the corners they
    /// have in common?
    fn crosses_neighbour(&self, other: &Side, shared: &[P2]) -> bool {
        // The mirror image of the corner is the only other place. Unlike a
        // square root, it stays exact where one side runs smoothly into the
        // next, as rounded corners do.
        let mirrored = |p: P2| {
            let (_, middle, along) = self.mirror(other)?;
            let by = 2.0 * ((middle[0] - p[0]) * along[0] + (middle[1] - p[1]) * along[1]);
            Some([p[0] + by * along[0], p[1] + by * along[1]])
        };
        let ends = [self.a, self.b, other.a, other.b];
        ends.into_iter()
            .chain(shared.iter().filter_map(|&p| mirrored(p)))
            .filter(|&p| shared.iter().all(|&s| dist_2d(p, s) > GEOMETRY_TOLERANCE))
            .any(|p| self.has(p) && other.has(p))
    }

    /// Does a ray from `p` to the right cross this side, counted so that an
    /// odd total means `p` is inside?
    fn flips(&self, p: P2) -> bool {
        let (a, b) = (self.a, self.b);
        let left = is_left(a, b, p);
        let chord = (a[1] > p[1]) != (b[1] > p[1]) && left == (b[1] > a[1]);
        // Between an arc and its chord the answer is the opposite. An arc
        // turning left bulges to the right of its chord.
        let beyond = self.arc.is_some_and(|c| {
            let whole = c.turn.abs() >= TAU;
            dist_2d(p, c.center) < c.radius && (whole || left != (c.turn > 0.0))
        });
        chord != beyond
    }
}

fn sides(ring: &Ring) -> Vec<Side> {
    let corners = match ring {
        Ring::Circle { center, radius } => {
            let start = [center.x + radius, center.y];
            let arc = Arc { center: xy(*center), radius: *radius, from: 0.0, turn: TAU };
            return vec![Side { a: start, b: start, arc: Some(arc) }];
        }
        r => r.corners().expect("not a circle"),
    };
    let n = corners.len();
    (0..n)
        .map(|i| {
            let (Corner { point, bulge }, next) = (corners[i], corners[(i + 1) % n].point);
            let arc = (bulge != 0.0).then(|| {
                let (c, radius) = arc_circle(point, next, bulge);
                Arc { center: xy(c), radius, from: (point.y - c.y).atan2(point.x - c.x), turn: 4.0 * bulge.atan() }
            });
            Side { a: xy(point), b: xy(next), arc }
        })
        .collect()
}

/// The least and greatest x and y on the ring, arcs included.
pub(crate) fn bounds(ring: &Ring) -> (P2, P2) {
    let mut ends = Vec::new();
    for s in sides(ring) {
        ends.push(s.a);
        // An arc may bulge past its ends, furthest straight along x or y.
        if let Some(Arc { center: [x, y], radius: r, .. }) = s.arc {
            ends.extend([[x + r, y], [x, y + r], [x - r, y], [x, y - r]].into_iter().filter(|&p| s.has(p)));
        }
    }
    ends.into_iter().fold(([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]), |(lo, hi), p| {
        ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])])
    })
}

pub(crate) fn crosses_itself(ring: &Ring) -> bool {
    let s = sides(ring);
    let n = s.len();
    (0..n).any(|i| {
        (i + 1..n).any(|j| {
            let shared = match (j == i + 1, (j + 1) % n == i) {
                (false, false) => return s[i].touches(&s[j]),
                (true, false) => vec![s[j].a],
                (false, true) => vec![s[i].a],
                (true, true) => vec![s[j].a, s[i].a], // only two sides
            };
            s[i].crosses_neighbour(&s[j], &shared)
        })
    })
}

fn touch(a: &[Side], b: &[Side]) -> bool {
    a.iter().any(|s| b.iter().any(|t| s.touches(t)))
}

/// Is `p`, which is not on the ring, inside it?
fn contains(ring: &[Side], p: P2) -> bool {
    ring.iter().filter(|s| s.flips(p)).count() % 2 == 1
}

/// Is `inner` strictly inside `outer`?
pub(crate) fn is_inside(outer: &Ring, inner: &Ring) -> bool {
    let (outer, inner) = (sides(outer), sides(inner));
    !touch(&outer, &inner) && contains(&outer, inner[0].a)
}

/// Are the regions inside `a` and `b` disjoint, without touching?
pub(crate) fn are_apart(a: &Ring, b: &Ring) -> bool {
    let (a, b) = (sides(a), sides(b));
    !touch(&a, &b) && !contains(&a, b[0].a) && !contains(&b, a[0].a)
}
