//! Conversion between `mini_brep` solids and BrepArray.
//!
//! Export writes exact analytic geometry: planes, cylinders, cones, spheres
//! and tori, lines, circles and ellipses, with optional UV trim curves
//! (degree 1 for lines, rational degree 2 for arcs). mini_brep uses the
//! schema's own parameterisations, so values are copied, not converted. Tori
//! whose tube reaches the axis are exact NURBS surfaces (`needs_nurbs`), which
//! import recognises.
//! The schema has no name for the curve in which two curved surfaces cross:
//! it is written as a cubic NURBS curve (`BrepCurve3dNurbAPI`) that follows it
//! within a hundred-millionth of its size, and so are UV curves that are neither
//! lines nor arcs. Import makes such an edge exact again: it is the curve in
//! which the surfaces of its two faces cross.
//!
//! Conventions (matching NVIDIA's OpenCASCADE importer):
//! * each separate piece of a solid is one Brep of the array, since a manifold
//!   solid has a single solid region (schema.usda, `BrepArray`);
//! * region 0 is the infinite void, region 1 the solid. Each hollow adds an
//!   inner shell to region 1 and a void region of its own, as in NVIDIA's
//!   `cubeWithVoid.usda`;
//! * the void shell sees each face from outside the solid: on the surface's
//!   `same` side when its normal points out (`BrepTopologyBuilder.cpp`
//!   AddStagedFaceusePairForCurrentTraversal), `opposite` otherwise, as for
//!   a round hole's wall;
//! * loops run counter-clockwise around the surface's own normal, holes
//!   clockwise. A face whose normal points into the solid has its loops
//!   reversed (`OcctStagingDriver.cpp`, `bReverseLoop`);
//! * an edgeuse running along its edge is entered from the bottom side of
//!   its face during a right-hand traversal around the edge (`bottomEntry`),
//!   one running against it from the top (`topEntry`);
//! * a full circle is one edge from a vertex back to itself, and a cylinder
//!   face is closed by a seam edge it uses twice, as in NVIDIA's
//!   `Cone_SmConnect_Brep.usda`.

use crate::model::*;
use mini_brep::{Brep, CUBIC_TOLERANCE, CoEdge, Curve, EdgeId, Loop, Surface, UvCurve, Vec3, VertexId, plane_x};
use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

#[derive(Debug, Clone)]
pub struct ExportOptions {
    /// Write a UV trim curve (degree-1 NURBS) for every edgeuse.
    pub uv_curves: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self { uv_curves: true }
    }
}

fn v3(p: Vec3) -> V3 {
    [p.x, p.y, p.z]
}

/// Angles in the sweep t0 → t1 where coordinate k of
/// center + r (cos t · x + sin t · y) is at a maximum or minimum.
fn extreme_angles(t0: f64, t1: f64, xk: f64, yk: f64) -> impl Iterator<Item = f64> {
    let (lo, hi) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
    let a = yk.atan2(xk);
    [a, a + PI].into_iter().map(move |t| lo + (t - lo).rem_euclid(TAU)).filter(move |&t| t <= hi)
}

/// Control points and knots of a smooth piecewise cubic, given its value and
/// slope at some parameters: a degree 3 B-spline with double knots inside.
fn cubic_spline<const N: usize>(joints: &[(f64, [f64; N], [f64; N])]) -> (Vec<[f64; N]>, Vec<f64>) {
    let beside = |(_, p, d): (f64, [f64; N], [f64; N]), h: f64| std::array::from_fn(|i| p[i] + d[i] * h / 3.0);
    let (first, last) = (joints[0], joints[joints.len() - 1]);
    let (mut points, mut knots) = (vec![first.1], vec![first.0; 4]);
    for w in joints.windows(2) {
        let h = w[1].0 - w[0].0;
        points.extend([beside(w[0], h), beside(w[1], -h)]);
        knots.extend([w[1].0; 2]);
    }
    points.push(last.1);
    knots.extend([last.0; 2]);
    (points, knots)
}

/// Points that bound a UV curve: its ends and where a coordinate turns back.
fn uv_bounding_points(c: &UvCurve) -> Vec<V2> {
    let mut pts = vec![c.start(), c.end()];
    if let UvCurve::Arc { x, y, t0, t1, .. } = *c {
        for k in 0..2 {
            pts.extend(extreme_angles(t0, t1, x[k], y[k]).map(|t| c.point_at(t)));
        }
    }
    if let UvCurve::Cubic(joints) = c {
        pts.extend(joints.iter().map(|j| j.1));
        for w in joints.windows(2) {
            let h = w[1].0 - w[0].0;
            for k in 0..2 {
                // The slope is a + b x + c x², x from 0 to 1.
                let (a, end, rise) = (w[0].2[k] * h, w[1].2[k] * h, w[1].1[k] - w[0].1[k]);
                let (b, c2) = (6.0 * rise - 4.0 * a - 2.0 * end, 3.0 * (a + end) - 6.0 * rise);
                let q = -0.5 * (b + (b * b - 4.0 * a * c2).sqrt().copysign(b));
                let turns = [q / c2, a / q].into_iter().filter(|x| (0.0..=1.0).contains(x));
                pts.extend(turns.map(|x| c.point_at(w[0].0 + x * h)));
            }
        }
    }
    pts
}

/// Whether a loop's UV curves follow each other without a gap (BA_763). They
/// do not at a sphere's pole or a cone's tip, where every u is one point.
fn is_connected(curves: &[UvCurve]) -> bool {
    (0..curves.len()).all(|i| {
        let (a, b) = (curves[i].end(), curves[(i + 1) % curves.len()].start());
        (a[0] - b[0]).hypot(a[1] - b[1]) <= 1e-6
    })
}

/// Appends one UV trim curve. `span` is the knot range: the edge's
/// parameter length. (A cubic brings its own, which is the same.)
fn push_uv_curve(c: &mut NurbsCurves2d, curve: &UvCurve, span: f64) {
    match *curve {
        UvCurve::Line { a, b } => {
            c.order.push(2);
            c.vertex_count.push(2);
            c.control_vertices.extend([a, b]);
            c.weights.extend([1.0, 1.0]);
            c.knots.extend([0.0, 0.0, span, span]);
        }
        // Rational quadratic arcs: ends on the circle, middle point where
        // their tangents meet, with weight cos(half angle). At least two and
        // at most 45° each, so that the middle points of a thin face's arcs
        // stay near the face (BA_750).
        UvCurve::Arc { center, radius, x, y, t0, t1 } => {
            let pieces = ((t1 - t0).abs() / FRAC_PI_4 - 1e-9).ceil().max(2.0) as usize;
            let step = (t1 - t0) / pieces as f64;
            let w = (step / 2.0).cos();
            let at = |t: f64, r: f64| [center[0] + r * (t.cos() * x[0] + t.sin() * y[0]), center[1] + r * (t.cos() * x[1] + t.sin() * y[1])];
            c.order.push(3);
            c.vertex_count.push(2 * pieces as u32 + 1);
            c.control_vertices.push(at(t0, radius));
            c.weights.push(1.0);
            c.knots.extend([0.0; 3]);
            for i in 0..pieces {
                let ti = t0 + step * i as f64;
                c.control_vertices.extend([at(ti + step / 2.0, radius / w), at(ti + step, radius)]);
                c.weights.extend([w, 1.0]);
                let k = span * (i + 1) as f64 / pieces as f64;
                c.knots.extend(if i + 1 < pieces { vec![k, k] } else { vec![k, k, k] });
            }
        }
        UvCurve::Cubic(ref joints) => {
            let (points, knots) = cubic_spline(joints);
            c.order.push(4);
            c.vertex_count.push(points.len() as u32);
            c.weights.extend(vec![1.0; points.len()]);
            c.control_vertices.extend(points);
            c.knots.extend(knots);
        }
    }
}

/// A curved face's surface, range and UV loops as NVIDIA's SMLib writes them:
/// the seam of a face that goes all the way round lies at u = 0. SMLib works
/// out the UV curves of these faces itself, and with a seam elsewhere it now
/// and then puts one a turn off, which closes the face round the wrong side.
fn from_the_seam(surface: &Surface, [mut lo, mut hi]: [V2; 2], loops: &mut [Vec<UvCurve>]) -> (Surface, [V2; 2]) {
    let mut s = surface.clone();
    let full = |k: usize, lo: V2, hi: V2| (hi[k] - lo[k] - TAU).abs() < 1e-9;
    if let Surface::Cylinder { axis, ref_dir, .. }
    | Surface::Cone { axis, ref_dir, .. }
    | Surface::Sphere { axis, ref_dir, .. }
    | Surface::Torus { axis, ref_dir, .. } = &mut s
        && full(0, lo, hi)
    {
        let turn = lo[0];
        *ref_dir = (*ref_dir * turn.cos() + axis.cross(*ref_dir) * turn.sin()).normalize();
        (lo[0], hi[0]) = (0.0, TAU);
        for c in loops.iter_mut().flatten() {
            match c {
                UvCurve::Line { a, b } => (a[0], b[0]) = (a[0] - turn, b[0] - turn),
                UvCurve::Arc { center, .. } => center[0] -= turn,
                UvCurve::Cubic(joints) => joints.iter_mut().for_each(|j| j.1[0] -= turn),
            }
        }
    }
    // Round a torus's tube there is no such freedom. SMLib refuses a range
    // wider than a turn by a rounding error, and rounds again, to degrees.
    if matches!(s, Surface::Torus { .. }) && full(1, lo, hi) && (lo[1] != 0.0 || hi[1] > TAU) {
        hi[1] = hi[1].min(lo[1] + TAU - 1e-14);
    }
    (s, [lo, hi])
}

/// Whether a surface is a torus whose tube's circle reaches its axis, or has
/// its centre beyond it, as the side of a barrel does. The schema has no form
/// for the second, as a major radius is positive (BA_521). It has one for the
/// first, which SMLib builds, but its check of a torus (`SmTorus::AssertValid`)
/// then compares the turn round the axis with the limits for the turn round
/// the tube, and calls nearly every such face invalid. Both are written as
/// NURBS surfaces, which can follow them exactly.
fn needs_nurbs(s: &Surface) -> bool {
    matches!(s, Surface::Torus { major_radius, minor_radius, .. } if *major_radius <= minor_radius * (1.0 + 1e-9))
}

/// Appends the part `lo`..`hi` of a torus as a rational quadratic NURBS
/// surface. Its knots are the angles u and v, and it agrees with the torus's
/// own parameters there; between knots they differ a little.
fn push_nurbs_torus(c: &mut NurbsSurfaces, s: &Surface, [lo, hi]: [V2; 2]) {
    // Pieces short enough for the control points, where tangents meet, to stay
    // within 2 % of the surface, as the extent must hold them (BA_465).
    let pieces = [0, 1].map(|k| ((hi[k] - lo[k]) / (PI / 8.0) - 1e-9).ceil().max(2.0) as usize);
    // Along one parameter: angle, how far out of the circle, and weight.
    let line = |k: usize| -> Vec<(f64, f64)> {
        let half = (hi[k] - lo[k]) / pieces[k] as f64 / 2.0;
        (0..=2 * pieces[k]).map(|i| (lo[k] + half * i as f64, if i % 2 == 1 { half.cos() } else { 1.0 })).collect()
    };
    let (o, a, x) = s.revolution().expect("a torus");
    let Surface::Torus { major_radius, minor_radius, .. } = *s else { unreachable!("a torus") };
    let y = a.cross(x);
    let (along_u, along_v) = (line(0), line(1));
    for &(u, wu) in &along_u {
        for &(v, wv) in &along_v {
            let (rho, h) = (major_radius + minor_radius / wv * v.cos(), minor_radius / wv * v.sin());
            c.control_vertices.push(v3(o + (x * u.cos() + y * u.sin()) * (rho / wu) + a * h));
            c.weights.push(wu * wv);
        }
    }
    let knots = |k: usize| {
        let at = |i: usize| if i == pieces[k] { hi[k] } else { lo[k] + (hi[k] - lo[k]) * i as f64 / pieces[k] as f64 };
        let inner = (1..pieces[k]).flat_map(move |i| [at(i); 2]);
        [lo[k]; 3].into_iter().chain(inner).chain([hi[k]; 3]).collect::<Vec<f64>>()
    };
    c.u_knots.extend(knots(0));
    c.v_knots.extend(knots(1));
    c.u_order.push(3);
    c.v_order.push(3);
    c.u_vertex_count.push(along_u.len() as u32);
    c.v_vertex_count.push(along_v.len() as u32);
}

/// Convert a closed `mini_brep` solid into a BrepArray with one Brep for each
/// separate piece, usually one.
pub fn from_mini_brep(solid: &Brep, name: &str, opts: &ExportOptions) -> BrepArray {
    let mut b = BrepArray { name: name.to_string(), ..Default::default() };
    for piece in solid.pieces() {
        push_piece(&mut b, &piece, opts);
    }
    // The Gprim extent covers every piece. It is float3: round outward so it
    // always contains brep:extent.
    let down = |x: f64| { let f = x as f32; if (f as f64) > x { f64::from(f.next_down()) } else { f as f64 } };
    let up = |x: f64| { let f = x as f32; if (f as f64) < x { f64::from(f.next_up()) } else { f as f64 } };
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for pair in b.extent.chunks(2) {
        for a in 0..3 {
            lo[a] = lo[a].min(pair[0][a]);
            hi[a] = hi[a].max(pair[1][a]);
        }
    }
    b.prim_extent = vec![lo.map(down), hi.map(up)];
    b
}

/// Appends one piece, outer shell first, as one Brep. Every array is
/// packed Brep after Brep, but indices count from the start of the array.
fn push_piece(b: &mut BrepArray, solid: &Brep, opts: &ExportOptions) {
    let (first_vertex, first_edge, first_face) = (b.vertex_point_type.len(), b.edge_curve_type.len(), b.face_surface_type.len());
    let (first_control, first_net) = (b.edge_nurbs.control_vertices.len(), b.surface_nurbs.control_vertices.len());

    // Vertices
    for v in &solid.vertices {
        b.vertex_point_type.push(VertexPointType::BrepPoint);
        b.vertex_points.push(v3(v.point));
    }

    // Edges: exact lines (parameter = arc length), circles and ellipses
    // (parameter = angle), and cubics (parameter = about arc length).
    for (i, e) in solid.edges.iter().enumerate() {
        let (t0, t1) = solid.edge_range(EdgeId(i));
        let mut range = [t0, t1];
        b.edge_vertex_indices.push([e.start, e.end].map(|v| (first_vertex + v.0) as i64));
        match e.curve {
            Curve::Ellipse { center, axis, ref_dir, x_radius, y_radius } => {
                b.edge_curve_type.push(CurveType::Ellipse);
                b.edge_ellipses.center.push(v3(center));
                b.edge_ellipses.axis.push(v3(axis));
                b.edge_ellipses.ref_direction.push(v3(ref_dir));
                b.edge_ellipses.x_radius.push(x_radius);
                b.edge_ellipses.y_radius.push(y_radius);
            }
            Curve::Traced(_) => {
                let joints = e.curve.cubic(t0, t1, CUBIC_TOLERANCE * (t1 - t0));
                let (points, knots) = cubic_spline(&joints);
                range = [joints[0].0, joints[joints.len() - 1].0];
                b.edge_curve_type.push(CurveType::Nurbs);
                b.edge_nurbs.order.push(4);
                b.edge_nurbs.vertex_count.push(points.len() as u32);
                b.edge_nurbs.weights.extend(vec![1.0; points.len()]);
                b.edge_nurbs.control_vertices.extend(points);
                b.edge_nurbs.knots.extend(knots);
            }
            Curve::Line { origin, dir } => {
                b.edge_curve_type.push(CurveType::Line);
                b.edge_lines.origin.push(v3(origin));
                b.edge_lines.direction.push(v3(dir.normalize()));
            }
            Curve::Circle { center, axis, ref_dir, radius } => {
                b.edge_curve_type.push(CurveType::Circle);
                b.edge_circles.center.push(v3(center));
                b.edge_circles.axis.push(v3(axis));
                b.edge_circles.ref_direction.push(v3(ref_dir));
                b.edge_circles.radius.push(radius);
            }
        }
        b.edge_range.extend(range);
    }

    // Regions: the infinite void, the solid, then the void in each hollow.
    // Each face is seen from outside the material by a void's shell and from
    // inside by one of the solid's, its outer shell first.
    let hollows = solid.shells.len() - 1;
    b.region_count.push(2 + hollows as u32);
    b.region_type.extend([RegionType::Void, RegionType::Solid]);
    b.region_type.extend(vec![RegionType::Void; hollows]);
    b.region_shell_count.extend([1, 1 + hollows as u32]);
    b.region_shell_count.extend(vec![1; hollows]);
    let (outer, inner) = solid.shells.split_at(1);
    let sides = outer.iter().map(|s| (s, true)).chain(solid.shells.iter().map(|s| (s, false))).chain(inner.iter().map(|s| (s, true)));
    for (shell, outside) in sides {
        b.shell_faceuse_count.push(shell.faces.len() as u32);
        b.shell_wire_edge_count.push(0);
        b.shell_point_type.push(ShellPointType::None);
        for f in &shell.faces {
            b.faceuse_face_index.push((first_face + f.0) as u32);
            b.faceuse_orientation.push(if solid.faces[f.0].sense == outside { Orientation::Same } else { Orientation::Opposite });
        }
    }

    // Faces, loops, edgeuses.
    let mut uses_of_edge: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for face in &solid.faces {
        b.face_loop_count.push(1 + face.holes.len() as u32);

        // A face covering its whole (u, v) rectangle is written as SMLib
        // writes spheres and tori: trimType rectangular, the rectangle as its
        // range, and no UV curves (a sphere's poles would leave its loop open).
        let (mut uv_loops, range) = match face.uv_rect {
            Some(rect) => {
                b.face_trim_type.push(TrimType::Rectangular);
                (vec![], rect)
            }
            None => {
                b.face_trim_type.push(TrimType::General);
                let loops = solid.face_uv_loops(face);
                let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
                for p in loops.iter().flatten().flat_map(uv_bounding_points) {
                    for a in 0..2 {
                        lo[a] = lo[a].min(p[a]);
                        hi[a] = hi[a].max(p[a]);
                    }
                }
                if matches!(face.surface, Surface::Sphere { .. }) && hi[0] - lo[0] > TAU - 1e-9 {
                    // From pole to pole, as SMLib writes it.
                    (lo[1], hi[1]) = (-FRAC_PI_2, FRAC_PI_2);
                }
                (loops, [lo, hi])
            }
        };
        let (surface, range) = from_the_seam(&face.surface, range, &mut uv_loops);
        b.face_range.extend(range);
        // UV curves run in the torus's own parameters, so a NURBS one has none.
        let as_nurbs = needs_nurbs(&surface);
        let uv_loops = (face.uv_rect.is_none() && !as_nurbs && uv_loops.iter().all(|lp| is_connected(lp))).then_some(uv_loops);
        match surface {
            _ if as_nurbs => {
                b.face_surface_type.push(SurfaceType::Nurbs);
                push_nurbs_torus(&mut b.surface_nurbs, &surface, range);
            }
            Surface::Plane { origin, normal } => {
                b.face_surface_type.push(SurfaceType::Plane);
                b.planes.origin.push(v3(origin));
                b.planes.axis.push(v3(normal));
                b.planes.ref_direction.push(v3(plane_x(normal)));
            }
            Surface::Cylinder { origin, axis, ref_dir, radius } => {
                b.face_surface_type.push(SurfaceType::Cylinder);
                b.cylinders.origin.push(v3(origin));
                b.cylinders.axis.push(v3(axis));
                b.cylinders.ref_direction.push(v3(ref_dir));
                b.cylinders.radius.push(radius);
            }
            Surface::Cone { origin, axis, ref_dir, radius, semi_angle } => {
                b.face_surface_type.push(SurfaceType::Cone);
                b.cones.origin.push(v3(origin));
                b.cones.axis.push(v3(axis));
                b.cones.ref_direction.push(v3(ref_dir));
                b.cones.radius.push(radius);
                b.cones.semi_angle.push(semi_angle);
            }
            Surface::Sphere { center, axis, ref_dir, radius } => {
                b.face_surface_type.push(SurfaceType::Sphere);
                b.spheres.center.push(v3(center));
                b.spheres.axis.push(v3(axis));
                b.spheres.ref_direction.push(v3(ref_dir));
                b.spheres.radius.push(radius);
            }
            Surface::Torus { origin, axis, ref_dir, major_radius, minor_radius } => {
                b.face_surface_type.push(SurfaceType::Torus);
                b.tori.origin.push(v3(origin));
                b.tori.axis.push(v3(axis));
                b.tori.ref_direction.push(v3(ref_dir));
                b.tori.major_radius.push(major_radius);
                b.tori.minor_radius.push(minor_radius);
            }
        }

        for (k, lp) in std::iter::once(&face.outer).chain(&face.holes).enumerate() {
            let uv: Vec<Option<UvCurve>> = match &uv_loops {
                Some(loops) => loops[k].iter().cloned().map(Some).collect(),
                None => vec![None; lp.coedges.len()],
            };
            let mut uses: Vec<_> = lp.coedges.iter().copied().zip(uv).collect();
            // Loops are stored round the surface normal; ours run round the
            // outward normal, so reverse them where the two differ.
            if !face.sense {
                uses.reverse();
                for (ce, c) in &mut uses {
                    ce.forward = !ce.forward;
                    *c = c.take().map(|c| c.reversed());
                }
            }
            b.loop_edgeuse_count.push(uses.len() as u32);
            b.loop_vertex_index.push(NO_LOOP_VERTEX);
            for (ce, c) in uses {
                let eu = b.edgeuse_edge_index.len();
                uses_of_edge.entry(ce.edge.0).or_default().push(eu);
                b.edgeuse_edge_index.push((first_edge + ce.edge.0) as u32);
                if ce.forward {
                    b.edgeuse_orientation.push(Orientation::Same);
                    b.edgeuse_entry.push(RadialEntry::Bottom);
                } else {
                    b.edgeuse_orientation.push(Orientation::Opposite);
                    b.edgeuse_entry.push(RadialEntry::Top);
                }
                b.edgeuse_next_radial.push(0); // filled below
                if opts.uv_curves {
                    match c {
                        Some(c) => {
                            let (t0, t1) = solid.edge_range(ce.edge);
                            push_uv_curve(&mut b.uv_curves, &c, t1 - t0);
                        }
                        // The schema's "no UV curve" record.
                        None => {
                            b.uv_curves.order.push(0);
                            b.uv_curves.vertex_count.push(0);
                        }
                    }
                }
            }
        }
    }

    // Radial links: the edgeuses of each edge form a cycle. For a manifold
    // solid there are exactly two, which simply point at each other.
    for uses in uses_of_edge.values() {
        for (k, &eu) in uses.iter().enumerate() {
            b.edgeuse_next_radial[eu] = uses[(k + 1) % uses.len()] as u32;
        }
    }

    // Extent: the exact bounding box (which reaches a sphere's equator, on
    // no edge), then tolerance.
    let zero = Vec3::new(0.0, 0.0, 0.0);
    let (lo, hi) = solid.bounding_box().unwrap_or((zero, zero));
    let (mut lo, mut hi) = (v3(lo), v3(hi));
    let diag = (0..3).map(|a| (hi[a] - lo[a]).powi(2)).sum::<f64>().sqrt();
    let tol = 1e-6 * diag.max(1.0);
    for a in 0..3 {
        // It must hold the control points of edges and surfaces too (BA_365,
        // BA_465), which may lie a little outside the curves they shape.
        for p in b.edge_nurbs.control_vertices[first_control..].iter().chain(&b.surface_nurbs.control_vertices[first_net..]) {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
        lo[a] -= tol;
        hi[a] += tol;
    }
    b.intersect_tol_3d.push(2.0 * tol);
    b.extent.extend([lo, hi]);
}

// ───────────────────────────── Import ─────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum ImportError {
    NoSuchBrep(usize),
    /// The Brep needs features `mini_brep` cannot represent.
    Unsupported(String),
    /// The data does not form a valid closed solid.
    Invalid(String),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ImportError::NoSuchBrep(i) => write!(f, "no Brep {i} in this BrepArray"),
            ImportError::Unsupported(s) => write!(f, "unsupported: {s}"),
            ImportError::Invalid(s) => write!(f, "invalid: {s}"),
        }
    }
}
impl std::error::Error for ImportError {}

fn vec3(p: &V3) -> Vec3 {
    Vec3::new(p[0], p[1], p[2])
}

/// The vertices and edges imported so far, by their index in the array.
struct Entities<'a> {
    b: &'a BrepArray,
    curves: Vec<(CurveType, usize)>,
    surfaces: Vec<(SurfaceType, usize)>,
    /// The faces that use each edge, once for every use.
    faces_of_edge: BTreeMap<usize, Vec<usize>>,
    vertices: BTreeMap<i64, VertexId>,
    edges: BTreeMap<usize, EdgeId>,
}

impl Entities<'_> {
    fn vertex(&mut self, out: &mut Brep, v: i64) -> Result<VertexId, ImportError> {
        if let Some(&id) = self.vertices.get(&v) {
            return Ok(id);
        }
        let p = usize::try_from(v).ok().and_then(|v| self.b.vertex_points.get(v));
        let id = out.add_vertex(vec3(p.ok_or_else(|| ImportError::Invalid(format!("vertex {v} has no position")))?));
        self.vertices.insert(v, id);
        Ok(id)
    }

    fn edge(&mut self, out: &mut Brep, e: usize) -> Result<EdgeId, ImportError> {
        if let Some(&id) = self.edges.get(&e) {
            return Ok(id);
        }
        let b = self.b;
        let missing = || ImportError::Invalid(format!("edge {e} is incomplete"));
        let &[s, t] = b.edge_vertex_indices.get(e).ok_or_else(missing)?;
        let (start, end) = (self.vertex(out, s)?, self.vertex(out, t)?);
        let (kind, k) = self.curves.get(e).cloned().ok_or_else(missing)?;
        let nurbs_is_straight = || b.edge_nurbs.order.get(k) == Some(&2) && b.edge_nurbs.vertex_count.get(k) == Some(&2);
        let range = b.edge_range.get(2 * e).copied().zip(b.edge_range.get(2 * e + 1).copied()).ok_or_else(missing)?;
        // (circle, angle it turns through)
        let mut arc = None;
        let id = match kind {
            CurveType::Line | CurveType::Nurbs if kind == CurveType::Line || nurbs_is_straight() => {
                let (p, q) = (out.point(start), out.point(end));
                if start == end || (q - p).length() <= mini_brep::TOLERANCE {
                    return Err(ImportError::Invalid(format!("edge {e} is straight but has no length")));
                }
                out.add_edge(Curve::Line { origin: p, dir: (q - p).normalize() }, start, end)
            }
            CurveType::Circle => {
                let c = &b.edge_circles;
                let (Some(center), Some(axis), Some(x), Some(&radius)) = (c.center.get(k), c.axis.get(k), c.ref_direction.get(k), c.radius.get(k)) else {
                    return Err(missing());
                };
                let curve = Curve::Circle { center: vec3(center), axis: vec3(axis).normalize(), ref_dir: vec3(x).normalize(), radius };
                arc = Some(range.1 - range.0);
                out.add_edge(curve, start, end)
            }
            CurveType::Ellipse => {
                let c = &b.edge_ellipses;
                let (Some(center), Some(axis), Some(x)) = (c.center.get(k), c.axis.get(k), c.ref_direction.get(k)) else { return Err(missing()) };
                let (Some(&x_radius), Some(&y_radius)) = (c.x_radius.get(k), c.y_radius.get(k)) else { return Err(missing()) };
                let (center, axis, ref_dir) = (vec3(center), vec3(axis).normalize(), vec3(x).normalize());
                arc = Some(range.1 - range.0);
                out.add_edge(Curve::Ellipse { center, axis, ref_dir, x_radius, y_radius }, start, end)
            }
            CurveType::Nurbs => {
                // A circle fits to rounding. A short piece of another curve
                // may come within tolerance of one, so that is asked last.
                let circle = |tol: f64| nurbs_circle(&b.edge_nurbs, k, range, tol);
                let (curve, turn) = match circle(1e-11) {
                    Some((c, turn)) => (c, Some(turn)),
                    None => match self.crossing(e, k, range, start == end) {
                        Ok(c) => (c, None),
                        Err(why) => circle(mini_brep::GEOMETRY_TOLERANCE).map(|(c, turn)| (c, Some(turn))).ok_or(why)?,
                    },
                };
                arc = turn;
                out.add_edge(curve, start, end)
            }
            _ => return Err(ImportError::Unsupported(format!("edge {e} is a curve of type {kind:?}"))),
        };
        // mini_brep finds an arc's range from its ends, running forward from
        // the first: make sure that is the same arc.
        if let Some(turn) = arc {
            let (t0, t1) = out.edge_range(id);
            if (turn - (t1 - t0)).abs() > 1e-6 {
                return Err(ImportError::Unsupported(format!("edge {e} turns by {turn} but its vertices are {} apart", t1 - t0)));
            }
        }
        self.edges.insert(e, id);
        Ok(id)
    }

    /// Edge `e`, the k-th NURBS curve, as the curve in which the surfaces of
    /// its two faces cross. The file's curve says which one and must follow it
    /// within the file's own tolerance.
    fn crossing(&self, e: usize, k: usize, range: (f64, f64), closed: bool) -> Result<Curve, ImportError> {
        let refuse = |why: &str| ImportError::Unsupported(format!("edge {e} is a NURBS curve, neither a line nor a circle, {why}"));
        let faces = self.faces_of_edge.get(&e).map_or(&[][..], |f| &f[..]);
        let &[f, g] = faces else { return Err(refuse("and has not got two faces")) };
        if f == g {
            return Err(refuse("along which a face meets itself"));
        }
        let surface = |f: usize| match self.surfaces.get(f) {
            Some((SurfaceType::Nurbs, k)) => self.torus_net(*k, f).map(|t| t.0).or_else(|| self.flat_net(*k)),
            Some((kind, k)) => analytic_surface(self.b, kind, *k),
            None => None,
        };
        let (Some(s), Some(t)) = (surface(f), surface(g)) else { return Err(refuse("on a surface that is not supported")) };
        // Twice as many as are kept: the others check the result.
        let pieces = 2 * (4 * self.b.edge_nurbs.vertex_count[k] as usize).clamp(64, 2000);
        let points = nurbs_points(&self.b.edge_nurbs, k, range, pieces).ok_or_else(|| ImportError::Invalid(format!("edge {e} is incomplete")))?;
        let kept: Vec<Vec3> = points.iter().copied().step_by(2).collect();
        let kept = if closed { &kept[..kept.len() - 1] } else { &kept[..] };
        let curve = Curve::traced([s, t], kept, closed).ok_or_else(|| refuse("where its faces do not cross at a clear angle"))?;
        let tol = self.b.intersect_tol_3d.iter().copied().fold(mini_brep::GEOMETRY_TOLERANCE, f64::max);
        let off = points.iter().map(|&p| curve.distance(p)).fold(0.0, f64::max);
        if off > tol {
            return Err(ImportError::Invalid(format!("edge {e} is {off:.1e} away from where its faces cross")));
        }
        Ok(curve)
    }

    /// The control points of the k-th NURBS surface.
    fn net(&self, k: usize) -> Option<&[V3]> {
        let s = &self.b.surface_nurbs;
        let sizes: Vec<usize> = s.u_vertex_count.iter().zip(&s.v_vertex_count).map(|(&u, &v)| u as usize * v as usize).collect();
        let first: usize = sizes.get(..k)?.iter().sum();
        s.control_vertices.get(first..first + sizes.get(k)?)
    }

    /// The k-th NURBS surface at (u, v).
    fn net_point(&self, k: usize, u: f64, v: f64) -> Option<Vec3> {
        let s = &self.b.surface_nurbs;
        let before = |n: &[u32], o: &[u32]| n[..k].iter().zip(o).map(|(n, o)| (n + o) as usize).sum::<usize>();
        let (nu, nv) = (*s.u_vertex_count.get(k)? as usize, *s.v_vertex_count.get(k)? as usize);
        let (ou, ov) = (*s.u_order.get(k)? as usize, *s.v_order.get(k)? as usize);
        let first: usize = s.u_vertex_count[..k].iter().zip(&s.v_vertex_count).map(|(&u, &v)| u as usize * v as usize).sum();
        let (u0, v0) = (before(&s.u_vertex_count, &s.u_order), before(&s.v_vertex_count, &s.v_order));
        let (u_knots, v_knots) = (s.u_knots.get(u0..u0 + nu + ou)?, s.v_knots.get(v0..v0 + nv + ov)?);
        // Each row of points at v, with its weight, makes a curve along u.
        let ones = vec![1.0; nv];
        let row = |i: usize| -> Option<[f64; 4]> {
            let at = first + i * nv..first + (i + 1) * nv;
            let cvs: Vec<[f64; 4]> =
                s.control_vertices.get(at.clone())?.iter().zip(s.weights.get(at)?).map(|(p, &w)| [p[0] * w, p[1] * w, p[2] * w, w]).collect();
            crate::validate::nurbs_eval(ov, v_knots, &cvs, &ones, v)
        };
        let rows: Vec<[f64; 4]> = (0..nu).map(row).collect::<Option<_>>()?;
        let [x, y, z, w] = crate::validate::nurbs_eval(ou, u_knots, &rows, &vec![1.0; nu], u)?;
        Some(Vec3::new(x / w, y / w, z / w))
    }

    /// The k-th NURBS surface, of face `f`, as a torus if it is a circle's arc
    /// turned round an axis, the way `push_nurbs_torus` writes one: u round the
    /// axis and v round the tube. Also the range of the face in its (u, v).
    fn torus_net(&self, k: usize, f: usize) -> Option<(Surface, [V2; 2])> {
        let [lo, hi] = *self.b.face_range.get(2 * f..2 * f + 2)? else { return None };
        let at = |i: f64, j: f64| self.net_point(k, lo[0] + (hi[0] - lo[0]) * i, lo[1] + (hi[1] - lo[1]) * j);
        // The centre of the circle through three points, and its axis.
        let circle = |p: [Vec3; 3]| -> Option<(Vec3, Vec3)> {
            let (a, b) = (p[1] - p[0], p[2] - p[0]);
            let n = a.cross(b);
            let l2 = n.dot(n);
            (l2.sqrt() > 1e-9 * a.dot(a).max(b.dot(b))).then(|| (p[0] + (n.cross(a) * b.dot(b) + b.cross(n) * a.dot(a)) * (0.5 / l2), n.normalize()))
        };
        const THIRD: f64 = 1.0 / 3.0;
        let start = at(0.0, 0.0)?;
        let (middle, axis) = circle([start, at(THIRD, 0.0)?, at(2.0 * THIRD, 0.0)?])?;
        let (center, across) = circle([start, at(0.0, 0.5)?, at(0.0, 1.0)?])?;
        let ref_dir = (start - middle).normalize();
        // v runs from outwards to upwards.
        if across.dot(ref_dir.cross(axis)) < 1.0 - 1e-6 {
            return None;
        }
        let origin = middle + axis * (center - middle).dot(axis);
        let s = Surface::Torus {
            origin,
            axis,
            ref_dir,
            major_radius: (center - origin).dot(ref_dir),
            minor_radius: (start - center).length(),
        };
        // All of it, with both angles always growing.
        const STEPS: usize = 12;
        let size = (start - center).length().max((start - middle).length()).min(1e3 * (at(0.0, 1.0)? - start).length());
        let step = |from: f64, to: f64| (to - from) - ((to - from) / TAU).round() * TAU;
        let (mut range, mut last) = ([[0.0, s.uv_of(start)[1]]; 2], [[0.0, s.uv_of(start)[1]]; 2]);
        for i in 0..=STEPS {
            for j in 0..=STEPS {
                let p = at(i as f64 / STEPS as f64, j as f64 / STEPS as f64)?;
                if s.distance(p) > 1e-9 * size.max(1.0) {
                    return None;
                }
                let uv = s.uv_of(p);
                for (side, kept, moving) in [(0, j, i), (1, i, j)] {
                    if kept == 0 && moving > 0 {
                        let by = step(last[side][side], uv[side]);
                        if by <= 0.0 {
                            return None;
                        }
                        range[1][side] += by;
                        last[side] = uv;
                    }
                }
            }
        }
        Some((s, range))
    }

    /// The plane of the k-th NURBS surface if it is flat, facing either way.
    fn flat_net(&self, k: usize) -> Option<Surface> {
        let net: Vec<Vec3> = self.net(k)?.iter().map(vec3).collect();
        let origin = *net.first()?;
        let longest = |v: &mut dyn Iterator<Item = Vec3>| v.max_by(|a, b| a.length().total_cmp(&b.length()));
        let along = longest(&mut net.iter().map(|&p| p - origin))?;
        let normal = longest(&mut net.iter().map(|&p| along.cross(p - origin)))?;
        if normal.length() <= 1e-9 * along.dot(along) {
            return None;
        }
        let normal = normal.normalize();
        let flat = net.iter().all(|&p| (p - origin).dot(normal).abs() <= mini_brep::GEOMETRY_TOLERANCE);
        flat.then_some(Surface::Plane { origin, normal })
    }

    /// The plane of a flat NURBS face (the k-th NURBS surface), facing the way
    /// its outer loop runs round. The whole control net must lie in the plane:
    /// a dome can have a flat rim.
    fn plane_through(&self, out: &Brep, lp: &Loop, f: usize, k: usize) -> Result<Surface, ImportError> {
        let mut p = Vec::new();
        for ce in &lp.coedges {
            let (t0, t1) = out.edge_range(ce.edge);
            p.extend((0..8).map(|i| {
                let s = i as f64 / 8.0;
                out.edges[ce.edge.0].curve.point_at(t0 + (t1 - t0) * if ce.forward { s } else { 1.0 - s })
            }));
        }
        let zero = Vec3::new(0.0, 0.0, 0.0);
        let area = (0..p.len()).fold(zero, |n, i| n + (p[i] - p[0]).cross(p[(i + 1) % p.len()] - p[0]));
        if area.length() <= mini_brep::TOLERANCE {
            // Such as a sphere closed along one seam.
            return Err(ImportError::Unsupported(format!("face {f} is a NURBS surface whose outline encloses no flat area")));
        }
        let normal = area.normalize();
        let net = self.net(k).ok_or_else(|| ImportError::Invalid(format!("face {f} has no control points")))?;
        if net.iter().any(|q| (vec3(q) - p[0]).dot(normal).abs() > mini_brep::GEOMETRY_TOLERANCE) {
            return Err(ImportError::Unsupported(format!("face {f} is a NURBS surface that is not flat")));
        }
        Ok(Surface::Plane { origin: p[0], normal })
    }
}

/// Points evenly along the k-th NURBS curve over `range`, both ends included.
fn nurbs_points(c: &NurbsCurves3d, k: usize, range: (f64, f64), pieces: usize) -> Option<Vec<Vec3>> {
    let (order, n) = (*c.order.get(k)? as usize, *c.vertex_count.get(k)? as usize);
    let cv0: usize = c.vertex_count[..k].iter().map(|&n| n as usize).sum();
    let knot0: usize = cv0 + c.order[..k].iter().map(|&o| o as usize).sum::<usize>();
    let (cvs, weights, knots) = (c.control_vertices.get(cv0..cv0 + n)?, c.weights.get(cv0..cv0 + n)?, c.knots.get(knot0..knot0 + n + order)?);
    let at = |i: usize| range.0 + (range.1 - range.0) * i as f64 / pieces as f64;
    (0..=pieces).map(|i| crate::validate::nurbs_eval(order, knots, cvs, weights, at(i)).map(|p| vec3(&p))).collect()
}

/// The k-th NURBS curve over `range` as a circle running the same way, and the
/// angle it turns through; None if it is not a circle, give or take `tol` times
/// the coordinates' size (but at least 1). SMLib writes all its
/// circles as rational NURBS curves.
fn nurbs_circle(c: &NurbsCurves3d, k: usize, range: (f64, f64), tol: f64) -> Option<(Curve, f64)> {
    const STEPS: usize = 48;
    let p = nurbs_points(c, k, range, STEPS)?;
    // The circle through three points a third of the way apart.
    let (a, b) = (p[STEPS / 3] - p[0], p[2 * STEPS / 3] - p[0]);
    let normal = a.cross(b);
    let l2 = normal.dot(normal);
    if l2.sqrt() <= 1e-9 * a.dot(a).max(b.dot(b)) {
        return None; // straight
    }
    let center = p[0] + (normal.cross(a) * b.dot(b) + b.cross(normal) * a.dot(a)) * (0.5 / l2);
    let (axis, radius) = (normal.normalize(), (p[0] - center).length());
    let curve = Curve::Circle { center, axis, ref_dir: (p[0] - center).normalize(), radius };
    // The curve's own size, not the circle's: a nearly straight curve fits a
    // circle of any huge radius closely.
    let size = p.iter().map(|q| q.length()).fold(1.0, f64::max);
    if p.iter().any(|&q| curve.distance(q) > tol * size) {
        return None;
    }
    // Sum signed steps, so a curve that doubles back does not pass.
    let steps: Vec<f64> = p.windows(2).map(|w| (w[0] - center).cross(w[1] - center).dot(axis).atan2((w[0] - center).dot(w[1] - center))).collect();
    steps.iter().all(|&s| s > 0.0).then(|| (curve, steps.iter().sum()))
}

/// The (u, v) rectangle of a curved face that runs round to a cone's tip or a
/// sphere's pole from a single circle. Every u is the same point there, so the
/// loop does not show how far round the face goes, but the circle does.
fn rect_to_tip(out: &Brep, surface: &Surface, sense: bool, outer: &Loop) -> Option<[V2; 2]> {
    let face = mini_brep::Face { surface: surface.clone(), sense, outer: outer.clone(), holes: vec![], uv_rect: None };
    let loops = out.face_uv_loops(&face);
    let [a, b, c] = &loops.first()?[..] else { return None };
    let at_tip = |v: f64| surface.profile(v).0.abs() <= mini_brep::GEOMETRY_TOLERANCE;
    let sides: Vec<(V2, V2)> = [a, b, c].iter().map(|c| (c.start(), c.end())).collect();
    if ![a, b, c].iter().all(|c| matches!(c, UvCurve::Line { .. })) {
        return None;
    }
    let tip = sides.iter().map(|s| s.0[1]).find(|&v| at_tip(v))?;
    let mut parallels = sides.iter().filter(|(a, b)| a[1] == b[1] && a[0] != b[0]);
    let (&(a, b), None) = (parallels.next()?, parallels.next()) else { return None };
    Some([[a[0].min(b[0]), a[1].min(tip)], [a[0].max(b[0]), a[1].max(tip)]])
}

/// The k-th plane, cylinder, cone, sphere or torus; None for other kinds or
/// missing data. mini_brep uses the schema's parameterisations, so values are
/// copied, but for two things SMLib does: a cone of angle 0 is a cylinder, and
/// a cone of negative angle is turned over (S(u, v) becomes S(−u, −v), with
/// the same normal), as BA_515 wants a positive one.
fn analytic_surface(b: &BrepArray, kind: &SurfaceType, k: usize) -> Option<Surface> {
    let at = |v: &[V3]| v.get(k).map(vec3);
    let unit = |v: &[V3]| at(v).map(Vec3::normalize);
    Some(match kind {
        SurfaceType::Plane => Surface::Plane { origin: at(&b.planes.origin)?, normal: unit(&b.planes.axis)? },
        SurfaceType::Cylinder => {
            let c = &b.cylinders;
            Surface::Cylinder { origin: at(&c.origin)?, axis: unit(&c.axis)?, ref_dir: unit(&c.ref_direction)?, radius: *c.radius.get(k)? }
        }
        SurfaceType::Cone => {
            let c = &b.cones;
            let (origin, axis, ref_dir) = (at(&c.origin)?, unit(&c.axis)?, unit(&c.ref_direction)?);
            let (radius, semi_angle) = (*c.radius.get(k)?, *c.semi_angle.get(k)?);
            if semi_angle.abs() < 1e-12 {
                Surface::Cylinder { origin, axis, ref_dir, radius }
            } else {
                Surface::Cone { origin, axis: axis * semi_angle.signum(), ref_dir, radius, semi_angle: semi_angle.abs() }
            }
        }
        SurfaceType::Sphere => {
            let c = &b.spheres;
            Surface::Sphere { center: at(&c.center)?, axis: unit(&c.axis)?, ref_dir: unit(&c.ref_direction)?, radius: *c.radius.get(k)? }
        }
        SurfaceType::Torus => {
            let c = &b.tori;
            Surface::Torus {
                origin: at(&c.origin)?,
                axis: unit(&c.axis)?,
                ref_dir: unit(&c.ref_direction)?,
                major_radius: *c.major_radius.get(k)?,
                minor_radius: *c.minor_radius.get(k)?,
            }
        }
        _ => return None,
    })
}

/// Convert one Brep of a BrepArray into a `mini_brep` solid.
///
/// Supported: a single solid region, hollows included, whose faces are exact
/// planes, cylinders, cones, spheres and tori, or flat NURBS patches (as SMLib
/// writes boxes). Edges are lines, circles, ellipses, or NURBS curves; one of
/// another shape must run where the surfaces of its two faces cross. A curved
/// face that goes round its axis must have a seam. Other NURBS geometry and
/// non-manifold models are rejected.
pub fn to_mini_brep(b: &BrepArray, brep: usize) -> Result<Brep, ImportError> {
    let spans = b.spans();
    let span = spans.get(brep).ok_or(ImportError::NoSuchBrep(brep))?;
    let solids: Vec<usize> = span.regions.clone().filter(|&r| b.region_type.get(r) == Some(&RegionType::Solid)).collect();
    if solids.len() != 1 {
        return Err(ImportError::Unsupported(format!("{} solid regions (exactly 1 supported)", solids.len())));
    }
    // Locate the solid region's shells (the outer one, then any hollows) and
    // their faceuses.
    let shell = span.shells.start + b.region_shell_count[span.regions.start..solids[0]].iter().map(|&c| c as usize).sum::<usize>();
    let shells = shell..shell + b.region_shell_count[solids[0]] as usize;
    let mut fu = span.faceuses.start + b.shell_faceuse_count[span.shells.start..shell].iter().map(|&c| c as usize).sum::<usize>();

    // Loop and edgeuse offsets per face.
    let mut loop_start = vec![0usize; b.face_loop_count.len() + 1];
    for (f, &c) in b.face_loop_count.iter().enumerate() {
        loop_start[f + 1] = loop_start[f] + c as usize;
    }
    let mut eu_start = vec![0usize; b.loop_edgeuse_count.len() + 1];
    for (l, &c) in b.loop_edgeuse_count.iter().enumerate() {
        eu_start[l + 1] = eu_start[l] + c as usize;
    }
    let mut out = Brep::new();
    let surfaces = b.face_surface_slots();
    let mut faces_of_edge: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for f in 0..b.face_loop_count.len() {
        for &e in b.edgeuse_edge_index.get(eu_start[loop_start[f]]..eu_start[loop_start[f + 1]]).unwrap_or_default() {
            faces_of_edge.entry(e as usize).or_default().push(f);
        }
    }
    let mut entities =
        Entities { b, curves: b.edge_curve_slots(), surfaces: surfaces.clone(), faces_of_edge, vertices: BTreeMap::new(), edges: BTreeMap::new() };
    for shell in shells {
        let mut faces = Vec::new();
        for _ in 0..b.shell_faceuse_count[shell] {
            let f = *b.faceuse_face_index.get(fu).ok_or_else(|| ImportError::Invalid(format!("faceuse {fu} missing")))? as usize;
            let side = b.faceuse_orientation.get(fu).cloned().unwrap_or(Orientation::Same);
            fu += 1;
            // The solid sees a face from inside, so from its `opposite` side
            // when the surface normal points out.
            let sense = side == Orientation::Opposite;
            let mut loops = Vec::new();
            for l in loop_start[f]..loop_start[f + 1] {
                let mut coedges = Vec::new();
                for eu in eu_start[l]..eu_start[l + 1] {
                    let edge = entities.edge(&mut out, b.edgeuse_edge_index[eu] as usize)?;
                    coedges.push(CoEdge { edge, forward: b.edgeuse_orientation[eu] != Orientation::Opposite });
                }
                if coedges.is_empty() {
                    return Err(ImportError::Unsupported(format!("face {f} has a loop that is a single point")));
                }
                // Stored loops run round the surface normal, ours round the
                // outward normal.
                if !sense {
                    coedges.reverse();
                    coedges.iter_mut().for_each(|ce| ce.forward = !ce.forward);
                }
                loops.push(Loop { coedges });
            }
            if loops.is_empty() {
                return Err(ImportError::Invalid(format!("face {f} has no loops")));
            }
            let outer = loops.remove(0);
            let mut nurbs_range = None;
            let (surface, sense) = match surfaces.get(f) {
                Some((SurfaceType::Nurbs, k)) => match entities.torus_net(*k, f) {
                    Some((torus, range)) => {
                        nurbs_range = Some(range);
                        (torus, sense)
                    }
                    None => (entities.plane_through(&out, &outer, f, *k)?, true),
                },
                Some((kind, k)) => (
                    analytic_surface(b, kind, *k).ok_or_else(|| ImportError::Unsupported(format!("face {f} has surface {kind:?}")))?,
                    sense,
                ),
                None => return Err(ImportError::Invalid(format!("face {f} has no surface"))),
            };
            let rect = match (b.face_trim_type.get(f), b.face_range.get(2 * f..2 * f + 2)) {
                _ if matches!(surface, Surface::Plane { .. }) || !loops.is_empty() => None,
                (Some(TrimType::Rectangular), _) if nurbs_range.is_some() => nurbs_range,
                (Some(TrimType::Rectangular), Some(r)) => {
                    let turned_over = surfaces.get(f).is_some_and(|(t, k)| *t == SurfaceType::Cone && b.cones.semi_angle[*k] < 0.0);
                    Some(if turned_over { [[TAU - r[1][0], -r[1][1]], [TAU - r[0][0], -r[0][1]]] } else { [r[0], r[1]] })
                }
                _ => rect_to_tip(&out, &surface, sense, &outer),
            };
            faces.push(match rect {
                Some(rect) => out.add_rect_face(surface, sense, outer, rect),
                None => out.add_face(surface, sense, outer, loops),
            });
        }
        out.add_shell(faces);
    }
    out.validate().map_err(|e| ImportError::Invalid(format!("{e:?}")))?;
    if out.volume() <= 0.0 {
        return Err(ImportError::Invalid("faces are oriented inward (negative volume)".into()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::{is_valid, validate};
    use mini_brep::BooleanOp;

    fn hexagon_prism() -> Brep {
        let pts: Vec<Vec3> = (0..6)
            .map(|k| {
                let a = std::f64::consts::TAU * k as f64 / 6.0;
                Vec3::new(5.0 * a.cos(), 5.0 * a.sin(), 0.0)
            })
            .collect();
        Brep::extrude_polygon(&pts, 3.0)
    }

    #[test]
    fn exported_box_has_expected_topology() {
        let solid = Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 2.0, 3.0, 4.0);
        let b = from_mini_brep(&solid, "Box", &ExportOptions::default());
        assert_eq!(b.faceuse_face_index.len(), 12);
        assert_eq!(b.edgeuse_edge_index.len(), 24);
        assert_eq!(b.edge_curve_type.len(), 12);
        // Every edge has one same and one opposite use, linked to each other.
        for eu in 0..24 {
            let mate = b.edgeuse_next_radial[eu] as usize;
            assert_eq!(b.edgeuse_next_radial[mate] as usize, eu);
            assert_eq!(b.edgeuse_edge_index[mate], b.edgeuse_edge_index[eu]);
            assert_ne!(b.edgeuse_orientation[mate], b.edgeuse_orientation[eu]);
        }
    }

    #[test]
    fn exports_pass_validation_after_writing_and_reading() {
        for (name, solid) in [
            ("Box", Brep::make_box(Vec3::new(1.0, -2.0, 0.5), 2.0, 3.0, 4.0)),
            ("Hex", hexagon_prism()),
        ] {
            let text = from_mini_brep(&solid, name, &ExportOptions::default()).to_usda();
            let back = BrepArray::read_all(&text).unwrap().remove(0);
            let issues = validate(&back);
            assert!(is_valid(&issues) && issues.is_empty(), "{name}: {issues:#?}");
        }
    }

    #[test]
    fn solid_with_through_hole_exports_validates_and_imports() {
        let sq = |h: f64| -> Vec<Vec3> {
            [(-h, -h), (h, -h), (h, h), (-h, h)].iter().map(|&(x, y)| Vec3::new(x, y, 0.0)).collect()
        };
        let solid = Brep::extrude_profile(&sq(2.0), &[&sq(1.0)], 1.0);
        let text = from_mini_brep(&solid, "Ring", &ExportOptions::default()).to_usda();
        let b = BrepArray::read_all(&text).unwrap().remove(0);
        let issues = validate(&b);
        assert!(issues.is_empty(), "{issues:#?}");
        assert_eq!(b.face_loop_count.iter().filter(|&&c| c == 2).count(), 2, "both caps carry a hole loop");
        let back = to_mini_brep(&b, 0).unwrap();
        assert_eq!(back.genus(), Some(1));
        assert!((back.volume() - 12.0).abs() < 1e-9);
        assert_eq!(back.counts(), solid.counts());
    }

    fn written_and_read_back(solid: &Brep, name: &str) -> BrepArray {
        let text = from_mini_brep(solid, name, &ExportOptions::default()).to_usda();
        BrepArray::read_all(&text).unwrap().remove(0)
    }

    #[test]
    fn cylinder_exports_like_nvidia_closed_surfaces() {
        let b = written_and_read_back(&Brep::make_cylinder(Vec3::new(1.0, 2.0, 0.0), 2.0, 3.0), "Cyl");
        let issues = validate(&b);
        assert!(issues.is_empty(), "{issues:#?}");
        assert_eq!(b.face_surface_type.iter().filter(|t| **t == SurfaceType::Cylinder).count(), 1);
        // Both circles are closed edges: one vertex at each end, a full turn of range.
        let circles: Vec<usize> = (0..b.edge_curve_type.len()).filter(|&e| b.edge_curve_type[e] == CurveType::Circle).collect();
        assert_eq!(circles.len(), 2);
        for &e in &circles {
            let [s, t] = b.edge_vertex_indices[e];
            assert_eq!(s, t);
            assert!((b.edge_range[2 * e + 1] - b.edge_range[2 * e] - TAU).abs() < 1e-12);
        }
        // The seam is used twice by the cylinder face (face 2), once each way.
        let seam = (0..b.edge_curve_type.len()).find(|&e| b.edge_curve_type[e] == CurveType::Line).unwrap();
        let seam_uses: Vec<usize> = (0..b.edgeuse_edge_index.len()).filter(|&u| b.edgeuse_edge_index[u] as usize == seam).collect();
        assert_eq!(seam_uses.len(), 2);
        assert_ne!(b.edgeuse_orientation[seam_uses[0]], b.edgeuse_orientation[seam_uses[1]]);
        // The extent reaches round the circles, not just to their vertices.
        assert!(b.extent[0][1] < 0.0 + 1e-6 && b.extent[1][1] > 4.0 - 1e-6, "{:?}", b.extent);
    }

    #[test]
    fn hole_wall_is_seen_from_its_opposite_side() {
        let hole = mini_brep::Ring::Circle { center: Vec3::new(0.0, 0.0, 0.0), radius: 1.0 };
        let sq = [(-2.0, -2.0), (2.0, -2.0), (2.0, 2.0), (-2.0, 2.0)].map(|(x, y)| Vec3::new(x, y, 0.0));
        let solid = Brep::extrude(&mini_brep::Profile { outer: mini_brep::Ring::Polygon(sq.to_vec()), holes: vec![hole] }, 1.0);
        let b = written_and_read_back(&solid, "Plate");
        let issues = validate(&b);
        assert!(issues.is_empty(), "{issues:#?}");
        // Faceuses 0..7 belong to the void shell; face 6 is the hole's wall.
        assert_eq!(b.faceuse_orientation[6], Orientation::Opposite);
        assert_eq!(b.faceuse_orientation[7 + 6], Orientation::Same);
        assert_eq!(b.face_loop_count.iter().filter(|&&c| c == 2).count(), 2, "both caps carry the hole");
    }

    fn cube(x: f64, size: f64) -> Brep {
        Brep::make_box(Vec3::new(x, x, x), size, size, size)
    }

    #[test]
    fn a_hollow_is_a_void_region_as_in_nvidias_sample() {
        let solid = cube(0.0, 4.0).boolean(&cube(1.0, 2.0), BooleanOp::Difference).unwrap();
        let b = written_and_read_back(&solid, "Hollow");
        assert!(validate(&b).is_empty(), "{:#?}", validate(&b));
        // The same layout as cubeWithVoid.usda.
        assert_eq!(b.region_count, [3]);
        assert_eq!(b.region_type, [RegionType::Void, RegionType::Solid, RegionType::Void]);
        assert_eq!(b.region_shell_count, [1, 2, 1]);
        assert_eq!(b.shell_faceuse_count, [6, 6, 6, 6]);
        // And back again, hollow included.
        let back = to_mini_brep(&b, 0).unwrap();
        assert_eq!((back.counts(), back.piece_counts()), (solid.counts(), (1, 1)));
        assert!((back.volume() - 56.0).abs() < 1e-9);
    }

    #[test]
    fn separate_pieces_are_separate_breps() {
        // A hollow box, and a box apart from it.
        let hollow = cube(0.0, 4.0).boolean(&cube(1.0, 2.0), BooleanOp::Difference).unwrap();
        let solid = hollow.boolean(&cube(5.0, 1.0), BooleanOp::Union).unwrap();
        let b = written_and_read_back(&solid, "Two");
        assert!(validate(&b).is_empty(), "{:#?}", validate(&b));
        assert_eq!(b.brep_count(), 2);
        assert_eq!((b.extent.len(), b.intersect_tol_3d.len()), (4, 2));
        let mut volumes: Vec<f64> = (0..2).map(|i| to_mini_brep(&b, i).unwrap().volume()).collect();
        volumes.sort_by(f64::total_cmp);
        assert!((volumes[0] - 1.0).abs() < 1e-9 && (volumes[1] - 56.0).abs() < 1e-9, "{volumes:?}");
    }

    #[test]
    fn curved_solids_survive_a_round_trip() {
        let origin = Vec3::new(1.0, -2.0, 0.5);
        let circle = |x: f64, radius| mini_brep::Ring::Circle { center: Vec3::new(x, 0.0, 0.0), radius };
        let turned = [[1.0, 0.0], [3.0, 0.0], [3.0, 2.0], [1.5, 2.5], [1.0, 1.0]];
        for (name, solid) in [
            ("cylinder", Brep::make_cylinder(origin, 2.0, 3.0)),
            ("pipe", Brep::extrude(&mini_brep::Profile { outer: circle(0.0, 3.0), holes: vec![circle(0.5, 1.0)] }, 2.0)),
            ("sphere", Brep::make_sphere(origin, 2.0)),
            ("torus", Brep::make_torus(origin, 5.0, 1.0)),
            ("cone", Brep::revolve(&[[0.0, 0.0], [3.0, 0.0], [0.0, 4.0]])),
            ("turned", Brep::revolve(&turned)),
            ("part turn", Brep::revolve_part(&turned, 4.0)),
            ("elbow", Brep::make_torus_part(origin, 5.0, 1.0, 2.0)),
        ] {
            let back = to_mini_brep(&written_and_read_back(&solid, "S"), 0).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(back.counts(), solid.counts(), "{name}");
            assert!((back.volume() - solid.volume()).abs() < 1e-9 * solid.volume(), "{name}: {} vs {}", back.volume(), solid.volume());
            assert!((back.surface_area() - solid.surface_area()).abs() < 1e-9 * solid.surface_area(), "{name}");
            let issues = validate(&written_and_read_back(&back, "S"));
            assert!(issues.is_empty(), "{name}: {issues:#?}");
        }
    }

    /// Solids with ellipses, with curves that need a cubic, with seams that
    /// stop at holes, and with poles.
    fn crossing_solids() -> Vec<(&'static str, Brep)> {
        let o = Vec3::new(0.0, 0.0, 0.0);
        let (x, y) = (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        let rod = |radius: f64| Brep::make_cylinder(Vec3::new(0.0, 0.0, -5.0), radius, 10.0);
        let across = |radius: f64| rod(radius).rotated(o, y, FRAC_PI_2);
        let ball = Brep::make_sphere(o, 3.0);
        let cone = Brep::revolve(&[[0.0, 0.0], [4.0, 0.0], [0.0, 6.0]]);
        let (union, minus, both) = (BooleanOp::Union, BooleanOp::Difference, BooleanOp::Intersection);
        let cut = |a: &Brep, b: &Brep, op| a.boolean(b, op).unwrap();
        vec![
            ("slanted rod", cut(&rod(2.0), &Brep::make_box(Vec3::new(-9.0, -9.0, 0.0), 18.0, 18.0, 18.0).rotated(o, x, 0.6), minus)),
            ("slanted hole", cut(&Brep::make_box(Vec3::new(-4.0, -4.0, -1.0), 8.0, 8.0, 2.0), &rod(1.0).rotated(o, x, 0.5), minus)),
            ("tee", cut(&rod(2.0), &across(1.0), union)),
            ("cross-drilled rod", cut(&rod(2.0), &across(1.0), minus)),
            ("equal pipes", cut(&rod(2.0), &across(2.0), union)),
            ("two rods' middle", cut(&rod(2.0), &across(2.0), both)),
            ("off-centre drilled ball", cut(&ball, &Brep::make_cylinder(Vec3::new(1.0, 0.5, -5.0), 1.0, 10.0), minus)),
            ("ball corner", cut(&ball, &Brep::make_box(Vec3::new(0.5, 0.25, 0.75), 9.0, 9.0, 9.0), both)),
            ("drilled cone", cut(&cone, &across(1.0).rotated(Vec3::new(0.0, 0.0, 0.5), x, 0.2), minus)),
            ("cone cut beside its axis", cut(&cone, &Brep::make_box(Vec3::new(1.0, -9.0, -9.0), 18.0, 18.0, 18.0), minus)),
            ("drilled ring", cut(&Brep::make_torus(o, 5.0, 1.0), &Brep::make_cylinder(Vec3::new(4.8, 0.0, -5.0), 0.5, 10.0), minus)),
            ("ring cut at a slant", cut(&Brep::make_torus(o, 5.0, 1.0), &Brep::make_box(Vec3::new(-9.0, -9.0, 0.0), 18.0, 18.0, 18.0).rotated(o, x, 1.0), minus)),
        ]
    }

    #[test]
    fn crossing_solids_survive_a_round_trip() {
        for (name, solid) in crossing_solids() {
            let b = written_and_read_back(&solid, "S");
            let issues = validate(&b);
            assert!(issues.is_empty(), "{name}: {issues:#?}");
            let back = to_mini_brep(&b, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(back.counts(), solid.counts(), "{name}");
            for (f, (kind, _)) in b.face_surface_slots().iter().enumerate().filter(|x| x.1.0 != SurfaceType::Plane) {
                let (lo, hi) = (b.face_range[2 * f], b.face_range[2 * f + 1]);
                assert!(hi[0] - lo[0] <= TAU, "{name}: face {f}, a {kind:?}, goes round more than once");
            }
            let near = |a: f64, b: f64| (a - b).abs() < 1e-9 * b;
            assert!(near(back.volume(), solid.volume()), "{name}: {} vs {}", back.volume(), solid.volume());
            assert!(near(back.surface_area(), solid.surface_area()), "{name}: {} vs {}", back.surface_area(), solid.surface_area());
        }
    }

    #[test]
    fn cubics_follow_their_curves_closely() {
        for (name, solid) in crossing_solids() {
            let b = from_mini_brep(&solid, "S", &ExportOptions::default());
            for (e, (kind, k)) in b.edge_curve_slots().into_iter().enumerate().filter(|x| x.1.0 == CurveType::Nurbs) {
                let curve = &solid.edges[e].curve;
                let points = nurbs_points(&b.edge_nurbs, k, (b.edge_range[2 * e], b.edge_range[2 * e + 1]), 997).unwrap();
                let length: f64 = points.windows(2).map(|w| (w[1] - w[0]).length()).sum();
                let off = points.iter().map(|&p| curve.distance(p)).fold(0.0, f64::max);
                assert!(off < 2e-8 * length, "{name} edge {e} ({kind:?}): {off}");
                assert!((length - b.edge_range[2 * e + 1]).abs() < 1e-4 * length, "{name}: the parameter is the length");
            }
        }
    }

    #[test]
    fn faces_all_the_way_round_start_at_their_seam() {
        // A ball with a hole up from below, off its axis: the face goes all the
        // way round, from the top pole down to the hole.
        let o = Vec3::new(0.0, 0.0, 0.0);
        let ball = Brep::make_sphere(o, 2.0);
        let hole = Brep::make_cylinder(Vec3::new(0.1, 0.0, -5.0), 0.5, 4.0);
        let cap = ball.boolean(&Brep::make_box(Vec3::new(-3.0, -3.0, 1.0), 6.0, 6.0, 6.0), BooleanOp::Intersection).unwrap();
        let mut solids = crossing_solids();
        solids.push(("drilled from below", ball.boolean(&hole, BooleanOp::Difference).unwrap()));
        solids.push(("cap", cap));
        for (name, solid) in solids {
            let b = written_and_read_back(&solid, "S");
            for (f, (kind, _)) in b.face_surface_slots().iter().enumerate().filter(|x| x.1.0 != SurfaceType::Plane) {
                let (lo, hi) = (b.face_range[2 * f], b.face_range[2 * f + 1]);
                if hi[0] - lo[0] > TAU - 1e-9 {
                    assert_eq!((lo[0], hi[0]), (0.0, TAU), "{name}: face {f}");
                    let whole = (lo[1], hi[1]) == (-FRAC_PI_2, FRAC_PI_2);
                    assert!(*kind != SurfaceType::Sphere || whole || b.face_trim_type[f] == TrimType::Rectangular, "{name}: face {f}");
                }
            }
            let back = to_mini_brep(&b, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!((back.volume() / solid.volume() - 1.0).abs() < 1e-9, "{name}");
        }
    }

    #[test]
    fn a_short_curve_is_not_taken_for_a_circle() {
        // The box leaves a short stretch of the edge where the rods cross.
        let o = Vec3::new(0.0, 0.0, 0.0);
        let rod = |r: f64| Brep::make_cylinder(Vec3::new(0.0, 0.0, -5.0), r, 10.0);
        let tee = rod(2.0).boolean(&rod(1.0).rotated(o, Vec3::new(0.0, 1.0, 0.0), FRAC_PI_2), BooleanOp::Union).unwrap();
        let bit = tee.boolean(&Brep::make_box(Vec3::new(1.5, 0.55, 0.5), 1.0, 0.05, 1.0), BooleanOp::Intersection).unwrap();
        let back = to_mini_brep(&from_mini_brep(&bit, "S", &ExportOptions::default()), 0).unwrap();
        let traced = |s: &Brep| s.edges.iter().filter(|e| matches!(e.curve, Curve::Traced(_))).count();
        assert!(traced(&bit) == 1 && traced(&back) == 1, "{} {}", traced(&bit), traced(&back));
        assert!((back.volume() / bit.volume() - 1.0).abs() < 1e-9);

        // A cone cut beside its axis: far down, the hyperbola is all but
        // straight, like a circle of a huge radius.
        let cone = Brep::revolve(&[[0.0, 0.0], [40.0, 0.0], [0.0, 60.0]]);
        let cut = cone.boolean(&Brep::make_box(Vec3::new(0.05, -90.0, -90.0), 180.0, 180.0, 180.0), BooleanOp::Difference).unwrap();
        let foot = cut.boolean(&Brep::make_box(Vec3::new(-90.0, 5.0, 1.0), 180.0, 90.0, 8.0), BooleanOp::Intersection).unwrap();
        let back = to_mini_brep(&from_mini_brep(&foot, "S", &ExportOptions::default()), 0).unwrap();
        assert_eq!((traced(&foot), traced(&back)), (2, 2));
        assert!((back.volume() / foot.volume() - 1.0).abs() < 1e-9, "{} {}", back.volume(), foot.volume());
    }

    #[test]
    fn import_refuses_a_nurbs_edge_away_from_both_faces() {
        let (_, tee) = crossing_solids().swap_remove(2);
        let mut b = from_mini_brep(&tee, "S", &ExportOptions::default());
        let middle = b.edge_nurbs.vertex_count[0] as usize / 2;
        b.edge_nurbs.control_vertices[middle][2] += 0.01;
        assert!(matches!(to_mini_brep(&b, 0), Err(ImportError::Invalid(e)) if e.contains("away from where its faces cross")));
    }

    #[test]
    fn faces_and_arcs_across_a_seam_keep_their_angles_within_a_turn() {
        // The notch's wall and its arcs cross the rod's seam at u = 0, and
        // the rod itself keeps the rest of its turn.
        let rod = Brep::make_cylinder(Vec3::new(0.0, 4.0, -1.0), 2.0, 6.0);
        let block = Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 10.0, 8.0, 4.0);
        for op in [BooleanOp::Difference, BooleanOp::Union] {
            let mut b = written_and_read_back(&block.boolean(&rod, op).unwrap(), "S");
            let issues = validate(&b);
            assert!(issues.is_empty(), "{op:?}: {issues:#?}");
            // The same arc two turns further on is refused, as NVIDIA does.
            let e = b.edge_curve_type.iter().position(|t| *t == CurveType::Circle).unwrap();
            b.edge_range[2 * e] += 2.0 * TAU;
            b.edge_range[2 * e + 1] += 2.0 * TAU;
            let f = b.face_surface_type.iter().position(|t| *t == SurfaceType::Cylinder).unwrap();
            b.face_range[2 * f + 1][0] += TAU;
            let codes: Vec<&str> = validate(&b).iter().map(|i| i.code).collect();
            assert!(codes.contains(&"BA_630") && codes.contains(&"BA_562"), "{codes:?}");
        }
    }

    #[test]
    fn import_turns_over_cones_with_a_negative_angle() {
        let solid = Brep::revolve_part(&[[0.0, 0.0], [3.0, 0.0], [1.0, 4.0], [0.0, 4.0]], 1.0);
        let mut b = written_and_read_back(&solid, "S");
        let f = b.face_surface_type.iter().position(|t| *t == SurfaceType::Cone).unwrap();
        assert_eq!(b.face_trim_type[f], TrimType::Rectangular);
        // The same cone and patch, described the other way up.
        b.cones.semi_angle[0] *= -1.0;
        b.cones.axis[0] = b.cones.axis[0].map(|x| -x);
        let [lo, hi] = [b.face_range[2 * f], b.face_range[2 * f + 1]];
        b.face_range[2 * f] = [TAU - hi[0], -hi[1]];
        b.face_range[2 * f + 1] = [TAU - lo[0], -lo[1]];
        let back = to_mini_brep(&b, 0).unwrap();
        assert!((back.volume() - solid.volume()).abs() < 1e-9);
        assert!((back.surface_area() - solid.surface_area()).abs() < 1e-9);
    }

    #[test]
    fn import_refuses_an_arc_that_is_not_the_one_between_its_vertices() {
        let mut b = written_and_read_back(&Brep::make_torus_part(Vec3::new(0.0, 0.0, 0.0), 5.0, 1.0, 1.0), "S");
        let e = (0..b.edge_curve_type.len()).find(|&e| b.edge_vertex_indices[e][0] != b.edge_vertex_indices[e][1]).unwrap();
        b.edge_range[2 * e + 1] += 1.0;
        assert!(matches!(to_mini_brep(&b, 0), Err(ImportError::Unsupported(_))));
    }

    #[test]
    fn part_turns_export_and_validate() {
        for (name, solid) in [
            ("ConeWedge", Brep::revolve_part(&[[0.0, 0.0], [3.0, 0.0], [0.0, 4.0]], 1.0)),
            ("TubePart", Brep::revolve_part(&[[1.0, 0.0], [3.0, 0.0], [3.0, 2.0], [1.5, 2.5], [1.0, 1.0]], 4.0)),
            ("Elbow", Brep::make_torus_part(Vec3::new(0.0, 0.0, 0.0), 5.0, 1.0, FRAC_PI_2)),
        ] {
            let issues = validate(&written_and_read_back(&solid, name));
            assert!(issues.is_empty(), "{name}: {issues:#?}");
        }
    }

    #[test]
    fn revolved_shapes_export_cone_sphere_and_torus_faces() {
        for (name, solid, surface) in [
            ("Cone", Brep::revolve(&[[0.0, 0.0], [3.0, 0.0], [0.0, 4.0]]), SurfaceType::Cone),
            ("Sphere", Brep::make_sphere(Vec3::new(1.0, 2.0, 3.0), 2.0), SurfaceType::Sphere),
            ("Torus", Brep::make_torus(Vec3::new(0.0, 0.0, 0.0), 5.0, 1.0), SurfaceType::Torus),
            ("Tube", Brep::revolve(&[[1.0, 0.0], [3.0, 0.0], [3.0, 2.0], [1.5, 2.5], [1.0, 1.0]]), SurfaceType::Cone),
        ] {
            let b = written_and_read_back(&solid, name);
            let issues = validate(&b);
            assert!(issues.is_empty(), "{name}: {issues:#?}");
            assert!(b.face_surface_type.contains(&surface), "{name}");
            // Curved faces are whole (u, v) rectangles, written as SMLib does.
            for (f, t) in b.face_surface_type.iter().enumerate() {
                let expected = if *t == SurfaceType::Plane { TrimType::General } else { TrimType::Rectangular };
                assert_eq!(b.face_trim_type[f], expected, "{name} face {f}");
            }
        }
    }

    /// Corners (x, y, bulge) of a half cross-section.
    fn outline(corners: &[[f64; 3]]) -> Vec<mini_brep::Corner> {
        corners.iter().map(|c| mini_brep::Corner { point: Vec3::new(c[0], c[1], 0.0), bulge: c[2] }).collect()
    }

    #[test]
    fn revolved_arcs_survive_the_round_trip() {
        let quarter = 2f64.sqrt() - 1.0;
        let shapes = [
            ("knob", outline(&[[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 3.0, quarter], [4.0, 9.0, 0.0], [0.0, 9.0, 0.0]])),
            ("barrel", outline(&[[0.0, 0.0, 0.0], [15.0, 0.0, 0.2], [15.0, 30.0, 0.0], [0.0, 30.0, 0.0]])),
            ("hollow barrel", outline(&[[12.0, 0.0, 0.0], [15.0, 0.0, 0.2], [15.0, 30.0, 0.0], [12.0, 30.0, -0.2]])),
            ("neck", outline(&[[3.0, 0.0, 0.0], [8.0, 0.0, -0.4], [8.0, 9.0, 0.0], [3.0, 9.0, 0.0]])),
            ("dome", outline(&[[0.0, 0.0, 0.0], [5.0, 0.0, quarter], [0.0, 5.0, 0.0]])),
        ];
        let drill = Brep::make_cylinder(Vec3::new(0.4, 4.0, -30.0), 1.5, 60.0).rotated(Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), FRAC_PI_2);
        for (name, c) in &shapes {
            let (full, part) = (Brep::revolve_path(c), Brep::revolve_path_part(c, 2.5));
            let drilled = full.boolean(&drill.translated(Vec3::new(0.0, 0.0, 7.0)), BooleanOp::Difference).unwrap();
            let cut_part = part.boolean(&drill.translated(Vec3::new(0.0, 0.0, 7.0)), BooleanOp::Difference).unwrap();
            for (kind, solid) in [("full", full), ("part", part), ("drilled", drilled), ("drilled part", cut_part)] {
                let b = written_and_read_back(&solid, "S");
                let issues = validate(&b);
                assert!(issues.is_empty(), "{name} {kind}: {issues:#?}");
                assert!(b.tori.major_radius.iter().zip(&b.tori.minor_radius).all(|(big, r)| big > r), "{name} {kind}");
                let back = to_mini_brep(&b, 0).unwrap_or_else(|e| panic!("{name} {kind}: {e:?}"));
                assert_eq!(back.counts(), solid.counts(), "{name} {kind}");
                assert!((back.volume() - solid.volume()).abs() < 1e-9 * solid.volume(), "{name} {kind}: {} not {}", back.volume(), solid.volume());
                assert!((back.surface_area() - solid.surface_area()).abs() < 1e-9 * solid.surface_area(), "{name} {kind}");
                // Faces keep their surfaces, and their ranges at the least up
                // to where u starts.
                for (f, g) in solid.faces.iter().zip(&back.faces) {
                    let (Surface::Torus { major_radius: r, .. }, Surface::Torus { major_radius: q, .. }) = (&f.surface, &g.surface) else { continue };
                    assert!((r - q).abs() < 1e-7 * r.abs().max(1.0), "{name} {kind}: {r} became {q}");
                }
            }
        }
        // Barrels, and knobs whose rim is rounder than half their width.
        assert!(needs_nurbs(&Brep::revolve_path(&shapes[1].1).faces[1].surface));
    }

    #[test]
    fn sphere_extent_reaches_its_equator() {
        // The equator is on no edge: only the bounding box knows it is there.
        let b = written_and_read_back(&Brep::make_sphere(Vec3::new(0.0, 0.0, 0.0), 2.0), "S");
        assert!(b.extent[0][1] <= -2.0 && b.extent[1][1] >= 2.0, "{:?}", b.extent);
        assert!(b.extent[1][1] < 2.0 + 1e-4, "and stays tight: {:?}", b.extent);
    }

    #[test]
    fn rational_uv_arcs_lie_on_their_circle() {
        let mut c = NurbsCurves2d::default();
        let arc = UvCurve::Arc { center: [1.0, -1.0], radius: 2.0, x: [1.0, 0.0], y: [0.0, 1.0], t0: 0.3, t1: 0.3 - TAU };
        push_uv_curve(&mut c, &arc, TAU);
        assert_eq!((c.order[0], c.vertex_count[0]), (3, 17), "a full turn in eight arcs");
        for k in 0..=40 {
            let t = TAU * k as f64 / 40.0;
            let p = crate::validate::nurbs_eval(3, &c.knots, &c.control_vertices, &c.weights, t).unwrap();
            let r = ((p[0] - 1.0).powi(2) + (p[1] + 1.0).powi(2)).sqrt();
            assert!((r - 2.0).abs() < 1e-12, "t {t}: radius {r}");
        }
    }

    #[test]
    fn round_trip_preserves_volume_and_area() {
        let p = |x, y| Vec3::new(x, y, 0.0);
        let l_shape = Brep::extrude_polygon(&[p(0.0, 0.0), p(3.0, 0.0), p(3.0, 1.0), p(1.0, 1.0), p(1.0, 3.0), p(0.0, 3.0)], 2.0);
        for solid in [l_shape, hexagon_prism()] {
            let b = from_mini_brep(&solid, "S", &ExportOptions::default());
            let back = to_mini_brep(&b, 0).unwrap();
            assert!((back.volume() - solid.volume()).abs() < 1e-9);
            assert!((back.surface_area() - solid.surface_area()).abs() < 1e-9);
            assert_eq!(back.counts(), solid.counts());
        }
    }
}
