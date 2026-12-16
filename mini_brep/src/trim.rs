//! Outlines of faces on any surface: arcs, and the loops they form.
//!
//! On a surface of revolution u is an angle, so an outline that runs round
//! the axis does not close in (u, v). Such a face is cut open along a seam,
//! an edge it uses twice, and then every loop can be unrolled into a closed
//! (u, v) curve. At a sphere's pole or a cone's tip all u are one point; a
//! loop through it jumps in u there, along v = const.

use crate::{Curve, GEOMETRY_TOLERANCE, Surface, Vec3, plane_x, segments_for};
use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

pub(crate) type P2 = [f64; 2];

// ───────────────────────────── Arcs ─────────────────────────────

/// The part t0..t1 (t0 < t1) of a curve, run along forwards or backwards.
#[derive(Debug, Clone)]
pub(crate) struct Arc {
    pub curve: Curve,
    pub t0: f64,
    pub t1: f64,
    pub forward: bool,
}

/// The point of an arc nearest to another point.
pub(crate) struct Nearest {
    pub t: f64,
    distance: f64,
    /// It is one of the arc's ends.
    at_end: bool,
}

impl Arc {
    /// Parameter a fraction `s` of the way along, in the running direction.
    pub fn at(&self, s: f64) -> f64 {
        self.t0 + (self.t1 - self.t0) * if self.forward { s } else { 1.0 - s }
    }
    pub fn point(&self, s: f64) -> Vec3 {
        self.curve.point_at(self.at(s))
    }
    pub fn reversed(&self) -> Arc {
        Arc { forward: !self.forward, ..self.clone() }
    }
    pub(crate) fn direction_at(&self, t: f64) -> Vec3 {
        let d = self.curve.derivative_at(t).normalize();
        if self.forward { d } else { -d }
    }
    /// Unit direction of travel a fraction `s` of the way along.
    pub fn direction(&self, s: f64) -> Vec3 {
        self.direction_at(self.at(s))
    }
    /// Whether it is a line or a circle.
    pub fn is_simple(&self) -> bool {
        matches!(self.curve, Curve::Line { .. } | Curve::Circle { .. })
    }

    pub(crate) fn nearest(&self, p: Vec3) -> Nearest {
        let gap = |t: f64| (self.curve.point_at(t) - p).length();
        let end = || {
            let (a, b) = (gap(self.t0), gap(self.t1));
            let (t, distance) = if a <= b { (self.t0, a) } else { (self.t1, b) };
            Nearest { t, distance, at_end: true }
        };
        if self.is_simple() {
            let t = within(&self.curve, self.curve.param_of(p), self.t0);
            return if t > self.t0 && t < self.t1 { Nearest { t, distance: gap(t), at_end: false } } else { end() };
        }
        // The distance may have several low points: where its slope turns from
        // falling to rising. Find each that could be the lowest. Of two
        // within one step either may be found: they differ by a few parts in
        // a million, and only for points out at the centre of curvature.
        let slopes = |t: f64| {
            let (q, d) = self.curve.point_and_derivative(t);
            ((q - p).dot(d), d.dot(d))
        };
        let at: Vec<(f64, f64, f64)> = breaks(&self.curve, self.t0, self.t1)
            .into_iter()
            .map(|t| {
                let (q, d) = self.curve.point_and_derivative(t);
                (t, (q - p).length(), (q - p).dot(d))
            })
            .collect();
        let lowest = at.iter().map(|x| x.1).fold(f64::INFINITY, f64::min);
        let fast = speed(&self.curve);
        let mut best = end();
        for w in at.windows(2) {
            let ((mut lo, low_gap, falls), (mut hi, high_gap, rises)) = (w[0], w[1]);
            if falls > 0.0 || rises <= 0.0 || low_gap.min(high_gap) > lowest + fast * (hi - lo) {
                continue;
            }
            let mut t = if low_gap < high_gap { lo } else { hi };
            for round in 0..200 {
                let (s, dd) = slopes(t);
                if s > 0.0 { hi = t } else { lo = t }
                let next = t - s / dd;
                // Near the curve's centre of curvature such steps are far too
                // short: halve the interval now and then.
                let next = if s == 0.0 { t } else if next > lo && next < hi && round % 4 != 3 { next } else { (lo + hi) / 2.0 };
                let done = (next - t).abs() <= 1e-14 * (1.0 + t.abs());
                t = next;
                if done {
                    break;
                }
            }
            let distance = gap(t);
            if distance < best.distance {
                best = Nearest { t, distance, at_end: false };
            }
        }
        best
    }

    pub fn distance(&self, p: Vec3) -> f64 {
        self.nearest(p).distance
    }

    /// Whether the arc runs along all or part of `other`, either way.
    fn lies_along(&self, other: &Arc, tol: f64) -> bool {
        [0.0, 0.5, 1.0].into_iter().all(|s| other.distance(self.point(s)) <= 10.0 * tol)
    }

    /// No point of the arc is nearer to `p` than this; quick to tell.
    fn at_least(&self, p: Vec3) -> f64 {
        (self.point(0.5) - p).length() - speed(&self.curve) * (self.t1 - self.t0) / 2.0
    }

    /// The arc cut at those of `points` that lie inside it, in running order.
    /// A closed curve starts and ends at the first of them.
    pub fn split(&self, points: &[Vec3], tol: f64) -> Vec<Arc> {
        let eps = tol / speed(&self.curve);
        let turn = self.curve.period();
        let closed = turn.filter(|turn| self.t1 - self.t0 > turn - eps);
        let mut ts: Vec<f64> = Vec::new();
        for &p in points {
            if self.curve.distance(p) > tol {
                continue;
            }
            let mut t = within(&self.curve, self.curve.param_of(p), self.t0);
            if closed.is_some_and(|turn| t > self.t0 + turn - eps) {
                t = self.t0;
            }
            let inside = closed.is_some() || (t > self.t0 + eps && t < self.t1 - eps);
            if inside && ts.iter().all(|&x| (x - t).abs() > eps) {
                ts.push(t);
            }
        }
        ts.sort_by(f64::total_cmp);
        if let Some(turn) = closed {
            if ts.is_empty() {
                return vec![self.clone()];
            }
            ts.push(ts[0] + turn);
        } else {
            ts.insert(0, self.t0);
            ts.push(self.t1);
        }
        let mut arcs: Vec<Arc> = ts.windows(2).map(|w| Arc { t0: w[0], t1: w[1], ..self.clone() }).collect();
        if !self.forward {
            arcs.reverse();
        }
        arcs
    }
}

/// `t` moved by whole turns of the curve to lie in `from`..`from` + a turn.
fn within(curve: &Curve, t: f64, from: f64) -> f64 {
    curve.period().map_or(t, |turn| from + (t - from).rem_euclid(turn))
}

/// The greatest length per unit of the curve's parameter.
fn speed(curve: &Curve) -> f64 {
    match *curve {
        Curve::Line { .. } => 1.0,
        Curve::Circle { radius, .. } => radius,
        Curve::Ellipse { x_radius, y_radius, .. } => x_radius.max(y_radius),
        // It runs at the speed of its chain, over the cosine of a few degrees.
        Curve::Traced(_) => 1.05,
    }
}

/// Parameters from t0 to t1, both included, between which the curve is smooth
/// and turns by little.
fn breaks(curve: &Curve, t0: f64, t1: f64) -> Vec<f64> {
    match curve {
        Curve::Line { .. } => vec![t0, t1],
        Curve::Circle { .. } | Curve::Ellipse { .. } => {
            let n = segments_for(t1 - t0);
            (0..=n).map(|i| if i == n { t1 } else { t0 + (t1 - t0) * i as f64 / n as f64 }).collect()
        }
        Curve::Traced(c) => {
            let marks = c.marks();
            let mut ts: Vec<f64> = match curve.period() {
                // The last mark is the first again.
                Some(_) => marks[1..].iter().map(|&t| within(curve, t, t0)).collect(),
                None => marks.to_vec(),
            };
            ts.retain(|&t| t > t0 && t < t1);
            ts.sort_by(f64::total_cmp);
            ts.insert(0, t0);
            ts.push(t1);
            ts
        }
    }
}

/// Every parameter from t0 to t1 at which the curve may not be smooth, and
/// enough others to follow its shape.
pub(crate) fn all_steps(curve: &Curve, t0: f64, t1: f64) -> Vec<f64> {
    let mut ts = steps(curve, t0, t1);
    ts.extend(breaks(curve, t0, t1));
    ts.sort_by(f64::total_cmp);
    ts.dedup();
    ts
}

/// Parameters at which an edge is drawn: the same for every face that uses
/// it, so that their triangles fit together.
pub(crate) fn steps(curve: &Curve, t0: f64, t1: f64) -> Vec<f64> {
    let mut ts = breaks(curve, t0, t1);
    if !matches!(curve, Curve::Traced(_)) {
        return ts;
    }
    // Leave out stored points that crowd the ends, then halve the steps.
    if ts.len() > 3 && ts[1] - ts[0] < 0.3 * (ts[2] - ts[1]) {
        ts.remove(1);
    }
    let n = ts.len();
    if n > 3 && ts[n - 1] - ts[n - 2] < 0.3 * (ts[n - 2] - ts[n - 3]) {
        ts.remove(n - 2);
    }
    let mut out = vec![t0];
    for w in ts.windows(2) {
        out.extend([(w[0] + w[1]) / 2.0, w[1]]);
    }
    out
}

/// Where an arc passes through or touches a surface (it may also lie in it:
/// then nowhere). None is missed: a stretch is put aside only if it is too
/// short to reach the surface, or if the distance to the surface grows
/// steadily along it and does not change sign.
pub(crate) fn pierce(a: &Arc, s: &Surface, tol: f64) -> Vec<Vec3> {
    let gap = |t: f64| s.signed_distance(a.curve.point_at(t));
    let between = |lo: f64, hi: f64, n: usize| (0..=n).map(move |k| lo + (hi - lo) * k as f64 / n as f64);
    if between(a.t0, a.t1, 12).all(|t| gap(t).abs() <= 4.0 * tol) {
        return vec![];
    }
    let fast = speed(&a.curve);
    let mut stretches: Vec<(f64, f64)> = breaks(&a.curve, a.t0, a.t1).windows(2).map(|w| (w[0], w[1])).collect();
    let mut found: Vec<f64> = Vec::new();
    let mut looked_at = 0;
    while let Some((lo, hi)) = stretches.pop() {
        looked_at += 1;
        let (m, half) = ((lo + hi) / 2.0, (hi - lo) / 2.0);
        let (p, reach) = (a.curve.point_at(m), fast * half);
        let d = s.signed_distance(p);
        if d.abs() > reach + tol || looked_at > 100_000 {
            continue;
        }
        let bend = match &a.curve {
            Curve::Line { .. } => 0.0,
            Curve::Traced(_) => {
                let (d0, d1) = (a.curve.derivative_at(lo + 0.01 * half), a.curve.derivative_at(hi - 0.01 * half));
                2.0 * (d1 - d0).length() / (hi - lo)
            }
            _ => fast,
        };
        let k = s.curvature(p);
        let k = if k == 0.0 { 0.0 } else { k / (1.0 - k * (d.abs() + 2.0 * reach)).max(0.0) };
        let slope = s.normal_at(p).dot(a.curve.derivative_at(m)).abs();
        if slope > (k * fast * fast + bend) * half {
            let (mut lo, mut hi) = (lo, hi);
            let rising = gap(hi) > 0.0;
            if (gap(lo) > 0.0) == rising {
                continue;
            }
            for _ in 0..200 {
                let m = 0.5 * (lo + hi);
                if m <= lo || m >= hi {
                    break;
                }
                if (gap(m) > 0.0) == rising { hi = m } else { lo = m }
            }
            found.push(0.5 * (lo + hi));
        } else if reach < 100.0 * tol {
            if d.abs() <= tol {
                found.push(m);
            }
        } else {
            stretches.extend([(lo, m), (m, hi)]);
        }
    }
    // Points between which it stays at the surface are one touching point,
    // not two a rounding error's square root apart.
    found.sort_by(f64::total_cmp);
    let mut groups: Vec<(f64, f64)> = Vec::new();
    for t in found {
        match groups.last_mut() {
            Some(g) if between(g.1, t, 4).all(|t| gap(t).abs() <= 2.0 * tol) => g.1 = t,
            _ => groups.push((t, t)),
        }
    }
    let slope = |t: f64| {
        let p = a.curve.point_at(t);
        s.normal_at(p).dot(a.curve.derivative_at(t))
    };
    let touch = |lo: f64, hi: f64| {
        // Exactly where it turns back, so that it is tangent there.
        let more = 200.0 * tol / fast;
        let (mut lo, mut hi) = ((lo - more).max(a.t0), (hi + more).min(a.t1));
        let m = (lo + hi) / 2.0;
        let rising = slope(hi) > 0.0;
        if (slope(lo) > 0.0) == rising || slope(m).abs() > 0.01 {
            return m;
        }
        for _ in 0..100 {
            let m = 0.5 * (lo + hi);
            if (slope(m) > 0.0) == rising { hi = m } else { lo = m }
        }
        0.5 * (lo + hi)
    };
    groups.into_iter().map(|(lo, hi)| a.curve.point_at(if lo == hi && slope(lo).abs() > 1e-3 { lo } else { touch(lo, hi) })).collect()
}

/// The circle round a surface's axis at v, at parameter t = u.
pub(crate) fn parallel_at(s: &Surface, v: f64) -> Curve {
    let (o, a, x) = s.revolution().expect("curved");
    let (rho, _, h, _) = s.profile(v);
    Curve::Circle { center: o + a * h, axis: a, ref_dir: x, radius: rho }
}

/// The profile line or circle of a surface at u, and its parameter per unit v
/// (it starts at v = 0).
pub(crate) fn meridian_at(s: &Surface, u: f64) -> (Curve, f64) {
    let (o, a, x) = s.revolution().expect("curved");
    let r = x * u.cos() + a.cross(x) * u.sin();
    match *s {
        Surface::Cylinder { radius, .. } => (Curve::Line { origin: o + r * radius, dir: a }, 1.0),
        Surface::Cone { radius, semi_angle, .. } => {
            (Curve::Line { origin: o + r * radius, dir: r * semi_angle.sin() + a * semi_angle.cos() }, 1.0 / semi_angle.cos())
        }
        Surface::Sphere { radius, .. } => (Curve::Circle { center: o, axis: r.cross(a), ref_dir: r, radius }, 1.0),
        Surface::Torus { major_radius, minor_radius, .. } => {
            (Curve::Circle { center: o + r * major_radius, axis: r.cross(a), ref_dir: r, radius: minor_radius }, 1.0)
        }
        Surface::Plane { .. } => unreachable!("curved"),
    }
}

// ───────────────────────────── Sides ────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Place {
    In,
    Boundary,
    Out,
}

/// Points welded together when closer than `tol`.
pub(crate) struct Weld {
    pub points: Vec<Vec3>,
    pub tol: f64,
}

impl Weld {
    pub fn new(tol: f64) -> Weld {
        Weld { points: Vec::new(), tol }
    }
    pub fn id(&mut self, p: Vec3) -> usize {
        match self.points.iter().position(|&q| (q - p).length() <= self.tol) {
            Some(i) => i,
            None => {
                self.points.push(p);
                self.points.len() - 1
            }
        }
    }
}

/// The angle of a direction seen against `n`.
fn heading(n: Vec3, d: Vec3) -> f64 {
    let x = plane_x(n);
    d.dot(n.cross(x)).atan2(d.dot(x))
}

/// The directions in which arcs leave the corner they all start from, as
/// angles round `n`. Two arcs may be tangent there, so they are compared a
/// little way out, all at one distance. That keeps their order, as arcs do
/// not cross before they end.
fn headings<'a>(n: Vec3, arcs: impl Iterator<Item = &'a Arc> + Clone) -> Vec<f64> {
    let out = |a: &Arc, s: f64| (a.point(s) - a.point(0.0)).length();
    let mut distance = f64::INFINITY;
    for a in arcs.clone() {
        let far = [0.25, 0.5, 0.75, 1.0].map(|s| out(a, s)).into_iter().fold(0.0, f64::max);
        distance = distance.min(0.25 * far);
        if !matches!(a.curve, Curve::Line { .. }) {
            let turned = (a.direction(0.0) - a.direction(1e-3)).length();
            distance = distance.min(0.2 * out(a, 1e-3) / turned.max(1e-300));
        }
    }
    arcs.map(|a| {
        if matches!(a.curve, Curve::Line { .. }) {
            return heading(n, a.direction(0.0));
        }
        let (mut lo, mut hi) = (0.0, [0.25, 0.5, 0.75, 1.0].into_iter().find(|&s| out(a, s) >= distance).unwrap_or(1.0));
        for _ in 0..45 {
            let m = (lo + hi) / 2.0;
            if out(a, m) < distance { lo = m } else { hi = m }
        }
        heading(n, a.point(hi) - a.point(0.0))
    })
    .collect()
}

/// Where `p` lies relative to the region to the left of the arcs, all of them
/// and `p` on one surface with normal `normal`. The nearest arc tells: `p`
/// lies to its left or its right. An arc run both ways has the region on both
/// sides. With no arcs at all the region is everything.
pub(crate) fn place_among<'a>(arcs: impl Iterator<Item = &'a Arc>, normal: &dyn Fn(Vec3) -> Vec3, p: Vec3, tol: f64) -> Place {
    let mut all: Vec<(f64, &Arc)> = arcs.map(|a| (a.at_least(p), a)).collect();
    if all.is_empty() {
        return Place::In;
    }
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut best = f64::INFINITY;
    let mut near: Vec<(&Arc, Nearest)> = Vec::new();
    for (at_least, a) in all {
        // Too far off to be nearest or to share the nearest corner.
        if at_least > 1.01 * best + 100.0 * tol {
            break;
        }
        let n = a.nearest(p);
        best = best.min(n.distance);
        near.push((a, n));
    }
    if best <= tol {
        return Place::Boundary;
    }
    let mut corner = None;
    let mut sides: Vec<(&Arc, f64, bool)> = Vec::new();
    for (a, n) in near.iter().filter(|n| n.1.distance <= best * (1.0 + 1e-9) + 0.01 * tol) {
        let m = a.curve.point_at(n.t);
        // Close to an end counts as the end: straight out from a corner
        // where two arcs are tangent, rounding decides which is nearest.
        let gap = |w: Vec3| (w - p).length();
        let ends = [a.point(0.0), a.point(1.0)].into_iter().filter(|&w| (w - m).length() <= 1e-3 * best);
        let end = ends.min_by(|&a, &b| gap(a).total_cmp(&gap(b))).or(n.at_end.then_some(m));
        if let Some(w) = end {
            if corner.is_none_or(|c| gap(w) < gap(c)) {
                corner = Some(w);
            }
        } else {
            sides.push((a, n.distance, (p - m).dot(normal(m).cross(a.direction_at(n.t))) > 0.0));
        }
    }
    let Some(w) = corner else {
        // Towards a cusp two arcs run close together, and only the nearer one
        // counts. A seam's two arcs both do, whichever rounding puts first.
        let &(first, _, left) = sides.iter().min_by(|a, b| a.1.total_cmp(&b.1)).expect("the nearest arc");
        let seam = || sides.iter().any(|&(a, _, left)| left && (a.lies_along(first, tol) || first.lies_along(a, tol)));
        return if left || seam() { Place::In } else { Place::Out };
    };
    // At a corner: turning clockwise from p's direction, the first arc met
    // has p on its left if it leaves the corner, on its right if it arrives.
    let n = normal(w);
    let mut around: Vec<(Arc, bool)> = Vec::new();
    for (a, _) in &near {
        for (s, leaves) in [(0.0, true), (1.0, false)] {
            if (a.point(s) - w).length() <= 10.0 * tol {
                around.push((if leaves { (*a).clone() } else { a.reversed() }, leaves));
            }
        }
    }
    let angles = headings(n, around.iter().map(|a| &a.0));
    let toward = heading(n, p - w);
    let mut first = (f64::INFINITY, false);
    for ((_, leaves), angle) in around.iter().zip(angles) {
        let turn = (toward - angle).rem_euclid(TAU);
        if (turn - first.0).abs() < 1e-7 {
            // An arc run both ways: the region is all round it.
            first.1 |= leaves;
        } else if turn < first.0 {
            first = (turn, *leaves);
        }
    }
    if first.1 { Place::In } else { Place::Out }
}

/// The arcs without those run both ways, such as seams.
pub(crate) fn without_seams(arcs: &[Arc], tol: f64) -> Vec<Arc> {
    let mut gone = vec![false; arcs.len()];
    let ends: Vec<[Vec3; 3]> = arcs.iter().map(|a| [a.point(0.0), a.point(0.5), a.point(1.0)]).collect();
    let near = |a: Vec3, b: Vec3| (a - b).length() <= 10.0 * tol;
    for i in 0..arcs.len() {
        for j in i + 1..arcs.len() {
            if !gone[i] && !gone[j] && near(ends[i][0], ends[j][2]) && near(ends[i][2], ends[j][0]) && arcs[j].distance(ends[i][1]) <= 10.0 * tol {
                // A closed arc must also run the other way.
                let t = arcs[j].nearest(ends[i][1]).t;
                if arcs[i].direction(0.5).dot(arcs[j].direction_at(t)) < 0.0 {
                    (gone[i], gone[j]) = (true, true);
                }
            }
        }
    }
    arcs.iter().zip(gone).filter(|x| !x.1).map(|x| x.0.clone()).collect()
}

// ─────────────────────────── Unrolling ──────────────────────────

/// An arc in its surface's (u, v), as points in running order between which
/// it is smooth and u changes by less than half a turn.
#[derive(Debug, Clone)]
pub(crate) struct Strand {
    pub curve: Curve,
    pub t: Vec<f64>,
    pub uv: Vec<P2>,
    /// Whether the point is one of the edge's `steps`.
    pub step: Vec<bool>,
}

/// How (u, v) change when a point `p` of the surface moves at velocity `d`.
pub(crate) fn uv_rate(s: &Surface, p: Vec3, d: Vec3) -> P2 {
    let Some((o, a, x)) = s.revolution() else {
        let Surface::Plane { normal, .. } = *s else { unreachable!() };
        let x = plane_x(normal);
        return [d.dot(x), d.dot(normal.cross(x))];
    };
    let w = p - o;
    let radial = w - a * w.dot(a);
    let rho = radial.length();
    let r = if rho > 0.0 { radial * (1.0 / rho) } else { x };
    let (_, drho, _, dh) = s.profile(s.uv_of(p)[1]);
    [d.dot(a.cross(r)) / rho.max(1e-300), (d.dot(r) * drho + d.dot(a) * dh) / (drho * drho + dh * dh)]
}

fn at_apex(s: &Surface, v: f64) -> bool {
    !matches!(s, Surface::Plane { .. }) && s.profile(v).0.abs() <= GEOMETRY_TOLERANCE
}

impl Strand {
    pub fn new(s: &Surface, a: &Arc) -> Strand {
        let steps = steps(&a.curve, a.t0, a.t1);
        let mut list: Vec<(f64, bool)> = steps.iter().map(|&t| (t, true)).collect();
        list.extend(breaks(&a.curve, a.t0, a.t1).into_iter().filter(|t| !steps.contains(t)).map(|t| (t, false)));
        list.sort_by(|a, b| a.0.total_cmp(&b.0));
        if !a.forward {
            list.reverse();
        }
        let turns = s.turns();
        let at = |t: f64| s.uv_of(a.curve.point_at(t));
        // At an apex u is taken from just beside it.
        let end = |t: f64, other: f64| {
            let uv = at(t);
            if at_apex(s, uv[1]) { [at(t + (other - t) * 1e-3)[0], uv[1]] } else { uv }
        };
        let last = list.len() - 1;
        let mut out = Strand { curve: a.curve.clone(), t: vec![list[0].0], uv: vec![end(list[0].0, list[last].0)], step: vec![true] };
        for (i, &(t, step)) in list.iter().enumerate().skip(1) {
            let target = if i == last { end(t, list[0].0) } else { at(t) };
            let mut ahead = vec![(t, target, step)];
            while let Some((t, raw, step)) = ahead.pop() {
                let (from, before) = (out.t[out.t.len() - 1], out.uv[out.uv.len() - 1]);
                let next = [0, 1].map(|k| if turns[k] { raw[k] - ((raw[k] - before[k]) / TAU).round() * TAU } else { raw[k] });
                let quick = (0..2).any(|k| turns[k] && (next[k] - before[k]).abs() > 0.8);
                if quick && (t - from).abs() > 1e-9 * (a.t1 - a.t0) {
                    let m = (from + t) / 2.0;
                    ahead.extend([(t, raw, step), (m, at(m), false)]);
                    continue;
                }
                out.t.push(t);
                out.uv.push(next);
                out.step.push(step);
            }
        }
        out
    }

    /// About the length of the arc.
    pub fn size(&self) -> f64 {
        self.t.windows(2).map(|w| (self.curve.point_at(w[1]) - self.curve.point_at(w[0])).length()).sum()
    }

    fn start(&self) -> P2 {
        self.uv[0]
    }
    fn end(&self) -> P2 {
        self.uv[self.uv.len() - 1]
    }
    pub fn shift(&mut self, by: P2) {
        self.uv.iter_mut().for_each(|p| *p = [p[0] + by[0], p[1] + by[1]]);
    }

    /// (u, v) at `t`, which lies between points k and k + 1.
    fn uv_at(&self, s: &Surface, k: usize, t: f64) -> P2 {
        self.uv_of(s, k, t, self.curve.point_at(t))
    }

    /// The same when the point `p` at `t` is known.
    fn uv_of(&self, s: &Surface, k: usize, t: f64, p: Vec3) -> P2 {
        let raw = s.uv_of(p);
        let f = (t - self.t[k]) / (self.t[k + 1] - self.t[k]);
        let turns = s.turns();
        [0, 1].map(|i| {
            let near = self.uv[k][i] + (self.uv[k + 1][i] - self.uv[k][i]) * f;
            if turns[i] { raw[i] - ((raw[i] - near) / TAU).round() * TAU } else { raw[i] }
        })
    }

    /// The (u, v) line it is, if it keeps u or v constant.
    pub fn as_line(&self) -> Option<(P2, P2)> {
        let (a, b) = (self.start(), self.end());
        let spread = |k: usize| {
            let inner = &self.uv[..];
            inner.iter().map(|p| (p[k] - a[k]).abs()).fold(0.0, f64::max)
        };
        let simple = matches!(self.curve, Curve::Line { .. } | Curve::Circle { .. });
        let m = self.uv[self.uv.len() / 2];
        if simple && spread(1) < 1e-9 * (1.0 + a[1].abs()) {
            Some(([a[0], m[1]], [b[0], m[1]]))
        } else if simple && spread(0) < 1e-7 {
            Some(([m[0], a[1]], [m[0], b[1]]))
        } else {
            None
        }
    }

    /// The strand as a smooth piecewise cubic: (parameter, (u, v), change of
    /// (u, v) per unit of it) at its joints. The parameter runs from 0 to the
    /// span the edge has on its own curve.
    pub fn spline(&self, s: &Surface, tol: f64) -> Vec<(f64, P2, P2)> {
        let way = (self.t[self.t.len() - 1] - self.t[0]).signum();
        let joint = |k: usize, t: f64, uv: P2| -> (f64, f64, P2, P2) {
            // Beside an apex, not on it.
            let t_in = if at_apex(s, uv[1]) { t + ((self.t[k] + self.t[k + 1]) / 2.0 - t) * 1e-3 } else { t };
            let d = self.curve.derivative_at(t_in) * way;
            let d = if matches!(self.curve, Curve::Traced(_)) { d.normalize() } else { d };
            (0.0, t, uv, uv_rate(s, self.curve.point_at(t_in), d))
        };
        let mut out = vec![joint(0, self.t[0], self.uv[0])];
        for k in 0..self.t.len() - 1 {
            let mut ahead = vec![(joint(k, self.t[k + 1], self.uv[k + 1]), 0)];
            while let Some((mut next, depth)) = ahead.pop() {
                let last = out[out.len() - 1];
                let width = self.curve.span(last.1, next.1);
                let m = (last.1 + next.1) / 2.0;
                let truth = self.curve.point_at(m);
                let mid = hermite(last.2, last.3, next.2, next.3, width, 0.5);
                // Near an axis u can turn fast: do not let it swing out.
                let turns = s.turns();
                let swings = (0..2).any(|i| {
                    let rise = next.2[i] - last.2[i];
                    turns[i] && [last.3[i], next.3[i]].iter().any(|d| (d * width - rise).abs() > 0.2)
                });
                // Compare across the curve: along it the two may be out of step.
                let off = s.point_at(mid[0], mid[1]) - truth;
                let along = self.curve.derivative_at(m).normalize();
                if ((off - along * off.dot(along)).length() > tol || swings) && depth < 12 {
                    ahead.push((next, depth + 1));
                    ahead.push((joint(k, m, self.uv_at(s, k, m)), depth + 1));
                    continue;
                }
                next.0 = last.0 + width;
                out.push(next);
            }
        }
        out.into_iter().map(|(x, _, p, d)| (x, p, d)).collect()
    }
}

/// The cubic from `p` to `q` with the given end slopes, over a parameter
/// interval `width`, a fraction `f` of the way along.
pub(crate) fn hermite<const N: usize>(p: [f64; N], dp: [f64; N], q: [f64; N], dq: [f64; N], width: f64, f: f64) -> [f64; N] {
    let g = 1.0 - f;
    std::array::from_fn(|i| {
        let (b, c) = (p[i] + dp[i] * width / 3.0, q[i] - dq[i] * width / 3.0);
        g * g * g * p[i] + 3.0 * g * g * f * b + 3.0 * g * f * f * c + f * f * f * q[i]
    })
}

/// A loop in (u, v), each arc starting where the last one ended. `ccw`: does
/// it have its region on the left there? None if it does not close, because
/// it runs round the axis.
pub(crate) fn unroll(s: &Surface, ccw: bool, arcs: &[Arc]) -> Option<Vec<Strand>> {
    let turns = s.turns();
    // Where the next strand starts, given where the last one ended.
    let join = |from: P2, to: P2| -> P2 {
        if at_apex(s, from[1]) && at_apex(s, to[1]) {
            // Round the inside of the corner: on the left at the low end of v.
            let low = match s {
                // A torus has a tip at both ends of v, like a sphere's poles.
                Surface::Sphere { .. } | Surface::Torus { .. } => from[1] - (from[1] / TAU).round() * TAU < 0.0,
                _ => true,
            };
            let by = (to[0] - from[0]).rem_euclid(TAU);
            let small = !(1e-6..=TAU - 1e-6).contains(&by);
            return [from[0] + if low == ccw { if small { TAU } else { by } } else if small { -TAU } else { by - TAU }, to[1]];
        }
        [0, 1].map(|k| if turns[k] { to[k] - ((to[k] - from[k]) / TAU).round() * TAU } else { to[k] })
    };
    let mut out: Vec<Strand> = Vec::with_capacity(arcs.len());
    for a in arcs {
        let mut strand = Strand::new(s, a);
        if let Some(last) = out.last() {
            let (raw, start) = (strand.start(), join(last.end(), strand.start()));
            strand.shift([start[0] - raw[0], start[1] - raw[1]]);
        }
        out.push(strand);
    }
    let (first, last) = (out.first()?.start(), out.last()?.end());
    let back = join(last, first);
    // Whole turns apart, or not at all.
    (0..2).all(|k| !turns[k] || (back[k] - first[k]).abs() < 1.0).then_some(out)
}

/// How fast a point of the surface moves when v changes at unit speed.
fn v_speed(s: &Surface, v: f64) -> f64 {
    match s {
        Surface::Plane { .. } => 1.0,
        _ => {
            let (_, drho, _, dh) = s.profile(v);
            drho.hypot(dh)
        }
    }
}

/// ∮ f(u, v) dv round some unrolled loops, to rounding.
pub(crate) fn integral<'a, const N: usize>(s: &Surface, strands: impl Iterator<Item = &'a Strand>, f: &dyn Fn(P2) -> [f64; N]) -> [f64; N] {
    const NODES: [(f64, f64); 4] = [
        (0.183_434_642_495_649_8, 0.362_683_783_378_362),
        (0.525_532_409_916_329, 0.313_706_645_877_887_3),
        (0.796_666_477_413_626_7, 0.222_381_034_453_374_5),
        (0.960_289_856_497_536_2, 0.101_228_536_290_376_3),
    ];
    let mut sum = [0.0; N];
    for c in strands {
        // The integral over a stretch, and how large it would be if the curve
        // ran straight along v there: rounding is in proportion to that.
        let part = |k: usize, a: f64, b: f64| -> ([f64; N], [f64; N]) {
            let (m, h) = ((a + b) / 2.0, (b - a) / 2.0);
            let (mut out, mut most) = ([0.0; N], [0.0; N]);
            for (x, w) in NODES {
                for t in [m - x * h, m + x * h] {
                    let (p, d) = c.curve.point_and_derivative(t);
                    let rate = uv_rate(s, p, d)[1];
                    let uv = c.uv_of(s, k, t, p);
                    let (y, speed) = (f(uv), d.length() / v_speed(s, uv[1]));
                    for i in 0..N {
                        out[i] += w * h * rate * y[i];
                        most[i] += (w * h * speed * y[i]).abs();
                    }
                }
            }
            (out, most)
        };
        for k in 0..c.t.len() - 1 {
            let (whole, _) = part(k, c.t[k], c.t[k + 1]);
            let mut stack = vec![(c.t[k], c.t[k + 1], whole, f64::INFINITY, 0)];
            while let Some((a, b, whole, before, depth)) = stack.pop() {
                let m = (a + b) / 2.0;
                let ((left, most_left), (right, most_right)) = (part(k, a, m), part(k, m, b));
                let error = |i: usize| (left[i] + right[i] - whole[i]).abs();
                let size = |i: usize| whole[i].abs() + left[i].abs() + right[i].abs();
                let most = |i: usize| most_left[i] + most_right[i];
                // To rounding, in proportion also to `most`: along a curve of
                // nearly constant v the parts themselves all but vanish.
                let exact = (0..N).all(|i| error(i) <= 1e-13 * size(i) + 1e-14 * most(i) + 1e-16);
                // Halving should divide the error by thousands. When it is
                // tiny and no longer falls it is noise: where two surfaces
                // cross at a small angle, points of the curve are uncertain
                // by more than a rounding.
                let change = (0..N).map(|i| error(i) / (size(i) + most(i)).max(1e-300)).fold(0.0, f64::max);
                let near = exact || (change <= 1e-10 && change > 0.1 * before);
                if near || depth >= 12 {
                    for i in 0..N {
                        sum[i] += left[i] + right[i];
                    }
                } else {
                    stack.push((a, m, left, change, depth + 1));
                    stack.push((m, b, right, change, depth + 1));
                }
            }
        }
    }
    sum
}

/// ∮ u dv to a percent or two, from the strands' points alone. None if that
/// would not settle its sign.
fn rough_area(strands: &[Strand]) -> Option<f64> {
    let base = strands.first()?.start();
    let (mut sum, mut size) = (0.0, 0.0);
    for w in strands.iter().flat_map(|c| c.uv.windows(2)) {
        let part = ((w[0][0] + w[1][0]) / 2.0 - base[0]) * (w[1][1] - w[0][1]);
        sum += part;
        size += part.abs();
    }
    (sum.abs() > 0.1 * size).then_some(sum)
}

/// Moves a hole's loop by whole turns to where the outer loop is.
pub(crate) fn move_into(s: &Surface, outer: &[Strand], hole: &mut [Strand]) {
    let turns = s.turns();
    let polygon: Vec<P2> = outer.iter().flat_map(|c| c.uv.iter().copied()).collect();
    let holds = |p: P2| {
        (0..polygon.len()).fold(false, |inside, i| {
            let (a, b) = (polygon[i], polygon[(i + 1) % polygon.len()]);
            inside != ((a[1] > p[1]) != (b[1] > p[1]) && p[0] < a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]))
        })
    };
    let points: Vec<P2> = hole.iter().map(|c| c.uv[c.uv.len() / 2]).collect();
    let shifts = |on: bool| if on { vec![0.0, TAU, -TAU, 2.0 * TAU, -2.0 * TAU] } else { vec![0.0] };
    for by_v in shifts(turns[1]) {
        for by_u in shifts(turns[0]) {
            if points.iter().any(|p| holds([p[0] + by_u, p[1] + by_v])) {
                hole.iter_mut().for_each(|c| c.shift([by_u, by_v]));
                return;
            }
        }
    }
}

/// The (u, v) rectangle a loop runs round exactly, if it does.
pub(crate) fn as_rect(s: &Surface, strands: &[Strand]) -> Option<[P2; 2]> {
    let lines: Vec<(P2, P2)> = strands.iter().map(Strand::as_line).collect::<Option<_>>()?;
    let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for p in lines.iter().flat_map(|l| [l.0, l.1]) {
        for k in 0..2 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let on_side = |l: &(P2, P2)| {
        (0..2).any(|k| [lo[k], hi[k]].iter().any(|x| (l.0[k] - x).abs() < 1e-6 && (l.1[k] - x).abs() < 1e-6))
    };
    let [area] = integral(s, strands.iter(), &|p| [p[0]]);
    let whole = (hi[0] - lo[0]) * (hi[1] - lo[1]);
    (lines.iter().all(on_side) && (area.abs() - whole).abs() < 1e-6 * whole).then_some([lo, hi])
}

// ───────────────────────────── Loops ────────────────────────────

/// Follows arcs, each with the region to its left, into closed loops of
/// indices. Where several meet at a vertex, the next one is the first
/// clockwise from where this one came from, which keeps to the same region.
/// None if a chain does not close.
pub(crate) fn trace(arcs: &[Arc], ends: &[(usize, usize)], normal: &dyn Fn(Vec3) -> Vec3) -> Option<Vec<Vec<usize>>> {
    let mut leaving: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, e) in ends.iter().enumerate() {
        leaving.entry(e.0).or_default().push(i);
    }
    let next = |i: usize| -> Option<usize> {
        let here = leaving.get(&ends[i].1)?;
        if let [only] = here[..] {
            return Some(only);
        }
        let back = arcs[i].reversed();
        let n = normal(back.point(0.0));
        let angles = headings(n, std::iter::once(&back).chain(here.iter().map(|&j| &arcs[j])));
        // Clockwise angle; the way back itself comes last.
        let turn = |k: usize| {
            let turn = (angles[0] - angles[k + 1]).rem_euclid(TAU);
            if (1e-7..=TAU - 1e-7).contains(&turn) { turn } else { TAU }
        };
        (0..here.len()).min_by(|&a, &b| turn(a).total_cmp(&turn(b))).map(|k| here[k])
    };
    let mut used = vec![false; arcs.len()];
    let mut loops = Vec::new();
    for start in 0..arcs.len() {
        if used[start] {
            continue;
        }
        let (mut chain, mut i) = (Vec::new(), start);
        loop {
            if used[i] {
                return None;
            }
            used[i] = true;
            chain.push(i);
            i = next(i)?;
            if i == start {
                break;
            }
        }
        loops.push(chain);
    }
    Some(loops)
}

/// A face's loops, the outer one first.
pub(crate) type Outline = Vec<Vec<Arc>>;

/// A surface's normal, on the side away from the solid.
pub(crate) fn outward(s: &Surface, sense: bool) -> impl Fn(Vec3) -> Vec3 {
    let s = s.clone();
    move |p| if sense { s.normal_at(p) } else { -s.normal_at(p) }
}

/// The faces that arcs, each with the region to its left, bound on a surface.
/// Seams are added where an outline runs round the axis. A sphere may be
/// given another axis, so that none of the arcs passes close to a pole. None
/// if the arcs do not close. There must be at least one.
///
/// Where possible no face winds round by more than a turn in u or v, as a
/// spiral strip would: BrepArray has no range for one.
pub(crate) fn faces_on(s: &Surface, sense: bool, arcs: &[Arc], tol: f64) -> Option<(Surface, Vec<Outline>)> {
    let s = with_clear_poles(s, arcs);
    let within = |turns| cut_open(&s, sense, arcs, turns, tol);
    within(1.0).or_else(|| within(f64::INFINITY)).map(|faces| (s.clone(), faces))
}

/// The faces, none of which goes round by more than `turns`.
fn cut_open(s: &Surface, sense: bool, arcs: &[Arc], turns: f64, tol: f64) -> Option<Vec<Outline>> {
    let close = |seams: &[Arc]| close(s, sense, arcs, seams, turns, tol);
    if let Some(faces) = close(&[]) {
        return Some(faces);
    }
    if matches!(s, Surface::Plane { .. }) {
        return None;
    }
    let u = clear_angle(s, 0, arcs, tol);
    let kinds: &[[bool; 2]] = if s.turns()[1] { &[[true, false], [false, true], [true, true]] } else { &[[true, false]] };
    let v = if s.turns()[1] { clear_angle(s, 1, arcs, tol) } else { 0.0 };
    for &[across, along] in kinds {
        let mut seams = Vec::new();
        if across {
            seams.extend(seam(s, sense, 0, u, arcs, along.then_some(v), tol));
        }
        if along {
            seams.extend(seam(s, sense, 1, v, arcs, across.then_some(u), tol));
        }
        let Some(mut faces) = close(&seams) else { continue };
        // Leave out the stretches that are not needed.
        let mut i = 0;
        while i < seams.len() && seams.len() > 1 {
            let gone = seams.remove(i);
            match close(&seams) {
                Some(f) => faces = f,
                None => {
                    seams.insert(i, gone);
                    i += 1;
                }
            }
        }
        return Some(faces);
    }
    None
}

/// The faces bounded by the arcs, with the seams run both ways. None if they
/// do not close or go round by more than `turns`.
fn close(s: &Surface, sense: bool, arcs: &[Arc], seams: &[Arc], turns: f64, tol: f64) -> Option<Vec<Outline>> {
    let mut vertices = Weld::new(4.0 * tol);
    let stops: Vec<Vec3> = seams.iter().flat_map(|a| [a.point(0.0), a.point(1.0)]).collect();
    stops.iter().for_each(|&p| { vertices.id(p); });
    let mut all: Vec<Arc> = arcs.iter().flat_map(|a| a.split(&stops, 4.0 * tol)).collect();
    all.extend(seams.iter().flat_map(|a| [a.clone(), a.reversed()]));
    let ends: Vec<(usize, usize)> = all.iter().map(|a| (vertices.id(a.point(0.0)), vertices.id(a.point(1.0)))).collect();
    let normal = outward(s, sense);
    let loops: Outline = trace(&all, &ends, &normal)?.into_iter().map(|lp| lp.into_iter().map(|i| all[i].clone()).collect()).collect();
    // Positive round a region, negative round a hole in one.
    let strands: Vec<Vec<Strand>> = loops.iter().map(|lp| unroll(s, sense, lp)).collect::<Option<_>>()?;
    let winds = |lp: &Vec<Strand>| {
        (0..2).filter(|&k| s.turns()[k]).any(|k| {
            let at = || lp.iter().flat_map(|c| &c.uv).map(|p| p[k]);
            at().fold(f64::NEG_INFINITY, f64::max) - at().fold(f64::INFINITY, f64::min) > turns * TAU + 1e-6
        })
    };
    if strands.iter().any(winds) {
        return None;
    }
    let exact = |i: usize| integral(s, strands[i].iter(), &|p| [p[0]])[0] * if sense { 1.0 } else { -1.0 };
    let areas: Vec<f64> =
        (0..loops.len()).map(|i| rough_area(&strands[i]).map_or_else(|| exact(i), |a| if sense { a } else { -a })).collect();
    let outer: Vec<usize> = (0..loops.len()).filter(|&i| areas[i] > 0.0).collect();
    let mut faces: Vec<Outline> = outer.iter().map(|&i| vec![loops[i].clone()]).collect();
    for h in (0..loops.len()).filter(|&i| areas[i] <= 0.0) {
        let p = loops[h][0].point(0.5);
        // The smallest region round it.
        let round: Vec<usize> = (0..outer.len())
            .filter(|&k| place_among(without_seams(&loops[outer[k]], tol).iter(), &normal, p, tol) == Place::In)
            .collect();
        let home = if let [only] = round[..] { only } else { round.into_iter().min_by(|&a, &b| exact(outer[a]).total_cmp(&exact(outer[b])))? };
        faces[home].push(loops[h].clone());
    }
    Some(faces)
}

/// The same sphere with its poles well away from the arcs.
fn with_clear_poles(s: &Surface, arcs: &[Arc]) -> Surface {
    let Surface::Sphere { center, axis, radius, .. } = *s else { return s.clone() };
    let clearance = |a: Vec3| {
        [a, -a].iter().flat_map(|&a| arcs.iter().map(move |c| c.distance(center + a * radius))).fold(f64::INFINITY, f64::min)
    };
    if clearance(axis) > 0.1 * radius {
        return s.clone();
    }
    let axis = (0..60)
        .map(|k| {
            let z = 1.0 - (k as f64 + 0.5) / 60.0;
            let (r, phi) = ((1.0 - z * z).sqrt(), 2.399_963_229_728_653 * k as f64 + 0.3);
            Vec3::new(r * phi.cos(), r * phi.sin(), z)
        })
        .map(|a| (clearance(a), a))
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .expect("there are candidates")
        .1;
    Surface::Sphere { center, axis, ref_dir: plane_x(axis), radius }
}

/// A value of u (`k` = 0) or v (1) at which a seam crosses few arcs, and none
/// of them close to its ends or at a flat angle.
fn clear_angle(s: &Surface, k: usize, arcs: &[Arc], tol: f64) -> f64 {
    let strands: Vec<Strand> = arcs.iter().map(|a| Strand::new(s, a)).collect();
    let wrap = |x: f64| x - (x / TAU).round() * TAU;
    let scale = |p: &P2| if k == 0 { s.profile(p[1]).0.abs() } else { s.v_scale() };
    let size = strands.iter().flat_map(|c| c.uv.iter().map(scale)).fold(0.0, f64::max);
    let judge = |x: f64| {
        let (mut clear, mut crossings) = (f64::INFINITY, 0);
        for c in &strands {
            let n = c.uv.len();
            for i in 0..n {
                let off = wrap(c.uv[i][k] - x);
                let turns_back = i == 0 || i == n - 1 || (c.uv[i][k] - c.uv[i - 1][k]) * (c.uv[i + 1][k] - c.uv[i][k]) <= 0.0;
                let gap = off.abs() * scale(&c.uv[i]);
                // Straight through a corner is fine.
                if turns_back && gap > tol {
                    clear = f64::min(clear, gap);
                }
                if i > 0 {
                    let before = wrap(c.uv[i - 1][k] - x);
                    crossings += ((before > 0.0) != (off > 0.0) && (before - off).abs() < PI) as usize;
                }
            }
        }
        (clear, crossings)
    };
    let first = judge(0.0);
    if first.0 > 0.03 * size && first.1 <= 2 {
        return 0.0;
    }
    let tried: Vec<(f64, (f64, usize))> =
        std::iter::once((0.0, first)).chain((0..36).map(|i| (i as f64 + 0.37) * TAU / 36.0).map(|x| (x, judge(x)))).collect();
    let good = tried.iter().filter(|t| t.1.0 > 0.03 * size).min_by_key(|t| t.1.1);
    good.or_else(|| tried.iter().max_by(|a, b| a.1.0.total_cmp(&b.1.0))).expect("there are candidates").0
}

/// The stretches inside the region of the seam at u = `x` (`k` = 0) or at
/// v = `x` (1). `other`: where a seam the other way crosses it.
fn seam(s: &Surface, sense: bool, k: usize, x: f64, arcs: &[Arc], other: Option<f64>, tol: f64) -> Vec<Arc> {
    let (curve, rate) = if k == 0 { meridian_at(s, x) } else { (parallel_at(s, x), 1.0) };
    let round = k == 1 || s.turns()[1];
    let wrap = |x: f64| x - (x / TAU).round() * TAU;
    let off = |p: Vec3| wrap(s.uv_of(p)[k] - x);
    // Where it has to stop, by its own parameter.
    let mut stops: Vec<f64> = other.map(|y| y * rate).into_iter().collect();
    match *s {
        Surface::Sphere { .. } => stops.extend([-FRAC_PI_2, FRAC_PI_2]),
        Surface::Cone { radius, semi_angle, .. } => stops.push(-radius / semi_angle.tan() * rate),
        _ => {}
    }
    // A torus's profile circle may go on past the axis, where it is not on the
    // surface.
    let tip = s.tip_angle().filter(|_| k == 0);
    stops.extend(tip.into_iter().flat_map(|v| [-v, v]));
    for a in arcs {
        for p in [a.point(0.0), a.point(1.0)] {
            if curve.distance(p) <= 4.0 * tol {
                stops.push(curve.param_of(p));
            }
        }
        let ts = steps(&a.curve, a.t0, a.t1);
        for w in ts.windows(2) {
            let (mut lo, mut hi) = (w[0], w[1]);
            let (before, after) = (off(a.curve.point_at(lo)), off(a.curve.point_at(hi)));
            if (before > 0.0) == (after > 0.0) || (before - after).abs() > PI {
                continue;
            }
            for _ in 0..100 {
                let m = (lo + hi) / 2.0;
                if m <= lo || m >= hi {
                    break;
                }
                if (off(a.curve.point_at(m)) > 0.0) == (after > 0.0) { hi = m } else { lo = m }
            }
            let p = a.curve.point_at((lo + hi) / 2.0);
            if curve.distance(p) <= 4.0 * tol {
                stops.push(curve.param_of(p));
            }
        }
    }
    if round {
        stops.iter_mut().for_each(|t| *t = t.rem_euclid(TAU));
    } else if let Surface::Sphere { .. } = s {
        // Past the poles the circle runs on at the opposite u.
        stops.retain(|t| t.abs() <= FRAC_PI_2);
    }
    stops.sort_by(f64::total_cmp);
    let eps = 8.0 * tol / speed(&curve);
    stops.dedup_by(|b, a| (*b - *a).abs() <= eps);
    if round {
        if stops.len() > 1 && stops[0] + TAU - stops[stops.len() - 1] <= eps {
            stops.pop();
        }
        let first = stops.first().copied().unwrap_or(0.0);
        if stops.is_empty() {
            stops.push(first);
        }
        stops.push(first + TAU);
    }
    let normal = outward(s, sense);
    stops
        .windows(2)
        .map(|w| Arc { curve: curve.clone(), t0: w[0], t1: w[1], forward: true })
        .filter(|a| tip.is_none() || s.distance(a.point(0.5)) <= 10.0 * tol)
        .filter(|a| {
            // The place nearest the middle that is clear of the outline.
            let places = [0.5, 0.41, 0.63, 0.27, 0.78].map(|f| place_among(arcs.iter(), &normal, a.point(f), tol));
            places.iter().filter(|&&p| p == Place::In).count() >= 3
        })
        .collect()
}

/// Points well inside a face, the best first.
pub(crate) fn inner_points(s: &Surface, sense: bool, loops: &[Vec<Arc>], tol: f64) -> Vec<Vec3> {
    let normal = outward(s, sense);
    let arcs = without_seams(&loops.concat(), tol);
    let Some(base) = arcs.first().map(|a| a.point(0.0)) else { return vec![] };
    let size = arcs.iter().flat_map(|a| [a.point(0.5), a.point(0.0)]).map(|p| (p - base).length()).fold(tol, f64::max);
    let mut found: Vec<(f64, Vec3)> = Vec::new();
    for a in &arcs {
        let m = a.point(0.5);
        let left = normal(m).cross(a.direction(0.5));
        for step in [1.0, 0.5, 0.25, 0.1, 0.03, 0.01, 0.001, 1e-4] {
            let [u, v] = s.uv_of(m + left * (step * size));
            if (matches!(s, Surface::Cone { .. }) || s.reaches_axis()) && s.profile(v).0 <= tol {
                continue; // past the tip, on the surface's mirror image
            }
            let p = s.point_at(u, v);
            if place_among(arcs.iter(), &normal, p, 10.0 * tol) == Place::In {
                found.push((arcs.iter().map(|b| b.distance(p)).fold(f64::INFINITY, f64::min), p));
            }
        }
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found.into_iter().map(|f| f.1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From points near an ellipse's centre of curvature the distance to it
    /// dips twice, close together and by very little.
    #[test]
    fn only_the_nearer_arc_counts_by_a_cusp() {
        // A sliver between the x axis and the top of a circle of radius 1000
        // that touches it at the origin, closed at x = 1.
        let v = Vec3::new;
        let (o, z) = (v(0.0, 0.0, 0.0), v(0.0, 0.0, 1.0));
        let far = (1.0f64 / 1000.0).asin();
        let circle = Curve::Circle { center: v(0.0, -1000.0, 0.0), axis: z, ref_dir: v(0.0, 1.0, 0.0), radius: 1000.0 };
        let low = circle.point_at(-far);
        let line = |a: Vec3, b: Vec3| Arc { curve: Curve::Line { origin: a, dir: (b - a).normalize() }, t0: 0.0, t1: (b - a).length(), forward: true };
        let arcs = [
            Arc { curve: circle, t0: -far, t1: 0.0, forward: false },
            line(low, v(1.0, 0.0, 0.0)),
            line(v(1.0, 0.0, 0.0), o),
        ];
        let place = |x: f64, y: f64| place_among(arcs.iter(), &|_| z, v(x, y, 0.0), 1e-9);
        // At first the two are only 4e-10 apart, seen from far enough to look alike.
        for x in [0.0009, 0.01, 0.1, 0.5] {
            assert!(place(x, 0.5) == Place::Out && place(x, -0.5) == Place::Out, "{x}");
        }
        assert!(place(0.5, -0.5 * 0.125e-3) == Place::In);
    }

    #[test]
    fn the_nearest_point_is_found_between_shallow_dips() {
        let (axis, ref_dir) = (Vec3::new(0.0, 0.0, 1.0), Vec3::new(1.0, 0.0, 0.0));
        let curve = Curve::Ellipse { center: Vec3::new(0.0, 0.0, 0.0), axis, ref_dir, x_radius: 2.0, y_radius: 1.0 };
        for k in 0..200 {
            let start = -0.5 - 0.001 * k as f64;
            let arc = Arc { curve: curve.clone(), t0: start, t1: start + 1.3, forward: true };
            for (x, y) in [(1.4999, 0.0), (1.4999, 1e-6), (1.499, -1e-5), (1.49, 1e-4), (1.5, 0.0), (1.6, 0.01)] {
                let p = Vec3::new(x, y, 0.0);
                let dense = (0..=2000).map(|i| (arc.point(i as f64 / 2000.0) - p).length()).fold(f64::INFINITY, f64::min);
                let found = arc.distance(p);
                assert!(found <= dense + 1e-5 && found > dense - 1e-6, "{start} ({x}, {y}): {found} {dense}");
            }
        }
    }
}
