//! mini_brep — a small, dependency-free Boundary Representation (B-rep) in Rust.
//!
//! Structure:
//!   Geometry : Point (Vec3), Curve (Line, Circle, Ellipse, and the curve in
//!              which any two surfaces cross),
//!              Surface (Plane, Cylinder, Cone, Sphere, Torus)
//!   Topology : Solid → Shell → Face → Loop → CoEdge → Edge → Vertex
//!   Faces may have holes; solids may have through-holes (genus > 0).
//!   Building : extrude (profiles with holes), revolve, sphere, torus, and
//!              booleans (`boolean.rs`, `curved.rs`).
//!
//! Curves and surfaces use the parameterisations of NVIDIA's OpenUSD
//! BrepArray schema, so exporting needs no conversion. Closed surfaces follow
//! its conventions too: a full circle is one edge whose start and end vertex
//! are the same, and a cylinder face is cut open along a "seam" edge that
//! the face uses twice, once in each direction.
//!
//! Topology lives in flat arenas (Vec) addressed by typed ids, which avoids
//! Rc<RefCell<..>> graphs and keeps the structure easy to serialize and copy.

pub mod parallel;
mod along;
mod boolean;
mod curved;
mod local;
mod ring;
mod round;
mod shell;
mod shells;
mod traced;
mod trim;
pub use along::RoutePoint;
pub use boolean::{BooleanError, BooleanOp};
pub use local::{Pick, ShapeError};
use ring::dist_2d;
pub use traced::Traced;

use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, TAU};
use std::fmt::Write as _;
use std::ops::{Add, Mul, Neg, Sub};

// ───────────────────────────── Math ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }
    pub fn dot(self, o: Self) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    pub fn length(self) -> f64 {
        self.dot(self).sqrt()
    }
    pub fn normalize(self) -> Self {
        let l = self.length();
        if l < TOLERANCE { self } else { self * (1.0 / l) }
    }
}

impl Add for Vec3 {
    type Output = Self;
    fn add(self, o: Self) -> Self { Self::new(self.x + o.x, self.y + o.y, self.z + o.z) }
}
impl Sub for Vec3 {
    type Output = Self;
    fn sub(self, o: Self) -> Self { Self::new(self.x - o.x, self.y - o.y, self.z - o.z) }
}
impl Mul<f64> for Vec3 {
    type Output = Self;
    fn mul(self, s: f64) -> Self { Self::new(self.x * s, self.y * s, self.z * s) }
}
impl Neg for Vec3 {
    type Output = Self;
    fn neg(self) -> Self { Self::new(-self.x, -self.y, -self.z) }
}

/// Global modeling tolerance (model units).
pub const TOLERANCE: f64 = 1e-9;

/// How far a vertex or edge may sit from its curve or surface.
pub const GEOMETRY_TOLERANCE: f64 = 1e-6;

/// Segments per full turn when a curved edge or face is tessellated.
pub const SEGMENTS_PER_TURN: usize = 64;

// ─────────────────────────── Geometry ───────────────────────────

/// Exact curve an edge lies on.
#[derive(Debug, Clone)]
pub enum Curve {
    /// C(t) = origin + t · dir, `dir` a unit vector.
    Line { origin: Vec3, dir: Vec3 },
    /// C(t) = center + radius · (cos t · ref_dir + sin t · (axis × ref_dir)),
    /// t in radians; `axis` and `ref_dir` are perpendicular unit vectors.
    Circle { center: Vec3, axis: Vec3, ref_dir: Vec3, radius: f64 },
    /// C(t) = center + x_radius · cos t · ref_dir + y_radius · sin t · (axis × ref_dir).
    Ellipse { center: Vec3, axis: Vec3, ref_dir: Vec3, x_radius: f64, y_radius: f64 },
    /// Where two surfaces cross, if that is none of the above.
    Traced(std::sync::Arc<Traced>),
}

/// A curve as a smooth piecewise cubic: at each joint the parameter (from 0
/// up), the point, and the change of the point per unit of the parameter.
pub type CubicJoints = Vec<(f64, [f64; 3], [f64; 3])>;

impl Curve {
    pub fn point_at(&self, t: f64) -> Vec3 {
        match *self {
            Curve::Line { origin, dir } => origin + dir * t,
            Curve::Circle { center, axis, ref_dir, radius } => {
                center + (ref_dir * t.cos() + axis.cross(ref_dir) * t.sin()) * radius
            }
            Curve::Ellipse { center, axis, ref_dir, x_radius, y_radius } => {
                center + ref_dir * (x_radius * t.cos()) + axis.cross(ref_dir) * (y_radius * t.sin())
            }
            Curve::Traced(ref c) => c.point_at(t),
        }
    }

    /// dC/dt.
    pub fn derivative_at(&self, t: f64) -> Vec3 {
        match *self {
            Curve::Line { dir, .. } => dir,
            Curve::Circle { axis, ref_dir, radius, .. } => (axis.cross(ref_dir) * t.cos() - ref_dir * t.sin()) * radius,
            Curve::Ellipse { axis, ref_dir, x_radius, y_radius, .. } => {
                axis.cross(ref_dir) * (y_radius * t.cos()) - ref_dir * (x_radius * t.sin())
            }
            Curve::Traced(ref c) => c.at(t).1,
        }
    }

    /// C(t) and dC/dt, for a traced curve quicker than one by one.
    fn point_and_derivative(&self, t: f64) -> (Vec3, Vec3) {
        match self {
            Curve::Traced(c) => c.at(t),
            _ => (self.point_at(t), self.derivative_at(t)),
        }
    }

    /// The parameter interval after which a closed curve repeats.
    pub fn period(&self) -> Option<f64> {
        match self {
            Curve::Line { .. } => None,
            Curve::Circle { .. } | Curve::Ellipse { .. } => Some(TAU),
            Curve::Traced(c) => c.is_closed().then(|| c.range().1 - c.range().0),
        }
    }

    /// Parameter of the curve point nearest to `p` (a circle's is in (−π, π]).
    /// For a curve other than a line or circle, `p` must be close to it.
    pub fn param_of(&self, p: Vec3) -> f64 {
        match *self {
            Curve::Line { origin, dir } => (p - origin).dot(dir),
            Curve::Circle { center, axis, ref_dir, .. } => {
                let d = p - center;
                d.dot(axis.cross(ref_dir)).atan2(d.dot(ref_dir))
            }
            Curve::Ellipse { center, axis, ref_dir, x_radius, y_radius } => {
                let d = p - center;
                let mut t = (d.dot(axis.cross(ref_dir)) / y_radius).atan2(d.dot(ref_dir) / x_radius);
                // Exact for points on the ellipse; a few steps of Newton's
                // method bring others to the nearest point.
                for _ in 0..4 {
                    let v = self.derivative_at(t);
                    let next = t + (p - self.point_at(t)).dot(v) / v.dot(v);
                    if (self.point_at(next) - p).length() >= (self.point_at(t) - p).length() {
                        break;
                    }
                    t = next;
                }
                t
            }
            Curve::Traced(ref c) => c.param_of(p),
        }
    }

    /// What the stretch between two parameters measures in an exported
    /// curve: its length for a traced curve, else the difference.
    fn span(&self, a: f64, b: f64) -> f64 {
        if !matches!(self, Curve::Traced(_)) {
            return (b - a).abs();
        }
        let (m, h) = ((a + b) / 2.0, (b - a) / 2.0);
        let speed = |x: f64| self.derivative_at(m + x * h).length();
        // 4-point Gauss–Legendre: the curve turns by a few degrees at most.
        let pair = |x: f64, w: f64| w * (speed(-x) + speed(x));
        h.abs() * (pair(0.339_981_043_584_856_3, 0.652_145_154_862_546_1) + pair(0.861_136_311_594_052_6, 0.347_854_845_137_453_85))
    }

    /// The stretch t0..t1 as a smooth piecewise cubic within `tol` of the
    /// curve. A traced curve's parameter becomes its length.
    pub fn cubic(&self, t0: f64, t1: f64, tol: f64) -> CubicJoints {
        let list = |p: Vec3| [p.x, p.y, p.z];
        let joint = |t: f64| {
            let d = self.derivative_at(t);
            (list(self.point_at(t)), list(if matches!(self, Curve::Traced(_)) { d.normalize() } else { d }))
        };
        let (p, d) = joint(t0);
        let mut out = vec![(0.0, p, d)];
        let mut from = t0;
        let mut ahead: Vec<(f64, u32)> = trim::all_steps(self, t0, t1).into_iter().skip(1).map(|t| (t, 0)).rev().collect();
        while let Some((t, depth)) = ahead.pop() {
            let (x, p, dp) = out[out.len() - 1];
            let (q, dq) = joint(t);
            let (width, m) = (self.span(from, t), (from + t) / 2.0);
            let [a, b, c] = trim::hermite(p, dp, q, dq, width, 0.5);
            let off = Vec3::new(a, b, c) - self.point_at(m);
            let along = self.derivative_at(m).normalize();
            if (off - along * off.dot(along)).length() > tol && depth < 10 {
                ahead.extend([(t, depth + 1), (m, depth + 1)]);
                continue;
            }
            out.push((x + width, q, dq));
            from = t;
        }
        out
    }

    pub fn distance(&self, p: Vec3) -> f64 {
        (self.point_at(self.param_of(p)) - p).length()
    }
}

/// Exact surface a face lies on. Its own normal may point into or out of
/// the solid; `Face::sense` says which.
///
/// Everything but the plane is a surface of revolution: with y = axis × ref_dir,
/// S(u, v) = origin + ρ(v) · (cos u · ref_dir + sin u · y) + h(v) · axis,
/// u the angle round the axis. `profile` gives ρ and h. Its normal is
/// ∂S/∂u × ∂S/∂v, which points away from the axis (for a torus, away from the
/// tube's centre line), as the BrepArray schema specifies.
#[derive(Debug, Clone)]
pub enum Surface {
    /// S(u, v) = origin + u · x + v · (normal × x), with x = `plane_x(normal)`.
    Plane { origin: Vec3, normal: Vec3 },
    /// ρ = radius, h = v.
    Cylinder { origin: Vec3, axis: Vec3, ref_dir: Vec3, radius: f64 },
    /// ρ = radius + v · tan(semi_angle), h = v; `origin` is where ρ = radius.
    Cone { origin: Vec3, axis: Vec3, ref_dir: Vec3, radius: f64, semi_angle: f64 },
    /// ρ = radius · cos v, h = radius · sin v; v = ±π/2 at the poles.
    Sphere { center: Vec3, axis: Vec3, ref_dir: Vec3, radius: f64 },
    /// ρ = major + minor · cos v, h = minor · sin v.
    ///
    /// Only the part with ρ > 0 belongs to it, which matters when the tube's
    /// circle reaches the axis (minor ≥ |major|). The major radius may be
    /// negative then: the circle's centre lies beyond the axis, and a flat arc
    /// of it sweeps a barrel.
    Torus { origin: Vec3, axis: Vec3, ref_dir: Vec3, major_radius: f64, minor_radius: f64 },
}

/// A plane's u direction: horizontal where possible, so the faces of an
/// axis-aligned box get axis-aligned (u, v) frames.
pub fn plane_x(normal: Vec3) -> Vec3 {
    let h = Vec3::new(0.0, 0.0, 1.0).cross(normal);
    if h.length() > 1e-6 { h.normalize() } else { (Vec3::new(1.0, 0.0, 0.0) - normal * normal.x).normalize() }
}

impl Surface {
    /// A surface of revolution's frame (origin, axis, ref_dir); None for a plane.
    pub fn revolution(&self) -> Option<(Vec3, Vec3, Vec3)> {
        match *self {
            Surface::Plane { .. } => None,
            Surface::Cylinder { origin, axis, ref_dir, .. }
            | Surface::Cone { origin, axis, ref_dir, .. }
            | Surface::Torus { origin, axis, ref_dir, .. } => Some((origin, axis, ref_dir)),
            Surface::Sphere { center, axis, ref_dir, .. } => Some((center, axis, ref_dir)),
        }
    }

    /// The profile of a surface of revolution at v: (ρ, dρ/dv, h, dh/dv).
    /// All zeros for a plane.
    pub fn profile(&self, v: f64) -> (f64, f64, f64, f64) {
        match *self {
            Surface::Plane { .. } => (0.0, 0.0, 0.0, 0.0),
            Surface::Cylinder { radius, .. } => (radius, 0.0, v, 1.0),
            Surface::Cone { radius, semi_angle, .. } => {
                let t = semi_angle.tan();
                (radius + v * t, t, v, 1.0)
            }
            Surface::Sphere { radius: r, .. } => (r * v.cos(), -r * v.sin(), r * v.sin(), r * v.cos()),
            Surface::Torus { major_radius: big, minor_radius: r, .. } => {
                (big + r * v.cos(), -r * v.sin(), r * v.sin(), r * v.cos())
            }
        }
    }

    pub fn point_at(&self, u: f64, v: f64) -> Vec3 {
        match (self, self.revolution()) {
            (Surface::Plane { origin, normal }, _) => {
                let x = plane_x(*normal);
                *origin + x * u + normal.cross(x) * v
            }
            (_, Some((o, a, x))) => {
                let (rho, _, h, _) = self.profile(v);
                o + (x * u.cos() + a.cross(x) * u.sin()) * rho + a * h
            }
            (_, None) => unreachable!("only planes have no axis"),
        }
    }

    /// (u, v) of the surface point nearest to `p`. Angles are in (−π, π].
    pub fn uv_of(&self, p: Vec3) -> [f64; 2] {
        let Some((o, a, x)) = self.revolution() else {
            let Surface::Plane { origin, normal } = *self else { unreachable!() };
            let (d, x) = (p - origin, plane_x(normal));
            return [d.dot(x), d.dot(normal.cross(x))];
        };
        let d = p - o;
        let (h, u) = (d.dot(a), d.dot(a.cross(x)).atan2(d.dot(x)));
        let rho = (d - a * h).length();
        let v = match *self {
            Surface::Sphere { .. } => h.atan2(rho),
            Surface::Torus { major_radius, .. } => h.atan2(rho - major_radius),
            _ => h,
        };
        [u, v]
    }

    pub fn distance(&self, p: Vec3) -> f64 {
        self.signed_distance(p).abs()
    }

    /// Distance from the surface, negative on the side its normal points away
    /// from.
    pub fn signed_distance(&self, p: Vec3) -> f64 {
        let Some((o, a, _)) = self.revolution() else {
            let Surface::Plane { origin, normal } = *self else { unreachable!() };
            return (p - origin).dot(normal);
        };
        let d = p - o;
        let h = d.dot(a);
        let rho = (d - a * h).length();
        match *self {
            Surface::Cylinder { radius, .. } => rho - radius,
            // Measured square to the cone's straight generating line.
            Surface::Cone { radius, semi_angle, .. } => (rho - radius - h * semi_angle.tan()) * semi_angle.cos(),
            Surface::Sphere { radius, .. } => rho.hypot(h) - radius,
            Surface::Torus { major_radius, minor_radius, .. } => (rho - major_radius).hypot(h) - minor_radius,
            Surface::Plane { .. } => unreachable!(),
        }
    }

    /// The surface's own unit normal at the surface point nearest to `p`.
    pub fn normal_at(&self, p: Vec3) -> Vec3 {
        let Some((o, a, x)) = self.revolution() else {
            let Surface::Plane { normal, .. } = *self else { unreachable!() };
            return normal;
        };
        let d = p - o;
        let radial = d - a * d.dot(a);
        let rho = radial.length();
        let r = if rho > 0.0 { radial * (1.0 / rho) } else { x };
        let (_, drho, _, dh) = self.profile(self.uv_of(p)[1]);
        let n = r * dh - a * drho;
        n * (1.0 / n.length())
    }

    /// Which of u and v are angles, repeating every full turn.
    pub(crate) fn turns(&self) -> [bool; 2] {
        match self {
            Surface::Plane { .. } => [false, false],
            Surface::Torus { .. } => [true, true],
            _ => [true, false],
        }
    }

    /// One unit of v as a length (along a cone, as a height).
    pub(crate) fn v_scale(&self) -> f64 {
        match *self {
            Surface::Sphere { radius, .. } => radius,
            Surface::Torus { minor_radius, .. } => minor_radius,
            _ => 1.0,
        }
    }

    /// Whether it is a torus whose tube's circle reaches the axis. Its surface
    /// ends there, in a point.
    pub(crate) fn reaches_axis(&self) -> bool {
        matches!(*self, Surface::Torus { major_radius, minor_radius, .. } if minor_radius >= major_radius)
    }

    /// The v, and −v, at which such a torus ends on its axis.
    pub(crate) fn tip_angle(&self) -> Option<f64> {
        match *self {
            Surface::Torus { major_radius, minor_radius, .. } if self.reaches_axis() => Some((-major_radius / minor_radius).acos()),
            _ => None,
        }
    }

    /// At least the greatest curvature near the surface point nearest to `p`.
    pub(crate) fn curvature(&self, p: Vec3) -> f64 {
        match *self {
            Surface::Plane { .. } => 0.0,
            Surface::Cylinder { radius, .. } | Surface::Sphere { radius, .. } => 1.0 / radius,
            Surface::Cone { origin, axis, .. } => {
                let d = p - origin;
                1.0 / (d - axis * d.dot(axis)).length().max(1e-300)
            }
            Surface::Torus { origin, axis, major_radius, minor_radius, .. } => {
                let inner = if self.reaches_axis() {
                    let d = p - origin;
                    (d - axis * d.dot(axis)).length().max(1e-300)
                } else {
                    major_radius - minor_radius
                };
                1.0 / minor_radius.min(inner)
            }
        }
    }
}

// ─────────────────────────── Topology ───────────────────────────

macro_rules! id_type {
    ($($name:ident),*) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub usize);
    )*};
}
id_type!(VertexId, EdgeId, FaceId, ShellId);

#[derive(Debug, Clone)]
pub struct Vertex {
    pub point: Vec3,
}

/// An edge is a bounded piece of a curve between two vertices.
/// It is shared by the two faces on either side of it. A closed edge (a full
/// circle) starts and ends at the same vertex.
#[derive(Debug, Clone)]
pub struct Edge {
    pub curve: Curve,
    pub start: VertexId,
    pub end: VertexId,
}

/// A face's use of an edge, with direction. In a valid closed shell every
/// edge is used exactly twice: once forward, once reversed.
#[derive(Debug, Clone, Copy)]
pub struct CoEdge {
    pub edge: EdgeId,
    pub forward: bool,
}

impl CoEdge {
    /// The same edge the other way.
    pub fn reversed(self) -> CoEdge {
        CoEdge { forward: !self.forward, ..self }
    }
}

/// A closed ring of coedges. Seen from outside the solid, outer loops run
/// counter-clockwise and holes clockwise.
#[derive(Debug, Clone, Default)]
pub struct Loop {
    pub coedges: Vec<CoEdge>,
}

#[derive(Debug, Clone)]
pub struct Face {
    pub surface: Surface,
    /// True when the surface's normal points out of the solid. A round hole's
    /// wall is a cylinder whose normal points into the material: false.
    pub sense: bool,
    pub outer: Loop,
    pub holes: Vec<Loop>,
    /// `Some([lo, hi])` when the face is the whole (u, v) rectangle lo..hi of
    /// its surface, like a full turn of a cylinder or a whole sphere. Its
    /// loops then only record which edges bound it (a sphere's poles are
    /// points, so its loop does not close in (u, v)); area, volume and
    /// tessellation use the rectangle. Exported with trimType `rectangular`,
    /// as SMLib does.
    pub uv_rect: Option<[[f64; 2]; 2]>,
}

#[derive(Debug, Clone, Default)]
pub struct Shell {
    pub faces: Vec<FaceId>,
}

/// The whole model: arenas for every entity plus the list of shells.
#[derive(Debug, Clone, Default)]
pub struct Brep {
    pub vertices: Vec<Vertex>,
    pub edges: Vec<Edge>,
    pub faces: Vec<Face>,
    pub shells: Vec<Shell>,
    /// Lookup so two faces that share a vertex pair share one edge.
    edge_lookup: HashMap<(VertexId, VertexId), EdgeId>,
}

// ─────────────────────────── Queries ────────────────────────────

impl Brep {
    pub fn point(&self, v: VertexId) -> Vec3 {
        self.vertices[v.0].point
    }

    /// (start, end) vertex of a coedge, respecting its direction.
    pub fn coedge_vertices(&self, ce: CoEdge) -> (VertexId, VertexId) {
        let e = &self.edges[ce.edge.0];
        if ce.forward { (e.start, e.end) } else { (e.end, e.start) }
    }

    /// Ordered vertex positions around a loop.
    pub fn loop_points(&self, lp: &Loop) -> Vec<Vec3> {
        lp.coedges.iter().map(|&ce| self.point(self.coedge_vertices(ce).0)).collect()
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        (self.vertices.len(), self.edges.len(), self.faces.len())
    }

    /// Parameter interval (t0, t1), t0 < t1, of an edge on its curve. A
    /// closed edge (start == end) is one full turn of its curve. An arc's
    /// interval ends in (0, 2π], as BrepArray wants (BA_630), so it may start
    /// below zero.
    pub fn edge_range(&self, e: EdgeId) -> (f64, f64) {
        let edge = &self.edges[e.0];
        let t0 = edge.curve.param_of(self.point(edge.start));
        let t1 = edge.curve.param_of(self.point(edge.end));
        let Some(turn) = edge.curve.period() else { return (t0, t1) };
        // An arc runs forward from t0, so t1 must come after it.
        let t1 = t0 + if edge.start == edge.end { turn } else { (t1 - t0).rem_euclid(turn) };
        let by = if t1 > turn + 1e-9 { turn } else if t1 < -1e-9 { -turn } else { 0.0 };
        (t0 - by, t1 - by)
    }
}

// ─────────────────────────── Building ───────────────────────────

impl Brep {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_vertex(&mut self, p: Vec3) -> VertexId {
        self.vertices.push(Vertex { point: p });
        VertexId(self.vertices.len() - 1)
    }

    /// Returns a coedge from `a` to `b`, reusing an existing edge if the
    /// neighbouring face already created one (then it is used reversed).
    fn coedge_between(&mut self, a: VertexId, b: VertexId) -> CoEdge {
        if let Some(&id) = self.edge_lookup.get(&(a, b)) {
            return CoEdge { edge: id, forward: true };
        }
        if let Some(&id) = self.edge_lookup.get(&(b, a)) {
            return CoEdge { edge: id, forward: false };
        }
        let (pa, pb) = (self.point(a), self.point(b));
        self.edges.push(Edge {
            curve: Curve::Line { origin: pa, dir: (pb - pa).normalize() },
            start: a,
            end: b,
        });
        let id = EdgeId(self.edges.len() - 1);
        self.edge_lookup.insert((a, b), id);
        CoEdge { edge: id, forward: true }
    }

    fn make_loop(&mut self, verts: &[VertexId]) -> Loop {
        let n = verts.len();
        Loop {
            coedges: (0..n).map(|i| self.coedge_between(verts[i], verts[(i + 1) % n])).collect(),
        }
    }

    /// Adds an edge on `curve` from `start` to `end`. For a closed edge (a
    /// full circle) pass the same vertex twice.
    pub fn add_edge(&mut self, curve: Curve, start: VertexId, end: VertexId) -> EdgeId {
        self.edges.push(Edge { curve, start, end });
        EdgeId(self.edges.len() - 1)
    }

    /// Adds a face from ready-made loops, which run counter-clockwise seen
    /// from outside (holes clockwise). `sense`: does the surface normal point
    /// out of the solid?
    pub fn add_face(&mut self, surface: Surface, sense: bool, outer: Loop, holes: Vec<Loop>) -> FaceId {
        self.faces.push(Face { surface, sense, outer, holes, uv_rect: None });
        FaceId(self.faces.len() - 1)
    }

    /// Adds a face that is the whole (u, v) rectangle `[lo, hi]` of its
    /// surface; see `Face::uv_rect`.
    pub fn add_rect_face(&mut self, surface: Surface, sense: bool, outer: Loop, rect: [[f64; 2]; 2]) -> FaceId {
        self.faces.push(Face { surface, sense, outer, holes: Vec::new(), uv_rect: Some(rect) });
        FaceId(self.faces.len() - 1)
    }

    /// Adds a planar face with straight edges. `outer` must be
    /// counter-clockwise seen from outside; each hole clockwise. The plane
    /// normal is computed from the outer loop.
    pub fn add_planar_face(&mut self, outer: &[VertexId], holes: &[&[VertexId]]) -> FaceId {
        assert!(outer.len() >= 3, "a face needs at least 3 vertices");
        let pts: Vec<Vec3> = outer.iter().map(|&v| self.point(v)).collect();
        let normal = newell_normal(&pts);
        let outer_loop = self.make_loop(outer);
        let hole_loops = holes.iter().map(|h| self.make_loop(h)).collect();
        self.add_face(Surface::Plane { origin: pts[0], normal }, true, outer_loop, hole_loops)
    }

    pub fn add_shell(&mut self, faces: Vec<FaceId>) -> ShellId {
        self.shells.push(Shell { faces });
        ShellId(self.shells.len() - 1)
    }

    /// The solid turned by `angle` radians round the line through `center`
    /// along `axis`, counter-clockwise seen against the axis.
    pub fn rotated(&self, center: Vec3, axis: Vec3, angle: f64) -> Brep {
        let k = axis.normalize();
        // Exact at quarter turns, so that flat faces stay exactly in line.
        let exact = |x: f64| if (x - x.round()).abs() < 1e-15 { x.round() } else { x };
        let (cos, sin) = (exact(angle.cos()), exact(angle.sin()));
        let turn = |d: Vec3| d * cos + k.cross(d) * sin + k * (k.dot(d) * (1.0 - cos));
        self.carried(&turn, &|p| center + turn(p - center))
    }

    /// The solid moved by `d`.
    pub fn translated(&self, d: Vec3) -> Brep {
        self.carried(&|dir| dir, &|p| p + d)
    }

    /// The mirror image across the plane through `point` square to `normal`.
    pub fn mirrored(&self, point: Vec3, normal: Vec3) -> Brep {
        let n = normal.normalize();
        let turn = |d: Vec3| d - n * (2.0 * d.dot(n));
        let mut out = self.carried(&turn, &|p| point + turn(p - point));
        // A circle turns the other way round its axis's image, and a surface's
        // u runs backwards.
        for e in &mut out.edges {
            if let Curve::Circle { axis, .. } | Curve::Ellipse { axis, .. } = &mut e.curve {
                *axis = -*axis;
            }
        }
        for f in &mut out.faces {
            f.uv_rect = f.uv_rect.map(|[lo, hi]| curved::tidy([[-hi[0], lo[1]], [-lo[0], hi[1]]]));
            for lp in std::iter::once(&mut f.outer).chain(&mut f.holes) {
                lp.coedges.reverse();
                lp.coedges.iter_mut().for_each(|ce| *ce = ce.reversed());
            }
        }
        out
    }

    /// The solid under a rigid motion: `turn` carries directions, `point`
    /// carries points.
    pub(crate) fn carried(&self, turn: &dyn Fn(Vec3) -> Vec3, point: &dyn Fn(Vec3) -> Vec3) -> Brep {
        let surface = |s: &Surface| {
            let mut s = s.clone();
            match &mut s {
                Surface::Plane { origin, normal } => (*origin, *normal) = (point(*origin), turn(*normal)),
                Surface::Cylinder { origin, axis, ref_dir, .. }
                | Surface::Cone { origin, axis, ref_dir, .. }
                | Surface::Torus { origin, axis, ref_dir, .. }
                | Surface::Sphere { center: origin, axis, ref_dir, .. } => {
                    (*origin, *axis, *ref_dir) = (point(*origin), turn(*axis), turn(*ref_dir));
                }
            }
            s
        };
        let mut out = self.clone();
        out.vertices.iter_mut().for_each(|v| v.point = point(v.point));
        for e in &mut out.edges {
            match &mut e.curve {
                Curve::Line { origin, dir } => (*origin, *dir) = (point(*origin), turn(*dir)),
                Curve::Circle { center, axis, ref_dir, .. } | Curve::Ellipse { center, axis, ref_dir, .. } => {
                    (*center, *axis, *ref_dir) = (point(*center), turn(*axis), turn(*ref_dir));
                }
                Curve::Traced(c) => *c = std::sync::Arc::new(c.carried(point, surface)),
            }
        }
        out.faces.iter_mut().for_each(|f| f.surface = surface(&f.surface));
        out
    }

    /// Extrudes a closed planar profile (lying at z = profile z) straight up
    /// by `height`. Produces a prism.
    pub fn extrude_polygon(profile: &[Vec3], height: f64) -> Self {
        Self::extrude_profile(profile, &[], height)
    }

    /// `extrude` for a polygon with polygonal holes.
    pub fn extrude_profile(outer: &[Vec3], holes: &[&[Vec3]], height: f64) -> Self {
        let holes = holes.iter().map(|h| Ring::Polygon(h.to_vec())).collect();
        Self::extrude(&Profile { outer: Ring::Polygon(outer.to_vec()), holes }, height)
    }

    /// Extrudes a profile straight up by `height`. Every hole becomes a
    /// through-hole (genus + 1). A circle becomes a cylinder face with one
    /// seam edge, an arc a part of a cylinder. Rings may run either way. The profile should pass
    /// `Profile::validate`; this only asserts the basics.
    pub fn extrude(profile: &Profile, height: f64) -> Self {
        assert!(profile.rings().all(Ring::is_proper) && height > TOLERANCE);
        let mut b = Brep::new();
        let (x, z) = (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        let up = z * height;
        // Each ring with its direction seen from +Z: outer counter-clockwise.
        let rings: Vec<(Ring, bool)> = std::iter::once((profile.outer.oriented(true), true))
            .chain(profile.holes.iter().map(|h| (h.oriented(false), false)))
            .collect();

        // Corners, or one point on a circle, at the bottom and top.
        let corners: Vec<(Vec<VertexId>, Vec<VertexId>)> = rings
            .iter()
            .map(|(ring, _)| {
                let pts = match ring {
                    Ring::Circle { center, radius } => vec![*center + x * *radius],
                    r => r.corners().expect("not a circle").iter().map(|c| c.point).collect(),
                };
                let bot = pts.iter().map(|&p| b.add_vertex(p)).collect();
                let top = pts.iter().map(|&p| b.add_vertex(p + up)).collect();
                (bot, top)
            })
            .collect();

        // Cap loops. The bottom cap faces down (-Z), so its loops run the
        // other way. `sides` has each ring's sides at the bottom and top, all
        // running the ring's way.
        let back = |ce: CoEdge| CoEdge { forward: !ce.forward, ..ce };
        let (mut bottom_loops, mut top_loops, mut sides) = (Vec::new(), Vec::new(), Vec::new());
        for ((ring, ccw), (bot, top)) in rings.iter().zip(&corners) {
            let (low, high): (Vec<CoEdge>, Vec<CoEdge>) = match ring {
                Ring::Circle { center, radius } => {
                    // Circles turn counter-clockwise seen from +Z.
                    let circle = |c: Vec3| Curve::Circle { center: c, axis: z, ref_dir: x, radius: *radius };
                    let cb = b.add_edge(circle(*center), bot[0], bot[0]);
                    let ct = b.add_edge(circle(*center + up), top[0], top[0]);
                    (vec![CoEdge { edge: cb, forward: *ccw }], vec![CoEdge { edge: ct, forward: *ccw }])
                }
                r => {
                    let c = r.corners().expect("not a circle");
                    let n = c.len();
                    (0..n).map(|i| [bot, top].map(|v| b.side_between(v[i], v[(i + 1) % n], c[i].bulge)).into()).unzip()
                }
            };
            bottom_loops.push(Loop { coedges: low.iter().rev().copied().map(back).collect() });
            top_loops.push(Loop { coedges: high.clone() });
            sides.push((low, high));
        }
        let base = b.point(corners[0].0[0]);
        let mut caps = Vec::new();
        for (loops, origin, normal) in [(bottom_loops, base, -z), (top_loops, base + up, z)] {
            let mut loops = loops.into_iter();
            let outer = loops.next().unwrap();
            caps.push(b.add_face(Surface::Plane { origin, normal }, true, outer, loops.collect()));
        }

        // Walls. Around a hole they face into the hole, away from the material.
        let mut faces = caps;
        for ((bot, top), (low, high)) in corners.iter().zip(&sides) {
            let n = bot.len();
            for i in 0..n {
                let (j, low, high) = ((i + 1) % n, low[i], high[i]);
                let Curve::Circle { center, ref_dir, radius, .. } = b.edges[low.edge.0].curve else {
                    faces.push(b.add_planar_face(&[bot[i], bot[j], top[j], top[i]], &[]));
                    continue;
                };
                // A side turning left has the material on its inside, so its
                // wall faces away from the axis.
                let outward = low.forward;
                let [up_i, up_j] = if i == j {
                    let seam = b.add_edge(Curve::Line { origin: b.point(bot[i]), dir: z }, bot[i], top[i]);
                    [CoEdge { edge: seam, forward: true }; 2]
                } else {
                    [i, j].map(|k| b.coedge_between(bot[k], top[k]))
                };
                // Along the bottom, up, back along the top, down; started where
                // the angle round the axis is 0.
                let coedges = if outward { vec![low, up_j, back(high), back(up_i)] } else { vec![up_j, back(high), back(up_i), low] };
                let surface = Surface::Cylinder { origin: center, axis: z, ref_dir, radius };
                let turn = b.edge_range(low.edge).1;
                faces.push(b.add_rect_face(surface, outward, Loop { coedges }, [[0.0, 0.0], [turn, height]]));
            }
        }
        b.add_shell(faces);
        b
    }

    /// A side of a ring from `a` to `b`, straight or an arc; see [`Corner`].
    fn side_between(&mut self, a: VertexId, b: VertexId, bulge: f64) -> CoEdge {
        if bulge == 0.0 {
            return self.coedge_between(a, b);
        }
        // An arc turns counter-clockwise on its circle, from angle 0.
        let (center, radius) = ring::arc_circle(self.point(a), self.point(b), bulge);
        let forward = bulge > 0.0;
        let (start, end) = if forward { (a, b) } else { (b, a) };
        let ref_dir = (self.point(start) - center).normalize();
        let circle = Curve::Circle { center, axis: Vec3::new(0.0, 0.0, 1.0), ref_dir, radius };
        CoEdge { edge: self.add_edge(circle, start, end), forward }
    }

    /// Axis-aligned box from `min` with size (dx, dy, dz).
    pub fn make_box(min: Vec3, dx: f64, dy: f64, dz: f64) -> Self {
        let p = |x, y| Vec3::new(min.x + x, min.y + y, min.z);
        Self::extrude_polygon(&[p(0.0, 0.0), p(dx, 0.0), p(dx, dy), p(0.0, dy)], dz)
    }

    /// Upright cylinder standing on the circle (`base`, `radius`).
    pub fn make_cylinder(base: Vec3, radius: f64, height: f64) -> Self {
        Self::extrude(&Profile::new(Ring::Circle { center: base, radius }), height)
    }

    /// Revolves a closed polygon a full turn round the Z axis. Points are
    /// `[r, z]`: distance from the axis (≥ 0) and height. The profile should
    /// pass `check_revolve_profile`.
    pub fn revolve(profile: &[[f64; 2]]) -> Self {
        Self::revolve_path(&straight(profile))
    }

    /// Revolves a closed outline of straight sides and arcs a full turn round
    /// the Z axis. It is drawn in the XY plane: x is the distance from the
    /// axis and y the height. It should pass `check_revolve_path`.
    ///
    /// Each side sweeps out one face: a horizontal line a flat disc or ring, a
    /// vertical one a cylinder, a slanted one a cone (with its tip on the axis
    /// if the side reaches it), an arc a part of a sphere if its centre is on
    /// the axis, else of a torus. Sides lying on the axis sweep nothing. Each
    /// corner off the axis sweeps a circle; each curved face is closed by a
    /// seam at u = 0, used twice, as for `extrude`.
    pub fn revolve_path(outline: &[Corner]) -> Self {
        assert!(check_revolve_path(outline).is_ok(), "invalid revolve profile");
        let sides = sweeping_sides(outline);
        let n = sides.len();
        let on_axis = |i: usize| sides[i].a[0] <= TOLERANCE;
        let (x, z) = (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0));

        let mut b = Brep::new();
        // One vertex per corner that a circle, a cone's tip or a pole needs.
        let mut vertex: Vec<Option<VertexId>> = vec![None; n];
        let mut circle: Vec<Option<EdgeId>> = vec![None; n];
        for i in 0..n {
            // A corner on the axis needs a vertex only where a curved face
            // ends: the centre of a flat disc is not on any edge.
            let [r, h] = sides[i].a;
            let tip = [&sides[(i + n - 1) % n], &sides[i]].iter().any(|s| !s.on_axis() && !s.is_flat());
            if !on_axis(i) || tip {
                vertex[i] = Some(b.add_vertex(x * r + z * h));
            }
            if let (false, Some(v)) = (on_axis(i), vertex[i]) {
                circle[i] = Some(b.add_edge(Curve::Circle { center: z * h, axis: z, ref_dir: x, radius: r }, v, v));
            }
        }

        let mut faces = Vec::new();
        for (i, side) in sides.iter().enumerate().filter(|(_, s)| !s.on_axis()) {
            let j = (i + 1) % n;
            // Every face uses circle i forwards and circle j backwards, so
            // each circle is used once each way by its two faces.
            let (ci, cj) = (circle[i].map(|e| CoEdge { edge: e, forward: true }), circle[j].map(|e| CoEdge { edge: e, forward: false }));
            let (surface, sense, v) = side.surface();
            let Some([v0, v1]) = v else {
                let (outer, hole) = if side.a[0] > side.b[0] { (ci, cj) } else { (cj, ci) };
                let outer = Loop { coedges: vec![outer.expect("the larger circle exists")] };
                let holes = hole.map(|h| Loop { coedges: vec![h] }).into_iter().collect();
                faces.push(b.add_face(surface, sense, outer, holes));
                continue;
            };
            let (vi, vj) = (vertex[i].expect("corner vertex"), vertex[j].expect("corner vertex"));
            let seam = b.side_edge(side, x, vi, vj);
            let coedges = [ci, Some(seam), cj, Some(seam.reversed())].into_iter().flatten().collect();
            faces.push(b.add_rect_face(surface, sense, Loop { coedges }, [[0.0, v0], [TAU, v1]]));
        }
        b.add_shell(faces);
        b
    }

    /// Revolves a closed polygon by `angle` radians (more than 0, less than a
    /// full turn; use `revolve` for that) from the XZ plane towards +Y. Points
    /// are as for `revolve`.
    pub fn revolve_part(profile: &[[f64; 2]], angle: f64) -> Self {
        Self::revolve_path_part(&straight(profile), angle)
    }

    /// Revolves an outline, as for `revolve_path`, by `angle` radians (more
    /// than 0, less than a full turn) from the XZ plane towards +Y.
    ///
    /// Each side off the axis sweeps out a four-sided face, or one with fewer
    /// sides where it ends on the axis, and the outline itself closes the
    /// solid at both ends. Sides on the axis are shared by the two end faces.
    pub fn revolve_path_part(outline: &[Corner], angle: f64) -> Self {
        assert!(check_revolve_path(outline).is_ok(), "invalid revolve profile");
        assert!(angle > 0.0 && angle < TAU, "angle must be a part of a turn");
        let sides = sweeping_sides(outline);
        let n = sides.len();
        let on_axis = |i: usize| sides[i].a[0] <= TOLERANCE;
        let (x, z) = (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        let x_end = Vec3::new(angle.cos(), angle.sin(), 0.0);

        let mut b = Brep::new();
        // Each corner at the start and at the end; the same vertex on the axis.
        let start: Vec<VertexId> = sides.iter().map(|s| b.add_vertex(x * s.a[0] + z * s.a[1])).collect();
        let end: Vec<VertexId> =
            (0..n).map(|i| if on_axis(i) { start[i] } else { b.add_vertex(x_end * sides[i].a[0] + z * sides[i].a[1]) }).collect();
        let arc: Vec<Option<EdgeId>> = (0..n)
            .map(|i| {
                let circle = Curve::Circle { center: z * sides[i].a[1], axis: z, ref_dir: x, radius: sides[i].a[0] };
                (!on_axis(i)).then(|| b.add_edge(circle, start[i], end[i]))
            })
            .collect();
        // The outline's sides, at the start and at the end.
        let mut ring = |r: Vec3, v: &[VertexId]| Loop { coedges: (0..n).map(|i| b.side_edge(&sides[i], r, v[i], v[(i + 1) % n])).collect() };
        let (start_loop, end_loop) = (ring(x, &start), ring(x_end, &end));

        let mut faces = Vec::new();
        for (i, side) in sides.iter().enumerate().filter(|(_, s)| !s.on_axis()) {
            let along = |k: usize, forward| arc[k].map(|edge| CoEdge { edge, forward });
            // Out along corner i, up the end profile, back along corner j,
            // down the start profile.
            let coedges = [along(i, true), Some(end_loop.coedges[i]), along((i + 1) % n, false), Some(start_loop.coedges[i].reversed())];
            let outer = Loop { coedges: coedges.into_iter().flatten().collect() };
            let (surface, sense, v) = side.surface();
            let downward = surface.revolution().is_some_and(|(_, axis, _)| axis.dot(z) < 0.0);
            faces.push(match v {
                Some([v0, v1]) => {
                    // Round an axis pointing down, u runs the other way.
                    let [u0, u1] = if downward { [TAU - angle, TAU] } else { [0.0, angle] };
                    b.add_rect_face(surface, sense, outer, [[u0, v0], [u1, v1]])
                }
                None => b.add_face(surface, sense, outer, vec![]),
            });
        }
        // The ends: the profile, seen from before the start and after the end.
        let origin = z * sides[0].a[1];
        let out = Vec3::new(0.0, -1.0, 0.0);
        faces.push(b.add_face(Surface::Plane { origin, normal: out }, true, start_loop, vec![]));
        let reversed = Loop { coedges: end_loop.coedges.iter().rev().map(|ce| ce.reversed()).collect() };
        faces.push(b.add_face(Surface::Plane { origin, normal: z.cross(x_end) }, true, reversed, vec![]));
        b.add_shell(faces);
        b
    }

    /// The edge a side of a revolved outline makes in the half-plane through
    /// the Z axis and `r`, from `a` to `b`.
    fn side_edge(&mut self, side: &SweptSide, r: Vec3, a: VertexId, b: VertexId) -> CoEdge {
        let Some(SweptArc { center: [cr, cz], radius, turn, .. }) = side.arc else { return self.coedge_between(a, b) };
        // Its angle runs from outwards to upwards, as v does on the surface.
        let z = Vec3::new(0.0, 0.0, 1.0);
        let circle = Curve::Circle { center: r * cr + z * cz, axis: r.cross(z), ref_dir: r, radius };
        let forward = turn > 0.0;
        let (start, end) = if forward { (a, b) } else { (b, a) };
        CoEdge { edge: self.add_edge(circle, start, end), forward }
    }

    /// A bent rod: a circle of `minor_radius`, `major_radius` from the
    /// vertical axis through `center`, revolved round it by `angle` radians
    /// (less than a full turn) from the XZ plane towards +Y.
    pub fn make_torus_part(center: Vec3, major_radius: f64, minor_radius: f64, angle: f64) -> Self {
        assert!(minor_radius > TOLERANCE && major_radius > minor_radius);
        assert!(angle > 0.0 && angle < TAU, "angle must be a part of a turn");
        let (x, z) = (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        let x_end = Vec3::new(angle.cos(), angle.sin(), 0.0);
        let mut b = Brep::new();
        // At each end, the tube's circle, turning from outwards to upwards.
        let [(v0, tube0), (v1, tube1)] = [x, x_end].map(|r| {
            let v = b.add_vertex(center + r * (major_radius + minor_radius));
            let circle = Curve::Circle { center: center + r * major_radius, axis: r.cross(z), ref_dir: r, radius: minor_radius };
            (v, b.add_edge(circle, v, v))
        });
        let equator = b.add_edge(Curve::Circle { center, axis: z, ref_dir: x, radius: major_radius + minor_radius }, v0, v1);
        let ce = |edge, forward| CoEdge { edge, forward };
        let side = Loop { coedges: vec![ce(equator, true), ce(tube1, true), ce(equator, false), ce(tube0, false)] };
        let surface = Surface::Torus { origin: center, axis: z, ref_dir: x, major_radius, minor_radius };
        let faces = vec![
            b.add_rect_face(surface, true, side, [[0.0, 0.0], [angle, TAU]]),
            b.add_face(Surface::Plane { origin: center, normal: x.cross(z) }, true, Loop { coedges: vec![ce(tube0, true)] }, vec![]),
            b.add_face(Surface::Plane { origin: center, normal: z.cross(x_end) }, true, Loop { coedges: vec![ce(tube1, false)] }, vec![]),
        ];
        b.add_shell(faces);
        b
    }

    /// Sphere with its poles on the Z axis, as SMLib builds it: one face, the
    /// two poles as vertices, and one seam edge (a half circle at u = 0 from
    /// the south pole to the north pole) used twice.
    pub fn make_sphere(center: Vec3, radius: f64) -> Self {
        assert!(radius > TOLERANCE);
        let (x, y, z) = (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        let mut b = Brep::new();
        let south = b.add_vertex(center - z * radius);
        let north = b.add_vertex(center + z * radius);
        // In the plane of x and z: cos t · x + sin t · z, so axis = x × z = −y.
        let meridian = Curve::Circle { center, axis: -y, ref_dir: x, radius };
        let seam = b.add_edge(meridian, south, north);
        let coedges = vec![CoEdge { edge: seam, forward: true }, CoEdge { edge: seam, forward: false }];
        let surface = Surface::Sphere { center, axis: z, ref_dir: x, radius };
        let face = b.add_rect_face(surface, true, Loop { coedges }, [[0.0, -FRAC_PI_2], [TAU, FRAC_PI_2]]);
        b.add_shell(vec![face]);
        b
    }

    /// Ring torus round the Z axis, as SMLib builds it: one face, one vertex
    /// on the outer equator, and two closed seams (the outer equator and one
    /// tube circle), each used twice. Genus 1.
    pub fn make_torus(center: Vec3, major_radius: f64, minor_radius: f64) -> Self {
        assert!(minor_radius > TOLERANCE && major_radius > minor_radius);
        let (x, y, z) = (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        let mut b = Brep::new();
        let v = b.add_vertex(center + x * (major_radius + minor_radius));
        let equator = b.add_edge(Curve::Circle { center, axis: z, ref_dir: x, radius: major_radius + minor_radius }, v, v);
        let tube = b.add_edge(Curve::Circle { center: center + x * major_radius, axis: -y, ref_dir: x, radius: minor_radius }, v, v);
        // In (u, v): along the equator (v = 0), up the tube circle, back, down.
        let ce = |edge, forward| CoEdge { edge, forward };
        let coedges = vec![ce(equator, true), ce(tube, true), ce(equator, false), ce(tube, false)];
        let surface = Surface::Torus { origin: center, axis: z, ref_dir: x, major_radius, minor_radius };
        let face = b.add_rect_face(surface, true, Loop { coedges }, [[0.0, 0.0], [TAU, TAU]]);
        b.add_shell(vec![face]);
        b
    }
}

/// The corners of a polygon of `[r, z]` points.
fn straight(profile: &[[f64; 2]]) -> Vec<Corner> {
    profile.iter().map(|p| Corner { point: Vec3::new(p[0], p[1], 0.0), bulge: 0.0 }).collect()
}

/// One side of an outline to revolve, from `a` to `b`, both `[r, z]`.
#[derive(Debug, Clone, Copy)]
struct SweptSide {
    a: [f64; 2],
    b: [f64; 2],
    arc: Option<SweptArc>,
}

#[derive(Debug, Clone, Copy)]
struct SweptArc {
    center: [f64; 2],
    radius: f64,
    /// The angle it starts at, and how far it turns, positive from r to z.
    from: f64,
    turn: f64,
}

/// The sides of an outline, turned to run counter-clockwise in (r, z), so with
/// the material on the left.
fn sweeping_sides(outline: &[Corner]) -> Vec<SweptSide> {
    let corners = Ring::Path(outline.to_vec()).oriented(true).corners().expect("a path");
    (0..corners.len()).map(|i| SweptSide::new(corners[i], corners[(i + 1) % corners.len()])).collect()
}

impl SweptSide {
    fn new(from: Corner, to: Corner) -> SweptSide {
        let (a, b) = ([from.point.x, from.point.y], [to.point.x, to.point.y]);
        let arc = (from.bulge != 0.0).then(|| {
            let (c, mut radius) = ring::arc_circle(from.point, to.point, from.bulge);
            let mut center = [c.x, c.y];
            if center[0].abs() <= TOLERANCE * radius.max(1.0) {
                // On the axis but for rounding: a sphere.
                center[0] = 0.0;
                radius = a[0].hypot(a[1] - center[1]);
            }
            let arc = SweptArc { center, radius, from: (a[1] - center[1]).atan2(a[0] - center[0]), turn: 4.0 * from.bulge.atan() };
            // A smooth dome arrives at the axis square to it. Rounded numbers
            // never say that exactly, so take it as meant if they say it to
            // three digits.
            let at_axis = a[0] <= TOLERANCE || b[0] <= TOLERANCE;
            let square = if at_axis { SweptArc::to_pole(a, b) } else { None };
            square.filter(|s| dist_2d(s.middle(), arc.middle()) <= 1e-3 * dist_2d(a, b)).unwrap_or(arc)
        });
        SweptSide { a, b, arc }
    }

    /// A side along the axis sweeps nothing.
    fn on_axis(&self) -> bool {
        self.arc.is_none() && self.a[0] <= TOLERANCE && self.b[0] <= TOLERANCE
    }

    /// Sweeps a disc or a flat ring.
    fn is_flat(&self) -> bool {
        self.arc.is_none() && (self.b[1] - self.a[1]).abs() <= TOLERANCE
    }

    /// What it sweeps round the Z axis: the surface, whether its normal points
    /// out of the solid, and for a curved one its range of v.
    fn surface(&self) -> (Surface, bool, Option<[f64; 2]>) {
        let (x, z) = (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        let ([ra, za], [rb, zb]) = (self.a, self.b);
        if let Some(SweptArc { center: [cr, cz], radius, from, turn }) = self.arc {
            // The surface's normal points away from the arc's centre, and so
            // does the solid's outside when the centre is on its left.
            let sense = turn > 0.0;
            let (mut v0, mut v1) = (from.min(from + turn), from.max(from + turn));
            if cr == 0.0 {
                let s = Surface::Sphere { center: z * cz, axis: z, ref_dir: x, radius };
                return (s, sense, Some([v0, v1]));
            }
            let turns = ((v1 / TAU - 1e-9).ceil() - 1.0) * TAU;
            (v0, v1) = (v0 - turns, v1 - turns);
            let s = Surface::Torus { origin: z * cz, axis: z, ref_dir: x, major_radius: cr, minor_radius: radius };
            return (s, sense, Some([v0, v1]));
        }
        let (dr, dz) = (rb - ra, zb - za);
        if self.is_flat() {
            // The outward normal is (dz, −dr) in (r, z), so it faces down when
            // the side runs outwards.
            return (Surface::Plane { origin: z * za, normal: z * -dr.signum() }, true, None);
        }
        // A curved surface's normal points away from the axis, and so does the
        // solid's outside exactly when the side runs upwards.
        let sense = dz > 0.0;
        if dr.abs() <= TOLERANCE {
            let s = Surface::Cylinder { origin: Vec3::new(0.0, 0.0, 0.0), axis: z, ref_dir: x, radius: ra };
            return (s, sense, Some([za.min(zb), za.max(zb)]));
        }
        // The cone's axis points from its narrow end to its wide end, so its
        // semi-angle is positive: NVIDIA's validator requires (0, π/2)
        // (BA_515), although the schema allows (−π/2, π/2). v runs from 0 at
        // the narrow end.
        let ((r_narrow, z_narrow), z_wide) = if ra < rb { ((ra, za), zb) } else { ((rb, zb), za) };
        let axis = z * (z_wide - z_narrow).signum();
        let s = Surface::Cone { origin: z * z_narrow, axis, ref_dir: x, radius: r_narrow, semi_angle: (dr.abs() / dz.abs()).atan() };
        (s, sense, Some([0.0, dz.abs()]))
    }

}

impl SweptArc {
    /// The arc between two points, one or both of them on the axis, that has
    /// its centre on the axis too. None if they are about level with each
    /// other.
    fn to_pole(a: [f64; 2], b: [f64; 2]) -> Option<SweptArc> {
        let (pole, [r, z]) = if a[0] <= TOLERANCE { (a[1], b) } else { (b[1], a) };
        let c = (r * r + z * z - pole * pole) / (2.0 * (z - pole));
        let radius = (pole - c).abs();
        let angle = |p: [f64; 2]| if p[0] <= TOLERANCE { (p[1] - c).signum() * FRAC_PI_2 } else { (p[1] - c).atan2(p[0]) };
        (radius < 1e4 * dist_2d(a, b)).then(|| SweptArc { center: [0.0, c], radius, from: angle(a), turn: angle(b) - angle(a) })
    }

    fn middle(&self) -> [f64; 2] {
        let angle = self.from + self.turn / 2.0;
        [self.center[0] + self.radius * angle.cos(), self.center[1] + self.radius * angle.sin()]
    }
}

/// Checks a polygon for `Brep::revolve`; see `check_revolve_path`.
pub fn check_revolve_profile(profile: &[[f64; 2]]) -> Result<(), ProfileError> {
    check_revolve_path(&straight(profile))
}

/// Checks an outline for `Brep::revolve_path`: it must not cross itself, stay
/// in the half-plane r ≥ 0, and touch the axis, if at all, along one stretch
/// of straight sides. A lone point on the axis would pinch the solid; two
/// separate stretches would enclose a hollow. An arc that ends on the axis
/// sweeps a pointed tip, as on a bullet, or a dent, unless its centre lies
/// there too, to about three digits: then it is a smooth dome.
pub fn check_revolve_path(outline: &[Corner]) -> Result<(), ProfileError> {
    let ring = Ring::Path(outline.to_vec());
    if !ring.is_proper() {
        return Err(ProfileError::Degenerate { ring: 0 });
    }
    if ring.bounds().0[0] < -TOLERANCE {
        return Err(ProfileError::CrossesAxis);
    }
    if ring::crosses_itself(&ring) {
        return Err(ProfileError::SelfIntersecting { ring: 0 });
    }
    let sides = sweeping_sides(outline);
    let n = sides.len();
    let along = |i: usize| sides[i % n].on_axis();
    let stretches = (0..n).filter(|&i| along(i) && !along(i + n - 1)).count();
    let lone_corner = (0..n).any(|i| sides[i].a[0] <= TOLERANCE && !along(i) && !along(i + n - 1));
    // An arc may also touch the axis between its ends, at its innermost point.
    let grazes = sides.iter().any(|s| {
        s.a[0] > TOLERANCE && s.b[0] > TOLERANCE && s.arc.is_some_and(|c| {
            let to_innermost = ((std::f64::consts::PI - c.from) * c.turn.signum()).rem_euclid(TAU);
            c.center[0] - c.radius <= TOLERANCE && to_innermost < c.turn.abs()
        })
    });
    if lone_corner || grazes || stretches > 1 {
        return Err(ProfileError::TouchesAxisAtPoints);
    }
    Ok(())
}

// ─────────────────────────── Profiles ───────────────────────────

/// One closed boundary of a profile lying in a plane z = const.
#[derive(Debug, Clone, PartialEq)]
pub enum Ring {
    Polygon(Vec<Vec3>),
    Circle { center: Vec3, radius: f64 },
    /// Straight sides and circular arcs.
    Path(Vec<Corner>),
}

/// A corner of a `Ring::Path`, and how the side from it to the next runs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Corner {
    pub point: Vec3,
    /// 0 for a straight side. For an arc, the tangent of a quarter of the
    /// angle it turns through, positive if it turns left (counter-clockwise
    /// seen from +Z): ±1 is a half circle. Any arc short of a full circle has
    /// one, and turning it round only changes the sign.
    pub bulge: f64,
}

impl Ring {
    /// A polygon's or path's corners; None for a circle.
    pub fn corners(&self) -> Option<Vec<Corner>> {
        match self {
            Ring::Polygon(p) => Some(p.iter().map(|&point| Corner { point, bulge: 0.0 }).collect()),
            Ring::Path(c) => Some(c.clone()),
            Ring::Circle { .. } => None,
        }
    }

    /// The least and greatest (x, y) on it.
    pub fn bounds(&self) -> ([f64; 2], [f64; 2]) {
        ring::bounds(self)
    }

    /// Twice the area inside, positive if it runs counter-clockwise.
    fn signed_area(&self) -> f64 {
        match self {
            Ring::Circle { radius, .. } => TAU * radius * radius,
            r => ring::signed_area(&r.corners().expect("not a circle")),
        }
    }

    /// The same ring running counter-clockwise (or clockwise) seen from +Z.
    /// A circle has no stored direction.
    fn oriented(&self, ccw: bool) -> Ring {
        match self {
            Ring::Circle { .. } => self.clone(),
            _ if (self.signed_area() > 0.0) == ccw => self.clone(),
            Ring::Polygon(p) => Ring::Polygon(p.iter().rev().copied().collect()),
            Ring::Path(c) => {
                // Corner i keeps its place; the side after it is the one that
                // came before it.
                let n = c.len();
                Ring::Path((0..n).rev().map(|i| Corner { point: c[i].point, bulge: -c[(i + n - 1) % n].bulge }).collect())
            }
        }
    }

    /// Some area enclosed by at least 3 points, or 2 if a side is an arc, or
    /// a positive radius.
    pub fn is_proper(&self) -> bool {
        match self {
            Ring::Polygon(p) => p.len() >= 3 && self.signed_area().abs() > TOLERANCE,
            Ring::Path(c) => {
                let side = |i: usize| (c[i].point - c[(i + 1) % c.len()].point).length();
                c.len() >= 2 && (0..c.len()).all(|i| side(i) > TOLERANCE && c[i].bulge.is_finite()) && self.signed_area().abs() > TOLERANCE
            }
            Ring::Circle { radius, .. } => *radius > TOLERANCE,
        }
    }

    pub fn translated(&self, d: Vec3) -> Ring {
        match self {
            Ring::Polygon(p) => Ring::Polygon(p.iter().map(|&q| q + d).collect()),
            Ring::Circle { center, radius } => Ring::Circle { center: *center + d, radius: *radius },
            Ring::Path(c) => Ring::Path(c.iter().map(|c| Corner { point: c.point + d, ..*c }).collect()),
        }
    }

    /// Turned by `angle` radians round the origin, counter-clockwise.
    pub fn turned(&self, angle: f64) -> Ring {
        let (sin, cos) = angle.sin_cos();
        let turn = |p: Vec3| Vec3::new(p.x * cos - p.y * sin, p.x * sin + p.y * cos, p.z);
        match self {
            Ring::Polygon(p) => Ring::Polygon(p.iter().map(|&q| turn(q)).collect()),
            Ring::Circle { center, radius } => Ring::Circle { center: turn(*center), radius: *radius },
            Ring::Path(c) => Ring::Path(c.iter().map(|c| Corner { point: turn(c.point), ..*c }).collect()),
        }
    }

    fn heights(&self) -> Vec<f64> {
        match self {
            Ring::Polygon(p) => p.iter().map(|q| q.z).collect(),
            Ring::Circle { center, .. } => vec![center.z],
            Ring::Path(c) => c.iter().map(|c| c.point.z).collect(),
        }
    }
}

/// A flat region in a plane z = const: an outer ring with holes in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub outer: Ring,
    pub holes: Vec<Ring>,
}

/// Why a profile cannot be extruded. Rings are numbered 0 for the outer
/// one and 1, 2, … for the holes; `hole` counts holes from 0.
#[derive(Debug, Clone, PartialEq)]
pub enum ProfileError {
    /// Too few points, a side without length or no area, or a radius ≤ 0.
    Degenerate { ring: usize },
    /// Not all in one plane z = const.
    NotFlat,
    SelfIntersecting { ring: usize },
    /// The hole crosses, touches or lies outside the outer boundary.
    HoleNotInside { hole: usize },
    /// Two holes cross, touch or lie one inside the other.
    HolesOverlap { a: usize, b: usize },
    /// A revolve profile reaches r < 0, across the axis.
    CrossesAxis,
    /// A revolve profile meets the axis at a lone corner (a pinch) or along
    /// more than one stretch (an enclosed hollow).
    TouchesAxisAtPoints,
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ProfileError::Degenerate { ring } => write!(f, "ring {ring} is degenerate"),
            ProfileError::NotFlat => write!(f, "rings are not in one plane z = const"),
            ProfileError::SelfIntersecting { ring } => write!(f, "ring {ring} crosses itself"),
            ProfileError::HoleNotInside { hole } => write!(f, "hole {hole} is not strictly inside the outer boundary"),
            ProfileError::HolesOverlap { a, b } => write!(f, "holes {a} and {b} overlap or touch"),
            ProfileError::CrossesAxis => write!(f, "the profile crosses the axis (r < 0)"),
            ProfileError::TouchesAxisAtPoints => {
                write!(f, "the profile must meet the axis along one stretch of edges, or not at all")
            }
        }
    }
}

impl std::error::Error for ProfileError {}

impl Profile {
    pub fn new(outer: Ring) -> Self {
        Self { outer, holes: Vec::new() }
    }

    /// The outer ring, then the holes.
    pub fn rings(&self) -> impl Iterator<Item = &Ring> {
        std::iter::once(&self.outer).chain(&self.holes)
    }

    pub fn translated(&self, d: Vec3) -> Profile {
        Profile { outer: self.outer.translated(d), holes: self.holes.iter().map(|h| h.translated(d)).collect() }
    }

    /// Turned by `angle` radians round the origin, counter-clockwise.
    pub fn turned(&self, angle: f64) -> Profile {
        Profile { outer: self.outer.turned(angle), holes: self.holes.iter().map(|h| h.turned(angle)).collect() }
    }

    /// Checks that the region is well formed: flat, simple rings, every hole
    /// strictly inside the outer ring and clear of the other holes. Touching
    /// counts as overlapping, since it would make a non-manifold solid.
    pub fn validate(&self) -> Result<(), ProfileError> {
        let rings: Vec<&Ring> = self.rings().collect();
        if let Some(ring) = rings.iter().position(|r| !r.is_proper()) {
            return Err(ProfileError::Degenerate { ring });
        }
        let z0 = rings[0].heights()[0];
        if rings.iter().flat_map(|r| r.heights()).any(|z| (z - z0).abs() > GEOMETRY_TOLERANCE) {
            return Err(ProfileError::NotFlat);
        }
        for (ring, r) in rings.iter().enumerate() {
            if ring::crosses_itself(r) {
                return Err(ProfileError::SelfIntersecting { ring });
            }
        }
        for (hole, h) in self.holes.iter().enumerate() {
            if !ring::is_inside(&self.outer, h) {
                return Err(ProfileError::HoleNotInside { hole });
            }
        }
        for a in 0..self.holes.len() {
            for b in a + 1..self.holes.len() {
                if !ring::are_apart(&self.holes[a], &self.holes[b]) {
                    return Err(ProfileError::HolesOverlap { a, b });
                }
            }
        }
        Ok(())
    }
}

/// Robust polygon normal (Newell's method); works for non-convex polygons.
fn newell_normal(pts: &[Vec3]) -> Vec3 {
    let mut n = Vec3::new(0.0, 0.0, 0.0);
    for i in 0..pts.len() {
        let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
        n.x += (a.y - b.y) * (a.z + b.z);
        n.y += (a.z - b.z) * (a.x + b.x);
        n.z += (a.x - b.x) * (a.y + b.y);
    }
    n.normalize()
}

// ──────────────────────── Parameter space ───────────────────────

/// A trimming curve in a face's (u, v) parameter space.
#[derive(Debug, Clone, PartialEq)]
pub enum UvCurve {
    Line { a: [f64; 2], b: [f64; 2] },
    /// center + radius · (cos t · x + sin t · y) as t goes from t0 to t1
    /// (backwards when t1 < t0). Only planes have arcs in (u, v). For an
    /// ellipse, x and y are its half axes and the radius is 1.
    Arc { center: [f64; 2], radius: f64, x: [f64; 2], y: [f64; 2], t0: f64, t1: f64 },
    /// A smooth piecewise cubic close to the true curve. Each joint has a
    /// parameter (from 0 up), a point, and the change of the point per unit
    /// of the parameter.
    Cubic(Vec<(f64, [f64; 2], [f64; 2])>),
}

fn cross_2d(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

impl UvCurve {
    pub fn point_at(&self, t: f64) -> [f64; 2] {
        match *self {
            UvCurve::Line { a, b } => [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t],
            UvCurve::Arc { center: c, radius: r, x, y, .. } => {
                let (cos, sin) = (t.cos(), t.sin());
                [c[0] + r * (cos * x[0] + sin * y[0]), c[1] + r * (cos * x[1] + sin * y[1])]
            }
            UvCurve::Cubic(ref c) => {
                let k = c.partition_point(|j| j.0 <= t).clamp(1, c.len() - 1);
                let (a, b) = (&c[k - 1], &c[k]);
                trim::hermite(a.1, a.2, b.1, b.2, b.0 - a.0, (t - a.0) / (b.0 - a.0))
            }
        }
    }
    pub fn start(&self) -> [f64; 2] {
        match *self {
            UvCurve::Line { a, .. } => a,
            UvCurve::Arc { t0, .. } => self.point_at(t0),
            UvCurve::Cubic(ref c) => c[0].1,
        }
    }
    pub fn end(&self) -> [f64; 2] {
        match *self {
            UvCurve::Line { b, .. } => b,
            UvCurve::Arc { t1, .. } => self.point_at(t1),
            UvCurve::Cubic(ref c) => c[c.len() - 1].1,
        }
    }

    /// The same curve traversed the other way.
    pub fn reversed(&self) -> UvCurve {
        match *self {
            UvCurve::Line { a, b } => UvCurve::Line { a: b, b: a },
            UvCurve::Arc { center, radius, x, y, t0, t1 } => UvCurve::Arc { center, radius, x, y, t0: t1, t1: t0 },
            UvCurve::Cubic(ref c) => {
                let end = c[c.len() - 1].0;
                UvCurve::Cubic(c.iter().rev().map(|&(t, p, d)| (end - t, p, [-d[0], -d[1]])).collect())
            }
        }
    }

    /// ½ ∫ (u dv − v du) along the curve. Summed round a loop it is the
    /// enclosed area (Green's theorem), positive counter-clockwise.
    fn area_term(&self) -> f64 {
        match *self {
            UvCurve::Line { a, b } => 0.5 * cross_2d(a, b),
            UvCurve::Arc { center, radius, x, y, t0, t1 } => {
                let (s, e) = (self.point_at(t0), self.point_at(t1));
                0.5 * (cross_2d(center, [e[0] - s[0], e[1] - s[1]]) + radius * radius * (t1 - t0) * cross_2d(x, y))
            }
            UvCurve::Cubic(_) => unreachable!("faces with such edges are measured along the true curve"),
        }
    }
}

/// The angles base + kπ (any whole k) lying between `a` and `b`.
fn angles_in(base: f64, a: f64, b: f64) -> impl Iterator<Item = f64> {
    let (lo, hi) = (a.min(b), a.max(b));
    let first = base + ((lo - base) / std::f64::consts::PI).ceil() * std::f64::consts::PI;
    (0..).map(move |k| first + k as f64 * std::f64::consts::PI).take_while(move |&t| t <= hi)
}

/// ∫ from `a` to `b` of the v-parts of a surface of revolution's integrals:
/// [ρ h′, ρ² h′ − ρ ρ′ (o·a + h), ρ √(ρ′² + h′²)], for the flux through it
/// and its area. `oa` is o·a. 8-point Gauss–Legendre is exact for the
/// polynomials of cylinders and cones; spheres and tori are split into
/// pieces of at most π/8, which brings the error below rounding.
fn revolution_integrals(surface: &Surface, oa: f64, a: f64, b: f64) -> [f64; 3] {
    const NODES: [(f64, f64); 4] = [
        (0.183_434_642_495_649_8, 0.362_683_783_378_362),
        (0.525_532_409_916_329, 0.313_706_645_877_887_3),
        (0.796_666_477_413_626_7, 0.222_381_034_453_374_5),
        (0.960_289_856_497_536_2, 0.101_228_536_290_376_3),
    ];
    let pieces = match surface {
        Surface::Sphere { .. } | Surface::Torus { .. } => ((b - a).abs() / (std::f64::consts::PI / 8.0)).ceil().max(1.0) as usize,
        _ => 1,
    };
    let f = |v: f64| {
        let (rho, drho, h, dh) = surface.profile(v);
        [rho * dh, rho * rho * dh - rho * drho * (oa + h), rho * drho.hypot(dh)]
    };
    let width = (b - a) / pieces as f64;
    let mut sum = [0.0; 3];
    for p in 0..pieces {
        let mid = a + width * (p as f64 + 0.5);
        for (x, w) in NODES {
            for v in [mid - x * width / 2.0, mid + x * width / 2.0] {
                let y = f(v);
                for k in 0..3 {
                    sum[k] += w * width / 2.0 * y[k];
                }
            }
        }
    }
    sum
}

fn segments_for(angle: f64) -> usize {
    ((angle.abs() / TAU) * SEGMENTS_PER_TURN as f64 - 1e-9).ceil().max(1.0) as usize
}

impl Brep {
    fn arcs(&self, lp: &Loop) -> Vec<trim::Arc> {
        lp.coedges
            .iter()
            .map(|ce| {
                let (t0, t1) = self.edge_range(ce.edge);
                trim::Arc { curve: self.edges[ce.edge.0].curve.clone(), t0, t1, forward: ce.forward }
            })
            .collect()
    }

    /// A face's loops unrolled into (u, v), the outer loop first and holes
    /// inside it, with u within −2π..2π where possible. A loop that does not
    /// close there gives None.
    fn face_strands(&self, face: &Face) -> Option<Vec<Vec<trim::Strand>>> {
        let s = &face.surface;
        let mut loops = std::iter::once(&face.outer)
            .chain(&face.holes)
            .map(|lp| trim::unroll(s, face.sense, &self.arcs(lp)))
            .collect::<Option<Vec<_>>>()?;
        let (outer, holes) = loops.split_first_mut()?;
        for hole in holes {
            trim::move_into(s, outer, hole);
        }
        for k in (0..2).filter(|&k| s.turns()[k]) {
            let top = loops[0].iter().flat_map(|c| &c.uv).map(|p| p[k]).fold(f64::NEG_INFINITY, f64::max);
            let by = ((top / TAU - 1e-9).ceil() - 1.0) * TAU;
            if by != 0.0 {
                loops.iter_mut().flatten().for_each(|c| c.shift(if k == 0 { [-by, 0.0] } else { [0.0, -by] }));
            }
        }
        Some(loops)
    }

    /// A face's loops in its own (u, v) parameter space, outer loop first,
    /// each curve in its coedge's direction. Angles jump by a full turn
    /// across a seam, so loops close in (u, v) too, except at a sphere's pole
    /// or a cone's tip, where every u is one point. Lines and circles that
    /// keep u or v constant are exact lines; on a curved surface, others are
    /// cubics within `CUBIC_TOLERANCE` times the edge's size of the true curve.
    pub fn face_uv_loops(&self, face: &Face) -> Vec<Vec<UvCurve>> {
        let Surface::Plane { .. } = face.surface else {
            let loops = self.face_strands(face).unwrap_or_default();
            return loops
                .iter()
                .map(|lp| {
                    lp.iter()
                        .map(|c| match c.as_line() {
                            Some((a, b)) => UvCurve::Line { a, b },
                            None => UvCurve::Cubic(c.spline(&face.surface, CUBIC_TOLERANCE * c.size())),
                        })
                        .collect()
                })
                .collect();
        };
        std::iter::once(&face.outer)
            .chain(&face.holes)
            .map(|lp| self.arcs(lp).iter().map(|a| plane_uv(&face.surface, a)).collect())
            .collect()
    }
}

/// How close cubic approximations in (u, v) and of traced edges are to the
/// true curve, as a part of the edge's size.
pub const CUBIC_TOLERANCE: f64 = 1e-8;

/// An arc in a plane's (u, v).
fn plane_uv(plane: &Surface, a: &trim::Arc) -> UvCurve {
    let (ts, te) = (a.at(0.0), a.at(1.0));
    let round = |center: Vec3, radius: f64, x: Vec3, y: Vec3| {
        let c = plane.uv_of(center);
        let dir = |d: Vec3| {
            let q = plane.uv_of(center + d);
            [q[0] - c[0], q[1] - c[1]]
        };
        UvCurve::Arc { center: c, radius, x: dir(x), y: dir(y), t0: ts, t1: te }
    };
    match a.curve {
        Curve::Line { .. } => UvCurve::Line { a: plane.uv_of(a.point(0.0)), b: plane.uv_of(a.point(1.0)) },
        Curve::Circle { center, axis, ref_dir, radius } => round(center, radius, ref_dir, axis.cross(ref_dir)),
        Curve::Ellipse { center, axis, ref_dir, x_radius, y_radius } => {
            round(center, 1.0, ref_dir * x_radius, axis.cross(ref_dir) * y_radius)
        }
        Curve::Traced(_) => {
            let c = trim::Strand::new(plane, a);
            UvCurve::Cubic(c.spline(plane, CUBIC_TOLERANCE * c.size()))
        }
    }
}

// ────────────────────────── Validation ──────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum BrepError {
    OpenLoop { face: FaceId },
    EdgeUseCount { edge: EdgeId, uses: usize },
    EdgeSameDirection { edge: EdgeId },
    /// An edge of the face leaves the face's surface.
    OffSurface { face: FaceId, deviation: f64 },
    /// An edge of a `uv_rect` face lies outside that rectangle, so the face
    /// covers the wrong part of its surface.
    OutsideRect { face: FaceId },
    /// A loop of a curved face runs round the surface's axis with no seam to
    /// cut the face open, so it encloses no area in (u, v).
    MissingSeam { face: FaceId },
    /// An edge's end vertices are not on its curve.
    OffCurve { edge: EdgeId, deviation: f64 },
    /// V − E + F − H of a shell is odd or above 2, so it cannot be one closed
    /// surface of any genus.
    EulerMismatch { shell: ShellId, v: usize, e: usize, f: usize, holes: usize },
}

impl Brep {
    /// V − E + F − H for one shell (H = inner loops), counting only the
    /// vertices and edges its faces use.
    fn shell_euler(&self, shell: &Shell) -> (usize, usize, usize, usize, i64) {
        let mut edges = std::collections::BTreeSet::new();
        let (mut f, mut holes) = (0, 0);
        // Ids that point past the arena are skipped; the edge-use check reports the gap.
        for face in shell.faces.iter().filter_map(|f| self.faces.get(f.0)) {
            f += 1;
            holes += face.holes.len();
            for lp in std::iter::once(&face.outer).chain(&face.holes) {
                edges.extend(lp.coedges.iter().map(|ce| ce.edge));
            }
        }
        let verts: std::collections::BTreeSet<VertexId> =
            edges.iter().flat_map(|e| [self.edges[e.0].start, self.edges[e.0].end]).collect();
        let (v, e) = (verts.len(), edges.len());
        (v, e, f, holes, v as i64 - e as i64 + f as i64 - holes as i64)
    }

    /// Number of through-holes ("handles") of a closed shell, from
    /// Euler–Poincaré: V − E + F − H = 2 − 2·genus. A cube has genus 0, a
    /// ring genus 1. None if the counts fit no closed surface.
    pub fn shell_genus(&self, shell: ShellId) -> Option<usize> {
        let (.., chi) = self.shell_euler(&self.shells[shell.0]);
        (chi <= 2 && chi % 2 == 0).then(|| ((2 - chi) / 2) as usize)
    }

    /// Total genus over all shells.
    pub fn genus(&self) -> Option<usize> {
        (0..self.shells.len()).map(|s| self.shell_genus(ShellId(s))).sum()
    }

    /// Whether the edges of a `uv_rect` face lie in its rectangle. Volume and
    /// area cannot tell: a patch on the wrong side of the axis has the same.
    fn edges_in_rect(&self, face: &Face) -> bool {
        let Some([lo, hi]) = face.uv_rect else { return true };
        let inside = |x: f64, k: usize, turns: bool| {
            let x = if turns { lo[k] - 1e-6 + (x - lo[k] + 1e-6).rem_euclid(TAU) } else { x };
            (lo[k] - 1e-6..=hi[k] + 1e-6).contains(&x)
        };
        face.outer.coedges.iter().all(|ce| {
            let (t0, t1) = self.edge_range(ce.edge);
            (0..=4).all(|k| {
                let p = self.edges[ce.edge.0].curve.point_at(t0 + (t1 - t0) * k as f64 / 4.0);
                let [u, v] = face.surface.uv_of(p);
                // At a pole or a cone's tip every u is the same point.
                let no_u = face.surface.profile(v).0.abs() <= GEOMETRY_TOLERANCE;
                (no_u || inside(u, 0, true)) && inside(v, 1, matches!(face.surface, Surface::Torus { .. }))
            })
        })
    }

    /// Checks that the B-rep is a valid closed (watertight) solid.
    pub fn validate(&self) -> Result<(), Vec<BrepError>> {
        let mut errors = Vec::new();
        let mut uses: HashMap<EdgeId, (usize, usize)> = HashMap::new(); // (forward, reversed)

        for (fi, face) in self.faces.iter().enumerate() {
            let fid = FaceId(fi);
            for lp in std::iter::once(&face.outer).chain(face.holes.iter()) {
                // 1. Each loop must be closed: end of coedge i == start of coedge i+1.
                let n = lp.coedges.len();
                for i in 0..n {
                    let (_, end) = self.coedge_vertices(lp.coedges[i]);
                    let (start, _) = self.coedge_vertices(lp.coedges[(i + 1) % n]);
                    if end != start {
                        errors.push(BrepError::OpenLoop { face: fid });
                        break;
                    }
                }
                for ce in &lp.coedges {
                    let u = uses.entry(ce.edge).or_default();
                    if ce.forward { u.0 += 1 } else { u.1 += 1 }
                }
                // 2. Edges must lie on the face's surface: check their ends and
                //    three points between.
                let deviation = lp
                    .coedges
                    .iter()
                    .flat_map(|ce| {
                        let (t0, t1) = self.edge_range(ce.edge);
                        let curve = &self.edges[ce.edge.0].curve;
                        (0..=4).map(move |k| curve.point_at(t0 + (t1 - t0) * k as f64 / 4.0))
                    })
                    .map(|p| face.surface.distance(p))
                    .fold(0.0, f64::max);
                if deviation > GEOMETRY_TOLERANCE {
                    errors.push(BrepError::OffSurface { face: fid, deviation });
                }
            }
            let curved = !matches!(face.surface, Surface::Plane { .. });
            if curved && face.uv_rect.is_none() && self.face_strands(face).is_none() {
                errors.push(BrepError::MissingSeam { face: fid });
            }
            if !self.edges_in_rect(face) {
                errors.push(BrepError::OutsideRect { face: fid });
            }
        }

        // 3. Each edge's vertices lie on its curve. Manifold & consistently
        //    oriented: each edge used once each way (a seam is used twice by
        //    the same face, once each way).
        for ei in 0..self.edges.len() {
            let id = EdgeId(ei);
            let edge = &self.edges[ei];
            let deviation = edge.curve.distance(self.point(edge.start)).max(edge.curve.distance(self.point(edge.end)));
            if deviation > GEOMETRY_TOLERANCE {
                errors.push(BrepError::OffCurve { edge: id, deviation });
            }
            let (f, r) = uses.get(&id).copied().unwrap_or((0, 0));
            if f + r != 2 {
                errors.push(BrepError::EdgeUseCount { edge: id, uses: f + r });
            } else if f != 1 {
                errors.push(BrepError::EdgeSameDirection { edge: id });
            }
        }

        // 4. Euler–Poincaré per shell: V − E + F − H = 2 − 2·genus, so it must
        //    be even and at most 2. This cannot tell a through-hole from a
        //    defect with the same counts; checks 1–3 cover much of that.
        for (s, shell) in self.shells.iter().enumerate() {
            let (v, e, f, holes, chi) = self.shell_euler(shell);
            if chi > 2 || chi % 2 != 0 {
                errors.push(BrepError::EulerMismatch { shell: ShellId(s), v, e, f, holes });
            }
        }

        if errors.is_empty() { Ok(()) } else { Err(errors) }
    }
}

// ───────────────────── Mass properties & mesh ───────────────────

impl Brep {
    /// Triangulates every face, concave faces and holes included. Triangles
    /// wind counter-clockwise seen from outside, so they face out of the
    /// solid. Curved edges and faces are approximated with
    /// `SEGMENTS_PER_TURN` segments per full turn.
    pub fn tessellate(&self) -> Vec<[Vec3; 3]> {
        self.faces.iter().flat_map(|f| self.tessellate_face(f)).collect()
    }

    /// The triangles of one face; see `tessellate`.
    pub fn tessellate_face(&self, face: &Face) -> Vec<[Vec3; 3]> {
        if let Surface::Plane { normal, .. } = face.surface {
            let rings: Vec<Vec<Vec3>> = std::iter::once(&face.outer).chain(&face.holes).map(|lp| self.loop_steps(lp)).collect();
            return triangulate_planar(&rings, if face.sense { normal } else { -normal });
        }
        if !self.fits_grid(face) {
            return self.tessellate_trimmed(face);
        }
        // Curved faces: a grid over their (u, v) rectangle. Only spheres and
        // tori curve along v.
        let [[u0, v0], [u1, v1]] = self.face_rect(face);
        let nu = segments_for(u1 - u0);
        let nv = if matches!(face.surface, Surface::Sphere { .. } | Surface::Torus { .. }) { segments_for(v1 - v0) } else { 1 };
        let s = |i: usize, j: usize| {
            face.surface.point_at(u0 + (u1 - u0) * i as f64 / nu as f64, v0 + (v1 - v0) * j as f64 / nv as f64)
        };
        let mut tris = Vec::new();
        for i in 0..nu {
            for j in 0..nv {
                let q = [s(i, j), s(i + 1, j), s(i + 1, j + 1), s(i, j + 1)];
                for t in [[q[0], q[1], q[2]], [q[0], q[2], q[3]]] {
                    // Skip the slivers that collapse at a pole or a cone's tip.
                    if (t[1] - t[0]).cross(t[2] - t[0]).length() <= TOLERANCE {
                        continue;
                    }
                    // Counter-clockwise in (u, v) faces along the surface normal.
                    tris.push(if face.sense { t } else { [t[0], t[2], t[1]] });
                }
            }
        }
        tris
    }

    /// The points at which a loop's edges are drawn. Faces that share an edge
    /// get the very same points.
    fn loop_steps(&self, lp: &Loop) -> Vec<Vec3> {
        lp.coedges
            .iter()
            .flat_map(|&ce| {
                let (t0, t1) = self.edge_range(ce.edge);
                let mut ts = trim::steps(&self.edges[ce.edge.0].curve, t0, t1);
                if !ce.forward {
                    ts.reverse();
                }
                let start = self.point(self.coedge_vertices(ce).0);
                let inner: Vec<Vec3> = ts[1..ts.len() - 1].iter().map(|&t| self.edges[ce.edge.0].curve.point_at(t)).collect();
                std::iter::once(start).chain(inner)
            })
            .collect()
    }

    /// Whether the plain grid over a face's rectangle ends in the points at
    /// which its edges are drawn: each side must be a single edge.
    fn fits_grid(&self, face: &Face) -> bool {
        let Some([lo, hi]) = face.uv_rect else { return false };
        let parallels = [lo[1], hi[1]].iter().filter(|&&v| face.surface.profile(v).0.abs() > GEOMETRY_TOLERANCE).count();
        face.outer.coedges.len() == parallels + 2
    }

    /// Triangles of a curved face with any outline: its outline in (u, v) is
    /// cut into triangles, which then get extra points where the surface
    /// curves both ways, and are rearranged to lie close to it.
    fn tessellate_trimmed(&self, face: &Face) -> Vec<[Vec3; 3]> {
        let s = &face.surface;
        let Some(loops) = self.face_strands(face) else { return vec![] };
        // Lengths in place of angles. Where the surface is straight along v,
        // v counts less, so that triangles are narrow the way it curves.
        let bent = matches!(s, Surface::Sphere { .. } | Surface::Torus { .. });
        let all = || loops.iter().flatten().flat_map(|c| &c.uv);
        let range = |k: usize| all().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p[k]), hi.max(p[k])));
        let ((u0, u1), (v0, v1)) = (range(0), range(1));
        let scale = if bent { [s.profile(0.0).0, s.v_scale()] } else { [1.0, 0.1 / (v1 - v0).max(1e-300)] };
        let flip = if face.sense { 1.0 } else { -1.0 };
        let flat = |p: &P2| [p[0] * scale[0] * flip, p[1] * scale[1]];
        let (mut points, mut places, mut rings): (Vec<Vec3>, Vec<P2>, Vec<Vec<usize>>) = (vec![], vec![], vec![]);
        for (strands, lp) in loops.iter().zip(std::iter::once(&face.outer).chain(&face.holes)) {
            let first = points.len();
            for (c, &ce) in strands.iter().zip(&lp.coedges) {
                let at: Vec<usize> = (0..c.t.len()).filter(|&i| c.step[i]).collect();
                for (i, &k) in at[..at.len() - 1].iter().enumerate() {
                    points.push(if i == 0 { self.point(self.coedge_vertices(ce).0) } else { c.curve.point_at(c.t[k]) });
                    places.push(flat(&c.uv[k]));
                }
                // At a pole the next edge starts at another u.
                let end = c.uv[c.uv.len() - 1];
                if s.profile(end[1]).0.abs() <= GEOMETRY_TOLERANCE {
                    points.push(self.point(self.coedge_vertices(ce).1));
                    places.push(flat(&end));
                }
            }
            rings.push((first..points.len()).collect());
        }
        let outline = points.len();
        let mut triangles = triangulate_rings(&places, &rings);
        if bent {
            // A grid of points as close as those of the edges.
            let step = TAU / SEGMENTS_PER_TURN as f64;
            let rows = ((v1 - v0) / step).ceil().max(1.0);
            let clear = 0.5 * step * scale[1].min(scale[0]);
            for j in 0..rows as usize {
                let v = v0 + (v1 - v0) * (j as f64 + 0.5) / rows;
                let cols = ((u1 - u0) / step * (s.profile(v).0 / scale[0]).clamp(0.05, 1.0)).ceil().max(1.0);
                for i in 0..cols as usize {
                    let u = u0 + (u1 - u0) * (i as f64 + if j % 2 == 0 { 0.25 } else { 0.75 }) / cols;
                    // A little off the row: a point on an edge between two
                    // others fits into no triangle.
                    let v = v + (v1 - v0) / rows * 0.05 * ((7 * i + 3 * j) % 5) as f64;
                    let q = flat(&[u, v]);
                    let crowded = (0..outline).any(|k| dist_2d(places[k], q) < clear);
                    if !crowded && insert_point(&places, &mut triangles, q, places.len()) {
                        places.push(q);
                        points.push(s.point_at(u, v));
                    }
                }
            }
        }
        // An edge is as bad as it strays from the surface, then as it is long.
        let size = points.iter().map(|&p| (p - points[0]).length()).fold(TOLERANCE, f64::max);
        let cost = |a: usize, b: usize| {
            let (p, q) = (points[a], points[b]);
            s.distance((p + q) * 0.5) + 1e-3 * (q - p).dot(q - p) / size
        };
        // First avoid small angles (Lawson's way to a Delaunay
        // triangulation): alone, the second rule can get stuck.
        make_regular(&places, &mut triangles, &|[a, b, c, d]| {
            let corner = |p: usize, q: usize, r: usize| {
                let (p, q, r) = (places[p], places[q], places[r]);
                cross2(p, q, r).atan2((q[0] - p[0]) * (r[0] - p[0]) + (q[1] - p[1]) * (r[1] - p[1]))
            };
            corner(c, a, b) + corner(d, b, a) > std::f64::consts::PI + 1e-9
        });
        make_regular(&places, &mut triangles, &|[a, b, c, d]| cost(c, d) < cost(a, b) * (1.0 - 1e-9));
        triangles
            .into_iter()
            .map(|t| t.map(|i| points[i]))
            // Skip the slivers that collapse at a pole or a cone's tip.
            .filter(|t| t[0] != t[1] && t[1] != t[2] && t[2] != t[0])
            .collect()
    }

    /// A curved face's (u, v) rectangle: `uv_rect`, or the bounds of its loops.
    fn face_rect(&self, face: &Face) -> [[f64; 2]; 2] {
        face.uv_rect.unwrap_or_else(|| {
            let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
            for p in self.face_strands(face).iter().flatten().flatten().flat_map(|c| &c.uv) {
                lo = [lo[0].min(p[0]), lo[1].min(p[1])];
                hi = [hi[0].max(p[0]), hi[1].max(p[1])];
            }
            [lo, hi]
        })
    }

    /// (area, volume contribution) of one face.
    ///
    /// Volume uses the divergence theorem, V = ⅓ ∬ p·n dA over the boundary.
    /// On a plane p·n is constant, and Green's theorem turns the area into an
    /// integral round the (u, v) loops, so a hole's loop, which runs the
    /// other way, subtracts itself.
    ///
    /// On a surface of revolution, with N = ∂S/∂u × ∂S/∂v = ρ (h′·r̂ − ρ′·a),
    /// p·N = ρ h′ (o·r̂(u) + ρ) − ρ ρ′ (o·a + h), where r̂(u) is the radial
    /// direction. The u part integrates in closed form; the v part
    /// (`revolution_integrals`) by Gauss–Legendre, exact for cylinders and
    /// cones and to rounding for spheres and tori.
    fn face_area_volume(&self, face: &Face) -> (f64, f64) {
        let Some((o, a, x)) = face.surface.revolution() else {
            let Surface::Plane { origin, normal } = face.surface else { unreachable!() };
            let arcs: Vec<trim::Arc> = std::iter::once(&face.outer).chain(&face.holes).flat_map(|lp| self.arcs(lp)).collect();
            let area: f64 = if arcs.iter().any(|a| matches!(a.curve, Curve::Traced(_))) {
                let strands: Vec<trim::Strand> = arcs.iter().map(|a| trim::Strand::new(&face.surface, a)).collect();
                let [area] = trim::integral(&face.surface, strands.iter(), &|p| [p[0]]);
                area
            } else {
                arcs.iter().map(|a| plane_uv(&face.surface, a).area_term()).sum()
            };
            return (area.abs(), origin.dot(normal) * area / 3.0);
        };
        let y = a.cross(x);
        // ∫ o·r̂(u) du
        let s = |u: f64| o.dot(x * u.sin() - y * u.cos());
        let q = |va: f64, vb: f64| revolution_integrals(&face.surface, o.dot(a), va, vb);
        if let Some([[u0, v0], [u1, v1]]) = face.uv_rect {
            let [q1, q2, q3] = q(v0, v1);
            let flux = (s(u1) - s(u0)) * q1 + (u1 - u0) * q2;
            // N points out of the solid exactly when the face's sense is true.
            let sign = if face.sense { 1.0 } else { -1.0 };
            return (((u1 - u0) * q3).abs(), sign * flux / 3.0);
        }
        // A trimmed face: Green's theorem round its loops, ∬ f dA = ∮ F dv with
        // F the integral of f over u. Loops run counter-clockwise in (u, v)
        // exactly when N points out of the solid, so the sign takes care of
        // itself.
        let Some(loops) = self.face_strands(face) else { return (0.0, 0.0) };
        let [area, flux] = trim::integral(&face.surface, loops.iter().flatten(), &|[u, v]| {
            let (rho, drho, h, dh) = face.surface.profile(v);
            [u * rho * drho.hypot(dh), s(u) * rho * dh + u * (rho * rho * dh - rho * drho * (o.dot(a) + h))]
        });
        (area.abs(), flux / 3.0)
    }

    /// Enclosed volume: in closed form for planes, cylinders and cones with
    /// simple outlines, else to rounding by numerical integration.
    pub fn volume(&self) -> f64 {
        parallel::par_map(&self.faces, self.integrated_faces(), |_, f| self.face_area_volume(f).1).into_iter().sum()
    }

    /// Total face area, to the same accuracy as `volume`.
    pub fn surface_area(&self) -> f64 {
        parallel::par_map(&self.faces, self.integrated_faces(), |_, f| self.face_area_volume(f).0).into_iter().sum()
    }

    /// How many faces need numerical integration, which is slow.
    fn integrated_faces(&self) -> usize {
        self.faces.iter().filter(|f| f.uv_rect.is_none() && !matches!(f.surface, Surface::Plane { .. })).count()
    }

    /// Exact axis-aligned bounding box (lo, hi), or None if there are no
    /// vertices. Covers vertices, the bulge of circle edges and the bulge of
    /// surfaces of revolution (a sphere's equator is on no edge).
    pub fn bounding_box(&self) -> Option<(Vec3, Vec3)> {
        let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        let mut add = |k: usize, value: f64| {
            lo[k] = lo[k].min(value);
            hi[k] = hi[k].max(value);
        };
        let c = |p: Vec3, k: usize| [p.x, p.y, p.z][k];
        for v in &self.vertices {
            for k in 0..3 {
                add(k, c(v.point, k));
            }
        }
        for (i, e) in self.edges.iter().enumerate() {
            let (t0, t1) = self.edge_range(EdgeId(i));
            let (x, y) = match e.curve {
                Curve::Line { .. } => continue,
                Curve::Circle { axis, ref_dir, .. } => (ref_dir, axis.cross(ref_dir)),
                Curve::Ellipse { axis, ref_dir, x_radius, y_radius, .. } => (ref_dir * x_radius, axis.cross(ref_dir) * y_radius),
                Curve::Traced(_) => {
                    for w in trim::all_steps(&e.curve, t0, t1).windows(2) {
                        for k in 0..3 {
                            let rate = |t: f64| c(e.curve.derivative_at(t), k);
                            let (mut lo, mut hi) = (w[0], w[1]);
                            add(k, c(e.curve.point_at(lo), k));
                            let rising = rate(lo) > 0.0;
                            if rising == (rate(hi) > 0.0) {
                                continue;
                            }
                            for _ in 0..40 {
                                let m = (lo + hi) / 2.0;
                                if (rate(m) > 0.0) == rising { lo = m } else { hi = m }
                            }
                            add(k, c(e.curve.point_at(lo), k));
                        }
                    }
                    continue;
                }
            };
            // Coordinate k is extreme where tan t = y_k / x_k.
            for k in 0..3 {
                for t in angles_in(c(y, k).atan2(c(x, k)), t0, t1) {
                    add(k, c(e.curve.point_at(t), k));
                }
            }
        }
        for face in &self.faces {
            let Some((o, a, x)) = face.surface.revolution() else { continue };
            let whole_turn = face.uv_rect.filter(|[lo, hi]| hi[0] - lo[0] >= TAU - 1e-9);
            let Some([[_, v0], [_, v1]]) = whole_turn else {
                // Only spheres and tori can reach past the edges of a part of
                // a turn, where their normal is along an axis.
                if !matches!(face.surface, Surface::Sphere { .. } | Surface::Torus { .. }) {
                    continue;
                }
                let arcs: Vec<trim::Arc> = std::iter::once(&face.outer).chain(&face.holes).flat_map(|lp| self.arcs(lp)).collect();
                let arcs = trim::without_seams(&arcs, TOLERANCE);
                let normal = trim::outward(&face.surface, face.sense);
                let between = |x: f64, lo: f64, hi: f64| (x - lo).rem_euclid(TAU) <= hi - lo;
                let on_face = |u: f64, v: f64, p: Vec3| match face.uv_rect {
                    Some([lo, hi]) => between(u, lo[0], hi[0]) && between(v, lo[1], hi[1]),
                    None => face.surface.profile(v).0 >= 0.0 && trim::place_among(arcs.iter(), &normal, p, TOLERANCE) == trim::Place::In,
                };
                for (k, e) in [Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0)].into_iter().enumerate() {
                    let (up, out) = (e.dot(a), e - a * e.dot(a));
                    let turns: Vec<f64> = match face.uv_rect {
                        _ if out.length() >= 1e-9 => vec![out.dot(a.cross(x)).atan2(out.dot(x))],
                        Some([lo, hi]) => vec![(lo[0] + hi[0]) / 2.0],
                        None => (0..256).map(|i| i as f64 * TAU / 256.0).collect(),
                    };
                    for u in turns.iter().flat_map(|u| [*u, u + std::f64::consts::PI]) {
                        let r = x * u.cos() + a.cross(x) * u.sin();
                        let v = up.atan2(e.dot(r));
                        for v in [v, v + std::f64::consts::PI] {
                            let p = face.surface.point_at(u, v);
                            if on_face(u, v, p) {
                                add(k, c(p, k));
                            }
                        }
                    }
                }
                continue;
            };
            for k in 0..3 {
                // Over a full turn, coordinate k spans o_k + h·a_k ± ρ·w with
                // w = √(1 − a_k²). For a sphere or torus these are
                // A·cos v + B·sin v plus constants: extreme where tan v = ±a_k / w.
                let (ak, w) = (c(a, k), (1.0 - c(a, k).powi(2)).max(0.0).sqrt());
                let mut vs = vec![v0, v1];
                if matches!(face.surface, Surface::Sphere { .. } | Surface::Torus { .. }) {
                    vs.extend(angles_in(ak.atan2(w), v0, v1));
                    vs.extend(angles_in((-ak).atan2(w), v0, v1));
                }
                for v in vs {
                    let (rho, _, h, _) = face.surface.profile(v);
                    add(k, c(o, k) + h * ak + rho * w);
                    add(k, c(o, k) + h * ak - rho * w);
                }
            }
        }
        (lo[0] <= hi[0]).then(|| (Vec3::new(lo[0], lo[1], lo[2]), Vec3::new(hi[0], hi[1], hi[2])))
    }

    /// ASCII STL export of the tessellation.
    pub fn to_stl(&self, name: &str) -> String {
        let mut s = format!("solid {name}\n");
        for [a, b, c] in self.tessellate() {
            let n = (b - a).cross(c - a).normalize();
            let _ = writeln!(s, "  facet normal {} {} {}\n    outer loop", n.x, n.y, n.z);
            for p in [a, b, c] {
                let _ = writeln!(s, "      vertex {} {} {}", p.x, p.y, p.z);
            }
            s.push_str("    endloop\n  endfacet\n");
        }
        let _ = writeln!(s, "endsolid {name}");
        s
    }
}

// ───────────────────────── Triangulation ─────────────────────────

type P2 = [f64; 2];

/// (a − o) × (b − o): positive when o → a → b turns counter-clockwise.
fn cross2(o: P2, a: P2, b: P2) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

/// Is `p` inside or on the triangle abc (either winding)?
fn in_triangle(p: P2, a: P2, b: P2, c: P2) -> bool {
    let d = [cross2(a, b, p), cross2(b, c, p), cross2(c, a, p)];
    !(d.iter().any(|&x| x < 0.0) && d.iter().any(|&x| x > 0.0))
}

/// Triangulates a planar polygon with holes; see `triangulate_rings`.
/// `rings[0]` is the outer loop (counter-clockwise around `normal`), the rest
/// are holes (clockwise).
fn triangulate_planar(rings: &[Vec<Vec3>], normal: Vec3) -> Vec<[Vec3; 3]> {
    // (u, v, normal) is right-handed, so counter-clockwise around the normal
    // stays counter-clockwise in 2D.
    let seed = if normal.x.abs() < 0.9 { Vec3::new(1.0, 0.0, 0.0) } else { Vec3::new(0.0, 1.0, 0.0) };
    let u = (seed - normal * seed.dot(normal)).normalize();
    let v = normal.cross(u);
    let pts3: Vec<Vec3> = rings.concat();
    let pts: Vec<P2> = pts3.iter().map(|p| [p.dot(u), p.dot(v)]).collect();
    let mut start = 0;
    let ranges: Vec<Vec<usize>> = rings
        .iter()
        .map(|r| {
            start += r.len();
            (start - r.len()..start).collect()
        })
        .collect();
    triangulate_rings(&pts, &ranges).into_iter().map(|t| t.map(|i| pts3[i])).collect()
}

/// Triangulates a polygon with holes by ear clipping. `rings[0]` is the outer
/// loop, counter-clockwise, the rest are holes, clockwise. Each hole is first
/// joined to the boundary by a two-way "bridge" edge, which turns the face
/// into one simple polygon (D. Eberly, "Triangulation by Ear Clipping").
fn triangulate_rings(pts: &[P2], rings: &[Vec<usize>]) -> Vec<[usize; 3]> {
    let mut poly: Vec<usize> = rings[0].clone();
    // Right-most holes first, so a bridge never crosses a hole not yet merged.
    let mut holes: Vec<Vec<usize>> = rings[1..].to_vec();
    let max_x = |h: &Vec<usize>| h.iter().map(|&i| pts[i][0]).fold(f64::NEG_INFINITY, f64::max);
    holes.sort_by(|a, b| max_x(b).total_cmp(&max_x(a)));
    for hole in holes {
        let m = (0..hole.len()).max_by(|&a, &b| pts[hole[a]][0].total_cmp(&pts[hole[b]][0])).unwrap();
        let Some(k) = bridge_target(pts, &poly, pts[hole[m]]) else { continue };
        // … P, M, hole …, M, P, … : out along the bridge, round the hole, back.
        let mut merged = Vec::with_capacity(poly.len() + hole.len() + 2);
        merged.extend_from_slice(&poly[..=k]);
        merged.extend((0..=hole.len()).map(|i| hole[(m + i) % hole.len()]));
        merged.extend_from_slice(&poly[k..]);
        poly = merged;
    }
    ear_clip(pts, poly)
}

/// Puts point `id`, at `q`, into the triangle that holds it, which becomes
/// three. False if it is in none, or on an edge.
fn insert_point(pts: &[P2], triangles: &mut Vec<[usize; 3]>, q: P2, id: usize) -> bool {
    let home = triangles.iter().position(|&[a, b, c]| {
        let (a, b, c) = (pts[a], pts[b], pts[c]);
        let least = 1e-6 * cross2(a, b, c);
        cross2(a, b, q) > least && cross2(b, c, q) > least && cross2(c, a, q) > least
    });
    let Some(k) = home else { return false };
    let [a, b, c] = triangles[k];
    triangles[k] = [a, b, id];
    triangles.extend([[b, c, id], [c, a, id]]);
    true
}

/// Swaps the shared edge of pairs of triangles wherever the other diagonal is
/// better, until none is: `better([a, b, c, d])` compares c–d with a–b. The outline stays: its edges have a triangle
/// on one side only.
fn make_regular(pts: &[P2], triangles: &mut [[usize; 3]], better: &dyn Fn([usize; 4]) -> bool) {
    let mut beside: HashMap<(usize, usize), usize> = HashMap::new();
    let sides = |t: [usize; 3]| [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])];
    for (i, &t) in triangles.iter().enumerate() {
        sides(t).into_iter().for_each(|e| { beside.insert(e, i); });
    }
    let mut queue: Vec<(usize, usize)> = beside.keys().copied().filter(|e| e.0 < e.1).collect();
    queue.sort_unstable();
    let mut left = 50 * triangles.len();
    while let Some((a, b)) = queue.pop() {
        let (Some(&i), Some(&j)) = (beside.get(&(a, b)), beside.get(&(b, a))) else { continue };
        let third = |t: [usize; 3]| t.into_iter().find(|&k| k != a && k != b);
        let (Some(c), Some(d)) = (third(triangles[i]), third(triangles[j])) else { continue };
        let (pa, pb, pc, pd) = (pts[a], pts[b], pts[c], pts[d]);
        // Both new triangles, c d b and d c a, must be the right way round.
        let least = 1e-9 * (cross2(pa, pb, pc).abs() + cross2(pb, pa, pd).abs());
        if cross2(pc, pd, pb) <= least || cross2(pd, pc, pa) <= least {
            continue;
        }
        if left == 0 || !better([a, b, c, d]) {
            continue;
        }
        left -= 1;
        for e in sides(triangles[i]).into_iter().chain(sides(triangles[j])) {
            beside.remove(&e);
        }
        (triangles[i], triangles[j]) = ([c, d, b], [d, c, a]);
        for k in [i, j] {
            sides(triangles[k]).into_iter().for_each(|e| { beside.insert(e, k); });
        }
        queue.extend([(a, c), (c, b), (b, d), (d, a)]);
    }
}

/// Position in `poly` of a vertex that `m`, the right-most point of a hole,
/// can see: cast a ray towards +x, take the nearest edge it hits, and use
/// that edge's right end unless a reflex vertex blocks the view.
fn bridge_target(pts: &[P2], poly: &[usize], m: P2) -> Option<usize> {
    let n = poly.len();
    let mut best: Option<(f64, usize)> = None;
    for i in 0..n {
        let (a, b) = (pts[poly[i]], pts[poly[(i + 1) % n]]);
        // The material is on the left of every edge, so seen from inside
        // the ray meets edges that run upwards.
        if !(a[1] <= m[1] && m[1] <= b[1] && a[1] < b[1]) {
            continue;
        }
        let x = a[0] + (m[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
        if x >= m[0] && best.is_none_or(|(bx, _)| x < bx) {
            best = Some((x, if a[0] >= b[0] { i } else { (i + 1) % n }));
        }
    }
    let (hit_x, k) = best?;
    let (hit, p) = ([hit_x, m[1]], pts[poly[k]]);
    if p == hit {
        return Some(k);
    }
    // Reflex vertices inside triangle (m, hit, p) would hide p. Pick the one
    // closest in angle to the ray, then the nearest.
    let mut choice = (k, (f64::INFINITY, f64::INFINITY));
    for j in 0..n {
        let r = pts[poly[j]];
        let (prev, next) = (pts[poly[(j + n - 1) % n]], pts[poly[(j + 1) % n]]);
        if r == p || cross2(prev, r, next) >= 0.0 || !in_triangle(r, m, hit, p) {
            continue;
        }
        let (dx, dy) = (r[0] - m[0], r[1] - m[1]);
        let key = (dy.abs().atan2(dx), dx.hypot(dy));
        if key < choice.1 {
            choice = (j, key);
        }
    }
    Some(choice.0)
}

/// Repeatedly cuts off an "ear": a convex corner whose triangle holds no
/// other vertex. `poly` must be counter-clockwise.
fn ear_clip(pts: &[P2], mut poly: Vec<usize>) -> Vec<[usize; 3]> {
    let mut tris = Vec::with_capacity(poly.len().saturating_sub(2));
    let (mut i, mut misses) = (0, 0);
    while poly.len() > 3 {
        let n = poly.len();
        let (ia, ib, ic) = ((i + n - 1) % n, i % n, (i + 1) % n);
        let (a, b, c) = (pts[poly[ia]], pts[poly[ib]], pts[poly[ic]]);
        let is_ear = cross2(a, b, c) > 0.0
            && poly.iter().all(|&q| {
                let p = pts[q];
                p == a || p == b || p == c || !in_triangle(p, a, b, c)
            });
        // A degenerate polygon may have no strict ear; clip anyway so this ends.
        if is_ear || misses > n {
            tris.push([poly[ia], poly[ib], poly[ic]]);
            poly.remove(ib);
            i = (ib + poly.len() - 1) % poly.len();
            misses = 0;
        } else {
            i = (i + 1) % n;
            misses += 1;
        }
    }
    if poly.len() == 3 {
        tris.push([poly[0], poly[1], poly[2]]);
    }
    tris
}

// ───────────────────────────── Tests ────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn box_topology_counts() {
        let b = Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 2.0, 3.0, 4.0);
        assert_eq!(b.counts(), (8, 12, 6));
        assert_eq!(b.validate(), Ok(()));
    }

    #[test]
    fn box_mass_properties() {
        let b = Brep::make_box(Vec3::new(1.0, -2.0, 5.0), 2.0, 3.0, 4.0);
        assert!(approx(b.volume(), 24.0));
        assert!(approx(b.surface_area(), 2.0 * (6.0 + 8.0 + 12.0)));
    }

    #[test]
    fn faces_point_outward() {
        let b = Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 1.0, 1.0, 1.0);
        let centre = Vec3::new(0.5, 0.5, 0.5);
        for face in &b.faces {
            let Surface::Plane { origin, normal } = face.surface else { panic!("a box has only planes") };
            let face_centre = b.loop_points(&face.outer).iter().fold(origin * 0.0, |a, &p| a + p) * 0.25;
            assert!((face_centre - centre).dot(normal) > 0.0);
        }
    }

    #[test]
    fn concave_l_prism() {
        let p = |x, y| Vec3::new(x, y, 0.0);
        let profile = [p(0.0, 0.0), p(3.0, 0.0), p(3.0, 1.0), p(1.0, 1.0), p(1.0, 3.0), p(0.0, 3.0)];
        let b = Brep::extrude_polygon(&profile, 2.0);
        assert_eq!(b.counts(), (12, 18, 8));
        assert_eq!(b.validate(), Ok(()));
        assert!(approx(b.volume(), 5.0 * 2.0)); // L area = 5
    }

    #[test]
    fn detects_open_shell() {
        let mut b = Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 1.0, 1.0, 1.0);
        b.faces.pop(); // remove a side face → hole in the skin
        let errs = b.validate().unwrap_err();
        assert!(errs.iter().any(|e| matches!(e, BrepError::EdgeUseCount { .. })));
        assert_eq!(b.genus(), None, "5 faces left: V − E + F = 8 − 12 + 5 = 1");
    }

    #[test]
    fn detects_flipped_face() {
        let mut b = Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 1.0, 1.0, 1.0);
        // Reverse the top face's loop without fixing anything else.
        let lp = &mut b.faces[1].outer.coedges;
        lp.reverse();
        for ce in lp.iter_mut() {
            ce.forward = !ce.forward;
        }
        let errs = b.validate().unwrap_err();
        assert!(errs.iter().any(|e| matches!(e, BrepError::EdgeSameDirection { .. })));
    }

    /// Counter-clockwise square centred at (cx, cy) with half-size `h`.
    fn square(cx: f64, cy: f64, h: f64) -> Vec<Vec3> {
        [(-h, -h), (h, -h), (h, h), (-h, h)].iter().map(|&(x, y)| Vec3::new(cx + x, cy + y, 0.0)).collect()
    }

    /// Area and enclosed volume measured on the tessellation.
    fn mesh_area_volume(b: &Brep) -> (f64, f64) {
        b.tessellate().iter().fold((0.0, 0.0), |(area, vol), [p, q, r]| {
            (area + 0.5 * (*q - *p).cross(*r - *p).length(), vol + p.dot(q.cross(*r)) / 6.0)
        })
    }

    #[test]
    fn through_hole_has_genus_one() {
        // 4 x 4 block with a 2 x 2 hole, 1 high. The hole is given
        // counter-clockwise on purpose: the builder reverses it.
        let b = Brep::extrude_profile(&square(0.0, 0.0, 2.0), &[&square(0.0, 0.0, 1.0)], 1.0);
        assert_eq!(b.counts(), (16, 24, 10)); // 16 − 24 + 10 − 2 holes = 0 = 2 − 2·1
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(b.genus(), Some(1));
        assert!(approx(b.volume(), (16.0 - 4.0) * 1.0));
        assert!(approx(b.surface_area(), 2.0 * 12.0 + 16.0 + 8.0)); // caps, outer walls, hole walls
    }

    #[test]
    fn two_holes_give_genus_two() {
        let outer = [Vec3::new(0.0, 0.0, 0.0), Vec3::new(10.0, 0.0, 0.0), Vec3::new(10.0, 4.0, 0.0), Vec3::new(0.0, 4.0, 0.0)];
        let b = Brep::extrude_profile(&outer, &[&square(2.5, 2.0, 1.0), &square(7.5, 2.0, 1.0)], 3.0);
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(b.genus(), Some(2));
        assert!(approx(b.volume(), (40.0 - 8.0) * 3.0));
    }

    #[test]
    fn solid_without_holes_has_genus_zero() {
        assert_eq!(Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 1.0, 1.0, 1.0).genus(), Some(0));
    }

    #[test]
    fn clockwise_profile_is_reoriented() {
        let mut cw = square(0.0, 0.0, 1.0);
        cw.reverse();
        let b = Brep::extrude_polygon(&cw, 2.0);
        assert_eq!(b.validate(), Ok(()));
        assert!(approx(b.volume(), 8.0));
    }

    #[test]
    fn tessellation_matches_exact_area_and_volume() {
        let p = |x, y| Vec3::new(x, y, 0.0);
        let l_shape = [p(0.0, 0.0), p(3.0, 0.0), p(3.0, 1.0), p(1.0, 1.0), p(1.0, 3.0), p(0.0, 3.0)];
        // A concave (L-shaped) hole, off centre, in a concave outer profile.
        let u_shape = [p(0.0, 0.0), p(9.0, 0.0), p(9.0, 9.0), p(6.0, 9.0), p(6.0, 4.0), p(3.0, 4.0), p(3.0, 9.0), p(0.0, 9.0)];
        let l_hole: Vec<Vec3> = l_shape.iter().map(|&q| q * 0.5 + p(0.5, 0.5)).collect();
        for b in [
            Brep::make_box(Vec3::new(1.0, 2.0, 3.0), 2.0, 3.0, 4.0),
            Brep::extrude_polygon(&l_shape, 2.0),
            Brep::extrude_profile(&square(0.0, 0.0, 2.0), &[&square(0.0, 0.0, 1.0)], 1.0),
            Brep::extrude_profile(&u_shape, &[&l_hole, &square(7.5, 2.0, 0.5)], 1.5),
        ] {
            assert_eq!(b.validate(), Ok(()));
            let (area, vol) = mesh_area_volume(&b);
            assert!(approx(area, b.surface_area()), "area {area} vs {}", b.surface_area());
            assert!(approx(vol, b.volume()), "volume {vol} vs {}", b.volume());
        }
    }

    /// Unit cube at x0, built face by face into an existing Brep.
    fn add_cube(b: &mut Brep, x0: f64) -> Vec<FaceId> {
        let corners = [(0., 0., 0.), (1., 0., 0.), (1., 1., 0.), (0., 1., 0.), (0., 0., 1.), (1., 0., 1.), (1., 1., 1.), (0., 1., 1.)];
        let v: Vec<VertexId> = corners.iter().map(|&(x, y, z)| b.add_vertex(Vec3::new(x0 + x, y, z))).collect();
        [[0, 3, 2, 1], [4, 5, 6, 7], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]]
            .iter()
            .map(|q| b.add_planar_face(&q.map(|i| v[i]), &[]))
            .collect()
    }

    fn approx_rel(a: f64, b: f64, rel: f64) -> bool {
        (a - b).abs() <= rel * b.abs()
    }

    #[test]
    fn a_part_turn_holds_its_share_of_the_full_solid() {
        let profiles: [(&str, &[[f64; 2]]); 4] = [
            ("cone to its tip", &[[0.0, 0.0], [3.0, 0.0], [0.0, 4.0]]),
            ("cylinder on the axis", &[[0.0, 0.0], [2.0, 0.0], [2.0, 5.0], [0.0, 5.0]]),
            ("tube", &[[1.0, 0.0], [3.0, 0.0], [3.0, 2.0], [1.5, 2.5], [1.0, 1.0]]),
            ("spindle, two tips", &[[0.0, 0.0], [2.0, 1.0], [0.0, 3.0]]),
        ];
        for (name, p) in profiles {
            let full = Brep::revolve(p);
            let profile_area = ring::signed_area(&straight(p)).abs() / 2.0;
            for degrees in [1.0, 90.0, 180.0, 200.0, 359.0] {
                let angle = f64::to_radians(degrees);
                let part = Brep::revolve_part(p, angle);
                part.validate().unwrap_or_else(|e| panic!("{name} {degrees}: {e:?}"));
                assert_eq!(part.genus(), Some(0), "{name} {degrees}");
                let share = angle / TAU;
                assert!(approx_rel(part.volume(), full.volume() * share, 1e-12), "{name} {degrees}: volume {}", part.volume());
                assert!(approx_rel(part.surface_area(), full.surface_area() * share + 2.0 * profile_area, 1e-12), "{name} {degrees}: area");
                // The mesh is closed and faces outwards: its volume is close
                // to the exact one, not its negative.
                let (_, mesh_volume) = mesh_area_volume(&part);
                assert!(approx_rel(mesh_volume, part.volume(), 5e-3), "{name} {degrees}: mesh {mesh_volume}, exact {}", part.volume());
            }
        }
    }

    #[test]
    fn mirror_images_are_valid_and_the_same_size() {
        let v = Vec3::new;
        let mut solids: Vec<Brep> = turned_shapes().into_iter().flat_map(|(_, p)| [Brep::revolve_path(&p), Brep::revolve_path_part(&p, 2.0)]).collect();
        let pipe = Brep::make_cylinder(v(0.0, 0.0, -9.0), 2.0, 18.0);
        let branch = Brep::make_cylinder(v(0.0, 0.0, 0.0), 1.2, 9.0).rotated(v(0.0, 0.0, 0.0), v(0.3, 1.0, 0.0), 1.1);
        solids.push(pipe.boolean(&branch, BooleanOp::Union).unwrap());
        solids.push(Brep::make_torus(v(1.0, 2.0, 3.0), 5.0, 1.0));
        for s in solids {
            let m = s.mirrored(v(1.0, 0.0, 0.5), v(1.0, 2.0, -0.5));
            assert_eq!(m.validate(), Ok(()));
            assert!(approx_rel(m.volume(), s.volume(), 1e-9) && approx_rel(m.surface_area(), s.surface_area(), 1e-9));
            // Twice mirrored, it is where it was; and once is usable.
            let back = m.mirrored(v(1.0, 0.0, 0.5), v(1.0, 2.0, -0.5));
            let ((a, b), (c, d)) = (s.bounding_box().unwrap(), back.bounding_box().unwrap());
            assert!((a - c).length() + (b - d).length() < 1e-9);
            let (lo, hi) = m.bounding_box().unwrap();
            let half = Brep::make_box(lo - v(1.0, 1.0, 1.0), hi.x - lo.x + 2.0, hi.y - lo.y + 2.0, (hi.z - lo.z) * 0.47 + 1.0);
            let (cut, rest) = (m.boolean(&half, BooleanOp::Intersection).unwrap(), m.boolean(&half, BooleanOp::Difference).unwrap());
            assert!(approx_rel(cut.volume() + rest.volume(), s.volume(), 1e-7));
        }
    }

    #[test]
    fn a_patch_on_the_wrong_side_of_the_axis_is_caught() {
        let mut b = Brep::revolve_part(&[[0.0, 0.0], [3.0, 0.0], [0.0, 4.0]], 1.0);
        let (f, volume) = (b.faces.iter().position(|f| f.uv_rect.is_some()).unwrap(), b.volume());
        b.faces[f].uv_rect = Some([[0.0, 0.0], [1.0, 4.0]]); // u runs from 2π − 1 to 2π
        assert!((b.volume() - volume).abs() < 1e-9, "the volume does not show it");
        assert_eq!(b.validate(), Err(vec![BrepError::OutsideRect { face: FaceId(f) }]));
    }

    #[test]
    fn a_bent_rod_holds_its_share_of_the_torus() {
        let center = Vec3::new(1.0, -2.0, 0.5);
        let full = Brep::make_torus(center, 5.0, 1.0);
        for degrees in [10.0, 90.0, 270.0] {
            let angle = f64::to_radians(degrees);
            let part = Brep::make_torus_part(center, 5.0, 1.0, angle);
            part.validate().unwrap();
            assert_eq!((part.counts(), part.genus()), ((2, 3, 3), Some(0)));
            assert!(approx_rel(part.volume(), full.volume() * angle / TAU, 1e-12), "{degrees}: {}", part.volume());
            assert!(approx_rel(part.surface_area(), full.surface_area() * angle / TAU + TAU, 1e-12), "{degrees}");
            let (_, mesh_volume) = mesh_area_volume(&part);
            assert!(approx_rel(mesh_volume, part.volume(), 5e-3), "{degrees}: mesh {mesh_volume}");
        }
        // A quarter turn fills its corner of the box and no more.
        let (lo, hi) = Brep::make_torus_part(Vec3::new(0.0, 0.0, 0.0), 5.0, 1.0, FRAC_PI_2).bounding_box().unwrap();
        for (got, want) in [(lo.x, 0.0), (lo.y, 0.0), (lo.z, -1.0), (hi.x, 6.0), (hi.y, 6.0), (hi.z, 1.0)] {
            assert!((got - want).abs() < 1e-9, "{lo:?} {hi:?}");
        }
    }

    #[test]
    fn cylinder_is_valid_with_exact_volume_and_area() {
        // Off the origin on purpose: the volume formula has origin terms.
        let (r, h) = (2.0, 3.0);
        let b = Brep::make_cylinder(Vec3::new(1.0, -2.0, 0.5), r, h);
        // 2 vertices (one per circle), 3 edges (2 circles + seam), 3 faces:
        // V − E + F = 2 − 3 + 3 = 2, genus 0.
        assert_eq!(b.counts(), (2, 3, 3));
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(b.genus(), Some(0));
        let pi = std::f64::consts::PI;
        assert!(approx(b.volume(), pi * r * r * h), "volume {}", b.volume());
        assert!(approx(b.surface_area(), 2.0 * pi * r * h + 2.0 * pi * r * r), "area {}", b.surface_area());
    }

    #[test]
    fn round_hole_through_a_block() {
        // 4 x 4 x 2 block, hole of radius 1 off centre at (0.5, -0.5).
        let pi = std::f64::consts::PI;
        let hole = Ring::Circle { center: Vec3::new(0.5, -0.5, 0.0), radius: 1.0 };
        let b = Brep::extrude(&Profile { outer: Ring::Polygon(square(0.0, 0.0, 2.0)), holes: vec![hole] }, 2.0);
        // V 8 + 2, E 12 + 3, F 2 caps + 4 sides + 1 wall, H 2: 10 − 15 + 7 − 2 = 0.
        assert_eq!(b.counts(), (10, 15, 7));
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(b.genus(), Some(1));
        assert!(!b.faces[6].sense, "the hole's wall faces its axis");
        assert!(approx(b.volume(), (16.0 - pi) * 2.0), "volume {}", b.volume());
        let area = 2.0 * (16.0 - pi) + 16.0 * 2.0 + 2.0 * pi * 2.0; // caps, outer walls, hole wall
        assert!(approx(b.surface_area(), area), "area {}", b.surface_area());
    }

    #[test]
    fn square_hole_through_a_cylinder() {
        let pi = std::f64::consts::PI;
        let outer = Ring::Circle { center: Vec3::new(0.0, 0.0, 0.0), radius: 3.0 };
        let b = Brep::extrude(&Profile { outer, holes: vec![Ring::Polygon(square(0.0, 0.0, 1.0))] }, 1.0);
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(b.genus(), Some(1));
        assert!(approx(b.volume(), 9.0 * pi - 4.0));
    }

    #[test]
    fn uv_loops_close_across_the_seam() {
        let hole = Ring::Circle { center: Vec3::new(0.0, 0.0, 0.0), radius: 1.0 };
        let outer = Ring::Circle { center: Vec3::new(0.0, 0.0, 0.0), radius: 2.0 };
        let b = Brep::extrude(&Profile { outer, holes: vec![hole] }, 1.0);
        for face in &b.faces {
            for lp in b.face_uv_loops(face) {
                for k in 0..lp.len() {
                    let (end, next) = (lp[k].end(), lp[(k + 1) % lp.len()].start());
                    assert!(approx(end[0], next[0]) && approx(end[1], next[1]), "{:?}", lp);
                }
            }
        }
        // The outer wall spans one full turn of u.
        let wall = b.face_uv_loops(&b.faces[2]);
        let us: Vec<f64> = wall[0].iter().map(|c| c.start()[0]).collect();
        let span = us.iter().cloned().fold(f64::NEG_INFINITY, f64::max) - us.iter().cloned().fold(f64::INFINITY, f64::min);
        assert!(approx(span, TAU));
    }

    #[test]
    fn curved_tessellation_converges_to_exact_values() {
        let hole = Ring::Circle { center: Vec3::new(0.5, 0.0, 0.0), radius: 1.0 };
        for b in [
            Brep::make_cylinder(Vec3::new(1.0, 1.0, 1.0), 2.0, 3.0),
            Brep::extrude(&Profile { outer: Ring::Polygon(square(0.0, 0.0, 2.0)), holes: vec![hole] }, 2.0),
        ] {
            let (area, vol) = mesh_area_volume(&b);
            // 64 segments per turn: a chord polygon is within 0.2% of its circle.
            assert!(approx_rel(area, b.surface_area(), 0.002), "area {area} vs {}", b.surface_area());
            assert!(approx_rel(vol, b.volume(), 0.002), "volume {vol} vs {}", b.volume());
        }
    }

    #[test]
    fn detects_geometry_off_its_surface_or_curve() {
        let mut b = Brep::make_cylinder(Vec3::new(0.0, 0.0, 0.0), 1.0, 1.0);
        // The cylinder face no longer passes through its circles.
        if let Surface::Cylinder { radius, .. } = &mut b.faces[2].surface {
            *radius = 1.5;
        }
        let errs = b.validate().unwrap_err();
        assert!(errs.iter().any(|e| matches!(e, BrepError::OffSurface { .. })), "{errs:?}");

        let mut b = Brep::make_cylinder(Vec3::new(0.0, 0.0, 0.0), 1.0, 1.0);
        b.vertices[0].point = Vec3::new(1.2, 0.0, 0.0); // off its bottom circle
        let errs = b.validate().unwrap_err();
        assert!(errs.iter().any(|e| matches!(e, BrepError::OffCurve { .. })), "{errs:?}");
    }

    fn circle(x: f64, y: f64, radius: f64) -> Ring {
        Ring::Circle { center: Vec3::new(x, y, 0.0), radius }
    }

    #[test]
    fn profile_validation_accepts_a_drilled_plate() {
        let plate = Profile {
            outer: Ring::Polygon(square(0.0, 0.0, 4.0)),
            holes: vec![circle(-2.0, 0.0, 1.0), Ring::Polygon(square(2.0, 0.0, 1.0)), circle(0.0, 3.0, 0.5)],
        };
        assert_eq!(plate.validate(), Ok(()));
        let disc = Profile { outer: circle(0.0, 0.0, 3.0), holes: vec![Ring::Polygon(square(0.0, 0.0, 1.5))] };
        assert_eq!(disc.validate(), Ok(()), "square corners at 2.12 < 3");
    }

    #[test]
    fn profile_validation_rejects_bad_holes() {
        let plate = |holes: Vec<Ring>| Profile { outer: Ring::Polygon(square(0.0, 0.0, 2.0)), holes };
        // Outside, crossing the edge, and touching it (tangent at x = 2).
        for hole in [circle(5.0, 0.0, 1.0), circle(1.5, 0.0, 1.0), circle(1.0, 0.0, 1.0), Ring::Polygon(square(2.0, 0.0, 0.5))] {
            assert_eq!(plate(vec![hole.clone()]).validate(), Err(ProfileError::HoleNotInside { hole: 0 }), "{hole:?}");
        }
        // Crossing, tangent, and one inside the other.
        for (a, b) in [
            (circle(-0.5, 0.0, 0.8), circle(0.5, 0.0, 0.8)),
            (circle(-0.5, 0.0, 0.5), circle(0.5, 0.0, 0.5)),
            (circle(0.0, 0.0, 1.5), Ring::Polygon(square(0.0, 0.0, 0.5))),
            (Ring::Polygon(square(-0.5, 0.0, 0.6)), Ring::Polygon(square(0.5, 0.0, 0.6))),
        ] {
            assert_eq!(plate(vec![a, b]).validate(), Err(ProfileError::HolesOverlap { a: 0, b: 1 }));
        }
        // A square hole whose corners reach outside a circular outline.
        let disc = Profile { outer: circle(0.0, 0.0, 1.0), holes: vec![Ring::Polygon(square(0.0, 0.0, 0.8))] };
        assert_eq!(disc.validate(), Err(ProfileError::HoleNotInside { hole: 0 }));
    }

    #[test]
    fn a_path_with_arcs_extrudes_to_exact_values() {
        let c = |x: f64, y: f64, bulge: f64| Corner { point: Vec3::new(x, y, 0.0), bulge };
        let q = (PI / 8.0).tan(); // a quarter turn
        // (corners, area, length of the outline)
        let cases: [(&str, Vec<Corner>, f64, f64); 6] = [
            ("slot", vec![c(0., 0., 0.), c(6., 0., 1.), c(6., 4., 0.), c(0., 4., 1.)], 24. + 4. * PI, 12. + 4. * PI),
            ("half disc", vec![c(0., 0., 0.), c(4., 0., 1.)], 2. * PI, 4. + 2. * PI),
            ("two halves of a disc", vec![c(0., 0., 1.), c(4., 0., 1.)], 4. * PI, 4. * PI),
            ("bite out of a square", vec![c(0., 0., 0.), c(4., 0., 0.), c(4., 4., -q), c(0., 4., 0.)], 20. - 2. * PI, 12. + 2.0_f64.sqrt() * PI),
            ("three quarters", vec![c(3., 0., (3. * PI / 8.).tan()), c(0., -3., 0.), c(0., 0., 0.)], 27. * PI / 4., 6. + 4.5 * PI),
            ("one rounded corner", vec![c(0., 0., 0.), c(3., 0., q), c(4., 1., 0.), c(4., 4., 0.), c(0., 4., 0.)], 15. + PI / 4., 14. + PI / 2.),
        ];
        let (cos, sin) = (0.7_f64.cos(), 0.7_f64.sin());
        for (name, corners, area, length) in cases {
            // Either way round, and turned, so that no arc starts at angle 0.
            let turned = corners.iter().map(|k| c(k.point.x * cos - k.point.y * sin + 9., k.point.x * sin + k.point.y * cos, k.bulge)).collect();
            let reversed = Ring::Path(corners.clone()).oriented(false);
            assert!(approx(Ring::Path(corners.clone()).signed_area(), 2.0 * area) && approx(reversed.signed_area(), -2.0 * area), "{name}");
            for ring in [Ring::Path(corners), Ring::Path(turned), reversed] {
                let ([x0, y0], [x1, y1]) = ring.bounds();
                let (lo, hi) = Brep::extrude(&Profile::new(ring.clone()), 2.5).bounding_box().unwrap();
                assert!(approx(x0, lo.x) && approx(y0, lo.y) && approx(x1, hi.x) && approx(y1, hi.y), "{name}");
                let solid = Profile::new(ring.clone());
                assert_eq!(solid.validate(), Ok(()), "{name}");
                let b = Brep::extrude(&solid, 2.5);
                assert_eq!(b.validate(), Ok(()), "{name}");
                assert_eq!(b.genus(), Some(0));
                assert!(approx(b.volume(), area * 2.5), "{name}: {} vs {}", b.volume(), area * 2.5);
                assert!(approx(b.surface_area(), 2.0 * area + 2.5 * length), "{name}");
                let (mesh_area, mesh_volume) = mesh_area_volume(&b);
                assert!(approx_rel(mesh_area, b.surface_area(), 0.005) && approx_rel(mesh_volume, b.volume(), 0.005), "{name}");
                // As a hole: its walls face the other way.
                let plate = Profile { outer: circle(5.0, 2.0, 20.0), holes: vec![ring] };
                assert_eq!(plate.validate(), Ok(()), "{name}");
                let b = Brep::extrude(&plate, 2.5);
                assert_eq!(b.validate(), Ok(()), "{name} as a hole");
                assert_eq!(b.genus(), Some(1));
                assert!(approx(b.volume(), (400.0 * PI - area) * 2.5), "{name} as a hole: {}", b.volume());
            }
        }
    }

    #[test]
    fn booleans_work_on_extruded_arcs() {
        let c = |x: f64, y: f64, bulge: f64| Corner { point: Vec3::new(x, y, 0.0), bulge };
        let q = (PI / 8.0).tan();
        // A slot whose round ends are two quarters each, and half a disc.
        let slot = Ring::Path(vec![c(0., 0., 0.), c(6., 0., q), c(8., 2., q), c(6., 4., 0.), c(0., 4., q), c(-2., 2., q)]);
        let slot = Brep::extrude(&Profile::new(slot), 3.0);
        let area = 24.0 + 4.0 * PI;
        assert!(approx(slot.volume(), 3.0 * area));
        let cylinder = |x: f64, r: f64, z: f64, h: f64| Brep::make_cylinder(Vec3::new(x, 2.0, z), r, h);
        let cuts = [
            ("hole in the round end", slot.boolean(&cylinder(6.0, 1.0, -1.0, 5.0), BooleanOp::Difference), 3.0 * (area - PI)),
            ("boss flush with the round end", slot.boolean(&cylinder(6.0, 2.0, 1.0, 4.0), BooleanOp::Union), 3.0 * area + 2.0 * 4.0 * PI),
            ("the round end alone", slot.boolean(&cylinder(6.0, 2.0, 0.0, 3.0), BooleanOp::Intersection), 3.0 * 4.0 * PI),
            ("cut across an arc", slot.boolean(&Brep::make_box(Vec3::new(-9.0, 2.0, -1.0), 30.0, 30.0, 9.0), BooleanOp::Difference), 1.5 * area),
            ("pocket", slot.boolean(&slot.translated(Vec3::new(0.0, 0.0, 2.0)), BooleanOp::Difference), 2.0 * area),
        ];
        for (name, result, volume) in cuts {
            let b = result.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(b.validate(), Ok(()), "{name}");
            assert!(approx(b.volume(), volume), "{name}: {} vs {volume}", b.volume());
        }
    }

    #[test]
    fn profile_validation_understands_arcs() {
        let c = |x: f64, y: f64, bulge: f64| Corner { point: Vec3::new(x, y, 0.0), bulge };
        let path = |p: &[Corner]| Profile::new(Ring::Path(p.to_vec())).validate();
        let crosses = Err(ProfileError::SelfIntersecting { ring: 0 });
        // A side bending in as far as the opposite one, and almost as far.
        let dented = |depth: f64| path(&[c(0., 0., 0.), c(4., 0., 0.), c(4., 1., depth / -2.0), c(0., 1., 0.)]);
        assert_eq!(dented(-0.5), Ok(()));
        assert_eq!((dented(0.99), dented(1.0), dented(1.5)), (Ok(()), crosses.clone(), crosses.clone()));
        // An arc that cuts back through the side before it.
        assert_eq!(path(&[c(0., 0., 0.), c(4., 0., -3.0), c(3., 1., 0.), c(0., 3., 0.)]), crosses);
        // A side that runs back along the one before it.
        let spike = [c(0., 0., 0.), c(4., 0., 0.), c(1., 0., 0.), c(1., 2., 0.)];
        assert_eq!(path(&spike), crosses);
        assert_eq!(path(&[c(0., 0., 0.), c(4., 0., 0.)]), Err(ProfileError::Degenerate { ring: 0 }));
        assert_eq!(path(&[c(0., 0., 0.), c(0., 0., 1.), c(4., 0., 0.)]), Err(ProfileError::Degenerate { ring: 0 }));

        // Holes in half a disc of radius 4 that stands on y = 0.
        let half = |holes: Vec<Ring>| Profile { outer: Ring::Path(vec![c(-4., 0., 0.), c(4., 0., 1.)]), holes }.validate();
        let outside = Err(ProfileError::HoleNotInside { hole: 0 });
        assert_eq!(half(vec![circle(0.0, 2.0, 1.5)]), Ok(()));
        for hole in [circle(0.0, 1.0, 1.0), circle(0.0, 3.0, 1.0), circle(3.5, 3.5, 0.2), circle(0.0, -2.0, 1.0), circle(3.0, 1.5, 1.0)] {
            assert_eq!(half(vec![hole.clone()]), outside, "{hole:?}");
        }
        // Two holes, one lying in the other's bay without touching it.
        let moon = Ring::Path(vec![c(-3., 1., 0.8), c(-3., 2., 0.)]);
        let bay = Ring::Path(vec![c(-1., 0.5, 1.0), c(-1., 3.5, -0.8)]);
        assert_eq!(half(vec![bay.clone(), circle(-1.0, 2.0, 0.2)]), Ok(()));
        assert_eq!(half(vec![bay, circle(0.3, 2.0, 0.2)]), Err(ProfileError::HolesOverlap { a: 0, b: 1 }));
        assert_eq!(half(vec![moon, circle(-2.9, 1.5, 0.05)]), Err(ProfileError::HolesOverlap { a: 0, b: 1 }));
    }

    #[test]
    fn points_level_with_corners_and_chords_are_told_apart() {
        // The test point of a hole lies on the chord of an arc, or level with
        // a corner: easy to count twice or not at all.
        let c = |x: f64, y: f64, bulge: f64| Corner { point: Vec3::new(x, y, 0.0), bulge };
        for turn in 0..8 {
            let (sin, cos) = (turn as f64 * PI / 4.0).sin_cos();
            let at = |x: f64, y: f64| (x * cos - y * sin, x * sin + y * cos);
            let k = |x: f64, y: f64, bulge| c(at(x, y).0, at(x, y).1, bulge);
            let outer = Ring::Path(vec![k(-4., 0., 1.), k(4., 0., 1.)]);
            let bent = Ring::Path(vec![k(-4., 0., -0.5), k(4., 0., 1.)]); // its lower side bends up to y = 2
            // Circles whose first point is (0, 0), then (0, 3).
            let hole = |y: f64| circle(at(0., y).0 - 0.25, at(0., y).1, 0.25);
            assert_eq!(Profile { outer: outer.clone(), holes: vec![hole(0.)] }.validate(), Ok(()), "{turn}");
            assert!(Profile { outer: bent.clone(), holes: vec![hole(0.)] }.validate().is_err(), "{turn}");
            assert_eq!(Profile { outer: bent, holes: vec![hole(3.)] }.validate(), Ok(()), "{turn}");
        }
    }

    #[test]
    fn profile_validation_rejects_bad_rings() {
        let p = |x, y| Vec3::new(x, y, 0.0);
        // Lopsided, so its two lobes do not cancel to zero area.
        let bow_tie = Profile::new(Ring::Polygon(vec![p(0.0, 0.0), p(3.0, 3.0), p(3.0, 0.0), p(0.0, 2.0)]));
        assert_eq!(bow_tie.validate(), Err(ProfileError::SelfIntersecting { ring: 0 }));
        let flat_line = Profile::new(Ring::Polygon(vec![p(0.0, 0.0), p(1.0, 0.0), p(2.0, 0.0)]));
        assert_eq!(flat_line.validate(), Err(ProfileError::Degenerate { ring: 0 }));
        let zero_hole = Profile { outer: Ring::Polygon(square(0.0, 0.0, 2.0)), holes: vec![circle(0.0, 0.0, 0.0)] };
        assert_eq!(zero_hole.validate(), Err(ProfileError::Degenerate { ring: 1 }));
        let raised = Ring::Circle { center: Vec3::new(0.0, 0.0, 1.0), radius: 0.5 };
        let tilted = Profile { outer: Ring::Polygon(square(0.0, 0.0, 2.0)), holes: vec![raised] };
        assert_eq!(tilted.validate(), Err(ProfileError::NotFlat));
    }

    const PI: f64 = std::f64::consts::PI;

    /// Volume of a revolved (r, z) polygon by Pappus: 2π ∬ r dA = 2π ∮ r²/2 dz,
    /// exact for straight edges. Independent of how `revolve` builds faces.
    fn pappus_volume(p: &[[f64; 2]]) -> f64 {
        let n = p.len();
        let s: f64 = (0..n)
            .map(|i| {
                let ([r0, z0], [r1, z1]) = (p[i], p[(i + 1) % n]);
                (z1 - z0) * (r0 * r0 + r0 * r1 + r1 * r1) / 6.0
            })
            .sum();
        2.0 * PI * s.abs()
    }

    #[test]
    fn revolved_rectangle_is_a_cylinder() {
        let (r, h) = (2.0, 3.0);
        let b = Brep::revolve(&[[0.0, 0.0], [r, 0.0], [r, h], [0.0, h]]);
        assert_eq!(b.counts(), (2, 3, 3), "same topology as make_cylinder");
        assert_eq!(b.validate(), Ok(()));
        assert!(approx(b.volume(), PI * r * r * h));
        assert!(approx(b.surface_area(), 2.0 * PI * r * h + 2.0 * PI * r * r));
    }

    #[test]
    fn revolved_triangle_is_a_cone_with_its_tip_on_the_axis() {
        let (r, h) = (3.0, 4.0);
        let b = Brep::revolve(&[[0.0, 0.0], [r, 0.0], [0.0, h]]);
        // Base circle's vertex + tip; base circle + seam; base disc + cone.
        assert_eq!(b.counts(), (2, 2, 2));
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(b.genus(), Some(0));
        assert!(approx(b.volume(), PI * r * r * h / 3.0), "{}", b.volume());
        assert!(approx(b.surface_area(), PI * r * r + PI * r * (r * r + h * h).sqrt()));
    }

    #[test]
    fn revolved_profiles_match_pappus() {
        let cases: [&[[f64; 2]]; 5] = [
            // Frustum, either way round.
            &[[0.0, 0.0], [3.0, 0.0], [1.5, 2.0], [0.0, 2.0]],
            &[[0.0, 2.0], [1.5, 2.0], [3.0, 0.0], [0.0, 0.0]],
            // Tube (genus 1): its inner wall faces the axis.
            &[[1.0, 0.0], [3.0, 0.0], [3.0, 2.0], [1.0, 2.0]],
            // Tube with a cone flaring inwards, and a cone tip on top.
            &[[1.0, 0.0], [3.0, 0.0], [3.0, 2.0], [1.5, 2.5], [1.0, 1.0]],
            &[[0.0, -1.0], [2.0, -1.0], [2.0, 1.0], [1.0, 1.0], [0.0, 3.0]],
        ];
        for p in cases {
            let b = Brep::revolve(p);
            assert_eq!(b.validate(), Ok(()), "{p:?}");
            // NVIDIA's validator accepts only semi-angles in (0, π/2) (BA_515).
            for f in &b.faces {
                if let Surface::Cone { semi_angle, .. } = f.surface {
                    assert!(semi_angle > 0.0 && semi_angle < FRAC_PI_2, "{p:?}: {semi_angle}");
                }
            }
            let expected_genus = if p.iter().any(|q| q[0] == 0.0) { 0 } else { 1 };
            assert_eq!(b.genus(), Some(expected_genus), "{p:?}");
            assert!(approx(b.volume(), pappus_volume(p)), "{p:?}: {} vs {}", b.volume(), pappus_volume(p));
            let (area, vol) = mesh_area_volume(&b);
            assert!(approx_rel(area, b.surface_area(), 0.003) && approx_rel(vol, b.volume(), 0.003), "{p:?}");
        }
    }

    /// Corners (r, z, bulge) of an outline to revolve.
    fn outline(corners: &[[f64; 3]]) -> Vec<Corner> {
        corners.iter().map(|c| Corner { point: Vec3::new(c[0], c[1], 0.0), bulge: c[2] }).collect()
    }

    /// The bulge of a quarter circle.
    const QUARTER: f64 = std::f64::consts::SQRT_2 - 1.0;

    /// Outlines with arcs, by the kind of surface they sweep.
    fn turned_shapes() -> Vec<(&'static str, Vec<Corner>)> {
        // 30 high and bulging by 1: its centre is about 93 beyond the axis.
        let barrel = 1.0 / 15.0;
        let shapes: Vec<(&str, Vec<[f64; 3]>)> = vec![
            ("ball", vec![[0.0, -3.0, 1.0], [0.0, 3.0, 0.0]]),
            ("dome", vec![[0.0, 0.0, 0.0], [5.0, 0.0, QUARTER], [0.0, 5.0, 0.0]]),
            ("bowl", vec![[0.0, 0.0, 0.0], [6.0, 0.0, 0.0], [6.0, 5.0, 0.0], [4.0, 5.0, -QUARTER], [0.0, 1.0, 0.0]]),
            ("shell of half a ball", vec![[0.0, -5.0, QUARTER], [5.0, 0.0, 0.0], [4.0, 0.0, -QUARTER], [0.0, -4.0, 0.0]]),
            ("disc with a round rim", vec![[0.0, 0.0, 0.0], [10.0, 0.0, 1.0], [10.0, 4.0, 0.0], [0.0, 4.0, 0.0]]),
            // The rim's circle has its centre at r = 4 and a radius of 6.
            ("knob", vec![[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 3.0, QUARTER], [4.0, 9.0, 0.0], [0.0, 9.0, 0.0]]),
            ("barrel", vec![[0.0, 0.0, 0.0], [20.0, 0.0, barrel], [20.0, 30.0, 0.0], [0.0, 30.0, 0.0]]),
            // Rounder ones: the centre 21 beyond the axis, and 3.75 before it.
            ("round barrel", vec![[0.0, 0.0, 0.0], [15.0, 0.0, 0.2], [15.0, 30.0, 0.0], [0.0, 30.0, 0.0]]),
            ("apple", vec![[0.0, 0.0, 0.0], [15.0, 0.0, 0.5], [15.0, 30.0, 0.0], [0.0, 30.0, 0.0]]),
            ("barrel with a bore", vec![[18.0, 0.0, 0.0], [20.0, 0.0, barrel], [20.0, 30.0, 0.0], [18.0, 30.0, -barrel]]),
            ("waist", vec![[0.0, 0.0, 0.0], [8.0, 0.0, -0.5], [8.0, 12.0, 0.0], [0.0, 12.0, 0.0]]),
            ("pulley", vec![[2.0, 0.0, 0.0], [9.0, 0.0, 0.0], [9.0, 1.0, -1.0], [9.0, 5.0, 0.0], [9.0, 6.0, 0.0], [2.0, 6.0, 0.0]]),
            ("ring of two arcs", vec![[6.0, 1.0, 1.0], [4.0, 1.0, 1.0]]),
            ("lens ring", vec![[5.0, -2.0, 0.3], [5.0, 2.0, 0.3]]),
            ("bullet", vec![[0.0, 0.0, 0.0], [5.0, 0.0, 0.0], [5.0, 10.0, 0.15], [0.0, 22.0, 0.0]]),
            ("hollow bullet", vec![[4.0, 0.0, 0.0], [5.0, 0.0, 0.15], [0.0, 16.0, 0.0], [0.0, 14.0, -0.15]]),
            ("spindle", vec![[0.0, -6.0, 0.3], [0.0, 6.0, 0.0]]),
            ("dented apple", vec![[0.0, -3.0, 1.4], [0.0, 3.0, 0.0]]),
            ("spike", vec![[0.0, 0.0, 0.0], [6.0, 0.0, -0.15], [0.0, 15.0, 0.0]]),
            (
                "bottle",
                vec![[0.0, 0.0, 0.0], [8.0, 0.0, QUARTER], [10.0, 2.0, 0.0], [10.0, 20.0, QUARTER], [6.0, 24.0, -QUARTER], [3.0, 27.0, 0.0], [3.0, 33.0, 0.0], [0.0, 33.0, 0.0]],
            ),
        ];
        shapes.into_iter().map(|(name, c)| (name, outline(&c))).collect()
    }

    /// Volume, area of the surface swept and area of an outline, from many
    /// short straight sides: good to about 1e-9 of the size.
    fn by_slicing(c: &[Corner]) -> (f64, f64, f64) {
        let (mut volume, mut area, mut flat) = (0.0, 0.0, 0.0);
        for (i, from) in c.iter().enumerate() {
            let (a, b) = (from.point, c[(i + 1) % c.len()].point);
            let n = if from.bulge == 0.0 { 1 } else { 20_000 };
            let at = |k: usize| {
                let t = k as f64 / n as f64;
                if from.bulge == 0.0 {
                    return a + (b - a) * t;
                }
                let (o, _) = ring::arc_circle(a, b, from.bulge);
                let (s, turn) = (a - o, 4.0 * from.bulge.atan() * t);
                o + Vec3::new(s.x * turn.cos() - s.y * turn.sin(), s.x * turn.sin() + s.y * turn.cos(), 0.0)
            };
            for k in 0..n {
                let (p, q) = (at(k), at(k + 1));
                volume += (q.y - p.y) * (p.x * p.x + p.x * q.x + q.x * q.x) * PI / 3.0;
                area += PI * (p.x + q.x) * (q - p).length();
                flat += (p.x * q.y - q.x * p.y) / 2.0;
            }
        }
        (volume.abs(), area, flat.abs())
    }

    #[test]
    fn revolved_arcs_have_known_values() {
        let shapes = turned_shapes();
        let solid = |name: &str| Brep::revolve_path(&shapes.iter().find(|s| s.0 == name).unwrap().1);
        // The ball is the one `make_sphere` builds.
        let ball = solid("ball");
        assert_eq!(ball.counts(), (2, 1, 1));
        assert!(approx(ball.volume(), 36.0 * PI) && approx(ball.surface_area(), 36.0 * PI));
        let dome = solid("dome");
        assert_eq!(dome.counts(), (2, 2, 2));
        assert!(approx(dome.volume(), 250.0 / 3.0 * PI) && approx(dome.surface_area(), 75.0 * PI));
        // Pappus: a half disc of radius 2 beside a disc; its centre of area is
        // 4r/3π from its straight side.
        let half_disc = 2.0 * PI * (10.0 + 8.0 / (3.0 * PI)) * 2.0 * PI;
        assert!(approx(solid("disc with a round rim").volume(), 400.0 * PI + half_disc));
        // The knob: a cylinder, a smaller one and a revolved quarter disc.
        let quarter = 2.0 * PI * (4.0 + 24.0 / (3.0 * PI)) * 9.0 * PI;
        assert!(approx(solid("knob").volume(), 300.0 * PI + 96.0 * PI + quarter));
        // Two half circles make the torus of one circle.
        let ring = solid("ring of two arcs");
        assert!(approx(ring.volume(), 2.0 * PI * PI * 5.0) && approx(ring.surface_area(), 4.0 * PI * PI * 5.0));
        assert_eq!(ring.genus(), Some(1));
    }

    #[test]
    fn revolved_arcs_are_valid_and_match_slicing() {
        for (name, c) in turned_shapes() {
            let (volume, swept, flat) = by_slicing(&c);
            let full = Brep::revolve_path(&c);
            full.validate().unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(full.genus(), Some(if c.iter().any(|c| c.point.x == 0.0) { 0 } else { 1 }), "{name}");
            assert!(approx_rel(full.volume(), volume, 1e-7), "{name}: {} not {volume}", full.volume());
            assert!(approx_rel(full.surface_area(), swept, 1e-7), "{name}: {} not {swept}", full.surface_area());
            // Drawn the other way round it is the same solid.
            let back = Brep::revolve_path(&Ring::Path(c.clone()).oriented(false).corners().unwrap());
            assert!(approx_rel(back.volume(), full.volume(), 1e-12), "{name}");
            let mut solids = vec![(full.clone(), 1.0)];
            for degrees in [20.0, 90.0, 300.0] {
                let angle = f64::to_radians(degrees);
                let part = Brep::revolve_path_part(&c, angle);
                part.validate().unwrap_or_else(|e| panic!("{name} {degrees}: {e:?}"));
                assert_eq!(part.genus(), Some(0), "{name} {degrees}");
                assert!(approx_rel(part.volume(), full.volume() * angle / TAU, 1e-11), "{name} {degrees}: {}", part.volume());
                let area = full.surface_area() * angle / TAU + 2.0 * flat;
                assert!(approx_rel(part.surface_area(), area, 1e-7), "{name} {degrees}: {} not {area}", part.surface_area());
                solids.push((part, angle / TAU));
            }
            for (b, share) in solids {
                // The mesh is closed, faces out and fills the same box.
                let (_, mesh_volume) = mesh_area_volume(&b);
                assert!(approx_rel(mesh_volume, b.volume(), 2e-2), "{name} {share}: mesh {mesh_volume}, exact {}", b.volume());
                let (lo, hi) = b.bounding_box().unwrap();
                let size = (hi - lo).length();
                let points: Vec<Vec3> = b.tessellate().into_iter().flatten().collect();
                for f in [|p: Vec3| p.x, |p: Vec3| p.y, |p: Vec3| p.z] {
                    let (low, high) = points.iter().map(|&p| f(p)).fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), x| (l.min(x), h.max(x)));
                    assert!(f(lo) <= low + 1e-9 && f(hi) >= high - 1e-9, "{name} {share}: the mesh sticks out");
                    assert!(f(lo) > low - 5e-3 * size && f(hi) < high + 5e-3 * size, "{name} {share}: the box is too large");
                }
            }
        }
    }

    #[test]
    fn booleans_work_on_revolved_arcs() {
        use BooleanOp::*;
        let wide = 60.0;
        for (name, c) in turned_shapes() {
            for (part, a) in [("whole", Brep::revolve_path(&c)), ("part", Brep::revolve_path_part(&c, 4.0))] {
                let (lo, hi) = a.bounding_box().unwrap();
                let (mid, size) = ((lo + hi) * 0.5, (hi - lo).length());
                let tools = [
                    ("level cut", Brep::make_box(Vec3::new(-wide, -wide, mid.z + 0.07 * size), 2.0 * wide, 2.0 * wide, wide)),
                    ("cut through the axis", Brep::make_box(Vec3::new(-wide, 0.0, -wide), 2.0 * wide, wide, 2.0 * wide)),
                    ("cut beside the axis", Brep::make_box(Vec3::new(-wide, 0.11 * size, -wide), 2.0 * wide, wide, 2.0 * wide)),
                    ("hole on the axis", Brep::make_cylinder(Vec3::new(0.0, 0.0, -wide), 0.08 * size, 2.0 * wide)),
                    ("hole beside the axis", Brep::make_cylinder(Vec3::new(0.21 * size, 0.03 * size, -wide), 0.05 * size, 2.0 * wide)),
                    (
                        "hole from the side",
                        Brep::make_cylinder(Vec3::new(0.013 * size, mid.z + 0.02 * size, -wide), 0.06 * size, 2.0 * wide).rotated(
                            Vec3::new(0.0, 0.0, 0.0),
                            Vec3::new(1.0, 0.0, 0.0),
                            FRAC_PI_2,
                        ),
                    ),
                    ("ball", Brep::make_sphere(Vec3::new(0.3 * size, 0.1 * size, mid.z), 0.15 * size)),
                ];
                for (tool, b) in tools {
                    let run = |op| a.boolean(&b, op).unwrap_or_else(|e| panic!("{name} {part}, {tool}, {op:?}: {e}"));
                    let [cut, common, both] = [Difference, Intersection, Union].map(run);
                    for s in [&cut, &common, &both] {
                        assert_eq!(s.validate(), Ok(()), "{name} {part}, {tool}");
                    }
                    let near = |x: f64, y: f64| (x - y).abs() < 1e-7 * a.volume();
                    assert!(near(cut.volume() + common.volume(), a.volume()), "{name} {part}, {tool}: {} + {} not {}", cut.volume(), common.volume(), a.volume());
                    assert!((both.volume() - cut.volume() - b.volume()).abs() < 1e-9 * b.volume(), "{name} {part}, {tool}");
                }
            }
        }
    }

    #[test]
    fn revolve_outline_check_understands_arcs() {
        let check = |c: &[[f64; 3]]| check_revolve_path(&outline(c));
        for (name, c) in turned_shapes() {
            assert_eq!(check_revolve_path(&c), Ok(()), "{name}");
        }
        // An arc that bulges across the axis between corners that do not.
        assert_eq!(check(&[[3.0, 4.0, 1.0], [3.0, -4.0, 0.0]]), Err(ProfileError::CrossesAxis));
        // One that just reaches it, and one that stops short.
        assert_eq!(check(&[[4.0, 4.0, 1.0], [4.0, -4.0, 0.0]]), Err(ProfileError::TouchesAxisAtPoints));
        assert_eq!(check(&[[4.1, 4.0, 1.0], [4.1, -4.0, 0.0]]), Ok(()));
        // Two arcs that meet on the axis.
        assert_eq!(check(&[[0.0, 0.0, 0.2], [5.0, 0.0, 0.2]]), Err(ProfileError::TouchesAxisAtPoints));
        // A dome arrives at the axis square to it: its centre lies there.
        let c = 3.0 - (64.0 + 9.0) / 6.0;
        let bulge = ((8.0_f64).atan2(-c) / 4.0).tan();
        // Rounded to three digits it is taken as that arc, exactly.
        for off in [1e-9, -1e-3, 1e-3] {
            let dome = outline(&[[0.0, 0.0, 0.0], [8.0, 0.0, bulge + off], [0.0, 3.0, 0.0]]);
            let cap = PI * 9.0 * (3.0 * (3.0 - c) - 3.0) / 3.0;
            let solid = Brep::revolve_path(&dome);
            assert!(solid.validate().is_ok() && approx(solid.volume(), cap), "{off}: {} not {cap}", solid.volume());
        }
    }

    #[test]
    fn sphere_matches_smlib_topology_and_exact_values() {
        let r = 2.0;
        let b = Brep::make_sphere(Vec3::new(1.0, -1.0, 0.5), r);
        // Two poles, one seam, one face: 2 − 1 + 1 = 2.
        assert_eq!(b.counts(), (2, 1, 1));
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(b.genus(), Some(0));
        assert!(approx(b.volume(), 4.0 / 3.0 * PI * r.powi(3)), "{}", b.volume());
        assert!(approx(b.surface_area(), 4.0 * PI * r * r));
        let (area, vol) = mesh_area_volume(&b);
        assert!(approx_rel(area, b.surface_area(), 0.003) && approx_rel(vol, b.volume(), 0.005));
    }

    #[test]
    fn torus_matches_smlib_topology_and_exact_values() {
        let (big, r) = (5.0, 1.5);
        let b = Brep::make_torus(Vec3::new(0.0, 2.0, -1.0), big, r);
        // One vertex, two closed seams, one face: 1 − 2 + 1 = 0, genus 1.
        assert_eq!(b.counts(), (1, 2, 1));
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(b.genus(), Some(1));
        assert!(approx(b.volume(), 2.0 * PI * PI * big * r * r), "{}", b.volume());
        assert!(approx(b.surface_area(), 4.0 * PI * PI * big * r));
        let (area, vol) = mesh_area_volume(&b);
        assert!(approx_rel(area, b.surface_area(), 0.003) && approx_rel(vol, b.volume(), 0.005));
    }

    #[test]
    fn bounding_boxes_reach_the_bulges() {
        let close = |a: Vec3, b: Vec3| (a - b).length() < 1e-9;
        let (lo, hi) = Brep::make_sphere(Vec3::new(1.0, 2.0, 3.0), 2.0).bounding_box().unwrap();
        assert!(close(lo, Vec3::new(-1.0, 0.0, 1.0)) && close(hi, Vec3::new(3.0, 4.0, 5.0)), "{lo:?} {hi:?}");
        let (lo, hi) = Brep::make_torus(Vec3::new(0.0, 0.0, 0.0), 5.0, 1.0).bounding_box().unwrap();
        assert!(close(lo, Vec3::new(-6.0, -6.0, -1.0)) && close(hi, Vec3::new(6.0, 6.0, 1.0)), "{lo:?} {hi:?}");
        let (lo, hi) = Brep::make_cylinder(Vec3::new(0.0, 0.0, 0.0), 1.0, 2.0).bounding_box().unwrap();
        assert!(close(lo, Vec3::new(-1.0, -1.0, 0.0)) && close(hi, Vec3::new(1.0, 1.0, 2.0)), "{lo:?} {hi:?}");
    }

    #[test]
    fn revolve_profile_check_rejects_bad_profiles() {
        let check = |p: &[[f64; 2]]| check_revolve_profile(p);
        assert_eq!(check(&[[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]), Ok(()));
        assert_eq!(check(&[[-1.0, 0.0], [1.0, 0.0], [0.0, 1.0]]), Err(ProfileError::CrossesAxis));
        // A diamond touching the axis at one corner would pinch to a point.
        assert_eq!(check(&[[0.0, 0.0], [1.0, -1.0], [2.0, 0.0], [1.0, 1.0]]), Err(ProfileError::TouchesAxisAtPoints));
        // A C shape meeting the axis twice would enclose a hollow.
        let c_shape = [[0.0, 0.0], [2.0, 0.0], [2.0, 3.0], [0.0, 3.0], [0.0, 2.0], [1.0, 2.0], [1.0, 1.0], [0.0, 1.0]];
        assert_eq!(check(&c_shape), Err(ProfileError::TouchesAxisAtPoints));
        assert_eq!(check(&[[1.0, 0.0], [2.0, 0.0], [3.0, 0.0]]), Err(ProfileError::Degenerate { ring: 0 }));
    }

    #[test]
    fn euler_rejects_two_solids_in_one_shell() {
        let mut one = Brep::new();
        let mut faces = add_cube(&mut one, 0.0);
        faces.extend(add_cube(&mut one, 5.0));
        one.add_shell(faces); // V − E + F − H = 4: no single closed surface
        let errs = one.validate().unwrap_err();
        assert!(errs.iter().any(|e| matches!(e, BrepError::EulerMismatch { .. })));
        assert_eq!(one.genus(), None);

        let mut two = Brep::new();
        let (a, b) = (add_cube(&mut two, 0.0), add_cube(&mut two, 5.0));
        two.add_shell(a);
        two.add_shell(b);
        assert_eq!(two.validate(), Ok(()));
        assert_eq!(two.genus(), Some(0));
    }
}
