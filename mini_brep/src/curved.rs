//! Booleans of solids with curved faces.
//!
//! Method:
//! 1. Turn each solid into patches: flat ones bounded by arcs, curved ones
//!    that are whole (u, v) rectangles, and curved ones with any outline.
//! 2. Intersect the surfaces of each pair of patches (`meet`): lines, circles
//!    and ellipses where the curve is one, else a traced curve
//!    (`traced.rs`). Cut the patches along the curves. Where they are
//!    circles round a surface's axis or lines of its profile, as in most
//!    parts, a rectangle is cut into a (u, v) grid; otherwise the arcs are
//!    traced into new outlines (`trim.rs`).
//! 3. No cell crosses the other solid's boundary now, so one point of it
//!    tells whether it is inside, outside, or on a coincident face. Points
//!    are classified by exact ray casting.
//! 4. Keep the cells the operation asks for. Merge cells of one surface, sew
//!    equal arcs into edges, drop needless vertices, group shells, validate.
//!
//! Surfaces that touch, or very nearly, where both faces are is refused:
//! which way such a place should go depends on rounding. The exceptions are
//! flat, coaxial and parallel surfaces and crossing pipes of one radius.

use crate::parallel::par_map;
use crate::boolean::{BooleanError, BooleanOp};
use crate::traced::{Window, crossings};
use crate::trim::{
    Arc, Outline, P2, Place, Weld, as_rect, faces_on, inner_points, meridian_at, outward, parallel_at, pierce, place_among, steps, trace, unroll,
    without_seams,
};
use crate::{Brep, CoEdge, Curve, EdgeId, Loop, Surface, Vec3, VertexId, plane_x, segments_for};
use std::collections::{BTreeSet, HashMap};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

type Rect = [P2; 2];

/// Axes closer than this (the sine of their angle) count as parallel.
const PARALLEL: f64 = 1e-9;

// ───────────────────────────── Arcs ─────────────────────────────

/// +1 for an arc running counter-clockwise round `n`, −1 clockwise, 0 for a
/// curve without an axis.
fn turning(a: &Arc, n: Vec3) -> f64 {
    match a.curve {
        Curve::Line { .. } | Curve::Traced(_) => 0.0,
        Curve::Circle { axis, .. } | Curve::Ellipse { axis, .. } => axis.dot(n).signum() * if a.forward { 1.0 } else { -1.0 },
    }
}

/// The area a closed chain of arcs encloses, positive when it runs
/// counter-clockwise round `n`.
fn signed_area(arcs: &[Arc], n: Vec3) -> f64 {
    let Some(first) = arcs.first() else { return 0.0 };
    let base = first.point(0.0);
    arcs.iter()
        .map(|a| {
            let (s, e) = (a.point(0.0) - base, a.point(1.0) - base);
            let round = |center: Vec3, xy: f64| 0.5 * (n.dot((center - base).cross(e - s)) + xy * (a.t1 - a.t0) * turning(a, n));
            match a.curve {
                Curve::Line { .. } => 0.5 * n.dot(s.cross(e)),
                Curve::Circle { center, radius, .. } => round(center, radius * radius),
                Curve::Ellipse { center, x_radius, y_radius, .. } => round(center, x_radius * y_radius),
                // Only the sign and rough size are used.
                Curve::Traced(_) => {
                    let points: Vec<Vec3> = steps(&a.curve, a.t0, a.t1).iter().map(|&t| a.curve.point_at(t) - base).collect();
                    let sum: f64 = points.windows(2).map(|w| 0.5 * n.dot(w[0].cross(w[1]))).sum();
                    if a.forward { sum } else { -sum }
                }
            }
        })
        .sum()
}

/// Where `p` lies relative to the region the arcs bound, all in one plane.
fn place_in_arcs<'a>(arcs: impl Iterator<Item = &'a Arc> + Clone, n: Vec3, p: Vec3, tol: f64) -> Place {
    if !arcs.clone().all(Arc::is_simple) {
        return place_among(arcs, &|_| n, p, tol);
    }
    let mut angle = 0.0;
    for a in arcs {
        if a.distance(p) <= tol {
            return Place::Boundary;
        }
        let pieces = match a.curve {
            Curve::Line { .. } => 1,
            _ => ((a.t1 - a.t0) / 2.0).ceil().max(1.0) as usize,
        };
        for k in 0..pieces {
            let (s, e) = (a.point(k as f64 / pieces as f64), a.point((k + 1) as f64 / pieces as f64));
            // The angle the chord covers seen from p: negative when p is to
            // the right of it.
            let (side, ahead) = (n.dot((s - p).cross(e - p)), (s - p).dot(e - p));
            angle += match a.curve {
                // Between chord and arc, the arc covers a full turn more. On
                // the chord it covers half a turn, whatever sign rounding
                // gives `side`.
                Curve::Circle { center, radius, .. } if (p - center).length() < radius => {
                    let turning = turning(a, n);
                    match turning * side {
                        x if x < 0.0 => side.atan2(ahead) + turning * TAU,
                        0.0 if ahead < 0.0 => turning * PI,
                        _ => side.atan2(ahead),
                    }
                }
                _ => side.atan2(ahead),
            };
        }
    }
    if (angle / TAU).round() != 0.0 { Place::In } else { Place::Out }
}

// ──────────────────────────── Patches ───────────────────────────

#[derive(Debug, Clone)]
pub(crate) enum Patch {
    /// `normal` points out of the solid; the loops run counter-clockwise
    /// round it, holes clockwise.
    Flat { origin: Vec3, normal: Vec3, loops: Vec<Vec<Arc>> },
    Curved { surface: Surface, sense: bool, rect: Rect },
    /// A curved patch with any outline, like a flat one's. The loops include
    /// seams; `edges` are the arcs that are not.
    Trimmed { surface: Surface, sense: bool, loops: Outline, edges: Vec<Arc> },
}

/// Where x lies in lo..hi, an angle if `turns`.
fn place_in_range(x: f64, lo: f64, hi: f64, turns: bool, eps: f64) -> Place {
    if turns && hi - lo > TAU - eps {
        return Place::In;
    }
    let x = if turns { lo - eps + (x - lo + eps).rem_euclid(TAU) } else { x };
    if (x - lo).abs() <= eps || (x - hi).abs() <= eps {
        Place::Boundary
    } else if x > lo && x < hi {
        Place::In
    } else {
        Place::Out
    }
}

impl Patch {
    fn surface(&self) -> Surface {
        match self {
            Patch::Flat { origin, normal, .. } => Surface::Plane { origin: *origin, normal: *normal },
            Patch::Curved { surface, .. } | Patch::Trimmed { surface, .. } => surface.clone(),
        }
    }

    fn trimmed(surface: Surface, sense: bool, loops: Outline, tol: f64) -> Patch {
        let edges = without_seams(&loops.concat(), tol);
        Patch::Trimmed { surface, sense, loops, edges }
    }

    fn is_trimmed(&self) -> bool {
        matches!(self, Patch::Trimmed { .. })
    }

    /// The arcs round it, without seams.
    fn edges(&self, tol: f64) -> Vec<Arc> {
        match self {
            Patch::Flat { loops, .. } => loops.concat(),
            Patch::Curved { surface, sense, rect } => without_seams(&rect_sides(surface, *sense, *rect, tol), tol),
            Patch::Trimmed { edges, .. } => edges.clone(),
        }
    }

    /// Bounds in (u, v).
    fn window(&self) -> Window {
        let points: Vec<P2> = match self {
            Patch::Flat { .. } => {
                let s = self.surface();
                self.samples().into_iter().map(|p| s.uv_of(p)).collect()
            }
            Patch::Curved { rect, .. } => rect.to_vec(),
            Patch::Trimmed { surface, sense, loops, .. } => {
                loops.iter().filter_map(|lp| unroll(surface, *sense, lp)).next().into_iter().flatten().flat_map(|c| c.uv).collect()
            }
        };
        let end = |k: usize, f: fn(f64, f64) -> f64, from: f64| points.iter().map(|p| p[k]).fold(from, f);
        let (low, high) = (f64::INFINITY, f64::NEG_INFINITY);
        Window::around(self.surface(), [end(0, f64::min, low), end(1, f64::min, low)], [end(0, f64::max, high), end(1, f64::max, high)])
    }

    /// Where `p`, a point of the patch's surface, lies relative to the patch.
    pub(crate) fn place(&self, p: Vec3, tol: f64) -> Place {
        match self {
            // Round a torus that reaches its axis, curves such as the circles
            // of its profile go on past the axis, where they leave it.
            Patch::Curved { surface, .. } | Patch::Trimmed { surface, .. } if surface.reaches_axis() && surface.distance(p) > 10.0 * tol => Place::Out,
            Patch::Flat { normal, loops, .. } => place_in_arcs(loops.iter().flatten(), *normal, p, tol),
            Patch::Trimmed { surface, sense, edges, .. } => place_among(edges.iter(), &outward(surface, *sense), p, tol),
            Patch::Curved { surface, rect: [lo, hi], .. } => {
                let [u, v] = surface.uv_of(p);
                let rho = surface.profile(v).0.abs();
                let along_v = place_in_range(v, lo[1], hi[1], surface.turns()[1], tol / surface.v_scale());
                let full = hi[0] - lo[0] > TAU - 1e-9;
                if rho <= tol {
                    // A pole or tip: inside a patch that goes all the way round.
                    return match along_v {
                        Place::Out => Place::Out,
                        _ if full => Place::In,
                        _ => Place::Boundary,
                    };
                }
                match (place_in_range(u, lo[0], hi[0], true, tol / rho), along_v) {
                    (Place::Out, _) | (_, Place::Out) => Place::Out,
                    (Place::In, Place::In) => Place::In,
                    _ => Place::Boundary,
                }
            }
        }
    }

    /// The unit normal out of the solid at `p`.
    fn outward(&self, p: Vec3) -> Vec3 {
        match self {
            Patch::Flat { normal, .. } => *normal,
            Patch::Curved { surface, sense, .. } | Patch::Trimmed { surface, sense, .. } => {
                let n = surface.normal_at(p);
                if *sense { n } else { -n }
            }
        }
    }

    /// Points spread over a curved patch, or along a flat one's boundary.
    fn samples(&self) -> Vec<Vec3> {
        match self {
            Patch::Flat { loops, .. } => loops
                .iter()
                .flatten()
                .flat_map(|a| {
                    let n = match a.curve {
                        Curve::Line { .. } => 1,
                        Curve::Traced(_) => steps(&a.curve, a.t0, a.t1).len(),
                        _ => segments_for(a.t1 - a.t0),
                    };
                    (0..n).map(move |k| a.point(k as f64 / n as f64))
                })
                .collect(),
            Patch::Trimmed { surface, sense, .. } => {
                let w = self.window();
                Patch::Curved { surface: surface.clone(), sense: *sense, rect: [w.lo, w.hi] }.samples()
            }
            Patch::Curved { surface, rect: [lo, hi], .. } => {
                let nu = segments_for(hi[0] - lo[0]);
                let round = matches!(surface, Surface::Sphere { .. } | Surface::Torus { .. });
                let nv = if round { segments_for(hi[1] - lo[1]) } else { 8 };
                let at = |k: usize, i: usize, n: usize| lo[k] + (hi[k] - lo[k]) * i as f64 / n as f64;
                (0..=nu).flat_map(|i| (0..=nv).map(move |j| (i, j))).map(|(i, j)| surface.point_at(at(0, i, nu), at(1, j, nv))).collect()
            }
        }
    }
}

/// The lines, circles and ellipses in which two surfaces cross; empty if they
/// do not, or in something else.
pub(crate) fn curves_where(a: &Surface, b: &Surface, tol: f64) -> Vec<Curve> {
    if let Meet::Cross(curves, _) = meet(a, b, tol) { curves } else { Vec::new() }
}

/// The patches that arcs, each with the region to its left, bound on a
/// surface; the whole of a ball or ring if there are none. None if the arcs do
/// not close.
pub(crate) fn wall_patches(s: &Surface, sense: bool, arcs: &[Arc], tol: f64) -> Option<Vec<Patch>> {
    if arcs.is_empty() {
        let rect = match s {
            Surface::Sphere { .. } => [[0.0, -FRAC_PI_2], [TAU, FRAC_PI_2]],
            Surface::Torus { .. } => [[0.0; 2], [TAU; 2]],
            _ => return None,
        };
        return Some(vec![Patch::Curved { surface: s.clone(), sense, rect }]);
    }
    let (surface, faces) = faces_on(s, sense, arcs, tol)?;
    let patch = |loops: Outline| match surface {
        Surface::Plane { origin, normal } => Patch::Flat { origin, normal: if sense { normal } else { -normal }, loops },
        _ => Patch::trimmed(surface.clone(), sense, loops, tol),
    };
    Some(faces.into_iter().map(patch).collect())
}

pub(crate) fn patches(b: &Brep) -> Vec<Patch> {
    b.faces
        .iter()
        .map(|f| {
            let loops = || std::iter::once(&f.outer).chain(&f.holes).map(|lp| b.arcs(lp)).collect();
            match (&f.surface, f.uv_rect) {
                (&Surface::Plane { origin, normal }, _) => {
                    Patch::Flat { origin, normal: if f.sense { normal } else { -normal }, loops: loops() }
                }
                (s, Some(rect)) => Patch::Curved { surface: s.clone(), sense: f.sense, rect },
                (s, None) => Patch::trimmed(s.clone(), f.sense, loops(), crate::TOLERANCE),
            }
        })
        .collect()
}

/// An axis-aligned box that a patch lies in for certain.
#[derive(Debug, Clone, Copy)]
struct Extent {
    lo: [f64; 3],
    hi: [f64; 3],
    /// How far it reaches beyond the patch's samples.
    slack: f64,
}

impl Extent {
    fn around(samples: &[Vec3], tol: f64) -> Extent {
        let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        for q in samples {
            for (k, x) in [q.x, q.y, q.z].into_iter().enumerate() {
                lo[k] = lo[k].min(x);
                hi[k] = hi[k].max(x);
            }
        }
        // Samples fall short of a bulge by a part in a thousand.
        let slack = 0.01 * (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f64::max) + tol;
        Extent { lo: lo.map(|x| x - slack), hi: hi.map(|x| x + slack), slack }
    }

    fn meets(&self, other: &Extent) -> bool {
        (0..3).all(|k| self.lo[k] <= other.hi[k] && other.lo[k] <= self.hi[k])
    }

    /// The box two that meet have in common.
    fn common(&self, other: &Extent) -> Extent {
        Extent {
            lo: [0, 1, 2].map(|k| self.lo[k].max(other.lo[k])),
            hi: [0, 1, 2].map(|k| self.hi[k].min(other.hi[k])),
            slack: self.slack.max(other.slack),
        }
    }

    /// Whether a whole curve might pass through the box. Never no to one that
    /// does; may say yes to one that only comes close.
    fn may_hold(&self, c: &Curve) -> bool {
        let corner = |x: [f64; 3]| Vec3::new(x[0], x[1], x[2]);
        let (lo, hi) = (corner(self.lo), corner(self.hi));
        let (middle, radius) = ((lo + hi) * 0.5, (hi - lo).length() / 2.0);
        let fast = match *c {
            Curve::Line { .. } => 1.0,
            Curve::Circle { radius, .. } => radius,
            Curve::Ellipse { x_radius, y_radius, .. } => x_radius.max(y_radius),
            Curve::Traced(_) => return true,
        };
        // A line is in the ball round the box only this near its closest point.
        let mut stretches = match c.period() {
            Some(turn) => (0..8).map(|k| (turn * k as f64 / 8.0, turn * (k + 1) as f64 / 8.0)).collect(),
            None => {
                let t = c.param_of(middle);
                vec![(t - radius, t + radius)]
            }
        };
        let gap = |p: Vec3| {
            let out = |x: f64, lo: f64, hi: f64| (lo - x).max(x - hi).max(0.0);
            Vec3::new(out(p.x, lo.x, hi.x), out(p.y, lo.y, hi.y), out(p.z, lo.z, hi.z)).length()
        };
        while let Some((t0, t1)) = stretches.pop() {
            let (m, reach) = ((t0 + t1) / 2.0, fast * (t1 - t0) / 2.0);
            match gap(c.point_at(m)) {
                g if g > reach => {}
                // Through it, or so close that it makes no difference.
                g if g == 0.0 || reach < 1e-3 * radius => return true,
                _ => stretches.extend([(t0, m), (m, t1)]),
            }
        }
        false
    }
}

/// Whether two patches with the given extents might touch. May say yes to
/// patches that only come close, never no to patches that meet.
fn may_meet(a: &Patch, b: &Patch, ea: &Extent, eb: &Extent) -> bool {
    if !ea.meets(eb) {
        return false;
    }
    let (pa, pb) = (a.samples(), b.samples());
    // A curved patch that stays on one side of the other's surface. Between
    // samples the distance changes by no more than the way to the nearest.
    let one_side = |x: &Patch, samples: &[Vec3], slack: f64, other: &Patch| {
        let (Patch::Curved { surface, .. } | Patch::Trimmed { surface, .. }) = x else { return false };
        let w = x.window();
        let wide = [w.lo[1], w.hi[1], 0.0].map(|v| surface.profile(v).0).into_iter().fold(0.0, f64::max);
        let steep = if let Surface::Cone { semi_angle, .. } = surface { 1.0 / semi_angle.cos() } else { surface.v_scale() };
        let rows = if matches!(surface, Surface::Sphere { .. } | Surface::Torus { .. }) { segments_for(w.hi[1] - w.lo[1]) } else { 8 };
        let half_cell = (wide * (w.hi[0] - w.lo[0]) / segments_for(w.hi[0] - w.lo[0]) as f64).hypot(steep * (w.hi[1] - w.lo[1]) / rows as f64) / 2.0;
        let (s, clear) = (other.surface(), slack + half_cell);
        samples.iter().all(|&p| s.signed_distance(p) > clear) || samples.iter().all(|&p| s.signed_distance(p) < -clear)
    };
    !one_side(a, &pa, ea.slack, b) && !one_side(b, &pb, eb.slack, a)
}

// ─────────────────────── Surface intersection ───────────────────

#[derive(Debug, Clone)]
enum Meet {
    Apart,
    Same,
    /// They cross along these curves, which cross each other at the points.
    Cross(Vec<Curve>, Vec<Vec3>),
    /// They touch along a curve without crossing.
    Touch(Curve),
    TouchAt(Vec3),
    /// They may meet in something other than lines, circles and ellipses.
    Other,
}

fn parallel(a: Vec3, b: Vec3) -> bool {
    a.cross(b).length() < PARALLEL
}

fn circle(center: Vec3, axis: Vec3, radius: f64) -> Curve {
    Curve::Circle { center, axis, ref_dir: plane_x(axis), radius }
}

fn cross(curves: Vec<Curve>) -> Meet {
    Meet::Cross(curves, vec![])
}

#[derive(Debug, Clone, Copy)]
enum Flat2 {
    Line { p: P2, d: P2 },
    Circle { c: P2, r: f64 },
}

enum Meet2 {
    Same,
    /// The points, and whether the curves only touch there.
    At(Vec<P2>, bool),
}

/// Where two lines or circles in a plane meet.
fn meet_2d(a: Flat2, b: Flat2, tol: f64) -> Meet2 {
    let cross = |a: P2, b: P2| a[0] * b[1] - a[1] * b[0];
    let sub = |a: P2, b: P2| [a[0] - b[0], a[1] - b[1]];
    let along = |p: P2, d: P2, t: f64| [p[0] + d[0] * t, p[1] + d[1] * t];
    match (a, b) {
        (Flat2::Line { p, d }, Flat2::Line { p: q, d: e }) => {
            let den = cross(d, e);
            if den.abs() < PARALLEL {
                return if cross(d, sub(q, p)).abs() <= tol { Meet2::Same } else { Meet2::At(vec![], false) };
            }
            Meet2::At(vec![along(p, d, cross(sub(q, p), e) / den)], false)
        }
        (Flat2::Line { p, d }, Flat2::Circle { c, r }) | (Flat2::Circle { c, r }, Flat2::Line { p, d }) => {
            let w = sub(c, p);
            let (t, dist) = (w[0] * d[0] + w[1] * d[1], cross(d, w).abs());
            if dist > r + tol {
                Meet2::At(vec![], false)
            } else if dist > r - tol {
                Meet2::At(vec![along(p, d, t)], true)
            } else {
                let half = (r * r - dist * dist).sqrt();
                Meet2::At(vec![along(p, d, t - half), along(p, d, t + half)], false)
            }
        }
        (Flat2::Circle { c, r }, Flat2::Circle { c: e, r: s }) => {
            let w = sub(e, c);
            let dist = w[0].hypot(w[1]);
            if dist <= tol {
                return if (r - s).abs() <= tol { Meet2::Same } else { Meet2::At(vec![], false) };
            }
            let d = [w[0] / dist, w[1] / dist];
            if dist > r + s + tol || dist < (r - s).abs() - tol {
                Meet2::At(vec![], false)
            } else if dist > r + s - tol {
                Meet2::At(vec![along(c, d, r)], true)
            } else if dist < (r - s).abs() + tol {
                Meet2::At(vec![along(c, d, if r > s { r } else { -r })], true)
            } else {
                let t = (dist * dist + r * r - s * s) / (2.0 * dist);
                let half = (r * r - t * t).max(0.0).sqrt();
                let m = along(c, d, t);
                Meet2::At(vec![along(m, [-d[1], d[0]], half), along(m, [-d[1], d[0]], -half)], false)
            }
        }
    }
}

/// A surface's profile in the half-plane (ρ, h) of the axis `o`, `a`.
fn profile_2d(s: &Surface, o: Vec3, a: Vec3) -> Flat2 {
    let (so, sa, _) = s.revolution().expect("curved");
    let (h0, up) = ((so - o).dot(a), sa.dot(a).signum());
    match *s {
        Surface::Cylinder { radius, .. } => Flat2::Line { p: [radius, h0], d: [0.0, 1.0] },
        Surface::Cone { radius, semi_angle, .. } => Flat2::Line { p: [radius, h0], d: [semi_angle.sin(), up * semi_angle.cos()] },
        Surface::Sphere { radius, .. } => Flat2::Circle { c: [0.0, h0], r: radius },
        Surface::Torus { major_radius, minor_radius, .. } => Flat2::Circle { c: [major_radius, h0], r: minor_radius },
        Surface::Plane { .. } => unreachable!("curved"),
    }
}

/// Where two whole surfaces meet.
fn meet(s: &Surface, t: &Surface, tol: f64) -> Meet {
    use Surface::*;
    match (s, t) {
        (&Plane { origin: p, normal: n }, &Plane { origin: q, normal: m }) => {
            if parallel(n, m) {
                return if (q - p).dot(n).abs() <= tol { Meet::Same } else { Meet::Apart };
            }
            let d = n.cross(m);
            let (a, b) = (n.dot(p), m.dot(q));
            let origin = (m.cross(d) * a + d.cross(n) * b) * (1.0 / d.dot(d));
            cross(vec![Curve::Line { origin, dir: d.normalize() }])
        }
        (Plane { .. }, _) => plane_meet(s, t, tol),
        (_, Plane { .. }) => plane_meet(t, s, tol),
        (&Sphere { center: c, radius: r, .. }, &Sphere { center: d, radius: q, .. }) => {
            let w = d - c;
            let dist = w.length();
            if dist <= tol {
                return if (r - q).abs() <= tol { Meet::Same } else { Meet::Apart };
            }
            let n = w * (1.0 / dist);
            match meet_2d(Flat2::Circle { c: [0.0, 0.0], r }, Flat2::Circle { c: [dist, 0.0], r: q }, tol) {
                Meet2::At(p, _) if p.is_empty() => Meet::Apart,
                Meet2::At(p, true) => Meet::TouchAt(c + n * p[0][0]),
                Meet2::At(p, false) => cross(vec![circle(c + n * p[0][0], n, p[0][1].abs())]),
                Meet2::Same => unreachable!("centres differ"),
            }
        }
        _ => {
            // Two surfaces of revolution. A sphere takes any axis.
            let (s, t) = if matches!(s, Sphere { .. }) { (t, s) } else { (s, t) };
            let ((o, a, _), (q, b, _)) = (s.revolution().expect("curved"), t.revolution().expect("curved"));
            let off = (q - o) - a * (q - o).dot(a);
            let same_way = matches!(t, Sphere { .. }) || parallel(a, b);
            if same_way && off.length() <= tol {
                return match meet_2d(profile_2d(s, o, a), profile_2d(t, o, a), tol) {
                    Meet2::Same => Meet::Same,
                    Meet2::At(points, touch) => {
                        let mut c: Vec<Curve> =
                            points.iter().filter(|p| p[0] > tol).map(|p| circle(o + a * p[1], a, p[0])).collect();
                        match (c.len(), touch) {
                            (0, _) => Meet::Apart,
                            (_, true) => Meet::Touch(c.remove(0)),
                            _ => cross(c),
                        }
                    }
                };
            }
            if let (&Cylinder { radius: r, .. }, &Cylinder { radius: p, .. }, true) = (s, t, same_way) {
                let x = off.normalize();
                let y = a.cross(x);
                let line = |p: P2| Curve::Line { origin: o + x * p[0] + y * p[1], dir: a };
                return match meet_2d(Flat2::Circle { c: [0.0, 0.0], r }, Flat2::Circle { c: [off.length(), 0.0], r: p }, tol) {
                    Meet2::At(p, _) if p.is_empty() => Meet::Apart,
                    Meet2::At(p, true) => Meet::Touch(line(p[0])),
                    Meet2::At(p, false) => cross(p.into_iter().map(line).collect()),
                    Meet2::Same => unreachable!("axes differ"),
                };
            }
            if let (&Cylinder { radius: r, .. }, &Cylinder { radius: p, .. }) = (s, t)
                && (r - p).abs() <= tol
            {
                // Crossing pipes of one radius meet in two ellipses, in the
                // planes halfway between their axes.
                let square = a.cross(b).normalize();
                if (q - o).dot(square).abs() <= tol {
                    let w = b.cross(square);
                    let middle = o + a * ((q - o).dot(w) / a.dot(w));
                    let half = |n: Vec3| plane_meet(&Plane { origin: middle, normal: n.normalize() }, s, tol);
                    if let (Meet::Cross(mut c, _), Meet::Cross(d, _)) = (half(a - b), half(a + b)) {
                        c.extend(d);
                        return Meet::Cross(c, vec![middle + square * r, middle - square * r]);
                    }
                }
            }
            Meet::Other
        }
    }
}

fn plane_meet(plane: &Surface, t: &Surface, tol: f64) -> Meet {
    let Surface::Plane { origin: p, normal: n } = *plane else { unreachable!() };
    let (o, a, x) = t.revolution().expect("curved");
    // Signed distance from the plane to the surface's origin.
    let d = (o - p).dot(n);
    if let Surface::Sphere { radius, .. } = *t {
        return if d.abs() > radius + tol {
            Meet::Apart
        } else if d.abs() > radius - tol {
            Meet::TouchAt(o - n * d)
        } else {
            cross(vec![circle(o - n * d, n, (radius * radius - d * d).sqrt())])
        };
    }
    if parallel(n, a) {
        // Square to the axis, at height h: circles.
        let h = -d * n.dot(a).signum();
        let at = |rho: f64| Curve::Circle { center: o + a * h, axis: a, ref_dir: x, radius: rho };
        return match *t {
            Surface::Torus { major_radius, minor_radius, .. } => {
                if h.abs() > minor_radius + tol {
                    Meet::Apart
                } else if h.abs() > minor_radius - tol {
                    if major_radius > tol { Meet::Touch(at(major_radius)) } else { Meet::Apart }
                } else {
                    let half = (minor_radius * minor_radius - h * h).sqrt();
                    let circles: Vec<Curve> = [major_radius - half, major_radius + half].into_iter().filter(|&rho| rho > tol).map(at).collect();
                    if circles.is_empty() { Meet::Apart } else { cross(circles) }
                }
            }
            _ => {
                let rho = t.profile(h).0;
                if rho > tol { cross(vec![at(rho)]) } else { Meet::Apart }
            }
        };
    }
    if n.dot(a).abs() < PARALLEL {
        let side = n.cross(a).normalize();
        if d.abs() <= tol {
            // Through the axis: two profiles, opposite each other.
            let u = side.dot(a.cross(x)).atan2(side.dot(x));
            return cross(vec![meridian_at(t, u).0, meridian_at(t, u + PI).0]);
        }
        if let Surface::Cylinder { radius, .. } = *t {
            let foot = o - n * d;
            return if d.abs() > radius + tol {
                Meet::Apart
            } else if d.abs() > radius - tol {
                Meet::Touch(Curve::Line { origin: foot, dir: a })
            } else {
                let half = (radius * radius - d * d).sqrt();
                cross([-half, half].map(|s| Curve::Line { origin: foot + side * s, dir: a }).to_vec())
            };
        }
    }
    let (r, k) = match *t {
        Surface::Cylinder { radius, .. } => (radius, 0.0),
        Surface::Cone { radius, semi_angle, .. } => (radius, semi_angle.tan()),
        _ => return Meet::Other,
    };
    // In the half-planes through the axis and the plane's normal, which is
    // (nw, na) there, the surface is the two lines x = ±(r + k·h).
    let na = n.dot(a);
    let w = (n - a * na).normalize();
    let nw = n.dot(w);
    if k != 0.0 {
        let tip = o - a * (r / k);
        if (tip - p).dot(n).abs() <= tol {
            // The profile lines that lie in the plane.
            let c = -na / (nw * k);
            let u0 = w.dot(a.cross(x)).atan2(w.dot(x));
            return if c.abs() > 1.0 + 1e-9 {
                Meet::Apart
            } else if c.abs() > 1.0 - 1e-9 {
                Meet::Other
            } else {
                Meet::Cross([c.acos(), -c.acos()].map(|by| meridian_at(t, u0 + by).0).to_vec(), vec![tip])
            };
        }
    }
    let (low, high) = (na - nw * k, na + nw * k);
    if low * high <= 0.0 {
        return Meet::Other;
    }
    let end = |sign: f64| {
        let h = -(d + sign * nw * r) / (na + sign * nw * k);
        (sign * (r + k * h), h)
    };
    let ((x0, h0), (x1, h1)) = (end(-1.0), end(1.0));
    let (xm, hm) = ((x0 + x1) / 2.0, (h0 + h1) / 2.0);
    let long = w * (x1 - x0) + a * (h1 - h0);
    let (x_radius, y_radius) = (long.length() / 2.0, ((r + k * hm).powi(2) - xm * xm).max(0.0).sqrt());
    // Each end on its own side of the axis, or it is on the mirror cone. A
    // very long ellipse is better traced.
    if x0 >= 0.0 || x1 <= 0.0 || y_radius < 0.01 * x_radius {
        return Meet::Other;
    }
    cross(vec![Curve::Ellipse { center: o + w * xm + a * hm, axis: n, ref_dir: long.normalize(), x_radius, y_radius }])
}

/// Where two patches' surfaces meet, near both patches.
fn meet_patches(f: &Patch, g: &Patch, ef: &Extent, eg: &Extent, size: f64, tol: f64) -> Result<Meet, BooleanError> {
    // Surfaces go on for ever and nearly always cross somewhere. Left in, a
    // crossing far from both patches would have each of them cut for nothing.
    if !ef.meets(eg) {
        return Ok(Meet::Apart);
    }
    match meet(&f.surface(), &g.surface(), tol) {
        Meet::Other => {}
        Meet::Cross(mut curves, points) => {
            let common = ef.common(eg);
            curves.retain(|c| common.may_hold(c));
            // Looking closer is worth it only for an outline that is slow to cut.
            let slow = f.is_trimmed() || g.is_trimmed();
            let apart = curves.is_empty() || (slow && !may_meet(f, g, ef, eg));
            return Ok(if apart { Meet::Apart } else { Meet::Cross(curves, points) });
        }
        known => return Ok(known),
    }
    if !may_meet(f, g, ef, eg) {
        return Ok(Meet::Apart);
    }
    let (wf, wg) = (f.window(), g.window());
    let (first, second) = if matches!(f, Patch::Flat { .. }) { (&wg, &wf) } else { (&wf, &wg) };
    let matters = |p: Vec3| f.place(p, 1e-4 * size) != Place::Out && g.place(p, 1e-4 * size) != Place::Out;
    match crossings(first, second, &matters, size, tol) {
        Ok(curves) if curves.is_empty() => Ok(Meet::Apart),
        Ok(curves) => Ok(cross(curves)),
        Err(p) => Err(BooleanError::Unsupported(format!(
            "{} and {} touch, or very nearly, near ({:.4}, {:.4}, {:.4}); move or resize one a little",
            kind(f),
            kind(g),
            p.x,
            p.y,
            p.z
        ))),
    }
}

/// The (u, v) grid lines of a curved surface that a curve on it follows:
/// values of u, or one of v. None if it follows neither.
fn grid_line(s: &Surface, c: &Curve, tol: f64) -> Option<(Vec<f64>, Option<f64>)> {
    let on = |p: Vec3| {
        let uv = s.uv_of(p);
        (s.distance(p) <= 10.0 * tol && s.profile(uv[1]).0 > 10.0 * tol).then_some(uv)
    };
    let same = |x: f64, y: f64| ((x - y) / TAU - ((x - y) / TAU).round()).abs() * TAU < 1e-7;
    match *c {
        // A line on a curved surface is one of its profile.
        Curve::Line { .. } => {
            let (o, ..) = s.revolution()?;
            let t = c.param_of(o);
            [0.0, 1.0, -1.0, 10.0, -10.0, 100.0, -100.0].iter().find_map(|d| on(c.point_at(t + d))).map(|uv| (vec![uv[0]], None))
        }
        Curve::Circle { .. } => {
            let uv: Vec<P2> = (0..12).filter_map(|k| on(c.point_at(0.1234 + k as f64 * TAU / 12.0))).collect();
            let first = *uv.first()?;
            if uv.iter().all(|q| same(q[1], first[1])) {
                return Some((vec![], Some(first[1])));
            }
            let mut us = vec![first[0]];
            for q in &uv {
                if !us.iter().any(|&u| same(u, q[0])) {
                    us.push(q[0]);
                }
            }
            (us.len() <= 2).then_some((us, None))
        }
        _ => None,
    }
}

// ───────────────────────── Point in solid ───────────────────────

/// Roots of a polynomial (coefficients from the constant up) in lo..hi where
/// it changes sign: between the roots of its derivative it is monotonic.
fn roots(c: &[f64], lo: f64, hi: f64) -> Vec<f64> {
    let f = |t: f64| c.iter().rev().fold(0.0, |s, x| s * t + x);
    if c.len() < 2 {
        return vec![];
    }
    let mut stops = vec![lo];
    if c.len() > 2 {
        let slope: Vec<f64> = c.iter().enumerate().skip(1).map(|(k, x)| k as f64 * x).collect();
        stops.extend(roots(&slope, lo, hi));
    }
    stops.push(hi);
    stops
        .windows(2)
        .filter_map(|w| {
            let (mut a, mut b) = (w[0], w[1]);
            let rising = f(b) > 0.0;
            if (f(a) > 0.0) == rising {
                return None;
            }
            for _ in 0..200 {
                let m = 0.5 * (a + b);
                if m <= a || m >= b {
                    break;
                }
                if (f(m) > 0.0) == rising { b = m } else { a = m }
            }
            Some(0.5 * (a + b))
        })
        .collect()
}

/// Where the ray p + t·d, t in lo..hi, crosses a whole surface.
fn ray_hits(s: &Surface, p: Vec3, d: Vec3, lo: f64, hi: f64) -> Vec<f64> {
    let Some((o, a, _)) = s.revolution() else {
        let Surface::Plane { origin, normal } = *s else { unreachable!() };
        let t = (origin - p).dot(normal) / d.dot(normal);
        return if t > lo && t < hi { vec![t] } else { vec![] };
    };
    let w = p - o;
    // h = h0 + h1·t is the height along the axis; `sq` is |p + t·d − o|².
    let (h0, h1) = (w.dot(a), d.dot(a));
    let sq = [w.dot(w), 2.0 * w.dot(d), d.dot(d)];
    let rho2 = [sq[0] - h0 * h0, sq[1] - 2.0 * h0 * h1, sq[2] - h1 * h1];
    match *s {
        Surface::Cylinder { radius, .. } => roots(&[rho2[0] - radius * radius, rho2[1], rho2[2]], lo, hi),
        Surface::Cone { radius, semi_angle, .. } => {
            let k = semi_angle.tan();
            let (r0, r1) = (radius + h0 * k, h1 * k);
            let mut t = roots(&[rho2[0] - r0 * r0, rho2[1] - 2.0 * r0 * r1, rho2[2] - r1 * r1], lo, hi);
            t.retain(|t| r0 + r1 * t > 0.0); // not the cone's mirror image
            t
        }
        Surface::Sphere { radius, .. } => roots(&[sq[0] - radius * radius, sq[1], sq[2]], lo, hi),
        Surface::Torus { major_radius: big, minor_radius: r, .. } => {
            // (|q|² + R² − r²)² = 4 R² ρ²
            let m = [sq[0] + big * big - r * r, sq[1], sq[2]];
            let f = 4.0 * big * big;
            let mut t = roots(
                &[
                    m[0] * m[0] - f * rho2[0],
                    2.0 * m[0] * m[1] - f * rho2[1],
                    m[1] * m[1] + 2.0 * m[0] * m[2] - f * rho2[2],
                    2.0 * m[1] * m[2],
                    m[2] * m[2],
                ],
                lo,
                hi,
            );
            // Squaring adds the tube's other side of the axis: ρ < 0.
            t.retain(|t| (m[0] + (m[1] + m[2] * t) * t) * big > 0.0);
            t
        }
        Surface::Plane { .. } => unreachable!(),
    }
}

/// Whether `p`, which is not on the solid's surface, is inside it. None if
/// every ray tried passes too close to an edge to tell.
fn inside(solid: &[Patch], p: Vec3, size: f64, tol: f64) -> Option<bool> {
    'ray: for k in 0..24 {
        // Directions spread over a sphere by the golden angle.
        let z = 1.0 - (2.0 * k as f64 + 1.0) / 24.0;
        let (r, phi) = ((1.0 - z * z).sqrt(), 2.399_963_229_728_653 * k as f64 + 0.3);
        let d = Vec3::new(r * phi.cos(), r * phi.sin(), z);
        let mut crossings = 0;
        for patch in solid {
            for t in ray_hits(&patch.surface(), p, d, 0.0, 4.0 * size) {
                let q = p + d * t;
                match patch.place(q, 10.0 * tol) {
                    Place::Out => {}
                    Place::Boundary => continue 'ray,
                    Place::In if t < 10.0 * tol || patch.outward(q).dot(d).abs() < 1e-5 => continue 'ray,
                    Place::In => crossings += 1,
                }
            }
        }
        return Some(crossings % 2 == 1);
    }
    None
}

// ────────────────────────── Arrangements ────────────────────────

/// Groups loops into regions, each an outer loop followed by its holes.
/// None if a hole is in no outer loop.
fn nest(loops: Vec<Vec<usize>>, arcs: &[Arc], n: Vec3, tol: f64) -> Option<Vec<Vec<Vec<usize>>>> {
    let chain = |lp: &[usize]| lp.iter().map(|&i| arcs[i].clone()).collect::<Vec<Arc>>();
    let areas: Vec<f64> = loops.iter().map(|lp| signed_area(&chain(lp), n)).collect();
    let outer: Vec<usize> = (0..loops.len()).filter(|&i| areas[i] > 0.0).collect();
    let mut regions: Vec<Vec<Vec<usize>>> = outer.iter().map(|&i| vec![loops[i].clone()]).collect();
    for h in (0..loops.len()).filter(|&i| areas[i] <= 0.0) {
        let p = arcs[loops[h][0]].point(0.5);
        let home = (0..outer.len())
            .filter(|&k| place_in_arcs(chain(&loops[outer[k]]).iter(), n, p, tol) == Place::In)
            .min_by(|&a, &b| areas[outer[a]].total_cmp(&areas[outer[b]]))?;
        regions[home].push(loops[h].clone());
    }
    Some(regions)
}

/// Where a curve passes through or touches a plane (it may also lie in it:
/// then none).
fn pierce_plane(c: &Curve, origin: Vec3, n: Vec3, tol: f64) -> Vec<Vec3> {
    match *c {
        Curve::Line { origin: p, dir } => {
            let k = dir.dot(n);
            if k.abs() < PARALLEL { vec![] } else { vec![p + dir * ((origin - p).dot(n) / k)] }
        }
        Curve::Circle { center, axis, ref_dir, radius } => {
            // d + r (A cos t + B sin t) = 0
            let (a, b, d) = (ref_dir.dot(n), axis.cross(ref_dir).dot(n), (center - origin).dot(n));
            let m = a.hypot(b);
            if m < PARALLEL || d.abs() > radius * m + tol {
                return vec![];
            }
            let mid = b.atan2(a);
            if d.abs() > radius * m - tol {
                // One point, not two a rounding error's square root apart.
                return vec![c.point_at(if d < 0.0 { mid } else { mid + PI })];
            }
            let half = (-d / (radius * m)).acos();
            vec![c.point_at(mid - half), c.point_at(mid + half)]
        }
        _ => unreachable!("only lines and circles"),
    }
}

/// A whole curve as an arc; lines reach just past the points.
fn whole(c: &Curve, outline: &[Vec3]) -> Arc {
    let (t0, t1) = match (c, c.period()) {
        (_, Some(turn)) => (0.0, turn),
        (Curve::Traced(t), None) => t.range(),
        _ => {
            let t = || outline.iter().map(|&p| c.param_of(p));
            let (lo, hi) = (t().fold(f64::INFINITY, f64::min), t().fold(f64::NEG_INFINITY, f64::max));
            let more = 0.1 * (hi - lo) + 1.0;
            (lo - more, hi + more)
        }
    };
    Arc { curve: c.clone(), t0, t1, forward: true }
}

/// What of a cut can matter: a line only as far as the patch it comes from
/// reaches. A detailed solid has hundreds of faces, and lines that ran on
/// would cross each other at tens of thousands of points where nothing is.
/// None if it does not reach `outline` at all.
fn cut_arc(c: &Curve, outline: &[Vec3], from: &Patch, tol: f64) -> Option<Arc> {
    let mut arc = whole(c, outline);
    if let Curve::Line { .. } = c {
        let samples = from.samples();
        let (lo, hi) = samples.iter().map(|&p| c.param_of(p)).fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), t| (lo.min(t), hi.max(t)));
        let more = 0.1 * (hi - lo) + 2.0 * Extent::around(&samples, tol).slack + 100.0 * tol;
        (arc.t0, arc.t1) = (arc.t0.max(lo - more), arc.t1.min(hi + more));
    }
    (arc.t1 > arc.t0).then_some(arc)
}

/// Cuts a flat patch into the cells its boundary and the other solid's faces
/// make of it, all of them lines and circles. `cuts` are whole curves, each with the patch of `other` it
/// comes from; `same` lists the patches of `other` in the same plane.
fn cut_flat(patch: &Patch, cuts: &[(Curve, usize)], same: &[usize], other: &[Patch], tol: f64) -> Option<Vec<Vec<Vec<Arc>>>> {
    let Patch::Flat { origin, normal, loops } = patch else { unreachable!() };
    let n = *normal;
    let x = plane_x(n);
    let y = n.cross(x);
    let to_2d = |p: Vec3| [(p - *origin).dot(x), (p - *origin).dot(y)];
    let flat = |c: &Curve| match *c {
        Curve::Line { origin, dir } => Flat2::Line { p: to_2d(origin), d: [dir.dot(x), dir.dot(y)] },
        Curve::Circle { center, radius, .. } => Flat2::Circle { c: to_2d(center), r: radius },
        _ => unreachable!("only lines and circles"),
    };
    let boundary: Vec<&Arc> = loops.iter().flatten().collect();
    let outline = patch.samples();

    // (arc, the patch of `other` it lies on, and whether on its outline)
    let mut cutting: Vec<(Arc, usize, bool)> = cuts.iter().filter_map(|(c, g)| Some((cut_arc(c, &outline, &other[*g], tol)?, *g, false))).collect();
    for &g in same {
        let Patch::Flat { loops, .. } = &other[g] else { unreachable!() };
        cutting.extend(loops.iter().flatten().map(|a| (a.clone(), g, true)));
    }
    if cutting.is_empty() {
        return Some(vec![loops.clone()]);
    }

    // Every point where something may start, stop or cross.
    let mut points = Weld::new(tol);
    let all: Vec<&Arc> = boundary.iter().copied().chain(cutting.iter().map(|c| &c.0)).collect();
    let curves: Vec<Flat2> = all.iter().map(|a| flat(&a.curve)).collect();
    for a in &all {
        points.id(a.point(0.0));
        points.id(a.point(1.0));
    }
    let reaches = |a: &Arc, p: Vec3| match a.curve {
        Curve::Line { .. } => (a.t0 - 10.0 * tol..=a.t1 + 10.0 * tol).contains(&a.curve.param_of(p)),
        _ => true,
    };
    for i in 0..curves.len() {
        for j in i.max(boundary.len() - 1) + 1..curves.len() {
            if let Meet2::At(p, _) = meet_2d(curves[i], curves[j], tol) {
                for q in p.into_iter().map(|q| *origin + x * q[0] + y * q[1]) {
                    if reaches(all[i], q) && reaches(all[j], q) {
                        points.id(q);
                    }
                }
            }
        }
    }
    for g in other {
        if let Patch::Flat { loops, .. } = g {
            for p in loops.iter().flatten().flat_map(|a| pierce_plane(&a.curve, *origin, n, tol)) {
                points.id(p);
            }
        }
    }

    // Split there, and keep the cuts that lie on both patches.
    let mut arcs: Vec<Arc> = boundary.iter().flat_map(|a| a.split(&points.points, tol)).collect();
    let boundary_count = arcs.len();
    let mut seen: Vec<(usize, usize, Vec3)> = Vec::new();
    for (a, g, on_outline) in &cutting {
        for piece in a.split(&points.points, tol) {
            let m = piece.point(0.5);
            if patch.place(m, tol) != Place::In {
                continue; // outside, or along the patch's own boundary
            }
            let wanted = match other[*g].place(m, tol) {
                Place::Out => false,
                Place::Boundary => true,
                Place::In => !on_outline,
            };
            let (s, e) = (points.id(piece.point(0.0)), points.id(piece.point(1.0)));
            let key = (s.min(e), s.max(e), m);
            if wanted && !seen.iter().any(|k| (k.0, k.1) == (key.0, key.1) && (k.2 - m).length() <= 10.0 * tol) {
                seen.push(key);
                arcs.push(piece);
            }
        }
    }
    // Drop cuts that lead nowhere.
    loop {
        let mut degree: HashMap<usize, usize> = HashMap::new();
        for a in &arcs {
            for s in [0.0, 1.0] {
                *degree.entry(points.id(a.point(s))).or_default() += 1;
            }
        }
        let before = arcs.len();
        let mut i = 0;
        arcs.retain(|a| {
            i += 1;
            i <= boundary_count || [0.0, 1.0].iter().all(|&s| degree[&points.id(a.point(s))] > 1)
        });
        if arcs.len() == before {
            break;
        }
    }
    // A cut has cells on both sides.
    let back: Vec<Arc> = arcs[boundary_count..].iter().map(Arc::reversed).collect();
    arcs.extend(back);
    let ends: Vec<(usize, usize)> = arcs.iter().map(|a| (points.id(a.point(0.0)), points.id(a.point(1.0)))).collect();
    let cells = nest(trace(&arcs, &ends, &|_| n)?, &arcs, n, tol)?;
    Some(cells.into_iter().map(|c| c.into_iter().map(|lp| lp.into_iter().map(|i| arcs[i].clone()).collect()).collect()).collect())
}

/// Cuts any patch into cells along any curves; see `cut_flat`. `knots` are
/// points where cuts cross each other away from the edges of `other`.
fn cut_any(patch: &Patch, cuts: &[(Curve, usize)], knots: &[Vec3], same: &[usize], other: &[Patch], near: &[bool], tol: f64) -> Option<Vec<Patch>> {
    let (surface, sense) = match patch {
        Patch::Flat { .. } => (patch.surface(), true),
        Patch::Curved { surface, sense, .. } | Patch::Trimmed { surface, sense, .. } => (surface.clone(), *sense),
    };
    let own = patch.edges(tol);
    // Cuts start, stop and cross only where an edge of one solid passes
    // through a face of the other, as faces meet only in edges.
    let mut points = Weld::new(tol);
    for a in &own {
        points.id(a.point(0.0));
        points.id(a.point(1.0));
        for (g, _) in other.iter().zip(near).filter(|(_, near)| **near) {
            for p in pierce(a, &g.surface(), tol) {
                if g.place(p, 10.0 * tol) != Place::Out {
                    points.id(p);
                }
            }
        }
    }
    let outline = patch.samples();
    let mut cutting: Vec<(Arc, usize, bool)> = cuts.iter().filter_map(|(c, g)| Some((cut_arc(c, &outline, &other[*g], tol)?, *g, false))).collect();
    for (i, g) in other.iter().enumerate().filter(|(i, _)| near[*i]) {
        for a in g.edges(tol) {
            for p in pierce(&a, &surface, tol).into_iter().chain([a.point(0.0), a.point(1.0)]) {
                if surface.distance(p) <= tol && patch.place(p, 10.0 * tol) != Place::Out {
                    points.id(p);
                }
            }
            if same.contains(&i) {
                cutting.push((a, i, true));
            }
        }
    }
    for &p in knots {
        points.id(p);
    }

    let mut arcs: Vec<Arc> = own.iter().flat_map(|a| a.split(&points.points, tol)).collect();
    let boundary_count = arcs.len();
    for (a, g, on_outline) in &cutting {
        for piece in a.split(&points.points, tol) {
            let m = piece.point(0.5);
            if patch.place(m, tol) != Place::In {
                continue;
            }
            let wanted = match other[*g].place(m, tol) {
                Place::Out => false,
                Place::Boundary => true,
                Place::In => !on_outline,
            };
            let ends = |a: &Arc| {
                let near = |p: Vec3| points.points.iter().position(|q| (*q - p).length() <= 4.0 * tol);
                let (s, e) = (near(a.point(0.0)), near(a.point(1.0)));
                (s.min(e), s.max(e))
            };
            let known = || arcs[boundary_count..].iter().any(|b| ends(b) == ends(&piece) && b.distance(m) <= 10.0 * tol);
            if wanted && !known() {
                arcs.push(piece);
            }
        }
    }
    // Drop cuts that lead nowhere.
    let mut vertices = Weld::new(4.0 * tol);
    loop {
        let mut degree: HashMap<usize, usize> = HashMap::new();
        let ends: Vec<[usize; 2]> = arcs.iter().map(|a| [0.0, 1.0].map(|s| vertices.id(a.point(s)))).collect();
        ends.iter().flatten().for_each(|&v| *degree.entry(v).or_default() += 1);
        let before = arcs.len();
        let mut i = 0;
        arcs.retain(|_| {
            i += 1;
            i <= boundary_count || ends[i - 1].iter().all(|v| degree[v] > 1)
        });
        if arcs.len() == before {
            break;
        }
    }
    if arcs.len() == boundary_count {
        return Some(vec![patch.clone()]);
    }
    let back: Vec<Arc> = arcs[boundary_count..].iter().map(Arc::reversed).collect();
    arcs.extend(back);
    let (surface, cells) = faces_on(&surface, sense, &arcs, tol)?;
    Some(
        cells
            .into_iter()
            .map(|loops| match surface {
                Surface::Plane { origin, normal } => Patch::Flat { origin, normal, loops },
                _ => Patch::trimmed(surface.clone(), sense, loops, tol),
            })
            .collect(),
    )
}

/// Points well inside a flat cell, the best first.
fn flat_cell_points(loops: &[Vec<Arc>], n: Vec3, tol: f64) -> Vec<Vec3> {
    let all = || loops.iter().flatten();
    let size = all().map(|a| (a.point(0.5) - loops[0][0].point(0.0)).length()).fold(tol, f64::max);
    let mut found: Vec<(f64, Vec3)> = Vec::new();
    for a in all() {
        let left = n.cross(a.direction(0.5));
        for step in [1.0, 0.5, 0.25, 0.1, 0.03, 0.01, 0.001, 1e-4] {
            let p = a.point(0.5) + left * (step * size);
            if place_in_arcs(all(), n, p, 10.0 * tol) == Place::In {
                found.push((all().map(|b| b.distance(p)).fold(f64::INFINITY, f64::min), p));
            }
        }
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found.into_iter().map(|f| f.1).collect()
}

/// Sorted values without near-duplicates.
fn distinct(mut x: Vec<f64>, eps: f64) -> Vec<f64> {
    x.sort_by(f64::total_cmp);
    x.dedup_by(|b, a| (*b - *a).abs() <= eps);
    x
}

/// Cuts lo..hi at those of `at` inside it.
fn cut_range(lo: f64, hi: f64, at: &[f64], turns: bool, eps: f64) -> Vec<P2> {
    let inner = at.iter().map(|&x| if turns { lo + (x - lo).rem_euclid(TAU) } else { x }).filter(|&x| x > lo + eps && x < hi - eps);
    let mut stops = vec![lo];
    stops.extend(distinct(inner.collect(), eps));
    stops.push(hi);
    stops.windows(2).map(|w| [w[0], w[1]]).collect()
}

/// A rectangle of `from` in the (u, v) of `to`, the same surface with perhaps
/// another origin, reference direction or axis sense.
fn map_rect(from: &Surface, to: &Surface, [lo, hi]: Rect) -> Rect {
    let ((o, a, x), (q, b, _)) = (from.revolution().expect("curved"), to.revolution().expect("curved"));
    let up = a.dot(b).signum();
    // u of the first corner, off the axis.
    let y = a.cross(x);
    let u = |u: f64| to.uv_of(q + x * u.cos() + y * u.sin())[0];
    let shift = match to {
        Surface::Sphere { .. } | Surface::Torus { .. } => 0.0,
        _ => (o - q).dot(b),
    };
    let width = hi[0] - lo[0];
    let u0 = if up > 0.0 { u(lo[0]) } else { u(hi[0]) };
    let (va, vb) = (up * lo[1] + shift, up * hi[1] + shift);
    [[u0, va.min(vb)], [u0 + width, va.max(vb)]]
}

/// The fewest rectangles found that cover the union of `rects` on one surface.
fn merge_rects(s: &Surface, rects: &[Rect], tol: f64) -> Vec<Rect> {
    let rho = rects.iter().flat_map(|r| [r[0][1], r[1][1], (r[0][1] + r[1][1]) / 2.0]).map(|v| s.profile(v).0).fold(tol, f64::max);
    let eps = [2.0 * tol / rho, 2.0 * tol / s.v_scale()];
    let turns = [true, s.turns()[1]];
    // Strips between neighbouring bounds, in u and in v. Round a full turn
    // the last one runs on to the first.
    let strips = |k: usize| -> (Vec<P2>, bool) {
        let full = |r: &Rect| turns[k] && r[1][k] - r[0][k] > TAU - eps[k];
        let base = rects[0][0][k];
        let mut at = Vec::new();
        for r in rects.iter().filter(|r| !full(r)) {
            at.extend([r[0][k], r[1][k]].map(|x| if turns[k] { base + (x - base + eps[k]).rem_euclid(TAU) - eps[k] } else { x }));
        }
        let at = distinct(at, eps[k]);
        if at.is_empty() {
            return (vec![[base, base + TAU]], true);
        }
        let mut out: Vec<P2> = at.windows(2).map(|w| [w[0], w[1]]).collect();
        if turns[k] {
            out.push([at[at.len() - 1], at[0] + TAU]);
        }
        (out, turns[k])
    };
    let ((us, u_round), (vs, v_round)) = (strips(0), strips(1));
    let covered = |u: &P2, v: &P2| {
        let m = [(u[0] + u[1]) / 2.0, (v[0] + v[1]) / 2.0];
        rects.iter().any(|r| (0..2).all(|k| place_in_range(m[k], r[0][k], r[1][k], turns[k], eps[k] / 4.0) == Place::In))
    };
    let full: Vec<Vec<bool>> = us.iter().map(|u| vs.iter().map(|v| covered(u, v)).collect()).collect();

    let (nu, nv) = (us.len(), vs.len());
    let mut best: Option<Vec<Rect>> = None;
    for u_start in 0..if u_round { nu } else { 1 } {
        for v_start in 0..if v_round { nv } else { 1 } {
            let u = |i: usize| ((i + u_start) % nu, if i + u_start >= nu { TAU } else { 0.0 });
            let v = |j: usize| ((j + v_start) % nv, if j + v_start >= nv { TAU } else { 0.0 });
            for u_first in [true, false] {
                let mut left: Vec<Vec<bool>> = (0..nu).map(|i| (0..nv).map(|j| full[u(i).0][v(j).0]).collect()).collect();
                let mut out = Vec::new();
                for i in 0..nu {
                    for j in 0..nv {
                        if !left[i][j] {
                            continue;
                        }
                        let (mut w, mut h) = (1, 1);
                        for grow_u in [u_first, !u_first] {
                            if grow_u {
                                while i + w < nu && (j..j + h).all(|b| left[i + w][b]) {
                                    w += 1;
                                }
                            } else {
                                while j + h < nv && (i..i + w).all(|a| left[a][j + h]) {
                                    h += 1;
                                }
                            }
                        }
                        left[i..i + w].iter_mut().for_each(|col| col[j..j + h].fill(false));
                        let (ua, ub, va, vb) = (u(i), u(i + w - 1), v(j), v(j + h - 1));
                        out.push([[us[ua.0][0] + ua.1, vs[va.0][0] + va.1], [us[ub.0][1] + ub.1, vs[vb.0][1] + vb.1]]);
                    }
                }
                if best.as_ref().is_none_or(|b| out.len() < b.len()) {
                    best = Some(out);
                }
            }
        }
    }
    best.unwrap_or_default()
}

/// The sides of a curved patch, as a loop round its outward normal.
fn rect_sides(s: &Surface, sense: bool, [lo, hi]: Rect, tol: f64) -> Vec<Arc> {
    let along_u = |v: f64, forward: bool| {
        (s.profile(v).0 > tol).then(|| Arc { curve: parallel_at(s, v), t0: lo[0], t1: hi[0], forward })
    };
    let along_v = |u: f64, forward: bool| {
        let (curve, k) = meridian_at(s, u);
        Some(Arc { curve, t0: lo[1] * k, t1: hi[1] * k, forward })
    };
    let sides = [along_u(lo[1], true), along_v(hi[0], true), along_u(hi[1], false), along_v(lo[0], false)];
    let mut sides: Vec<Arc> = sides.into_iter().flatten().collect();
    if !sense {
        sides.reverse();
        sides = sides.iter().map(Arc::reversed).collect();
    }
    sides
}

// ───────────────────────────── Sewing ───────────────────────────

struct SewnEdge {
    arc: Arc, // forward
    ends: (usize, usize),
}

/// Faces under construction, sharing vertices and edges.
struct Sewing {
    vertices: Weld,
    edges: Vec<SewnEdge>,
    /// The edges between each pair of vertices.
    lookup: HashMap<(usize, usize), Vec<usize>>,
}

type Use = (usize, bool); // (edge, forward)

impl Sewing {
    fn new(points: &[Vec3], tol: f64) -> Sewing {
        Sewing { vertices: Weld { points: points.to_vec(), tol: 4.0 * tol }, edges: Vec::new(), lookup: HashMap::new() }
    }

    /// Edges for arcs, cut wherever another ends on them.
    fn edges(&mut self, arcs: &[Arc], ends: &[Vec3], tol: f64) -> Vec<Use> {
        arcs.iter().flat_map(|a| a.split(ends, 4.0 * tol)).map(|a| self.edge(&a)).collect()
    }

    /// The edge an arc without vertices inside it runs along.
    fn edge(&mut self, a: &Arc) -> Use {
        let (s, e) = (self.vertices.id(a.point(0.0)), self.vertices.id(a.point(1.0)));
        let middle = a.point(0.5);
        let between = self.lookup.entry((s.min(e), s.max(e))).or_default();
        let known = between.iter().copied().find(|&i| self.edges[i].arc.distance(middle) <= 10.0 * self.vertices.tol);
        let Some(id) = known else {
            between.push(self.edges.len());
            let ends = if a.forward { (s, e) } else { (e, s) };
            self.edges.push(SewnEdge { arc: Arc { forward: true, ..a.clone() }, ends });
            return (self.edges.len() - 1, a.forward);
        };
        let edge = &self.edges[id];
        let forward = if s == e {
            let t = edge.arc.curve.param_of(middle);
            edge.arc.curve.derivative_at(t).dot(a.direction(0.5)) > 0.0
        } else {
            edge.ends.0 == s
        };
        (id, forward)
    }

    fn run(&self, (e, forward): Use) -> (usize, usize) {
        let (s, t) = self.edges[e].ends;
        if forward { (s, t) } else { (t, s) }
    }

    fn arc(&self, (e, forward): Use) -> Arc {
        Arc { forward, ..self.edges[e].arc.clone() }
    }

    /// Joins pairs of edges that continue one curve through a vertex nothing
    /// else uses.
    fn drop_needless_vertices(&mut self, loops: &mut [Vec<Use>], tol: f64) {
        loop {
            let used: BTreeSet<usize> = loops.iter().flatten().map(|u| u.0).collect();
            let mut at: HashMap<usize, Vec<usize>> = HashMap::new();
            for &e in &used {
                at.entry(self.edges[e].ends.0).or_default().push(e);
                at.entry(self.edges[e].ends.1).or_default().push(e);
            }
            let mut candidates: Vec<(usize, usize, usize)> =
                at.iter().filter(|(_, e)| e.len() == 2 && e[0] != e[1]).map(|(&v, e)| (v, e[0], e[1])).collect();
            candidates.sort();
            let joined = candidates.into_iter().find_map(|(v, first, second)| self.join(v, first, second, tol).map(|e| (v, first, second, e)));
            let Some((v, first, second, edge)) = joined else { return };
            let id = self.edges.len();
            self.edges.push(edge);
            for lp in loops.iter_mut() {
                while let Some(i) = lp.iter().position(|&u| (u.0 == first || u.0 == second) && self.run(u).1 == v) {
                    lp[i] = (id, lp[i].0 == first);
                    let after = (i + 1) % lp.len();
                    lp.remove(after);
                }
            }
        }
    }

    /// One edge running along `first` to `v` and on along `second`.
    fn join(&self, v: usize, first: usize, second: usize, tol: f64) -> Option<SewnEdge> {
        let (a, b) = (&self.edges[first], &self.edges[second]);
        let into = self.arc((first, a.ends.1 == v));
        let out = self.arc((second, b.ends.0 == v));
        let same = match (&a.arc.curve, &b.arc.curve) {
            (Curve::Line { .. }, Curve::Line { .. }) => true,
            (Curve::Circle { radius: r, .. }, Curve::Circle { radius: s, .. }) => (r - s).abs() <= 10.0 * tol,
            (Curve::Ellipse { .. }, Curve::Ellipse { .. }) | (Curve::Traced(_), Curve::Traced(_)) => true,
            _ => false,
        };
        let on = [0.25, 0.5, 1.0].iter().all(|&s| a.arc.curve.distance(out.point(s)) <= 10.0 * tol);
        if !same || !on || into.direction(1.0).dot(out.direction(0.0)) < 0.0 {
            return None;
        }
        let reversed = |c: &Curve| match *c {
            Curve::Line { origin, dir } => Curve::Line { origin, dir: -dir },
            Curve::Circle { center, axis, ref_dir, radius } => Curve::Circle { center, axis: -axis, ref_dir, radius },
            Curve::Ellipse { center, axis, ref_dir, x_radius, y_radius } => {
                Curve::Ellipse { center, axis: -axis, ref_dir, x_radius, y_radius }
            }
            Curve::Traced(ref c) => Curve::Traced(std::sync::Arc::new(c.reversed())),
        };
        let mut arc = if into.forward { into } else { Arc { curve: reversed(&into.curve), t0: -into.t1, t1: -into.t0, forward: true } };
        // On along the curve to the end of `second`.
        let end = arc.curve.param_of(out.point(1.0));
        arc.t1 = match arc.curve.period() {
            Some(turn) => {
                let more = (end - arc.t1).rem_euclid(turn);
                arc.t1 + if more < 1e-9 * turn { turn } else { more }
            }
            None => end,
        };
        // Back to where it started: exactly one turn.
        if let Some(turn) = arc.curve.period()
            && arc.t1 - arc.t0 > turn * (1.0 - 1e-9)
        {
            arc.t1 = arc.t0 + turn;
        }
        let into = (first, a.ends.1 == v);
        Some(SewnEdge { arc, ends: (self.run(into).0, self.run((second, out.forward)).1) })
    }
}

// ──────────────────────────── Boolean ───────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
enum Side {
    Inside,
    Outside,
    /// On a face of the other solid, facing the same way or the other.
    OnSame,
    OnOpposite,
}

/// A whole sphere has no seam that matters, so turn its axis to suit the
/// faces that cut it: they must cut along circles round it.
fn align_spheres(a: &mut [Patch], b: &[Patch], tol: f64) {
    for patch in a {
        let Patch::Curved { surface: Surface::Sphere { center, radius, .. }, rect: [lo, hi], .. } = &*patch else { continue };
        if hi[0] - lo[0] < TAU - 1e-9 || hi[1] - lo[1] < PI - 1e-9 {
            continue;
        }
        let (c, r) = (*center, *radius);
        let axes: Vec<Vec3> = b
            .iter()
            .filter(|g| may_meet(patch, g, &Extent::around(&patch.samples(), tol), &Extent::around(&g.samples(), tol)))
            .filter_map(|g| match g.surface() {
                Surface::Plane { origin, normal } => ((c - origin).dot(normal).abs() < r).then_some(normal),
                Surface::Sphere { center, axis, .. } => Some(if (center - c).length() > tol { (center - c).normalize() } else { axis }),
                s => {
                    let (o, a, _) = s.revolution().expect("curved");
                    ((c - o).cross(a).length() <= tol).then_some(a)
                }
            })
            .collect();
        let Some(&axis) = axes.first() else { continue };
        if !axes.iter().all(|&x| parallel(x, axis)) {
            continue;
        }
        // One sense for either direction, so that two balls cutting each
        // other put their seams on the same side.
        let down = [axis.z, axis.y, axis.x].into_iter().find(|x| x.abs() > PARALLEL).is_some_and(|x| x < 0.0);
        let axis = if down { -axis } else { axis };
        if let Patch::Curved { surface, .. } = patch {
            *surface = Surface::Sphere { center: c, axis, ref_dir: plane_x(axis), radius: r };
        }
    }
}

fn kind(p: &Patch) -> &'static str {
    match p {
        Patch::Flat { .. } => "a flat face",
        Patch::Curved { surface, .. } | Patch::Trimmed { surface, .. } => match surface {
            Surface::Cylinder { .. } => "a cylinder",
            Surface::Cone { .. } => "a cone",
            Surface::Sphere { .. } => "a sphere",
            _ => "a torus",
        },
    }
}

/// Points spread over a rectangle.
fn grid_points(surface: &Surface, [lo, hi]: Rect) -> Vec<Vec3> {
    [(0.5, 0.5), (0.37, 0.59), (0.71, 0.31), (0.23, 0.17), (0.83, 0.77)]
        .map(|(s, t)| surface.point_at(lo[0] + (hi[0] - lo[0]) * s, lo[1] + (hi[1] - lo[1]) * t))
        .to_vec()
}

/// Cuts a rectangle of a curved surface into rectangles, each with points to
/// test. None if a cut runs along neither u nor v.
#[allow(clippy::too_many_arguments)]
fn cut_grid(
    f: &Patch,
    surface: &Surface,
    sense: bool,
    [lo, hi]: Rect,
    cuts: &[(Curve, usize)],
    same: &[usize],
    other: &[Patch],
    tol: f64,
) -> Option<Vec<(Patch, Vec<Vec3>)>> {
    let (mut us, mut vs) = (Vec::new(), Vec::new());
    for (c, g) in cuts {
        if let Some((u, v)) = grid_line(surface, c, tol) {
            us.extend(u);
            vs.extend(v);
            continue;
        }
        // Another curve: fine if it is nowhere near both faces.
        let a = whole(c, &f.samples());
        let points: Vec<Vec3> = (0..=512).map(|k| a.point(k as f64 / 512.0)).collect();
        let apart = points.windows(2).map(|w| (w[1] - w[0]).length()).fold(tol, f64::max);
        if points.iter().any(|&p| f.place(p, apart) != Place::Out && other[*g].place(p, apart) != Place::Out) {
            return None;
        }
    }
    for &g in same {
        let Patch::Curved { surface: s, rect, .. } = &other[g] else { return None };
        if !parallel(s.revolution().expect("curved").1, surface.revolution().expect("curved").1) {
            return None;
        }
        let [a, b] = map_rect(s, surface, *rect);
        if b[0] - a[0] < TAU - 1e-9 {
            us.extend([a[0], b[0]]);
        }
        if !surface.turns()[1] || b[1] - a[1] < TAU - 1e-9 {
            vs.extend([a[1], b[1]]);
        }
    }
    let rho = surface.profile(lo[1]).0.max(surface.profile(hi[1]).0).max(surface.profile((lo[1] + hi[1]) / 2.0).0);
    let us = cut_range(lo[0], hi[0], &us, true, 2.0 * tol / rho);
    let vs = cut_range(lo[1], hi[1], &vs, surface.turns()[1], 2.0 * tol / surface.v_scale());
    let cells = us.iter().flat_map(|u| vs.iter().map(move |v| [[u[0], v[0]], [u[1], v[1]]]));
    Some(cells.map(|rect| (Patch::Curved { surface: surface.clone(), sense, rect }, grid_points(surface, rect))).collect())
}

/// Whether an extent is outside the box round all the others.
fn clear_of_all(e: &Extent, others: &[Extent]) -> bool {
    let end = |f: fn(f64, f64) -> f64, from: f64, side: fn(&Extent) -> [f64; 3]| {
        others.iter().map(side).fold([from; 3], |acc, x| [0, 1, 2].map(|k| f(acc[k], x[k])))
    };
    let all = Extent { lo: end(f64::min, f64::INFINITY, |e| e.lo), hi: end(f64::max, f64::NEG_INFINITY, |e| e.hi), slack: 0.0 };
    !e.meets(&all)
}

/// Cuts every patch of `own` along `other` and says where each cell is.
/// `meets(i, j)` is how patch i of `own` and j of `other` meet. Patches come
/// with their extents.
fn classify<'a>(
    (own, own_extents): (&[Patch], &[Extent]),
    (other, other_extents): (&[Patch], &[Extent]),
    meets: impl Fn(usize, usize) -> &'a Meet + Sync,
    size: f64,
    tol: f64,
) -> Result<Vec<(Patch, Side)>, BooleanError> {
    let all_simple = |p: &Patch| p.edges(tol).iter().all(Arc::is_simple);
    let other_simple = other.iter().all(all_simple);
    let failed = |what: &str| BooleanError::InvalidResult(what.to_string());
    // Cutting curved faces along one another is what takes time.
    let slow = if own.iter().chain(other).any(Patch::is_trimmed) { own.len() } else { 0 };
    let cells = par_map(own, slow, |i, f| {
        let near: Vec<bool> = other_extents.iter().map(|e| e.meets(&own_extents[i])).collect();
        // A solid lies within its faces' extents.
        if !near.contains(&true) && clear_of_all(&own_extents[i], other_extents) {
            return Ok(vec![(f.clone(), Side::Outside)]);
        }
        let mut out = Vec::new();
        let mut cuts: Vec<(Curve, usize)> = Vec::new();
        let mut knots: Vec<Vec3> = Vec::new();
        let mut same: Vec<usize> = Vec::new();
        for j in 0..other.len() {
            match meets(i, j) {
                Meet::Apart | Meet::Touch(_) | Meet::TouchAt(_) => {}
                Meet::Same => same.push(j),
                Meet::Cross(curves, points) => {
                    cuts.extend(curves.iter().map(|c| (c.clone(), j)));
                    knots.extend(points);
                }
                Meet::Other => unreachable!("resolved by meet_patches"),
            }
        }
        // A point where the other solid just touches would not do.
        let clear = |p: Vec3| other.iter().all(|g| g.surface().distance(p) > 100.0 * tol || g.place(p, tol) == Place::Out);
        let side_of = |points: &[Vec3]| {
            let answer = points.iter().filter(|&&p| clear(p)).take(5).find_map(|&p| inside(other, p, size, tol));
            answer.map(|inside| if inside { Side::Inside } else { Side::Outside })
        };
        // A face that nothing crosses is all on one side, its edges too, and
        // points of them are far quicker to find than points within it.
        if cuts.is_empty() && same.is_empty() && let Patch::Flat { .. } | Patch::Trimmed { .. } = f {
            let points: Vec<Vec3> = f.edges(tol).iter().map(|a| a.point(0.5)).collect();
            if let Some(side) = side_of(&points) {
                return Ok(vec![(f.clone(), side)]);
            }
        }
        let grid = if let Patch::Curved { surface, sense, rect } = f { cut_grid(f, surface, *sense, *rect, &cuts, &same, other, tol) } else { None };
        // Cells, each with points to test.
        let cells: Vec<(Patch, Vec<Vec3>)> = if let Some(cells) = grid {
            cells
        } else if cuts.is_empty() && same.is_empty() {
            let points = match f {
                Patch::Flat { normal, loops, .. } => flat_cell_points(loops, *normal, tol),
                Patch::Curved { .. } => unreachable!("cut_grid takes it"),
                Patch::Trimmed { surface, sense, loops, .. } => inner_points(surface, *sense, loops, tol),
            };
            vec![(f.clone(), points)]
        } else {
            let simple = matches!(f, Patch::Flat { .. })
                && other_simple
                && all_simple(f)
                && cuts.iter().all(|c| matches!(c.0, Curve::Line { .. } | Curve::Circle { .. }));
            let cells = match f {
                Patch::Flat { origin, normal, .. } if simple => cut_flat(f, &cuts, &same, other, tol)
                    .map(|cells| cells.into_iter().map(|loops| Patch::Flat { origin: *origin, normal: *normal, loops }).collect()),
                _ => cut_any(f, &cuts, &knots, &same, other, &near, tol),
            };
            cells
                .ok_or_else(|| failed("the cuts across a face do not close"))?
                .into_iter()
                .map(|cell| {
                    let points = match &cell {
                        Patch::Flat { normal, loops, .. } => flat_cell_points(loops, *normal, tol),
                        Patch::Trimmed { surface, sense, loops, .. } => inner_points(surface, *sense, loops, tol),
                        Patch::Curved { surface, rect, .. } => grid_points(surface, *rect),
                    };
                    (cell, points)
                })
                .collect()
        };
        for (cell, points) in cells {
            let first = *points.first().ok_or_else(|| failed("a piece of a face is too thin"))?;
            let on = same.iter().find(|&&g| other[g].place(first, tol) != Place::Out);
            let side = if let Some(&g) = on {
                if f.outward(first).dot(other[g].outward(first)) > 0.0 { Side::OnSame } else { Side::OnOpposite }
            } else {
                side_of(&points).ok_or_else(|| failed("cannot tell which side a piece of a face is on"))?
            };
            out.push((cell, side));
        }
        Ok(out)
    });
    Ok(cells.into_iter().collect::<Result<Vec<_>, BooleanError>>()?.concat())
}

/// Where faces touch without crossing, the result can pinch to no thickness
/// along a line or at a point, which is not a solid.
fn check_touching(a: &[Patch], b: &[Patch], meets: &[Vec<Meet>], op: BooleanOp, tol: f64) -> Result<(), BooleanError> {
    for (f, row) in a.iter().zip(meets) {
        for (g, met) in b.iter().zip(row) {
            let points: Vec<(Vec3, Vec3)> = match met {
                &Meet::TouchAt(p) => vec![(p, plane_x(f.outward(p)))],
                Meet::Touch(c) => {
                    let arc = whole(c, &f.samples());
                    (0..64).map(|k| (k as f64 + 0.5) / 64.0).map(|s| (arc.point(s), arc.direction(s))).collect()
                }
                _ => continue,
            };
            for (p, along) in points {
                if f.place(p, tol) != Place::In || g.place(p, tol) != Place::In {
                    continue;
                }
                let n = f.outward(p);
                let facing = n.dot(g.outward(p)) < 0.0;
                let pinched = match op {
                    BooleanOp::Union => facing,
                    BooleanOp::Intersection => false,
                    // The tool touches from inside: is its surface, a little
                    // way off, under the face?
                    BooleanOp::Difference => {
                        !facing && {
                            let s = g.surface();
                            let step = n.cross(along).normalize() * (0.01 * (f.samples()[0] - p).length().max(1000.0 * tol));
                            let [u, v] = s.uv_of(p + step);
                            let q = s.point_at(u, v);
                            f.surface().signed_distance(q) * n.dot(f.surface().normal_at(p)).signum() < 0.0
                        }
                    }
                };
                if pinched {
                    return Err(no_thickness(p));
                }
            }
        }
    }
    Ok(())
}

/// The same for an edge or corner that rests on the middle of a face, such as
/// a box standing with one edge against a round wall.
fn check_contacts(b: &Brep, tol: f64) -> Result<(), BooleanError> {
    for (patch, face) in patches(b).iter().zip(&b.faces) {
        let own: BTreeSet<EdgeId> = std::iter::once(&face.outer).chain(&face.holes).flat_map(|lp| &lp.coedges).map(|ce| ce.edge).collect();
        let own_vertices: BTreeSet<VertexId> = own.iter().flat_map(|e| [b.edges[e.0].start, b.edges[e.0].end]).collect();
        let surface = patch.surface();
        let middles = (0..b.edges.len()).map(EdgeId).filter(|e| !own.contains(e)).map(|e| {
            let (t0, t1) = b.edge_range(e);
            b.edges[e.0].curve.point_at((t0 + t1) / 2.0)
        });
        let corners = (0..b.vertices.len()).map(VertexId).filter(|v| !own_vertices.contains(v)).map(|v| b.point(v));
        for p in middles.chain(corners) {
            if surface.distance(p) <= tol && patch.place(p, 10.0 * tol) == Place::In {
                return Err(no_thickness(p));
            }
        }
    }
    Ok(())
}

/// Wherever faces of the two solids cross, the result must have an edge. A
/// curve followed wrongly could otherwise leave two solids run into each other.
fn check_crossings(a: &[Patch], b: &[Patch], meets: &[Vec<Meet>], result: &Brep, tol: f64) -> Result<(), BooleanError> {
    let edges: Vec<Arc> = result.faces.iter().flat_map(|f| std::iter::once(&f.outer).chain(&f.holes)).flat_map(|lp| result.arcs(lp)).collect();
    let followed = |c: &&Curve| !matches!(c, Curve::Line { .. } | Curve::Circle { .. });
    let mut crossings: Vec<(&Patch, &Patch, &Curve)> = Vec::new();
    for (f, row) in a.iter().zip(meets) {
        for (g, met) in b.iter().zip(row) {
            if let Meet::Cross(curves, _) = met {
                crossings.extend(curves.iter().filter(followed).map(|c| (f, g, c)));
            }
        }
    }
    let missed = par_map(&crossings, crossings.len(), |_, &(f, g, c)| {
        let arc = whole(c, &[]);
        let inner = |x: &Patch, p: Vec3| x.place(p, 100.0 * tol) == Place::In;
        let lost = |p: &Vec3| inner(f, *p) && inner(g, *p) && !edges.iter().any(|e| e.distance(*p) <= 100.0 * tol);
        (0..32).map(|k| arc.point((k as f64 + 0.37) / 32.0)).find(lost)
    });
    match missed.into_iter().flatten().next() {
        None => Ok(()),
        Some(p) => Err(BooleanError::InvalidResult(format!(
            "faces cross near ({:.4}, {:.4}, {:.4}) where the result has no edge",
            p.x, p.y, p.z
        ))),
    }
}

fn no_thickness(p: Vec3) -> BooleanError {
    BooleanError::InvalidResult(format!(
        "the solids touch without overlapping near ({:.4}, {:.4}, {:.4}), which leaves no thickness there",
        p.x, p.y, p.z
    ))
}

fn turned_over(loops: &[Vec<Arc>]) -> Outline {
    loops.iter().map(|lp| lp.iter().rev().map(Arc::reversed).collect()).collect()
}

/// `boxes` are the bounding boxes of the two.
pub(crate) fn boolean(a: &Brep, b: &Brep, op: BooleanOp, boxes: &[(Vec3, Vec3)], size: f64) -> Result<Brep, BooleanError> {
    let tol = 1e-8 * size;
    let (mut pa, mut pb) = (patches(a), patches(b));
    align_spheres(&mut pa, &pb, tol);
    align_spheres(&mut pb, &pa, tol);
    // Rays must reach across both solids wherever they are.
    let reach = {
        let corners: Vec<Vec3> = boxes.iter().flat_map(|&(lo, hi)| [lo, hi]).collect();
        corners.iter().flat_map(|p| corners.iter().map(move |q| (*p - *q).length())).fold(size, f64::max)
    };
    // Both solids are cut along the very same curves.
    let extents = |patches: &[Patch]| -> Vec<Extent> { patches.iter().map(|p| Extent::around(&p.samples(), tol)).collect() };
    let (ea, eb) = (extents(&pa), extents(&pb));
    let meets: Vec<Vec<Meet>> = par_map(&pa, pa.iter().chain(&pb).filter(|p| p.is_trimmed()).count(), |i, f| pb.iter().zip(&eb).map(|(g, e)| meet_patches(f, g, &ea[i], e, size, tol)).collect())
        .into_iter()
        .collect::<Result<_, BooleanError>>()?;
    let cells_a = classify((&pa, &ea), (&pb, &eb), |i, j| &meets[i][j], reach, tol)?;
    let cells_b = classify((&pb, &eb), (&pa, &ea), |i, j| &meets[j][i], reach, tol)?;
    check_touching(&pa, &pb, &meets, op, tol)?;

    let keep_a = |s: Side| match op {
        BooleanOp::Union => matches!(s, Side::Outside | Side::OnSame),
        BooleanOp::Difference => matches!(s, Side::Outside | Side::OnOpposite),
        BooleanOp::Intersection => matches!(s, Side::Inside | Side::OnSame),
    };
    let keep_b = |s: Side| s == if op == BooleanOp::Union { Side::Outside } else { Side::Inside };
    let mut kept: Vec<Patch> = cells_a.into_iter().filter(|c| keep_a(c.1)).map(|c| c.0).collect();
    kept.extend(cells_b.into_iter().filter(|c| keep_b(c.1)).map(|(cell, _)| match (op, cell) {
        // What the tool leaves behind faces the other way.
        (BooleanOp::Difference, Patch::Flat { origin, normal, loops }) => Patch::Flat {
            origin,
            normal: -normal,
            loops: turned_over(&loops),
        },
        (BooleanOp::Difference, Patch::Trimmed { surface, sense, loops, .. }) => Patch::trimmed(surface, !sense, turned_over(&loops), tol),
        (BooleanOp::Difference, Patch::Curved { surface, sense, rect }) => Patch::Curved { surface, sense: !sense, rect },
        (_, cell) => cell,
    }));
    let result = sew(kept, tol)?;
    check_contacts(&result, tol)?;
    check_crossings(&pa, &pb, &meets, &result, tol)?;

    // Nothing in common: no volume of the two could say otherwise, and
    // integrating them takes longer than all the rest.
    if op == BooleanOp::Intersection && result.faces.is_empty() {
        return Ok(result);
    }
    // A wrong classification can still close up; its volume gives it away.
    let (va, vb, v) = (a.volume(), b.volume(), result.volume());
    let (lo, hi) = match op {
        BooleanOp::Union => (va.max(vb), va + vb),
        BooleanOp::Difference => ((va - vb).max(0.0), va),
        BooleanOp::Intersection => (0.0, va.min(vb)),
    };
    let slack = 1e-7 * (va + vb);
    if v < lo - slack || v > hi + slack {
        return Err(BooleanError::InvalidResult(format!("its volume {v} is not between {lo} and {hi}")));
    }
    Ok(result)
}

/// Builds a solid from patches that together close it.
pub(crate) fn sew(kept: Vec<Patch>, tol: f64) -> Result<Brep, BooleanError> {
    // Patches of one surface facing the same way belong together.
    struct Plane {
        origin: Vec3,
        normal: Vec3,
        arcs: Vec<Arc>,
    }
    struct Curved {
        surface: Surface,
        sense: bool,
        rects: Vec<Rect>,
        /// The outlines of patches that are not rectangles, without seams.
        arcs: Vec<Arc>,
        trimmed: bool,
    }
    let (mut planes, mut curved): (Vec<Plane>, Vec<Curved>) = (Vec::new(), Vec::new());
    for p in kept {
        match p {
            Patch::Flat { origin, normal, loops } => {
                let arcs = loops.into_iter().flatten();
                match planes.iter_mut().find(|g| (g.normal - normal).length() < 1e-8 && (g.origin - origin).dot(normal).abs() <= 2.0 * tol) {
                    Some(g) => g.arcs.extend(arcs),
                    None => planes.push(Plane { origin, normal, arcs: arcs.collect() }),
                }
            }
            Patch::Curved { .. } | Patch::Trimmed { .. } => {
                let (surface, sense) = match &p {
                    Patch::Curved { surface, sense, .. } | Patch::Trimmed { surface, sense, .. } => (surface.clone(), *sense),
                    Patch::Flat { .. } => unreachable!(),
                };
                let axis = |s: &Surface| s.revolution().expect("curved").1;
                let same = |s: &Surface| {
                    (matches!(s, Surface::Sphere { .. }) || parallel(axis(s), axis(&surface))) && matches!(meet(s, &surface, tol), Meet::Same)
                };
                let k = curved.iter().position(|g| g.sense == sense && same(&g.surface)).unwrap_or_else(|| {
                    curved.push(Curved { surface: surface.clone(), sense, rects: vec![], arcs: vec![], trimmed: false });
                    curved.len() - 1
                });
                let home = &mut curved[k];
                match p {
                    Patch::Curved { rect, .. } if parallel(axis(&home.surface), axis(&surface)) => {
                        home.rects.push(map_rect(&surface, &home.surface, rect));
                    }
                    p => {
                        home.arcs.extend(p.edges(tol));
                        home.trimmed = true;
                    }
                }
            }
        }
    }
    let mut corners = Weld::new(4.0 * tol);
    let mut mark = |arcs: &mut dyn Iterator<Item = &Arc>| {
        for a in arcs {
            corners.id(a.point(0.0));
            corners.id(a.point(1.0));
        }
    };
    mark(&mut planes.iter().flat_map(|g| &g.arcs));
    for g in curved.iter_mut().filter(|g| g.trimmed) {
        for rect in std::mem::take(&mut g.rects) {
            g.arcs.extend(without_seams(&rect_sides(&g.surface, g.sense, rect, tol), tol));
        }
        mark(&mut g.arcs.iter());
    }
    let rects: Vec<(Surface, bool, Rect, Vec<Arc>)> = curved
        .iter()
        .filter(|g| !g.trimmed)
        .flat_map(|g| merge_rects(&g.surface, &g.rects, tol).into_iter().map(move |r| (g, r)))
        .map(|(g, r)| (g.surface.clone(), g.sense, r, rect_sides(&g.surface, g.sense, r, tol)))
        .collect();

    mark(&mut rects.iter().flat_map(|r| &r.3));

    // Split every arc wherever any other ends on it, so equal arcs match.
    // First for the faces with any outline: what is left when their cells
    // are joined may need new seams, whose ends then split other faces too.
    let mut ends = corners.points;
    let mut trimmed: Vec<(Surface, bool, Outline)> = Vec::new();
    for g in curved.iter().filter(|g| g.trimmed) {
        let mut sewing = Sewing::new(&ends, tol);
        let uses = sewing.edges(&g.arcs, &ends, tol);
        let outline: Vec<Arc> = uses.iter().filter(|u| !uses.contains(&(u.0, !u.1))).map(|&u| sewing.arc(u)).collect();
        if outline.is_empty() {
            let (lo, hi) = if matches!(g.surface, Surface::Sphere { .. }) { ([0.0, -FRAC_PI_2], [TAU, FRAC_PI_2]) } else { ([0.0; 2], [TAU; 2]) };
            trimmed.push((g.surface.clone(), g.sense, vec![rect_sides(&g.surface, g.sense, [lo, hi], tol)]));
            continue;
        }
        let (surface, faces) = faces_on(&g.surface, g.sense, &outline, tol)
            .ok_or_else(|| BooleanError::InvalidResult("the outline of a curved face does not close".into()))?;
        trimmed.extend(faces.into_iter().map(|loops| (surface.clone(), g.sense, loops)));
    }
    let mut corners = Weld { points: ends, tol: 4.0 * tol };
    for a in trimmed.iter().flat_map(|t| t.2.iter().flatten()) {
        corners.id(a.point(0.0));
        corners.id(a.point(1.0));
    }
    ends = corners.points;
    let mut sewing = Sewing::new(&ends, tol);

    // All loops in one list, so that edges can be joined across faces;
    // a face knows its loops by index.
    let mut loops: Vec<Vec<Use>> = Vec::new();
    let mut faces: Vec<(Surface, bool, Option<Rect>, std::ops::Range<usize>)> = Vec::new();
    for g in &planes {
        let mut uses = sewing.edges(&g.arcs, &ends, tol);
        // An arc run both ways has the face on both sides: it goes.
        let both: BTreeSet<usize> = uses.iter().filter(|u| uses.contains(&(u.0, !u.1))).map(|u| u.0).collect();
        uses.retain(|u| !both.contains(&u.0));
        let arcs: Vec<Arc> = uses.iter().map(|&u| sewing.arc(u)).collect();
        let runs: Vec<(usize, usize)> = uses.iter().map(|&u| sewing.run(u)).collect();
        let regions = trace(&arcs, &runs, &|_| g.normal)
            .and_then(|t| nest(t, &arcs, g.normal, tol))
            .ok_or_else(|| BooleanError::InvalidResult("the outline of a flat face does not close".into()))?;
        for region in regions {
            let first = loops.len();
            loops.extend(region.into_iter().map(|lp| lp.into_iter().map(|i| uses[i]).collect::<Vec<Use>>()));
            faces.push((Surface::Plane { origin: g.origin, normal: g.normal }, true, None, first..loops.len()));
        }
    }
    for (surface, sense, rect, sides) in rects {
        let lp = sewing.edges(&sides, &ends, tol);
        loops.push(lp);
        faces.push((surface, sense, Some(rect), loops.len() - 1..loops.len()));
    }
    for (surface, sense, outline) in trimmed {
        let rect = match &outline[..] {
            [only] => unroll(&surface, sense, only).and_then(|c| as_rect(&surface, &c)),
            _ => None,
        };
        let first = loops.len();
        for lp in &outline {
            loops.push(sewing.edges(lp, &ends, tol));
        }
        faces.push((surface, sense, rect, first..loops.len()));
    }
    sewing.drop_needless_vertices(&mut loops, tol);

    let mut out = Brep::new();
    let mut vertices: HashMap<usize, VertexId> = HashMap::new();
    let mut edges: HashMap<usize, EdgeId> = HashMap::new();
    for &(e, _) in loops.iter().flatten() {
        if edges.contains_key(&e) {
            continue;
        }
        let edge = &sewing.edges[e];
        let [s, t] = [edge.ends.0, edge.ends.1].map(|v| *vertices.entry(v).or_insert_with(|| out.add_vertex(sewing.vertices.points[v])));
        edges.insert(e, out.add_edge(edge.arc.curve.clone(), s, t));
    }
    // Faces that share an edge are in the same shell.
    let mut shell_of: Vec<usize> = (0..faces.len()).collect();
    let mut owner: HashMap<usize, usize> = HashMap::new();
    for (f, face) in faces.iter().enumerate() {
        for &(e, _) in loops[face.3.clone()].iter().flatten() {
            let g = *owner.entry(e).or_insert(f);
            let (from, to) = (shell_of[f], shell_of[g]);
            shell_of.iter_mut().filter(|s| **s == from).for_each(|s| *s = to);
        }
    }
    let mut shells: Vec<(usize, Vec<crate::FaceId>)> = Vec::new();
    for (f, (surface, sense, rect, range)) in faces.into_iter().enumerate() {
        let mut lps = loops[range].iter().map(|lp| Loop { coedges: lp.iter().map(|&(e, forward)| CoEdge { edge: edges[&e], forward }).collect() });
        let outer = lps.next().expect("a face has an outer loop");
        let holes: Vec<Loop> = lps.collect();
        let id = match rect {
            Some(rect) => out.add_rect_face(surface, sense, outer, tidy(rect)),
            None => out.add_face(surface, sense, outer, holes),
        };
        match shells.iter_mut().find(|s| s.0 == shell_of[f]) {
            Some(s) => s.1.push(id),
            None => shells.push((shell_of[f], vec![id])),
        }
    }
    for (_, faces) in shells {
        out.add_shell(faces);
    }
    match out.validate() {
        Ok(()) => Ok(out),
        Err(e) => Err(pinch(&out).map_or_else(|| BooleanError::InvalidResult(format!("{e:?}")), no_thickness)),
    }
}

/// A place where the surface meets itself: an edge with more than two faces,
/// or a vertex whose faces do not form one ring round it.
fn pinch(b: &Brep) -> Option<Vec3> {
    let loops = || b.faces.iter().flat_map(|f| std::iter::once(&f.outer).chain(&f.holes));
    let mut uses = vec![0; b.edges.len()];
    loops().flat_map(|lp| &lp.coedges).for_each(|ce| uses[ce.edge.0] += 1);
    if let Some(e) = uses.iter().position(|&n| n > 2) {
        let (t0, t1) = b.edge_range(EdgeId(e));
        return Some(b.edges[e].curve.point_at((t0 + t1) / 2.0));
    }
    // Each corner of a face joins two edge ends; ends are numbered 2e (start)
    // and 2e + 1 (end).
    let mut ring: Vec<usize> = (0..2 * b.edges.len()).collect();
    for lp in loops() {
        for (i, ce) in lp.coedges.iter().enumerate() {
            let next = lp.coedges[(i + 1) % lp.coedges.len()];
            let (from, to) = (ring[2 * ce.edge.0 + ce.forward as usize], ring[2 * next.edge.0 + !next.forward as usize]);
            ring.iter_mut().filter(|r| **r == from).for_each(|r| *r = to);
        }
    }
    let mut ring_at: HashMap<VertexId, usize> = HashMap::new();
    for (e, edge) in b.edges.iter().enumerate() {
        for (end, v) in [edge.start, edge.end].into_iter().enumerate() {
            if *ring_at.entry(v).or_insert(ring[2 * e + end]) != ring[2 * e + end] {
                return Some(b.point(v));
            }
        }
    }
    None
}

/// A rectangle with rounding removed where it matters: v exactly at a pole,
/// and u in −2π..2π, starting below zero if it would pass 2π (SMLib refuses
/// angles above a full turn).
pub(crate) fn tidy([mut lo, mut hi]: Rect) -> Rect {
    let turns = ((hi[0] / TAU - 1e-12).ceil() - 1.0) * TAU;
    lo[0] -= turns;
    hi[0] -= turns;
    for v in [&mut lo[1], &mut hi[1]] {
        if (v.abs() - FRAC_PI_2).abs() < 1e-12 {
            *v = FRAC_PI_2.copysign(*v);
        }
    }
    [lo, hi]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Profile, Ring};
    use BooleanOp::*;

    fn v(x: f64, y: f64, z: f64) -> Vec3 {
        Vec3::new(x, y, z)
    }
    fn block() -> Brep {
        Brep::make_box(v(0.0, 0.0, 0.0), 10.0, 8.0, 4.0)
    }
    fn rod(x: f64, y: f64, z: f64, r: f64, h: f64) -> Brep {
        Brep::make_cylinder(v(x, y, z), r, h)
    }
    #[track_caller]
    fn check(name: &str, r: &Brep, counts: (usize, usize, usize), volume: f64, area: f64) {
        assert_eq!(r.validate(), Ok(()), "{name}");
        assert!((r.volume() - volume).abs() < 1e-9 * volume.max(1.0), "{name}: volume {} not {volume}", r.volume());
        assert!((r.surface_area() - area).abs() < 1e-9 * area.max(1.0), "{name}: area {} not {area}", r.surface_area());
        assert_eq!(r.counts(), counts, "{name}");
    }

    #[test]
    fn a_curve_is_only_dropped_if_it_misses_the_box() {
        let cube = Extent { lo: [-1.0; 3], hi: [1.0; 3], slack: 0.0 };
        let line = |o: Vec3, d: Vec3| Curve::Line { origin: o, dir: d.normalize() };
        let z = v(0.0, 0.0, 1.0);
        // A line from far away, through a corner and just past it.
        assert!(cube.may_hold(&line(v(500.0, 0.0, 0.0), v(1.0, 0.0, 0.0))));
        assert!(cube.may_hold(&line(v(1.99, 0.0, 0.0), v(-1.0, 1.0, 0.0))));
        assert!(!cube.may_hold(&line(v(2.1, 0.0, 0.0), v(-1.0, 1.0, 0.0))));
        // Circles round the box, through it, and one that only dips in.
        assert!(!cube.may_hold(&circle(v(0.0, 0.0, 0.0), z, 1.5)));
        assert!(cube.may_hold(&circle(v(0.0, 0.0, 0.0), z, 1.2)));
        assert!(cube.may_hold(&circle(v(100.0, 0.0, 0.0), z, 99.01)));
        assert!(!cube.may_hold(&circle(v(100.0, 0.0, 0.0), z, 98.9)));
        // Whatever passes through a box, sampled finely, is never dropped.
        let mut r = Random(7);
        let mut held = 0;
        for _ in 0..2000 {
            let mut between = |lo: f64, hi: f64| lo + (hi - lo) * r.real();
            let mut p = |k: f64| v(between(-k, k), between(-k, k), between(-k, k));
            let (c, axis) = (p(4.0), p(1.0).normalize());
            let x = plane_x(axis);
            let (a, b) = (between(0.5, 5.0), between(0.1, 1.0));
            let e = Curve::Ellipse { center: c, axis, ref_dir: x, x_radius: a, y_radius: a * b };
            for curve in [line(c, axis), circle(c, axis, a), e] {
                let (t0, t1) = curve.period().map_or((-12.0, 12.0), |turn| (0.0, turn));
                let inside = |p: Vec3| [p.x, p.y, p.z].iter().all(|x| x.abs() <= 1.0);
                if (0..500).any(|k| inside(curve.point_at(t0 + (t1 - t0) * k as f64 / 500.0))) {
                    held += 1;
                    assert!(cube.may_hold(&curve), "{curve:?}");
                }
            }
        }
        assert!(held > 500, "{held}");
    }

    #[test]
    fn holes_and_bosses_are_exact() {
        let cut = |tool: &Brep| block().boolean(tool, Difference).unwrap();
        check("through hole", &cut(&rod(5.0, 4.0, -1.0, 2.0, 6.0)), (10, 15, 7), 320.0 - 16.0 * PI, 304.0 + 8.0 * PI);
        check("flush through hole", &cut(&rod(5.0, 4.0, 0.0, 2.0, 4.0)), (10, 15, 7), 320.0 - 16.0 * PI, 304.0 + 8.0 * PI);
        check("blind hole", &cut(&rod(5.0, 4.0, 2.0, 2.0, 6.0)), (10, 15, 8), 320.0 - 8.0 * PI, 304.0 + 8.0 * PI);
        check("notch in an edge", &cut(&rod(5.0, 0.0, -1.0, 2.0, 6.0)), (12, 18, 8), 320.0 - 8.0 * PI, 288.0 + 4.0 * PI);
        check("scooped corner", &cut(&rod(0.0, 0.0, -1.0, 2.0, 6.0)), (10, 15, 7), 320.0 - 4.0 * PI, 304.0 - 2.0 * PI - 16.0 + 4.0 * PI);
        let boss = block().boolean(&rod(5.0, 4.0, 4.0, 2.0, 3.0), Union).unwrap();
        check("boss", &boss, (10, 15, 8), 320.0 + 12.0 * PI, 304.0 + 12.0 * PI);
        // A counterbore, drilled in two steps.
        let bored = cut(&rod(5.0, 4.0, -1.0, 1.0, 6.0)).boolean(&rod(5.0, 4.0, 3.0, 2.0, 5.0), Difference).unwrap();
        check("counterbore", &bored, (12, 18, 9), 320.0 - 3.0 * PI - 4.0 * PI, 304.0 + 6.0 * PI + 4.0 * PI - 2.0 * PI);
        assert_eq!(bored.genus(), Some(1));
    }

    #[test]
    fn a_plug_fills_its_hole_again() {
        let hole = rod(5.0, 4.0, 0.0, 2.0, 4.0);
        let back = block().boolean(&hole, Difference).unwrap().boolean(&hole, Union).unwrap();
        check("plugged", &back, (8, 12, 6), 320.0, 304.0);
    }

    #[test]
    fn a_circle_that_touches_a_side_cuts_cleanly() {
        // Turned off the axes, the touching points carry rounding errors.
        let a = v(1.0, 2.0, 3.0).normalize();
        let m = [plane_x(a), a.cross(plane_x(a)), a];
        let bar = turned(&Brep::make_box(v(-1.0, -0.5, 2.0), 1.0, 3.0, 2.5), m);
        let outside = bar.boolean(&turned(&rod(1.5, 1.5, 2.0, 1.5, 1.5), m), Difference).unwrap();
        check("rod beside", &outside, (8, 12, 6), 7.5, 26.0);
        // The rod is wider than the box but level with its far side.
        let b = turned(&Brep::make_box(v(0.0, 0.5, 1.0), 3.0, 2.0, 3.5), m);
        let c = turned(&rod(1.5, 0.5, 1.0, 2.0, 3.0), m);
        let [u, i] = [Union, Intersection].map(|op| b.boolean(&c, op).unwrap().volume());
        assert!((u + i - 21.0 - 12.0 * PI).abs() < 1e-9);
    }

    #[test]
    fn points_on_a_chord_are_placed_right() {
        // A half disc: its middle chord pieces pass through points whose
        // triangle areas round to either sign.
        for k in 0..200 {
            let a = v((k as f64).sin(), (k as f64 * 1.7).cos(), 0.3).normalize();
            let x = plane_x(a);
            let c = Curve::Circle { center: x * 0.1, axis: a, ref_dir: x, radius: 1.5 };
            let disc = Arc { curve: c.clone(), t0: 0.2, t1: 0.2 + TAU, forward: true };
            // `disc` is looked at in four pieces; take points on their chords.
            for q in 0..4 {
                let (s, e) = (disc.point(q as f64 / 4.0), disc.point((q + 1) as f64 / 4.0));
                for t in [0.25, 0.5, 0.6] {
                    for arc in [disc.clone(), disc.reversed()] {
                        assert_eq!(place_in_arcs([arc].iter(), a, s + (e - s) * t, 1e-9), Place::In, "{k} {q} {t}");
                    }
                }
            }
        }
    }

    #[test]
    fn slots_join_flat_and_round_sides_smoothly() {
        // A box with a half round at each end, its sides tangent to them.
        let bar = Brep::make_box(v(0.0, -1.0, 0.0), 6.0, 2.0, 3.0);
        let slot = bar.boolean(&rod(0.0, 0.0, 0.0, 1.0, 3.0), Union).unwrap().boolean(&rod(6.0, 0.0, 0.0, 1.0, 3.0), Union).unwrap();
        check("slot", &slot, (8, 12, 6), 3.0 * (12.0 + PI), 2.0 * (12.0 + PI) + 3.0 * (12.0 + TAU));
        let plate = Brep::make_box(v(-5.0, -5.0, 0.0), 16.0, 10.0, 3.0);
        let cut = plate.boolean(&slot, Difference).unwrap();
        // Each round end is one face, though the rod's seam was on one of
        // them, and its angles stay within a turn.
        let rects: Vec<Rect> = cut.faces.iter().filter_map(|f| f.uv_rect).collect();
        assert_eq!(rects.len(), 2);
        assert!(rects.iter().all(|[lo, hi]| lo[0] > -TAU && hi[0] <= TAU + 1e-9), "{rects:?}");
        check("slotted plate", &cut, (16, 24, 10), 480.0 - 3.0 * (12.0 + PI), 320.0 + 156.0 - 2.0 * (12.0 + PI) + 3.0 * (12.0 + TAU));
    }

    #[test]
    fn coaxial_rods_stack_and_nest() {
        let a = rod(0.0, 0.0, 0.0, 2.0, 3.0);
        let stacked = a.boolean(&rod(0.0, 0.0, 3.0, 2.0, 4.0), Union).unwrap();
        check("same radius, end to end", &stacked, (2, 3, 3), 28.0 * PI, 8.0 * PI + 28.0 * PI);
        let overlapping = a.boolean(&rod(0.0, 0.0, 1.0, 2.0, 4.0), Union).unwrap();
        check("same radius, overlapping", &overlapping, (2, 3, 3), 20.0 * PI, 8.0 * PI + 20.0 * PI);
        let common = a.boolean(&rod(0.0, 0.0, 1.0, 2.0, 4.0), Intersection).unwrap();
        check("common part", &common, (2, 3, 3), 8.0 * PI, 8.0 * PI + 8.0 * PI);
        let pipe = a.boolean(&rod(0.0, 0.0, -1.0, 1.0, 5.0), Difference).unwrap();
        check("pipe", &pipe, (4, 6, 4), 9.0 * PI, 6.0 * PI + 18.0 * PI);
        assert_eq!(pipe.genus(), Some(1));
    }

    #[test]
    fn parallel_rods_cross_in_straight_lines() {
        // Two circles of radius 2, centres 2 apart: a lens of area
        // 2r² acos(d/2r) − (d/2)√(4r² − d²).
        let lens = 8.0 * 0.5_f64.acos() - 12.0_f64.sqrt();
        let (a, b) = (rod(0.0, 0.0, 0.0, 2.0, 3.0), rod(2.0, 0.0, 0.0, 2.0, 3.0));
        let both = a.boolean(&b, Union).unwrap();
        let (round, total) = (4.0 * PI, 8.0 * PI - lens);
        // Each keeps 240° of its wall outside the other.
        check("union", &both, (4, 6, 4), 3.0 * total, 2.0 * total + 3.0 * 2.0 * 2.0 * (4.0 * PI / 3.0));
        check("lens", &a.boolean(&b, Intersection).unwrap(), (4, 6, 4), 3.0 * lens, 2.0 * lens + 3.0 * 2.0 * 2.0 * (2.0 * PI / 3.0));
        let moon = a.boolean(&b, Difference).unwrap();
        check("moon", &moon, (4, 6, 4), 3.0 * (round - lens), 2.0 * (round - lens) + 3.0 * 2.0 * TAU);
    }

    #[test]
    fn balls_are_cut_square_to_any_direction() {
        let ball = |x, y, z, r| Brep::make_sphere(v(x, y, z), r);
        let pocket = block().boolean(&ball(5.0, 4.0, 4.0, 2.0), Difference).unwrap();
        check("pocket in the top", &pocket, (10, 14, 7), 320.0 - 16.0 * PI / 3.0, 304.0 + 4.0 * PI);
        // The sphere's axis has to turn to follow X.
        let side = block().boolean(&ball(10.0, 4.0, 2.0, 1.5), Difference).unwrap();
        check("pocket in a side", &side, (10, 14, 7), 320.0 - 2.25 * PI, 304.0 + 2.25 * PI);
        let hollow = block().boolean(&ball(5.0, 4.0, 2.0, 1.0), Difference).unwrap();
        check("enclosed hollow", &hollow, (10, 13, 7), 320.0 - 4.0 * PI / 3.0, 304.0 + 4.0 * PI);
        assert_eq!(hollow.piece_counts(), (1, 1));
        // Two unit balls a unit apart share two caps of height 1/2.
        let cap = PI * 0.25 * (3.0 - 0.5) / 3.0;
        let pair = ball(0.0, 0.0, 0.0, 1.0).boolean(&ball(0.6, 0.0, 0.8, 1.0), Union).unwrap();
        check("two balls", &pair, (3, 3, 2), 8.0 * PI / 3.0 - 2.0 * cap, 8.0 * PI - 2.0 * PI);
        // A ball on the end of a rod, level with its rim.
        let capped = rod(0.0, 0.0, 0.0, 1.0, 3.0).boolean(&ball(0.0, 0.0, 3.0, 1.0), Union).unwrap();
        check("round-ended rod", &capped, (3, 4, 3), 3.0 * PI + 2.0 * PI / 3.0, PI + 6.0 * PI + TAU);
    }

    #[test]
    fn cones_and_tori_are_cut_round_and_through_their_axis() {
        let cone = Brep::revolve(&[[0.0, 0.0], [3.0, 0.0], [0.0, 6.0]]);
        let slab = Brep::make_box(v(-9.0, -9.0, 2.0), 18.0, 18.0, 9.0);
        let base = cone.boolean(&slab, Difference).unwrap();
        check("cone cut across", &base, (2, 3, 3), 18.0 * PI - 16.0 * PI / 3.0, 13.0 * PI + 5.0 * PI * 5.0_f64.sqrt());
        let half_space = Brep::make_box(v(-9.0, 0.0, -9.0), 18.0, 18.0, 18.0);
        let half = cone.boolean(&half_space, Intersection).unwrap();
        check("half a cone", &half, (3, 4, 3), 9.0 * PI, 4.5 * PI + 18.0 + 1.5 * PI * 45.0_f64.sqrt());
        let ring = Brep::make_torus(v(0.0, 0.0, 0.0), 5.0, 1.0);
        let top = ring.boolean(&Brep::make_box(v(-9.0, -9.0, 0.0), 18.0, 18.0, 9.0), Intersection).unwrap();
        check("half a ring, flat side down", &top, (2, 3, 2), 5.0 * PI * PI, 10.0 * PI * PI + 20.0 * PI);
        let bow = ring.boolean(&half_space, Intersection).unwrap();
        check("half a ring, cut through", &bow, (2, 3, 3), 5.0 * PI * PI, 10.0 * PI * PI + TAU);
    }

    #[test]
    fn unions_and_intersections_add_up() {
        // V(A ∪ B) + V(A ∩ B) = V(A) + V(B), and A − B with A ∩ B makes A.
        let drilled = block().boolean(&rod(5.0, 4.0, -1.0, 2.0, 6.0), Difference).unwrap();
        let plate = Profile { outer: Ring::Circle { center: v(4.0, 4.0, 0.0), radius: 3.5 }, holes: vec![Ring::Circle { center: v(5.0, 4.0, 0.0), radius: 1.0 }] };
        let turned = Brep::revolve(&[[1.0, 0.0], [3.0, 0.0], [3.0, 2.0], [1.5, 2.5], [1.0, 1.0]]);
        let cases = [
            ("block and rod through its corner", block(), rod(9.0, 7.0, 1.0, 2.5, 9.0)),
            ("drilled block and pipe", drilled.clone(), Brep::extrude(&plate, 3.0)),
            ("block and larger ball", block(), Brep::make_sphere(v(5.0, 4.0, 8.0), 4.5)),
            ("turned part and rod", turned.clone(), rod(0.0, 0.0, 0.5, 2.0, 1.0)),
            ("turned part and slab", turned, Brep::make_box(v(-5.0, -5.0, 0.5), 10.0, 10.0, 1.0)),
        ];
        for (name, a, b) in cases {
            let [u, i, d] = [Union, Intersection, Difference].map(|op| a.boolean(&b, op).unwrap_or_else(|e| panic!("{name} {op:?}: {e}")));
            let near = |x: f64, y: f64| (x - y).abs() < 1e-9 * (a.volume() + b.volume());
            assert!(near(u.volume() + i.volume(), a.volume() + b.volume()), "{name}");
            assert!(near(d.volume() + i.volume(), a.volume()), "{name}");
            assert!(near(d.boolean(&i, Union).unwrap_or_else(|e| panic!("{name} rejoined: {e}")).volume(), a.volume()), "{name}");
        }
    }

    /// A small repeatable random number generator (xorshift).
    struct Random(u64);
    impl Random {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) % n
        }
        /// A multiple of 1/2, so that faces often line up or touch.
        fn half(&mut self, lo: i64, hi: i64) -> f64 {
            (lo * 2 + self.below(((hi - lo) * 2 + 1) as u64) as i64) as f64 / 2.0
        }
        fn real(&mut self) -> f64 {
            self.below(1 << 40) as f64 / (1u64 << 40) as f64
        }
    }

    /// The solid turned so that x, y, z become the columns of `m`.
    fn turned(b: &Brep, m: [Vec3; 3]) -> Brep {
        let turn = |p: Vec3| m[0] * p.x + m[1] * p.y + m[2] * p.z;
        b.carried(&turn, &turn)
    }

    fn random_solid(r: &mut Random) -> Brep {
        let (x, y, z) = (r.half(-2, 2), r.half(-2, 2), r.half(-2, 2));
        let size = |r: &mut Random| r.half(1, 4);
        match r.below(8) {
            0 | 1 => Brep::make_box(v(x, y, z), size(r), size(r), size(r)),
            2 => rod(x, y, z, size(r) / 2.0, size(r)),
            3 => rod(x, y, z - 4.0, 0.15 + 0.1 * size(r), 8.0),
            4 => Brep::make_sphere(v(x, y, z), size(r) / 2.0),
            5 => Brep::make_torus(v(0.0, 0.0, z), 2.0 + size(r) / 2.0, 1.0),
            6 => {
                // With an arc up its side, bulging out or in, so that its
                // centre may lie on either side of the axis, and a rounded rim.
                let (wide, high) = (size(r) + 1.0, size(r));
                let corner = |x: f64, y: f64, bulge: f64| crate::Corner { point: v(x, y, 0.0), bulge };
                let side = [-0.2, 0.1, 0.3, 0.6][r.below(4) as usize];
                let rim = [0.0, 2f64.sqrt() - 1.0][r.below(2) as usize];
                let inner = [0.0, 0.5][r.below(2) as usize];
                let outline = [
                    corner(inner, 0.0, 0.0),
                    corner(wide, 0.0, side),
                    corner(wide, high, rim),
                    corner(wide - 1.0, high + 1.0, 0.0),
                    corner(inner, high + 1.0, 0.0),
                ];
                match r.below(4) {
                    0 => Brep::revolve_path_part(&outline, FRAC_PI_2 * (1 + r.below(3)) as f64),
                    _ => Brep::revolve_path(&outline),
                }
            }
            _ => {
                let profile = [[0.5, 0.0], [size(r), 0.0], [1.0, size(r)], [0.5, 1.0]];
                match r.below(4) {
                    0 => Brep::revolve(&profile),
                    quarters => Brep::revolve_part(&profile, FRAC_PI_2 * quarters as f64),
                }
            }
        }
    }

    /// Random solids, combined up to three times over, each result compared
    /// point by point with its inputs: (done, unsupported, refused).
    fn random_case(case: u64, verbose: bool) -> [u32; 3] {
        let mut counts = [0; 3];
        let r = &mut Random(0x9e37_79b9_7f4a_7c15 ^ (case + 1).wrapping_mul(0xbf58_476d_1ce4_e5b9));
        let frame = |r: &mut Random| {
            let a = v(r.real() - 0.5, r.real() - 0.5, r.real() - 0.5).normalize();
            [plane_x(a), a.cross(plane_x(a)), a]
        };
        let m = if r.below(3) == 0 { [v(1.0, 0.0, 0.0), v(0.0, 1.0, 0.0), v(0.0, 0.0, 1.0)] } else { frame(r) };
        let mut a = turned(&random_solid(r), m);
        for _ in 0..3 {
            // Now and then at an angle of its own.
            let own = frame(r);
            let tilt = r.below(3) == 0;
            let b = turned(&random_solid(r), if tilt { own } else { m });
            let op = [Union, Difference, Intersection][r.below(3) as usize];
            let result = match a.boolean(&b, op) {
                Ok(s) => s,
                Err(e) => {
                    counts[if matches!(e, BooleanError::Unsupported(_)) { 1 } else { 2 }] += 1;
                    if verbose {
                        println!("case {case} {op:?}: {}", e.to_string().chars().take(150).collect::<String>());
                    }
                    continue;
                }
            };
            counts[0] += 1;
            let (pa, pb, pr) = (patches(&a), patches(&b), patches(&result));
            for _ in 0..40 {
                let p = v(12.0 * r.real() - 6.0, 12.0 * r.real() - 6.0, 12.0 * r.real() - 6.0) * 0.7;
                let [ia, ib, ir] = [&pa, &pb, &pr].map(|s| if s.is_empty() { Some(false) } else { inside(s, p, 40.0, 1e-9) });
                let (Some(ia), Some(ib), Some(ir)) = (ia, ib, ir) else { continue };
                let expected = match op {
                    Union => ia || ib,
                    Difference => ia && !ib,
                    Intersection => ia && ib,
                };
                assert_eq!(ir, expected, "case {case} {op:?} at {p:?}");
            }
            if result.faces.is_empty() {
                break;
            }
            a = result;
        }
        counts
    }

    /// `CURVED_CASES` sets how many cases, from number `CURVED_FIRST`.
    #[test]
    fn random_results_hold_the_right_points() {
        let number = |name: &str| std::env::var(name).ok().and_then(|n| n.parse::<u64>().ok());
        let (cases, first) = (number("CURVED_CASES").unwrap_or(200), number("CURVED_FIRST").unwrap_or(0));
        let verbose = number("CURVED_CASES").is_some();
        let next = std::sync::atomic::AtomicU64::new(first);
        let work = || {
            let mut sum = [0; 3];
            loop {
                let case = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if case >= first + cases {
                    return sum;
                }
                let counts = random_case(case, verbose);
                (0..3).for_each(|k| sum[k] += counts[k]);
            }
        };
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let sums: Vec<[u32; 3]> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
            handles.into_iter().map(|h| h.join().expect("a wrong result")).collect()
        });
        let [done, unsupported, refused] = [0, 1, 2].map(|k| sums.iter().map(|s| s[k]).sum::<u32>());
        println!("{done} done, {unsupported} unsupported, {refused} refused as invalid");
        assert!(done as u64 > cases, "{done} done, {unsupported} unsupported, {refused} refused as invalid");
    }

    #[test]
    fn agrees_with_the_flat_method_on_boxes() {
        let cube = |x, y, z, s| Brep::make_box(v(x, y, z), s, s, s);
        for (a, b) in [
            (cube(0.0, 0.0, 0.0, 2.0), cube(1.0, 1.0, 1.0, 2.0)),
            (cube(0.0, 0.0, 0.0, 2.0), cube(2.0, 0.0, 0.0, 2.0)),
            (cube(0.0, 0.0, 0.0, 4.0), cube(1.0, 1.0, 2.0, 2.0)),
            (cube(0.0, 0.0, 0.0, 4.0), cube(1.0, 1.0, 1.0, 2.0)),
            (cube(0.0, 0.0, 0.0, 4.0), cube(1.0, 1.0, -1.0, 6.0)),
            (cube(0.0, 0.0, 0.0, 2.0), cube(5.0, 0.0, 0.0, 2.0)),
        ] {
            for op in [Union, Difference, Intersection] {
                let (flat, curved) = (a.boolean(&b, op).unwrap(), boolean(&a, &b, op, &[&a, &b].map(|s| s.bounding_box().unwrap()), 10.0).unwrap());
                assert_eq!(curved.counts(), flat.counts(), "{op:?}");
                assert_eq!(curved.shells.len(), flat.shells.len(), "{op:?}");
                assert!((curved.volume() - flat.volume()).abs() < 1e-9);
            }
        }
    }

    /// ∫ f over a..b by Simpson's rule, for functions smooth enough.
    fn integrate(f: impl Fn(f64) -> f64, a: f64, b: f64) -> f64 {
        let n = 20_000;
        let h = (b - a) / n as f64;
        (0..=n).map(|i| f(a + h * i as f64) * if i == 0 || i == n { 1.0 } else if i % 2 == 1 { 4.0 } else { 2.0 }).sum::<f64>() * h / 3.0
    }

    /// A large box whose only side near the origin is the plane through `p`
    /// with normal `n`; the box is behind it.
    fn behind(p: Vec3, n: Vec3, size: f64) -> Brep {
        let n = n.normalize();
        let x = plane_x(n);
        let b = turned(&Brep::make_box(v(-size, -size, -2.0 * size), 2.0 * size, 2.0 * size, 2.0 * size), [x, n.cross(x), n]);
        moved(&b, p)
    }

    fn moved(b: &Brep, by: Vec3) -> Brep {
        let mut b = b.clone();
        b.vertices.iter_mut().for_each(|v| v.point = v.point + by);
        for e in &mut b.edges {
            match &mut e.curve {
                Curve::Line { origin: c, .. } | Curve::Circle { center: c, .. } | Curve::Ellipse { center: c, .. } => *c = *c + by,
                Curve::Traced(_) => unimplemented!(),
            }
        }
        for f in &mut b.faces {
            match &mut f.surface {
                Surface::Plane { origin: o, .. }
                | Surface::Cylinder { origin: o, .. }
                | Surface::Cone { origin: o, .. }
                | Surface::Torus { origin: o, .. }
                | Surface::Sphere { center: o, .. } => *o = *o + by,
            }
        }
        b
    }

    #[test]
    fn slanting_cuts_through_rods_are_ellipses() {
        // A rod of radius 2 cut through (0, 0, 5) at 30° and at 60°.
        for slope in [(PI / 6.0).tan(), (PI / 3.0).tan()] {
            let stub = rod(0.0, 0.0, 0.0, 2.0, 20.0).boolean(&behind(v(0.0, 0.0, 5.0), v(-slope, 0.0, 1.0), 30.0), Intersection).unwrap();
            // Its mean height is 5; the cut is a circle stretched by √(1 + slope²).
            let area = 4.0 * PI + 20.0 * PI + 4.0 * PI * slope.hypot(1.0);
            check("slanted stub", &stub, (2, 3, 3), 20.0 * PI, area);
            assert_eq!(stub.edges.iter().filter(|e| matches!(e.curve, Curve::Ellipse { .. })).count(), 1);
        }
        // Through the base: a hoof, of volume ⅔ r² h and curved area 2 r h.
        let hoof = rod(0.0, 0.0, 0.0, 2.0, 20.0).boolean(&behind(v(0.0, 0.0, 0.0), v(-1.5, 0.0, 1.0), 30.0), Intersection).unwrap();
        check("hoof", &hoof, (2, 3, 3), 8.0, 2.0 * PI + 12.0 + 2.0 * PI * 1.5_f64.hypot(1.0));
    }

    #[test]
    fn slanting_cuts_through_cones() {
        let cone = Brep::revolve(&[[0.0, 0.0], [3.0, 0.0], [0.0, 6.0]]);
        // An ellipse: the part above the plane is a slanted cone, with volume
        // a third of its base times its height.
        let top = cone.boolean(&behind(v(0.0, 0.0, 3.0), v(-0.5, 0.0, 1.0), 30.0), Difference).unwrap();
        assert_eq!(top.validate(), Ok(()));
        let Some(Curve::Ellipse { x_radius, y_radius, .. }) = top.edges.iter().map(|e| &e.curve).find(|c| matches!(c, Curve::Ellipse { .. })) else {
            panic!("an ellipse")
        };
        let expected = PI * x_radius * y_radius * (3.0 / 0.5_f64.hypot(1.0)) / 3.0;
        assert!((top.volume() - expected).abs() < 1e-12 * 10.0, "{} {expected}", top.volume());
        // A hyperbola: the wall x = 1 leaves the part 1 < x < 3, whose slice
        // at height h is a segment of a circle of radius 3 − h/2.
        let side = cone.boolean(&behind(v(1.0, 0.0, 0.0), v(1.0, 0.0, 0.0), 30.0), Difference).unwrap();
        let segment = |r: f64| r * r * (1.0 / r).min(1.0).acos() - (r * r - 1.0).max(0.0).sqrt();
        // With r = 1 + s², smooth at the top; h = 6 − 2r.
        let volume = integrate(|s| segment(1.0 + s * s) * 4.0 * s, 0.0, 2.0_f64.sqrt());
        assert!((side.volume() - volume).abs() < 1e-10, "{} {volume}", side.volume());
        // A plane through the tip leaves two straight edges.
        let wedge = cone.boolean(&behind(v(0.0, 0.0, 6.0), v(1.0, 0.0, 0.25), 30.0), Difference);
        let wedge = wedge.unwrap();
        assert_eq!(wedge.validate(), Ok(()));
        // Its base is the part of the disc beyond x = 1.5.
        assert!((wedge.volume() - 2.0 * (9.0 * (0.5_f64).acos() - 1.5 * 6.75_f64.sqrt())).abs() < 1e-10, "{}", wedge.volume());
    }

    /// A rod of radius `r` along X, from −5 to 5.
    fn crossbar(r: f64) -> Brep {
        turned(&rod(0.0, 0.0, -5.0, r, 10.0), [v(0.0, 1.0, 0.0), v(0.0, 0.0, 1.0), v(1.0, 0.0, 0.0)])
    }

    #[test]
    fn crossing_rods_of_one_radius_share_the_steinmetz_solid() {
        let (a, b) = (rod(0.0, 0.0, -5.0, 1.5, 10.0), crossbar(1.5));
        let common = a.boolean(&b, Intersection).unwrap();
        // 16 r³ / 3 and 16 r².
        check("Steinmetz solid", &common, (2, 4, 4), 18.0, 36.0);
        let rod_volume = 22.5 * PI;
        let both = a.boolean(&b, Union).unwrap();
        assert!((both.volume() - (2.0 * rod_volume - 18.0)).abs() < 1e-10);
        assert_eq!(both.genus(), Some(0));
        let cut = a.boolean(&b, Difference).unwrap();
        assert!((cut.volume() - (rod_volume - 18.0)).abs() < 1e-10);
        assert_eq!(cut.piece_counts(), (2, 0));
    }

    #[test]
    fn pipes_enter_thicker_ones_in_saddle_shaped_edges() {
        let (a, b) = (rod(0.0, 0.0, -5.0, 2.0, 10.0), crossbar(1.0));
        // Slices y = const are rectangles 2√(4 − y²) by 2√(1 − y²); with
        // y = sin t the integrand is smooth.
        let shared = integrate(|t| 4.0 * (4.0 - t.sin().powi(2)).sqrt() * t.cos().powi(2), -FRAC_PI_2, FRAC_PI_2);
        let common = a.boolean(&b, Intersection).unwrap();
        assert_eq!((common.validate(), common.genus()), (Ok(()), Some(0)));
        assert!((common.volume() - shared).abs() < 1e-10, "{} {shared}", common.volume());
        let drilled = a.boolean(&b, Difference).unwrap();
        assert_eq!((drilled.validate(), drilled.genus()), (Ok(()), Some(1)));
        assert!((drilled.volume() - (40.0 * PI - shared)).abs() < 1e-10);
        // Filling the hole again gives the rod back.
        let filled = drilled.boolean(&common, Union).unwrap();
        check("filled", &filled, (2, 3, 3), 40.0 * PI, 48.0 * PI);
        let tee = a.boolean(&b, Union).unwrap();
        assert!((tee.volume() - (50.0 * PI - shared)).abs() < 1e-10);
        // And a hole drilled on through the crossing.
        let bore = tee.boolean(&rod(0.0, 0.0, -6.0, 0.5, 12.0), Difference).unwrap();
        assert_eq!((bore.validate(), bore.genus()), (Ok(()), Some(1)));
        assert!((bore.volume() - (tee.volume() - 2.5 * PI)).abs() < 1e-10);
    }

    /// A channel in a gently curved bottom, like a boat's: at its ends the two
    /// surfaces part at so small an angle that the edge is only known to about
    /// 1e-12, and integrating along it must not chase that noise.
    #[test]
    fn a_channel_that_runs_out_is_integrated_quickly() {
        let (big, r, down) = (9000.0, 60.0, 48.0);
        let along_y = [v(0.0, 0.0, 1.0), v(1.0, 0.0, 0.0), v(0.0, 1.0, 0.0)];
        let along_x = [v(0.0, 1.0, 0.0), v(0.0, 0.0, 1.0), v(1.0, 0.0, 0.0)];
        let rocker = moved(&turned(&rod(0.0, 0.0, 0.0, big, 1000.0), along_y), v(0.0, -500.0, big));
        let slab = Brep::make_box(v(-700.0, -200.0, -10.0), 1400.0, 400.0, 170.0);
        let hull = slab.boolean(&rocker, Intersection).unwrap();
        let tool = moved(&turned(&rod(0.0, 0.0, 0.0, r, 1600.0), along_x), v(-800.0, 0.0, -down));
        let cut = hull.boolean(&tool, Difference).unwrap();
        cut.validate().unwrap();

        // Across the board the channel is the part of its circle above the
        // bottom, whose height there is `down` + the rocker's rise.
        let end = (big * big - (big - (r - down)).powi(2)).sqrt();
        let removed = integrate(
            |a| {
                let x = end * a.sin();
                let h = (down + big - (big * big - x * x).sqrt()).min(r);
                (r * r * (h / r).acos() - h * (r * r - h * h).sqrt()) * end * a.cos()
            },
            -PI / 2.0,
            PI / 2.0,
        );
        let got = hull.volume() - cut.volume();
        assert!((got / removed - 1.0).abs() < 1e-6, "{got} for {removed}");

        for f in &cut.faces {
            let Some(loops) = cut.face_strands(f) else { continue };
            for strand in loops.iter().flatten().filter(|c| matches!(c.curve, Curve::Traced(_))) {
                let calls = std::cell::Cell::new(0);
                crate::trim::integral(&f.surface, std::iter::once(strand), &|p| {
                    calls.set(calls.get() + 1);
                    [p[0]]
                });
                let each = calls.get() / (strand.t.len() - 1);
                assert!(each < 200, "{each} evaluations for each stretch of {:?}", f.surface);
            }
        }
    }

    #[test]
    fn seams_stop_at_the_poles() {
        // An outline on the ball that crosses the half circle opposite u = 0.
        let ball = Brep::make_sphere(v(0.0, 0.0, 0.0), 2.0);
        let disc = rod(-1.5, 0.0, 0.5, 2.0, 1.0);
        let union = ball.boolean(&disc, Union).unwrap();
        let both = ball.boolean(&disc, Intersection).unwrap();
        assert!((union.volume() + both.volume() - ball.volume() - disc.volume()).abs() < 1e-10);
    }

    #[test]
    fn a_corner_that_just_pokes_through_is_cut_off() {
        // The cone's rim at z = 1 passes 0.01 outside the box's corner.
        let cone = Brep::revolve(&[[0.0, 0.0], [2.5, 0.0], [1.0, 3.5], [0.0, 3.5]]);
        let block = Brep::make_box(v(-2.0, 2.0, 1.0), 2.5, 2.0, 2.5);
        let [union, both] = [Union, Intersection].map(|op| cone.boolean(&block, op).unwrap());
        assert!((union.volume() + both.volume() - cone.volume() - block.volume()).abs() < 1e-10);
        assert!(both.volume() > 1e-3 && both.volume() < 0.1);
    }

    #[test]
    fn thin_tools_in_large_walls_are_found() {
        let m = [v(0.0, 1.0, 0.0), v(0.0, 0.0, 1.0), v(1.0, 0.0, 0.0)];
        let hole = |y: f64, z: f64| turned(&rod(y, z, -6.0, 0.3, 12.0), m);
        let tee = rod(0.0, 0.0, -5.0, 2.0, 10.0).boolean(&crossbar(1.0), Union).unwrap();
        // Through the rod alone, then partly through the crossbar's wall too,
        // and partly through its ends.
        for (y, z) in [(0.8, 2.0), (0.6, 0.5), (0.4, -1.0)] {
            let drilled = tee.boolean(&hole(y, z), Difference).unwrap();
            assert_eq!(drilled.validate(), Ok(()), "{y} {z}");
            let plug = tee.boolean(&hole(y, z), Intersection).unwrap();
            assert!((drilled.volume() + plug.volume() - tee.volume()).abs() < 1e-10, "{y} {z}");
        }
    }

    #[test]
    fn a_box_corner_cuts_a_ball_three_ways() {
        let ball = Brep::make_sphere(v(0.0, 0.0, 0.0), 2.0);
        // Through the centre the cuts are an equator and meridians…
        let eighth = ball.boolean(&Brep::make_box(v(0.0, 0.0, 0.0), 5.0, 5.0, 5.0), Intersection).unwrap();
        check("an eighth of a ball", &eighth, (4, 6, 4), 4.0 * PI / 3.0, 5.0 * PI);
        // …elsewhere they are circles round three different axes.
        let corner = Brep::make_box(v(0.5, 0.5, 0.5), 5.0, 5.0, 5.0);
        let bitten = ball.boolean(&corner, Difference).unwrap();
        let bite = ball.boolean(&corner, Intersection).unwrap();
        // The ball keeps both its poles, so its face has a seam between them.
        assert_eq!(bitten.counts(), (6, 7, 4));
        assert!((bitten.volume() + bite.volume() - 32.0 * PI / 3.0).abs() < 1e-10);
        // Slices z = const of the bite: x, y > ½ inside a circle.
        let slice = |r: f64| {
            let top = (r * r - 0.25_f64).sqrt();
            let under = |x: f64| 0.5 * (x * (r * r - x * x).max(0.0).sqrt() + r * r * (x / r).min(1.0).asin());
            under(top) - under(0.5) - 0.5 * (top - 0.5)
        };
        let expected = integrate(|z| slice((4.0 - z * z).sqrt()), 0.5, 3.5_f64.sqrt());
        assert!((bite.volume() - expected).abs() < 1e-9, "{} {expected}", bite.volume());
    }

    #[test]
    fn rings_are_cut_at_any_slant() {
        // Any plane through the centre halves a ring.
        let ring = Brep::make_torus(v(0.0, 0.0, 0.0), 5.0, 1.0);
        for n in [v(0.1, 0.0, 1.0), v(1.0, 0.0, 1.0), v(1.0, 0.5, 0.3)] {
            let half = ring.boolean(&behind(v(0.0, 0.0, 0.0), n, 30.0), Intersection).unwrap();
            assert_eq!(half.validate(), Ok(()));
            assert!((half.volume() - 5.0 * PI * PI).abs() < 1e-10, "{n:?}: {}", half.volume());
        }
    }

    #[test]
    fn meshes_of_trimmed_faces_are_closed_and_close() {
        let solids = [
            ("tee", rod(0.0, 0.0, -5.0, 2.0, 10.0).boolean(&crossbar(1.0), Union).unwrap()),
            ("cross", rod(0.0, 0.0, -5.0, 1.5, 10.0).boolean(&crossbar(1.5), Union).unwrap()),
            ("bitten ball", Brep::make_sphere(v(0.0, 0.0, 0.0), 2.0).boolean(&Brep::make_box(v(0.5, 0.5, 0.5), 5.0, 5.0, 5.0), Difference).unwrap()),
            ("ball with a hole", Brep::make_sphere(v(0.0, 0.0, 0.0), 2.0).boolean(&rod(0.7, 0.3, -5.0, 0.5, 10.0), Difference).unwrap()),
            ("cut ring", Brep::make_torus(v(0.0, 0.0, 0.0), 5.0, 1.0).boolean(&behind(v(0.0, 0.0, 0.3), v(0.1, 0.0, 1.0), 30.0), Intersection).unwrap()),
            ("cut cone", Brep::revolve(&[[0.0, 0.0], [3.0, 0.0], [0.0, 6.0]]).boolean(&crossbar(0.8), Difference).unwrap_or_else(|e| panic!("{e}"))),
        ];
        for (name, solid) in solids {
            let mesh = solid.tessellate();
            let bits = |p: Vec3| [p.x, p.y, p.z].map(|x| (x + 0.0).to_bits());
            let mut sides: HashMap<_, i32> = HashMap::new();
            let (mut volume, mut area) = (0.0, 0.0);
            for t in &mesh {
                volume += t[0].dot(t[1].cross(t[2])) / 6.0;
                area += 0.5 * (t[1] - t[0]).cross(t[2] - t[0]).length();
                for k in 0..3 {
                    let (a, b) = (bits(t[k]), bits(t[(k + 1) % 3]));
                    *sides.entry((a, b)).or_default() += 1;
                    *sides.entry((b, a)).or_default() -= 1;
                }
            }
            assert!(sides.values().all(|&n| n == 0), "{name}: {} open sides", sides.values().filter(|&&n| n != 0).count());
            assert!((volume / solid.volume() - 1.0).abs() < 0.01, "{name}: volume {volume}, not {}", solid.volume());
            assert!((area / solid.surface_area() - 1.0).abs() < 0.01, "{name}: area {area}, not {}", solid.surface_area());
            let (lo, hi) = solid.bounding_box().unwrap();
            assert!(mesh.iter().flatten().all(|p| [p.x - lo.x, p.y - lo.y, p.z - lo.z, hi.x - p.x, hi.y - p.y, hi.z - p.z].iter().all(|&d| d > -1e-9)), "{name}");
        }
    }

    #[test]
    fn refuses_surfaces_that_nearly_touch() {
        // Pipes whose radii differ by a millionth part: their saddles almost meet.
        let near = rod(0.0, 0.0, -5.0, 1.5, 10.0).boolean(&crossbar(1.5 - 1e-6), Union);
        assert!(near.is_err(), "{near:?}");
        // A ball resting inside a pipe touches it at one point.
        let ball = Brep::make_sphere(v(1.0, 0.0, 0.0), 1.0);
        assert!(matches!(rod(0.0, 0.0, -5.0, 2.0, 10.0).boolean(&ball, Difference), Err(BooleanError::Unsupported(_))));
    }

    #[test]
    fn refuses_results_without_thickness() {
        // A rod lying against a block's side, and a hole that just reaches it.
        let beside = block().boolean(&rod(5.0, -2.0, 0.0, 2.0, 4.0), Union);
        assert!(matches!(beside, Err(BooleanError::InvalidResult(_))), "{beside:?}");
        let grazing = block().boolean(&rod(5.0, 2.0, -1.0, 2.0, 6.0), Difference);
        assert!(matches!(grazing, Err(BooleanError::InvalidResult(_))), "{grazing:?}");
        // A box standing with an edge against a rod's wall.
        let edge_on = rod(0.0, 0.0, 0.0, 2.0, 4.0).boolean(&Brep::make_box(v(2.0, 0.0, 1.0), 3.0, 3.0, 1.0), Union);
        assert!(matches!(edge_on, Err(BooleanError::InvalidResult(_))), "{edge_on:?}");
        // Cutting with a rod that only touches changes nothing.
        let same = block().boolean(&rod(5.0, -2.0, 0.0, 2.0, 4.0), Difference).unwrap();
        check("untouched", &same, (8, 12, 6), 320.0, 304.0);
    }
}
