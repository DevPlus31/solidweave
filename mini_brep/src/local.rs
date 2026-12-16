//! What the operations that rework a finished solid share: picking edges and
//! faces, finding the point where several surfaces meet, the curve between
//! two such points, and putting faces together into a checked solid.

use crate::curved::{Patch, curves_where, sew, wall_patches};
use crate::trim::{Arc, P2};
use crate::{Brep, Curve, EdgeId, Face, FaceId, GEOMETRY_TOLERANCE, Surface, Vec3};
use std::collections::HashMap;

/// Why a solid could not be reworked as asked.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeError(pub String);

impl std::fmt::Display for ShapeError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ShapeError {}

pub(crate) fn fail<T>(why: impl Into<String>) -> Result<T, ShapeError> {
    Err(ShapeError(why.into()))
}

pub(crate) fn at(p: Vec3) -> String {
    let num = |x: f64| {
        let s = format!("{x:.3}");
        let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
        if s == "-0" { "0".into() } else { s }
    };
    format!("({}, {}, {})", num(p.x), num(p.y), num(p.z))
}

// ───────────────────────────── Picking ──────────────────────────

/// A way to say which edges, or which faces, are meant. It describes them
/// rather than numbering them, so that it still means the same ones after the
/// solid has changed.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    All,
    /// Lying wholly in the side of the bounding box towards this direction,
    /// which is along an axis.
    Side(Vec3),
    /// Edges: straight and along this direction. Faces: flat and square to it.
    Along(Vec3),
    /// Edges that are circles, or curved faces.
    Round,
    /// Straight edges, or flat faces.
    Straight,
    /// Edges that stick out, as on the outside of a box.
    Outer,
    /// Edges in a corner, as where a boss stands on a plate.
    Inner,
    /// The one nearest to this point.
    Near(Vec3),
    /// Those that every one of these picks.
    Both(Vec<Pick>),
}

/// Two faces meeting at less than this angle (its sine) run on smoothly.
pub(crate) const SMOOTH: f64 = 1e-4;

impl Brep {
    /// The faces on either side of each edge: that which uses it forwards,
    /// then that which uses it backwards. The same one for a seam.
    pub(crate) fn sides_of_edges(&self) -> Vec<[FaceId; 2]> {
        let mut sides = vec![[FaceId(usize::MAX); 2]; self.edges.len()];
        for (f, face) in self.faces.iter().enumerate() {
            for ce in std::iter::once(&face.outer).chain(&face.holes).flat_map(|lp| &lp.coedges) {
                sides[ce.edge.0][usize::from(!ce.forward)] = FaceId(f);
            }
        }
        sides
    }

    pub(crate) fn edge_arc(&self, e: EdgeId) -> Arc {
        let (t0, t1) = self.edge_range(e);
        Arc { curve: self.edges[e.0].curve.clone(), t0, t1, forward: true }
    }

    /// How an edge turns: positive where it sticks out, negative in an inner
    /// corner, 0 where the faces run on smoothly. The sine of the angle.
    pub(crate) fn turn_at(&self, e: EdgeId, sides: [FaceId; 2]) -> f64 {
        let arc = self.edge_arc(e);
        let (p, d) = (arc.point(0.5), arc.direction(0.5));
        let [l, r] = sides.map(|f| self.faces[f.0].outward(p));
        let turn = l.cross(r).dot(d);
        if turn.abs() < SMOOTH { if l.dot(r) > 0.0 { 0.0 } else { 1.0_f64.copysign(turn) } } else { turn }
    }

    /// The edges that any of `picks` picks, in order. Seams and edges between
    /// faces that run on smoothly are never picked.
    pub fn pick_edges(&self, picks: &[Pick]) -> Vec<EdgeId> {
        let Some((lo, hi)) = self.bounding_box() else { return Vec::new() };
        let sides = self.sides_of_edges();
        let turn: Vec<f64> = (0..self.edges.len()).map(|e| if sides[e][0] == sides[e][1] { 0.0 } else { self.turn_at(EdgeId(e), sides[e]) }).collect();
        let real: Vec<EdgeId> = (0..self.edges.len()).filter(|&e| turn[e] != 0.0).map(EdgeId).collect();
        let points = |e: EdgeId| (0..=8).map(move |k| (e, k as f64 / 8.0));
        fn picked(b: &Brep, real: &[EdgeId], e: EdgeId, pick: &Pick, test: &dyn Fn(EdgeId, &Pick) -> bool) -> bool {
            match pick {
                Pick::Both(all) => all.iter().all(|p| picked(b, real, e, p, test)),
                // The nearest of all of them, whatever else is asked.
                Pick::Near(p) => {
                    let gap = |e: &EdgeId| b.edge_arc(*e).distance(*p);
                    real.iter().min_by(|a, b| gap(a).total_cmp(&gap(b))) == Some(&e)
                }
                p => test(e, p),
            }
        }
        let tol = side_tolerance(lo, hi);
        let test = |e: EdgeId, pick: &Pick| match pick {
            Pick::All => true,
            Pick::Side(d) => {
                let arc = self.edge_arc(e);
                let side = support(lo, hi, *d);
                points(e).all(|(_, s)| (arc.point(s).dot(*d) - side).abs() <= tol)
            }
            Pick::Along(d) => matches!(self.edges[e.0].curve, Curve::Line { dir, .. } if dir.cross(*d).length() < 1e-6),
            Pick::Round => matches!(self.edges[e.0].curve, Curve::Circle { .. }),
            Pick::Straight => matches!(self.edges[e.0].curve, Curve::Line { .. }),
            Pick::Outer => turn[e.0] > 0.0,
            Pick::Inner => turn[e.0] < 0.0,
            Pick::Near(_) | Pick::Both(_) => unreachable!("handled above"),
        };
        real.iter().copied().filter(|&e| picks.iter().any(|p| picked(self, &real, e, p, &test))).collect()
    }

    /// The faces that any of `picks` picks, in order.
    pub fn pick_faces(&self, picks: &[Pick]) -> Vec<FaceId> {
        let Some((lo, hi)) = self.bounding_box() else { return Vec::new() };
        let tol = side_tolerance(lo, hi);
        // By its triangles: near enough to tell which face is meant.
        let gap = |f: usize, p: Vec3| {
            let triangles = self.tessellate_face(&self.faces[f]);
            triangles.iter().map(|t| distance_to_triangle(p, *t)).fold(f64::INFINITY, f64::min)
        };
        fn picked(f: usize, pick: &Pick, test: &dyn Fn(usize, &Pick) -> bool) -> bool {
            match pick {
                Pick::Both(all) => all.iter().all(|p| picked(f, p, test)),
                p => test(f, p),
            }
        }
        let test = |f: usize, pick: &Pick| {
            let face = &self.faces[f];
            let normal = match face.surface {
                Surface::Plane { normal, .. } => Some(if face.sense { normal } else { -normal }),
                _ => None,
            };
            match pick {
                Pick::All => true,
                Pick::Side(d) => {
                    normal.is_some_and(|n| n.dot(*d) > 1.0 - 1e-9) && {
                        let p = self.edge_arc(face.outer.coedges[0].edge).point(0.5);
                        (p.dot(*d) - support(lo, hi, *d)).abs() <= tol
                    }
                }
                Pick::Along(d) => normal.is_some_and(|n| n.cross(*d).length() < 1e-6),
                Pick::Round => normal.is_none(),
                Pick::Straight => normal.is_some(),
                Pick::Outer | Pick::Inner => false,
                Pick::Near(p) => (0..self.faces.len()).min_by(|&a, &b| gap(a, *p).total_cmp(&gap(b, *p))) == Some(f),
                Pick::Both(_) => unreachable!("handled above"),
            }
        };
        (0..self.faces.len()).filter(|&f| picks.iter().any(|p| picked(f, p, &test))).map(FaceId).collect()
    }
}

fn side_tolerance(lo: Vec3, hi: Vec3) -> f64 {
    1e-7 * (hi - lo).length().max(1.0)
}

/// How far the box reaches in a direction along an axis.
fn support(lo: Vec3, hi: Vec3, d: Vec3) -> f64 {
    lo.dot(d).max(hi.dot(d))
}

fn distance_to_triangle(p: Vec3, [a, b, c]: [Vec3; 3]) -> f64 {
    let n = (b - a).cross(c - a);
    let inside = [(a, b), (b, c), (c, a)].iter().all(|&(s, e)| n.dot((e - s).cross(p - s)) >= 0.0);
    if inside && n.length() > 0.0 {
        return (p - a).dot(n.normalize()).abs();
    }
    let to = |s: Vec3, e: Vec3| {
        let d = e - s;
        let t = ((p - s).dot(d) / d.dot(d).max(1e-300)).clamp(0.0, 1.0);
        (p - s - d * t).length()
    };
    to(a, b).min(to(b, c)).min(to(c, a))
}

impl Face {
    /// The unit normal out of the solid, at the surface point nearest to `p`.
    pub(crate) fn outward(&self, p: Vec3) -> Vec3 {
        let n = self.surface.normal_at(p);
        if self.sense { n } else { -n }
    }
}

// ───────────────────────────── Points ───────────────────────────

/// Points at distance `off` from a surface, on the side its normal points to
/// if that is positive.
#[derive(Debug, Clone)]
pub(crate) struct Offset {
    pub surface: Surface,
    pub off: f64,
}

impl Offset {
    pub fn on(surface: &Surface) -> Offset {
        Offset { surface: surface.clone(), off: 0.0 }
    }

    /// At `off` out of the solid from a face; negative is into it.
    pub fn from_face(face: &Face, off: f64) -> Offset {
        Offset { surface: face.surface.clone(), off: if face.sense { off } else { -off } }
    }

    fn miss(&self, p: Vec3) -> f64 {
        self.surface.signed_distance(p) - self.off
    }
}

pub(crate) fn plane(origin: Vec3, normal: Vec3) -> Offset {
    Offset { surface: Surface::Plane { origin, normal }, off: 0.0 }
}

/// The point that meets all conditions, reached from `start` by the shortest
/// way (Newton's method). Conditions may repeat each other, as two faces do
/// where they run on smoothly. None if there is no such point near.
pub(crate) fn settle(conditions: &[Offset], start: Vec3) -> Option<Vec3> {
    let mut p = start;
    let size = 1.0 + start.length();
    for _ in 0..60 {
        // Least squares, (GᵀG + λ) step = Gᵀ miss; the little λ picks the
        // shortest step where the conditions leave a choice.
        let mut m = [[1e-11, 0.0, 0.0], [0.0, 1e-11, 0.0], [0.0, 0.0, 1e-11]];
        let mut right = Vec3::new(0.0, 0.0, 0.0);
        let mut worst = 0.0_f64;
        for c in conditions {
            let (n, miss) = (c.surface.normal_at(p), c.miss(p));
            let g = [n.x, n.y, n.z];
            for i in 0..3 {
                for j in 0..3 {
                    m[i][j] += g[i] * g[j];
                }
            }
            right = right + n * miss;
            worst = worst.max(miss.abs());
        }
        let column = |j: usize| Vec3::new(m[0][j], m[1][j], m[2][j]);
        let (a, b, c) = (column(0), column(1), column(2));
        let det = a.dot(b.cross(c));
        let step = Vec3::new(right.dot(b.cross(c)), a.dot(right.cross(c)), a.dot(b.cross(right))) * (1.0 / det);
        if !step.length().is_finite() {
            return None;
        }
        p = p - step;
        if worst < 1e-12 * size && step.length() < 1e-10 * size {
            break;
        }
    }
    conditions.iter().all(|c| c.miss(p).abs() < 1e-9 * size).then_some(p)
}

/// The arc from `p` to `q`, through about `by`, in which two surfaces cross.
pub(crate) fn crossing_arc(a: &Surface, b: &Surface, p: Vec3, by: Vec3, q: Vec3, tol: f64) -> Option<Arc> {
    let by = settle(&[Offset::on(a), Offset::on(b)], by)?;
    let near = |c: &Curve| [p, by, q].iter().all(|&x| c.distance(x) <= 10.0 * tol);
    if let Some(curve) = curves_where(a, b, tol).into_iter().find(|c| near(c)) {
        return arc_through(curve, p, by, q);
    }
    // No line, circle or ellipse: follow it. Halve until the steps are short.
    let mut points = vec![p, by, q];
    for _ in 0..4 {
        let mut more = vec![points[0]];
        for w in points.windows(2) {
            let d = (w[1] - w[0]).normalize();
            let middle = (w[0] + w[1]) * 0.5;
            more.push(settle(&[Offset::on(a), Offset::on(b), plane(middle, d)], middle)?);
            more.push(w[1]);
        }
        points = more;
    }
    let curve = Curve::traced([a.clone(), b.clone()], &points, false)?;
    let Curve::Traced(ref t) = curve else { unreachable!("just traced") };
    let (t0, t1) = t.range();
    Some(Arc { curve, t0, t1, forward: true })
}

/// The curve through these points in which two surfaces cross: a line, circle
/// or ellipse if it is one, else traced.
pub(crate) fn curve_through(a: &Surface, b: &Surface, points: &[Vec3], closed: bool, tol: f64) -> Option<Curve> {
    let known = curves_where(a, b, tol).into_iter().find(|c| points.iter().all(|&p| c.distance(p) <= 10.0 * tol));
    known.or_else(|| Curve::traced([a.clone(), b.clone()], points, closed))
}

/// The stretch of `curve` from `p` past `by` to `q`.
pub(crate) fn arc_through(curve: Curve, p: Vec3, by: Vec3, q: Vec3) -> Option<Arc> {
    let [s, m, e] = [p, by, q].map(|x| curve.param_of(x));
    let Some(turn) = curve.period() else {
        let forward = e > s;
        return (((m - s) * (m - e)) < 0.0).then(|| Arc { curve, t0: s.min(e), t1: s.max(e), forward });
    };
    let (by, round) = ((m - s).rem_euclid(turn), (e - s).rem_euclid(turn));
    Some(if by < round { Arc { curve, t0: s, t1: s + round, forward: true } } else { Arc { curve, t0: e, t1: e + (turn - round), forward: false } })
}

/// The straight arc from `p` to `q`.
pub(crate) fn line_arc(p: Vec3, q: Vec3) -> Arc {
    let d = q - p;
    Arc { curve: Curve::Line { origin: p, dir: d.normalize() }, t0: 0.0, t1: d.length(), forward: true }
}

// ───────────────────────────── Faces ────────────────────────────

/// A face to be: the arcs round it in any order, each with the face on its
/// left seen from outside. With no arcs it is the whole of a closed surface.
pub(crate) struct Wall {
    pub surface: Surface,
    pub sense: bool,
    pub arcs: Vec<Arc>,
}

/// A solid from the faces that close it. Faces that lie in one surface and
/// meet become one. `size` is about the size of the solid.
pub(crate) fn assemble(walls: Vec<Wall>, size: f64) -> Result<Brep, ShapeError> {
    let tol = 1e-8 * size.max(1.0);
    let mut patches: Vec<Patch> = Vec::new();
    for w in walls {
        patches.extend(wall_patches(&w.surface, w.sense, &w.arcs, tol).ok_or_else(|| ShapeError("the outline of a face does not close".into()))?);
    }
    sew(patches, tol).map_err(|e| ShapeError(e.to_string()))
}

/// A place away from both arcs' shared ends where they cross or touch.
pub(crate) fn arcs_meet(a: &Arc, b: &Arc, tol: f64) -> Option<Vec3> {
    const STEPS: usize = 48;
    let shared: Vec<Vec3> = [0.0, 1.0].into_iter().map(|s| a.point(s)).filter(|p| [0.0, 1.0].iter().any(|&t| (b.point(t) - *p).length() < 1e3 * tol)).collect();
    let gap = |s: f64| b.distance(a.point(s));
    let gaps: Vec<f64> = (0..=STEPS).map(|k| gap(k as f64 / STEPS as f64)).collect();
    for k in 0..=STEPS {
        let (before, after) = (gaps[k.saturating_sub(1)], gaps[(k + 1).min(STEPS)]);
        if gaps[k] > before || gaps[k] > after {
            continue;
        }
        let (mut lo, mut hi) = (k.saturating_sub(1) as f64 / STEPS as f64, (k + 1).min(STEPS) as f64 / STEPS as f64);
        for _ in 0..60 {
            let (m, n) = (lo + (hi - lo) / 3.0, hi - (hi - lo) / 3.0);
            if gap(m) <= gap(n) { hi = n } else { lo = m }
        }
        let p = a.point((lo + hi) / 2.0);
        if b.distance(p) < 10.0 * tol && shared.iter().all(|q| (*q - p).length() > 1e4 * tol) {
            return Some(p);
        }
    }
    None
}

/// The edges round a face that it shares with other faces, so without its
/// seams, and whether it runs along them forwards.
pub(crate) fn true_edges(b: &Brep, face: FaceId, sides: &[[FaceId; 2]]) -> Vec<(EdgeId, bool)> {
    let f = &b.faces[face.0];
    let all = std::iter::once(&f.outer).chain(&f.holes).flat_map(|lp| &lp.coedges);
    all.filter(|ce| sides[ce.edge.0][0] != sides[ce.edge.0][1]).map(|ce| (ce.edge, ce.forward)).collect()
}

/// About how large a solid is, for tolerances.
pub(crate) fn size_of(b: &Brep) -> f64 {
    b.bounding_box().map_or(1.0, |(lo, hi)| (hi - lo).length().max(1.0))
}

/// The surface that the line from `p` to `q`, as (distance from the axis,
/// height along it), sweeps round the axis through `o`.
pub(crate) fn turned_line(o: Vec3, axis: Vec3, ref_dir: Vec3, p: P2, q: P2) -> Surface {
    let (dr, dh) = (q[0] - p[0], q[1] - p[1]);
    if dr.abs() <= GEOMETRY_TOLERANCE * 1e-2 {
        return Surface::Cylinder { origin: o, axis, ref_dir, radius: p[0] };
    }
    if dh.abs() <= GEOMETRY_TOLERANCE * 1e-2 {
        return Surface::Plane { origin: o + axis * p[1], normal: axis };
    }
    // The axis points from the narrow end to the wide one.
    let (narrow, wide) = if dr > 0.0 { (p, q) } else { (q, p) };
    let up = axis * (wide[1] - narrow[1]).signum();
    Surface::Cone { origin: o + axis * narrow[1], axis: up, ref_dir, radius: narrow[0], semi_angle: (dr.abs() / dh.abs()).atan() }
}

/// New places for the ends of edges: by face, edge and whether it is the
/// edge's start, since the two faces of a rounded edge part there.
pub(crate) type Ends = HashMap<(FaceId, EdgeId, bool), Vec3>;

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: f64, y: f64, z: f64) -> Vec3 {
        Vec3::new(x, y, z)
    }

    #[test]
    fn edges_are_picked_by_where_they_are() {
        let block = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 20.0, 10.0);
        let boss = Brep::make_cylinder(v(10.0, 10.0, 5.0), 4.0, 12.0);
        let b = block.boolean(&boss, crate::BooleanOp::Union).unwrap();
        let count = |picks: &[Pick]| b.pick_edges(picks).len();
        let (x, z) = (v(1.0, 0.0, 0.0), v(0.0, 0.0, 1.0));
        assert_eq!(count(&[Pick::All]), 14, "the boss's seam is no edge");
        assert_eq!(count(&[Pick::Side(z)]), 1);
        assert_eq!(count(&[Pick::Side(-z)]), 4);
        assert_eq!(count(&[Pick::Along(z)]), 4);
        assert_eq!(count(&[Pick::Round]), 2);
        assert_eq!(count(&[Pick::Inner]), 1);
        assert_eq!(count(&[Pick::Along(z), Pick::Along(x), Pick::Side(-z)]), 10);
        assert_eq!(count(&[Pick::Both(vec![Pick::Along(z), Pick::Side(x)])]), 2);
        let near = b.pick_edges(&[Pick::Near(v(14.0, 10.0, 10.5))]);
        assert!(near.len() == 1 && b.turn_at(near[0], b.sides_of_edges()[near[0].0]) < 0.0);
        let faces = |picks: &[Pick]| b.pick_faces(picks).len();
        assert_eq!((faces(&[Pick::All]), faces(&[Pick::Side(z)]), faces(&[Pick::Along(z)]), faces(&[Pick::Round])), (8, 1, 3, 1));
        let top = b.pick_faces(&[Pick::Near(v(1.0, 1.0, 12.0))]);
        assert!(top.len() == 1 && b.pick_faces(&[Pick::Along(z)]).contains(&top[0]) && !b.pick_faces(&[Pick::Side(z)]).contains(&top[0]));
    }

    #[test]
    fn points_settle_where_surfaces_meet() {
        let z = v(0.0, 0.0, 1.0);
        let rod = Offset { surface: Surface::Cylinder { origin: v(0.0, 0.0, 0.0), axis: z, ref_dir: v(1.0, 0.0, 0.0), radius: 5.0 }, off: -1.0 };
        let p = settle(&[rod.clone(), plane(v(0.0, 0.0, 3.0), z), plane(v(0.0, 2.0, 0.0), v(0.0, 1.0, 0.0))], v(4.0, 1.0, 2.0)).unwrap();
        assert!((p - v(12f64.sqrt(), 2.0, 3.0)).length() < 1e-9, "{p:?}");
        // Conditions that say the same twice leave the shortest way.
        let p = settle(&[plane(v(0.0, 0.0, 3.0), z), plane(v(1.0, 0.0, 3.0), z)], v(7.0, 1.0, 2.0)).unwrap();
        assert!((p - v(7.0, 1.0, 3.0)).length() < 1e-9, "{p:?}");
        assert!(settle(&[plane(v(0.0, 0.0, 3.0), z), plane(v(0.0, 0.0, 4.0), z)], v(0.0, 0.0, 0.0)).is_none());
    }
}
