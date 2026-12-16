//! Curves in which two surfaces cross and which have no simpler form, such as
//! the saddle-shaped edge where a pipe enters a thicker one.
//!
//! A `Traced` curve is defined by its two surfaces. It keeps a chain of points
//! on both, but only to say which parameter is where: a point between two of
//! them is found by solving for the place where both surfaces and a plane
//! across the chain meet, so it is exact to rounding, not interpolated.

use crate::{Curve, Surface, Vec3};
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::sync::Arc;

type P2 = [f64; 2];

#[derive(Debug)]
pub struct Traced {
    surfaces: [Surface; 2],
    /// Points in order; a closed curve's last one is its first.
    points: Vec<Vec3>,
    /// The parameter at each point: the length of the chain up to it.
    at: Vec<f64>,
    closed: bool,
}

impl Traced {
    fn new(surfaces: [Surface; 2], points: Vec<Vec3>, closed: bool) -> Traced {
        let mut at = vec![0.0];
        for w in points.windows(2) {
            at.push(at[at.len() - 1] + (w[1] - w[0]).length());
        }
        Traced { surfaces, points, at, closed }
    }

    pub fn surfaces(&self) -> &[Surface; 2] {
        &self.surfaces
    }

    /// First and last parameter.
    pub fn range(&self) -> (f64, f64) {
        (self.at[0], self.at[self.at.len() - 1])
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// The parameters of the points it keeps.
    pub(crate) fn marks(&self) -> &[f64] {
        &self.at
    }

    /// The link of the chain holding `t`, and `t` within the curve's range.
    fn link(&self, t: f64) -> (usize, f64) {
        let (lo, hi) = self.range();
        let t = if self.closed { lo + (t - lo).rem_euclid(hi - lo) } else { t.clamp(lo, hi) };
        (self.at.partition_point(|&x| x <= t).clamp(1, self.at.len() - 1) - 1, t)
    }

    fn direction(&self, k: usize) -> Vec3 {
        (self.points[k + 1] - self.points[k]) * (1.0 / (self.at[k + 1] - self.at[k]))
    }

    pub(crate) fn point_at(&self, t: f64) -> Vec3 {
        let (k, t) = self.link(t);
        let d = self.direction(k);
        let s = t - self.at[k];
        if s == 0.0 {
            return self.points[k];
        }
        let guess = self.points[k] + d * s;
        solve(&self.surfaces, guess, d).unwrap_or(guess)
    }

    /// The point at `t` and the derivative there.
    pub(crate) fn at(&self, t: f64) -> (Vec3, Vec3) {
        let (k, t) = self.link(t);
        let (p, d) = (self.point_at(t), self.direction(k));
        let along = self.surfaces[0].normal_at(p).cross(self.surfaces[1].normal_at(p));
        // A step of dt moves the plane across the chain by dt.
        (p, along * (1.0 / along.dot(d)))
    }

    /// For a point on the curve, its parameter; for others, about the nearest.
    pub(crate) fn param_of(&self, p: Vec3) -> f64 {
        let mut best = (f64::INFINITY, self.at[0]);
        for k in 0..self.points.len() - 1 {
            let d = self.direction(k);
            let s = (p - self.points[k]).dot(d).clamp(0.0, self.at[k + 1] - self.at[k]);
            let gap = (self.points[k] + d * s - p).length();
            if gap < best.0 {
                best = (gap, self.at[k] + s);
            }
        }
        best.1
    }

    /// The same curve run the other way: parameter t becomes −t.
    pub(crate) fn reversed(&self) -> Traced {
        Traced {
            surfaces: self.surfaces.clone(),
            points: self.points.iter().rev().copied().collect(),
            at: self.at.iter().rev().map(|t| -t).collect(),
            closed: self.closed,
        }
    }

    /// The same curve with everything it is made of carried along by a
    /// rotation and a shift.
    pub(crate) fn carried(&self, point: impl Fn(Vec3) -> Vec3, surface: impl Fn(&Surface) -> Surface) -> Traced {
        Traced {
            surfaces: [surface(&self.surfaces[0]), surface(&self.surfaces[1])],
            points: self.points.iter().map(|&p| point(p)).collect(),
            at: self.at.clone(),
            closed: self.closed,
        }
    }
}

impl Curve {
    /// The curve in which two surfaces cross near the given points, which must
    /// follow it closely: each is moved onto both surfaces. None if they do
    /// not cross there at a clear angle.
    pub fn traced(surfaces: [Surface; 2], points: &[Vec3], closed: bool) -> Option<Curve> {
        let n = points.len();
        let mut on = Vec::with_capacity(n + 1);
        for (i, &p) in points.iter().enumerate() {
            let next = if i + 1 < n { points[i + 1] } else { points[if closed { 0 } else { i }] };
            let before = if i > 0 { points[i - 1] } else { points[if closed { n - 1 } else { 0 }] };
            let q = solve(&surfaces, p, (next - before).normalize())?;
            if surfaces[0].normal_at(q).cross(surfaces[1].normal_at(q)).length() < FLAT_ANGLE {
                return None;
            }
            on.push(q);
        }
        if closed {
            on.push(on[0]);
        }
        (on.len() > 2 || (on.len() == 2 && !closed)).then(|| Curve::Traced(Arc::new(Traced::new(surfaces, on, closed))))
    }
}

/// Surfaces crossing at less than this (the sine of the angle) are taken to
/// touch: where they meet cannot be found reliably.
const FLAT_ANGLE: f64 = 1e-4;

/// The point near `q` on both surfaces and on the plane through `q` square to
/// `n` (Newton's method). None if it does not settle.
fn solve(surfaces: &[Surface; 2], q: Vec3, n: Vec3) -> Option<Vec3> {
    let mut p = q;
    let mut last = f64::INFINITY;
    for _ in 0..30 {
        let (a, b) = (surfaces[0].normal_at(p), surfaces[1].normal_at(p));
        let (bn, na, ab) = (b.cross(n), n.cross(a), a.cross(b));
        let det = a.dot(bn);
        if det.abs() < 1e-9 {
            return None;
        }
        let step = (bn * surfaces[0].signed_distance(p) + na * surfaces[1].signed_distance(p) + ab * (p - q).dot(n)) * (1.0 / det);
        p = p - step;
        let size = step.length();
        if size == 0.0 || (size < 1e-11 * (1.0 + p.length()) && size >= 0.5 * last) {
            return Some(p);
        }
        last = size;
    }
    (last < 1e-9 * (1.0 + p.length())).then_some(p)
}

// ───────────────────────────── Searching ────────────────────────────

/// How much more than a face a window shows on each side, as a part of its
/// width.
const MARGIN: f64 = 0.06;

/// The part of a surface worth searching: a little more than a face.
#[derive(Debug, Clone)]
pub(crate) struct Window {
    pub surface: Surface,
    pub lo: P2,
    pub hi: P2,
}

impl Window {
    /// The (u, v) rectangle lo..hi of a surface and some margin round it.
    pub fn around(surface: Surface, mut lo: P2, mut hi: P2) -> Window {
        let turns = surface.turns();
        for k in 0..2 {
            let more = MARGIN * (hi[k] - lo[k]);
            (lo[k], hi[k]) = (lo[k] - more, hi[k] + more);
            if turns[k] && hi[k] - lo[k] >= TAU {
                (lo[k], hi[k]) = (lo[k], lo[k] + TAU);
            }
        }
        if let Some(tip) = surface.tip_angle() {
            // The stretch of v where ρ > 0, a whole number of turns from 0.
            let turns = ((lo[1] + hi[1]) / 2.0 / TAU).round() * TAU;
            (lo[1], hi[1]) = (lo[1].max(turns - tip), hi[1].min(turns + tip));
        }
        match surface {
            Surface::Sphere { .. } => (lo[1], hi[1]) = (lo[1].max(-FRAC_PI_2), hi[1].min(FRAC_PI_2)),
            Surface::Cone { radius, semi_angle, .. } => lo[1] = lo[1].max(-radius / semi_angle.tan()),
            _ => {}
        }
        Window { surface, lo, hi }
    }

    /// How wide the margin round the face is at a point `p` of the surface.
    fn margin(&self, p: Vec3) -> f64 {
        let scale = match self.surface {
            Surface::Plane { .. } => [1.0, 1.0],
            _ => [self.surface.profile(self.surface.uv_of(p)[1]).0, self.surface.v_scale()],
        };
        let width = |k: usize| self.hi[k] - self.lo[k];
        let edges = (0..2).filter(|&k| !self.surface.turns()[k] || width(k) < TAU - 1e-9);
        edges.map(|k| scale[k] * width(k) * MARGIN / (1.0 + 2.0 * MARGIN)).fold(f64::INFINITY, f64::min)
    }

    /// Whether everything the window shows is further than `reach` from `p`.
    /// May say no when it is.
    fn out_of_reach(&self, p: Vec3, reach: f64) -> bool {
        let outside = |x: f64, k: usize| (self.lo[k] - x).max(x - self.hi[k]);
        let Some((o, a, _)) = self.surface.revolution() else {
            let uv = self.surface.uv_of(p);
            return (0..2).any(|k| outside(uv[k], k) > reach);
        };
        let h = (p - o).dot(a);
        let rho = (p - o - a * h).length();
        // An angle seen from `far` away changes by no more than this.
        let outside_angle = |x: f64, k: usize, far: f64| {
            let width = self.hi[k] - self.lo[k];
            let past = (x - self.lo[k]).rem_euclid(TAU) - width;
            far > reach && past > 0.0 && past.min(TAU - width - past) > (reach / far).asin()
        };
        outside_angle(self.surface.uv_of(p)[0], 0, rho)
            || match self.surface {
                Surface::Plane { .. } => unreachable!("has no axis"),
                Surface::Cylinder { .. } | Surface::Cone { .. } => outside(h, 1) > reach,
                Surface::Sphere { .. } => outside_angle(h.atan2(rho), 1, rho.hypot(h)),
                Surface::Torus { major_radius, .. } => outside_angle(h.atan2(rho - major_radius), 1, (rho - major_radius).hypot(h)),
            }
    }

    fn holds(&self, p: Vec3) -> bool {
        let uv = self.surface.uv_of(p);
        let turns = self.surface.turns();
        (0..2).all(|k| {
            let (lo, hi) = (self.lo[k], self.hi[k]);
            if turns[k] { hi - lo >= TAU - 1e-9 || (uv[k] - lo).rem_euclid(TAU) <= hi - lo } else { (lo..=hi).contains(&uv[k]) }
        })
    }
}

/// All curves in which two surfaces cross within both windows; they may run on
/// a little outside. The first window's surface must be curved. An error is a
/// place, one that `matters`, where they touch or nearly so.
///
/// No curve is missed, however small: the first surface is divided into cells,
/// and a cell is put aside only when the other surface is out of its reach, or
/// when the distance to that surface grows so steadily across it that no
/// closed curve fits inside. Each cell of the second kind gives a point from
/// which to follow a curve.
pub(crate) fn crossings(f: &Window, g: &Window, matters: &dyn Fn(Vec3) -> bool, size: f64, tol: f64) -> Result<Vec<Curve>, Vec3> {
    let surfaces = [f.surface.clone(), g.surface.clone()];
    let mut curves: Vec<Curve> = Vec::new();
    // Start with cells that turn by at most π/8 and are not too long.
    let middle = [0, 1].map(|k| (f.lo[k] + f.hi[k]) / 2.0);
    let turns = f.surface.turns();
    let count = |k: usize| {
        let width = f.hi[k] - f.lo[k];
        let angle = k == 0 || turns[1] || matches!(f.surface, Surface::Sphere { .. });
        let cells = if angle { width / (PI / 8.0) } else { width / f.surface.profile(middle[1]).0.max(width / 32.0) };
        cells.ceil().max(1.0) as usize
    };
    let (nu, nv) = (count(0), count(1));
    let at = |k: usize, i: usize, n: usize| f.lo[k] + (f.hi[k] - f.lo[k]) * i as f64 / n as f64;
    let mut cells: Vec<(P2, P2)> =
        (0..nu).flat_map(|i| (0..nv).map(move |j| (i, j))).map(|(i, j)| ([at(0, i, nu), at(1, j, nv)], [at(0, i + 1, nu), at(1, j + 1, nv)])).collect();

    let mut looked_at = 0;
    while let Some((lo, hi)) = cells.pop() {
        let s = |u: f64, v: f64| f.surface.point_at(u, v);
        let (um, vm) = ((lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0);
        let c = s(um, vm);
        let rim = [s(lo[0], lo[1]), s(hi[0], lo[1]), s(lo[0], hi[1]), s(hi[0], hi[1]), s(um, lo[1]), s(um, hi[1]), s(lo[0], vm), s(hi[0], vm)];
        let reach = 1.05 * rim.iter().map(|&p| (p - c).length()).fold(0.0, f64::max);
        let gap = g.surface.signed_distance(c);
        if gap.abs() > reach || g.out_of_reach(c, reach) {
            continue;
        }
        looked_at += 1;
        // How fast the angle between the surfaces can change: their
        // curvatures where they are tightest in reach.
        let tightest = |s: &Surface, reach: f64| {
            let k = s.curvature(c);
            if k == 0.0 { 0.0 } else { k / (1.0 - k * reach).max(0.0) }
        };
        let kg = tightest(&g.surface, gap.abs() + 2.0 * reach);
        let varies = matches!(f.surface, Surface::Cone { .. }) || f.surface.reaches_axis();
        let kf = if varies { tightest(&f.surface, reach) } else { f.surface.curvature(c) };
        let slope = f.surface.normal_at(c).cross(g.surface.normal_at(c)).length();
        // Across the cell the distance changes by its slope and its bend.
        if gap.abs() > slope * reach + (kf + kg) * reach * reach {
            continue;
        }
        let steady = (kf + kg) * reach < 0.25 && slope > 4.0 * (kf + kg) * reach;
        if steady {
            let along = f.surface.normal_at(c).cross(g.surface.normal_at(c)).normalize();
            let Some(p) = solve(&surfaces, c, along) else { continue };
            if (p - c).length() > 4.0 * reach || curves.iter().any(|c| c.distance(p) <= 10.0 * tol) {
                continue;
            }
            if f.holds(p) && g.holds(p) {
                if let Some(curve) = follow(f, g, &surfaces, p, matters, size)? {
                    curves.push(curve);
                }
                continue;
            }
            // A curve that crosses a face in this cell is in the window all
            // through the cell, if that is smaller than the margin.
            if reach < f.margin(p).min(g.margin(p)) / 6.0 {
                continue;
            }
        }
        if (!steady && reach < 1e-5 * size) || looked_at > 200_000 {
            if matters(c) || looked_at > 200_000 {
                return Err(c);
            }
            continue;
        }
        let across = (s(hi[0], vm) - s(lo[0], vm)).length();
        let up = (s(um, hi[1]) - s(um, lo[1])).length();
        if across >= up {
            cells.extend([(lo, [um, hi[1]]), ([um, lo[1]], hi)]);
        } else {
            cells.extend([(lo, [hi[0], vm]), ([lo[0], vm], hi)]);
        }
    }
    Ok(curves)
}

/// The curve through `start`, followed both ways until it closes or leaves a
/// window. None if no two points of it were found.
fn follow(f: &Window, g: &Window, surfaces: &[Surface; 2], start: Vec3, matters: &dyn Fn(Vec3) -> bool, size: f64) -> Result<Option<Curve>, Vec3> {
    let tangent = |p: Vec3| surfaces[0].normal_at(p).cross(surfaces[1].normal_at(p));
    let mut halves: [Vec<Vec3>; 2] = [Vec::new(), Vec::new()];
    for (half, way) in halves.iter_mut().zip([1.0, -1.0]) {
        let first = tangent(start).normalize() * way;
        let (mut p, mut d) = (start, first);
        let mut step = (0.1 / (surfaces[0].curvature(p) + surfaces[1].curvature(p)).max(1e-30)).min(size / 16.0);
        loop {
            // Back at the start?
            let home = start - p;
            if half.len() >= 3 && home.length() <= 1.3 * step && home.dot(d) > 0.0 && d.dot(first) > 0.9 {
                if home.length() < 0.1 * step {
                    half.pop();
                }
                let points = [start].into_iter().chain(half.iter().copied()).chain([start]).collect();
                return Ok(Some(Curve::Traced(Arc::new(Traced::new(surfaces.clone(), points, true)))));
            }
            // Where the surfaces are nearly tangent another branch of the
            // curve may be close: keep steps short against that distance.
            let bend = surfaces[0].curvature(p) + surfaces[1].curvature(p);
            step = step.min(0.3 * tangent(p).length() / bend.max(1e-30));
            // The next point, if the curve bends only a little on the way.
            let next = solve(surfaces, p + d * step, d).and_then(|q| {
                let chord = q - p;
                let along = tangent(q);
                let e = along.normalize() * along.dot(d).signum();
                let middle = solve(surfaces, p + chord * 0.5, chord.normalize())?;
                let bends = d.dot(e) < 0.99 || chord.normalize().dot(d) < 0.99 || (middle - p - chord * 0.5).length() > 0.05 * chord.length();
                (!bends && along.length() > FLAT_ANGLE).then_some((q, e))
            });
            match next {
                Some((q, e)) => {
                    if d.dot(e) > 0.998 {
                        step = (step * 1.4).min(size / 8.0);
                    }
                    half.push(q);
                    (p, d) = (q, e);
                    if !f.holds(p) || !g.holds(p) {
                        break;
                    }
                }
                None => {
                    step *= 0.5;
                    if step < 1e-7 * size {
                        if matters(p) {
                            return Err(p);
                        }
                        break;
                    }
                }
            }
            if half.len() > 20_000 {
                return Err(p);
            }
        }
    }
    let [forward, back] = halves;
    let points: Vec<Vec3> = back.into_iter().rev().chain([start]).chain(forward).collect();
    Ok((points.len() > 1).then(|| Curve::Traced(Arc::new(Traced::new(surfaces.clone(), points, false)))))
}

#[cfg(test)]
mod tests {
    use super::*;

    const X: Vec3 = Vec3::new(1.0, 0.0, 0.0);
    const Z: Vec3 = Vec3::new(0.0, 0.0, 1.0);
    const O: Vec3 = Vec3::new(0.0, 0.0, 0.0);

    fn pipe(axis: Vec3, ref_dir: Vec3, radius: f64) -> Window {
        Window::around(Surface::Cylinder { origin: O, axis, ref_dir, radius }, [0.0, -5.0], [TAU, 5.0])
    }

    #[test]
    fn crossing_pipes_meet_in_two_closed_curves() {
        let (a, b) = (pipe(Z, X, 2.0), pipe(X, Z, 1.0));
        let curves = crossings(&a, &b, &|_| true, 10.0, 1e-7).unwrap();
        assert_eq!(curves.len(), 2);
        for c in &curves {
            let Curve::Traced(t) = c else { panic!() };
            assert!(t.is_closed());
            let (lo, hi) = t.range();
            // |x| = √(4 − y²) along y² + z² = 1.
            for k in 0..1000 {
                let s = lo + (hi - lo) * k as f64 / 1000.0;
                let p = c.point_at(s);
                assert!((p.y.hypot(p.z) - 1.0).abs() < 1e-14 && (p.x.hypot(p.y) - 2.0).abs() < 1e-14);
                assert!((c.param_of(p) - s).abs() < 1e-9);
                let (h, d) = (1e-6, c.derivative_at(s));
                let slope = (c.point_at(s + h) - c.point_at(s - h)) * (0.5 / h);
                // (The speed has a small jump at each stored point.)
                assert!(d.cross(slope).length() < 1e-5, "{s}: {d:?} {slope:?}");
            }
        }
    }

    #[test]
    fn small_closed_curves_are_found() {
        // A ball poking through a large cylinder by less and less.
        for k in 1..7 {
            let depth = 10f64.powi(-k);
            let center = Vec3::new(50.0 - 1.0 + depth, 0.0, 0.3);
            let ball = Window::around(Surface::Sphere { center, axis: Z, ref_dir: X, radius: 1.0 }, [0.0, -FRAC_PI_2], [TAU, FRAC_PI_2]);
            let wall = Window::around(Surface::Cylinder { origin: O, axis: Z, ref_dir: X, radius: 50.0 }, [0.0, -5.0], [TAU, 5.0]);
            let found = crossings(&ball, &wall, &|_| true, 100.0, 1e-6).map(|c| c.len());
            // The closest are too flat for this size of model, and refused.
            assert!(if k < 5 { found == Ok(1) } else { found.is_err() || found == Ok(1) }, "{depth}: {found:?}");
            let inside = Window { surface: Surface::Sphere { center: Vec3::new(49.0 - depth, 0.0, 0.3), axis: Z, ref_dir: X, radius: 1.0 }, ..ball };
            assert!(!matches!(crossings(&inside, &wall, &|_| true, 100.0, 1e-6), Ok(c) if !c.is_empty()));
        }
    }

    #[test]
    fn touching_surfaces_are_an_error_where_it_matters() {
        let (a, b) = (pipe(Z, X, 1.0), pipe(X, Z, 1.0));
        assert!(crossings(&a, &b, &|_| true, 10.0, 1e-7).is_err(), "equal pipes touch at two points");
    }
}
