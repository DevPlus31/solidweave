//! Rules that compare one array with another, or with the rest of the file:
//! curve ends against vertices, surfaces against the extent, radial chains,
//! material subsets.

use super::{Checker, cross3, greater, len3, less, sub3};
use crate::model::*;
use std::collections::BTreeMap;

/// The rule for a kind of curve, its name, and its point at a parameter.
type CurveEnds = (&'static str, &'static str, Box<dyn Fn(f64) -> V3>);

/// `origin + p[0]·x + p[1]·(axis × x) + p[2]·axis`.
fn in_frame(origin: V3, axis: V3, x: V3, p: V3) -> V3 {
    let y = cross3(axis, x);
    [0, 1, 2].map(|k| origin[k] + p[0] * x[k] + p[1] * y[k] + p[2] * axis[k])
}

impl Checker<'_> {
    pub(super) fn consistency(&mut self) {
        self.nurbs_counts();
        self.edge_ends();
        self.surface_origins();
        self.finite_numbers();
        self.radial_chains();
        self.material_subsets();
        self.shell_points();
        self.known_types();
        self.uv_curves_near_face();
    }

    /// NURBS orders are at least 2 (BA_590) and no curve or surface has fewer
    /// control vertices than its order (BA_591). A UV curve may be 0/0, which
    /// means it is not given.
    fn nurbs_counts(&mut self) {
        let b = self.b;
        let s = &b.surface_nurbs;
        for (name, orders, counts, may_be_absent) in [
            ("edge NURBS", &b.edge_nurbs.order, &b.edge_nurbs.vertex_count, false),
            ("wireEdge NURBS", &b.wire_edge_nurbs.order, &b.wire_edge_nurbs.vertex_count, false),
            ("surface U", &s.u_order, &s.u_vertex_count, false),
            ("surface V", &s.v_order, &s.v_vertex_count, false),
            ("UV curve", &b.uv_curves.order, &b.uv_curves.vertex_count, true),
        ] {
            let absent = |i: usize| may_be_absent && orders[i] == 0 && counts.get(i) == Some(&0);
            if let Some(i) = (0..orders.len()).find(|&i| orders[i] < 2 && !absent(i)) {
                self.fail("BA_590", format!("{name} {i}: order {} is less than 2", orders[i]));
            }
            if orders.len() == counts.len()
                && let Some(i) = (0..orders.len()).find(|&i| counts[i] < orders[i] && !absent(i))
            {
                self.fail("BA_591", format!("{name} {i}: {} control vertices for order {}", counts[i], orders[i]));
            }
        }
    }

    /// The tolerance of the Brep that uses each edge; `None` when there is no
    /// usable one.
    fn edge_tolerances(&self) -> Vec<Option<f64>> {
        let b = self.b;
        let only = (b.intersect_tol_3d.len() == 1).then_some(0);
        let mut owner = vec![only; b.edge_curve_type.len()];
        for (i, span) in b.spans().iter().enumerate().rev() {
            for &e in b.edgeuse_edge_index.iter().take(span.edgeuses.end).skip(span.edgeuses.start) {
                if let Some(o) = owner.get_mut(e as usize) {
                    *o = Some(i);
                }
            }
        }
        let usable = |t: &f64| t.is_finite() && *t >= super::NUMERICAL_TOLERANCE;
        owner.into_iter().map(|o| b.intersect_tol_3d.get(o?).copied().filter(usable)).collect()
    }

    /// Line, circle and ellipse edges start and end at their vertices
    /// (BA_600, BA_601, BA_602), and a circle's vertices are one radius from
    /// its centre (BA_610).
    fn edge_ends(&mut self) {
        let b = self.b;
        let slots = b.edge_curve_slots();
        let have_ranges = b.edge_range.len() >= 2 * slots.len();
        if b.vertex_points.is_empty() {
            return;
        }
        let tolerances = self.edge_tolerances();
        for (e, (kind, slot)) in slots.iter().enumerate() {
            let slot = *slot;
            let Some(ends) = b.edge_vertex_indices.get(e) else { continue };
            let vertices = ends.map(|v| usize::try_from(v).ok().and_then(|v| b.vertex_points.get(v).copied()));

            let curve: Option<CurveEnds> = (|| match kind {
                CurveType::Line => {
                    let (o, d) = (*b.edge_lines.origin.get(slot)?, *b.edge_lines.direction.get(slot)?);
                    Some(("BA_600", "line", Box::new(move |t: f64| [0, 1, 2].map(|k| o[k] + t * d[k])) as Box<_>))
                }
                CurveType::Circle => {
                    let c = &b.edge_circles;
                    let (o, a) = (*c.center.get(slot)?, *c.axis.get(slot)?);
                    let (x, r) = (*c.ref_direction.get(slot)?, *c.radius.get(slot)?);
                    let at = move |t: f64| in_frame(o, a, x, [r * t.cos(), r * t.sin(), 0.0]);
                    Some(("BA_601", "circle", Box::new(at) as Box<_>))
                }
                CurveType::Ellipse => {
                    let c = &b.edge_ellipses;
                    let (o, a, x) = (*c.center.get(slot)?, *c.axis.get(slot)?, *c.ref_direction.get(slot)?);
                    let (rx, ry) = (*c.x_radius.get(slot)?, *c.y_radius.get(slot)?);
                    let at = move |t: f64| in_frame(o, a, x, [rx * t.cos(), ry * t.sin(), 0.0]);
                    Some(("BA_602", "ellipse", Box::new(at) as Box<_>))
                }
                _ => None,
            })();
            if let (Some((code, name, at)), [Some(_), Some(_)], true) = (&curve, vertices, have_ranges) {
                match tolerances[e] {
                    None => self.fail(code, format!("edge {e}: its ends cannot be checked without a positive brep:intersectTol3d")),
                    Some(tol) => {
                        for k in 0..2 {
                            let gap = len3(sub3(at(b.edge_range[2 * e + k]), vertices[k].unwrap()));
                            if gap > tol {
                                let end = ["start", "end"][k];
                                self.fail(code, format!("{name} edge {e}: its {end} is {gap} from vertex {}, more than the tolerance {tol}", ends[k]));
                                break;
                            }
                        }
                    }
                }
            }

            if *kind == CurveType::Circle
                && let (Some(&centre), Some(&radius)) = (b.edge_circles.center.get(slot), b.edge_circles.radius.get(slot))
            {
                let Some(tol) = tolerances[e] else {
                    self.fail("BA_610", format!("edge {e}: its radius cannot be checked without a positive brep:intersectTol3d"));
                    continue;
                };
                for (k, p) in vertices.iter().enumerate() {
                    if let Some(p) = p
                        && (len3(sub3(*p, centre)) - radius).abs() > tol
                    {
                        let d = len3(sub3(*p, centre));
                        self.fail("BA_610", format!("circle edge {e}: vertex {} is {d} from the centre, the radius is {radius}", ends[k]));
                        break;
                    }
                }
            }
        }
    }

    /// An analytic surface's origin lies within two diagonals of the extent
    /// (BA_620). For planes, cylinders and cones it may lie further away when
    /// the face itself is near.
    fn surface_origins(&mut self) {
        let b = self.b;
        let Some((lo, hi)) = self.union_extent() else { return };
        let diagonal = len3(sub3(hi, lo));
        if diagonal < 1e-12 {
            return;
        }
        let margin = 2.0 * diagonal;
        // True when the box `from`..`to` is wholly outside the widened extent.
        let apart = |from: V3, to: V3| (0..3).any(|k| to[k] < lo[k] - margin || from[k] > hi[k] + margin);

        // Points of the face, and how far the rest of it can be from them.
        type Samples = Option<(Vec<V3>, f64)>;
        let plane = |i: usize, [[u0, v0], [u1, v1]]: [V2; 2]| -> Samples {
            let (o, a, x) = (b.planes.origin[i], *b.planes.axis.get(i)?, *b.planes.ref_direction.get(i)?);
            Some(([[u0, v0], [u1, v0], [u0, v1], [u1, v1]].map(|[u, v]| in_frame(o, a, x, [u, v, 0.0])).into(), 0.0))
        };
        let round = |o: V3, a: V3, x: V3, [[u0, v0], [u1, v1]]: [V2; 2], radius: &dyn Fn(f64) -> f64| -> Samples {
            let points = [v0, v1].into_iter().flat_map(|v| {
                let r = radius(v);
                [u0, u1, (u0 + u1) / 2.0].map(|u| in_frame(o, a, x, [r * u.cos(), r * u.sin(), v]))
            });
            Some((points.collect(), radius(v0).abs().max(radius(v1).abs())))
        };
        let cylinder = |i: usize, r: [V2; 2]| -> Samples {
            let (c, radius) = (&b.cylinders, *b.cylinders.radius.get(i)?);
            round(c.origin[i], *c.axis.get(i)?, *c.ref_direction.get(i)?, r, &|_| radius)
        };
        let cone = |i: usize, r: [V2; 2]| -> Samples {
            let (c, radius, angle) = (&b.cones, *b.cones.radius.get(i)?, *b.cones.semi_angle.get(i)?);
            round(c.origin[i], *c.axis.get(i)?, *c.ref_direction.get(i)?, r, &|v| radius + v * angle.tan())
        };
        let whole = |_: usize, _: [V2; 2]| -> Samples { None };

        type Sampler<'a> = &'a dyn Fn(usize, [V2; 2]) -> Samples;
        let kinds: [(SurfaceType, &str, &[V3], Sampler); 5] = [
            (SurfaceType::Plane, "plane", &b.planes.origin, &plane),
            (SurfaceType::Cylinder, "cylinder", &b.cylinders.origin, &cylinder),
            (SurfaceType::Cone, "cone", &b.cones.origin, &cone),
            (SurfaceType::Sphere, "sphere", &b.spheres.center, &whole),
            (SurfaceType::Torus, "torus", &b.tori.origin, &whole),
        ];
        let ranges = b.face_range.as_chunks::<2>().0;
        let mut far = Vec::new();
        for (kind, name, origins, samples) in kinds {
            let faces: Vec<usize> = (0..b.face_surface_type.len()).filter(|&f| b.face_surface_type[f] == kind).collect();
            for (i, &origin) in origins.iter().enumerate() {
                if !apart(origin, origin) {
                    continue;
                }
                let face = faces.get(i).and_then(|&f| ranges.get(f)).and_then(|&r| samples(i, r));
                let near = face.is_some_and(|(points, reach)| {
                    let from = [0, 1, 2].map(|k| points.iter().map(|p| p[k]).fold(f64::INFINITY, f64::min) - reach);
                    let to = [0, 1, 2].map(|k| points.iter().map(|p| p[k]).fold(f64::NEG_INFINITY, f64::max) + reach);
                    !apart(from, to)
                });
                if !near {
                    far.push(format!("{name} {i}: origin {origin:?} is far outside the extent {lo:?}..{hi:?}"));
                }
            }
        }
        for message in far {
            self.fail("BA_620", message);
        }
    }

    /// Every number is finite (BA_660). NVIDIA's list leaves out the prim's
    /// own extent and analytic wire edges; those are warnings here.
    fn finite_numbers(&mut self) {
        let mut found = Vec::new();
        self.b.visit_non_finite(&mut |name, i| found.push((name, i)));
        for (name, i) in found {
            let message = format!("{name}[{i}] is not a finite number");
            let unlisted = ["extent", "brep:wireEdge3dLine:", "brep:wireEdge3dCircle:", "brep:wireEdge3dEllipse:"];
            if unlisted.iter().any(|u| name.starts_with(u)) {
                self.warn("BA_660", message);
            } else {
                self.fail("BA_660", message);
            }
        }
    }

    /// The edgeuses of an edge form one closed chain through
    /// `nextRadialEUIndex`, and a chain holds no other edge's (BA_670).
    fn radial_chains(&mut self) {
        let b = self.b;
        let (next, edges) = (&b.edgeuse_next_radial, &b.edgeuse_edge_index);
        if next.len() != edges.len() {
            return;
        }
        for (brep, span) in b.spans().iter().enumerate() {
            let range = span.edgeuses.start..span.edgeuses.end.min(next.len());
            if let Some(i) = range.clone().find(|&i| !span.edgeuses.contains(&(next[i] as usize))) {
                return self.fail("BA_670", format!("edgeuse {i}: next radial edgeuse {} is not in Brep {brep}", next[i]));
            }
            let mut chained = vec![false; range.len()];
            let mut chain_of_edge = BTreeMap::new();
            for start in range.clone() {
                if chained[start - range.start] {
                    continue;
                }
                let mut i = start;
                while range.contains(&i) && !chained[i - range.start] {
                    chained[i - range.start] = true;
                    if edges[i] != edges[start] {
                        return self.fail("BA_670", format!("the radial chain of edgeuse {start} joins edges {} and {}", edges[start], edges[i]));
                    }
                    i = next[i] as usize;
                }
                if let Some(other) = chain_of_edge.insert(edges[start], start) {
                    return self.fail("BA_670", format!("edge {}: edgeuses {other} and {start} are in separate radial chains", edges[start]));
                }
            }
        }
    }

    /// Material subsets name existing faces or Breps (BA_680), each at most
    /// once (BA_681), and are bound to materials that exist (BA_682).
    fn material_subsets(&mut self) {
        let b = self.b;
        let faces = if b.face_surface_type.is_empty() { b.face_loop_count.len() } else { b.face_surface_type.len() };
        let mut owners = BTreeMap::new();
        for s in &b.subsets {
            let (name, kind) = (&s.name, s.element_type.as_str());
            let count = match kind {
                "face" => faces,
                "brep" => b.brep_count(),
                _ => continue,
            } as i64;
            if count > 0 && let Some(i) = s.indices.iter().find(|&&i| !(0..count).contains(&i.into())) {
                self.fail("BA_680", format!("subset '{name}': {kind} {i} does not exist, there are {count}"));
            }
            for &i in &s.indices {
                if let Some(other) = owners.get(&(kind, i)) {
                    self.fail("BA_681", format!("subset '{name}': {kind} {i} is already in subset '{other}'"));
                    break;
                }
                owners.insert((kind, i), name);
            }
            for path in &s.missing_materials {
                self.fail("BA_682", format!("subset '{name}': there is no material at <{path}>"));
            }
        }
    }

    /// The point of a point shell lies in its Brep's extent (BA_710).
    fn shell_points(&mut self) {
        let b = self.b;
        let mut points = b.shell_points.iter().enumerate();
        for (span, extent) in b.spans().iter().zip(b.extent.as_chunks::<2>().0) {
            for s in span.shells.clone() {
                let is_point = b.shell_point_type.get(s) == Some(&ShellPointType::BrepPoint)
                    && b.shell_faceuse_count.get(s) == Some(&0)
                    && b.shell_wire_edge_count.get(s) == Some(&0);
                if !is_point {
                    continue;
                }
                let Some((i, p)) = points.next() else { return };
                if (0..3).any(|k| less(p[k], extent[0][k]) || greater(p[k], extent[1][k])) {
                    self.fail("BA_710", format!("shell point {i} at {p:?} is outside its Brep's extent"));
                }
            }
        }
    }

    /// Every edge (BA_720), wire edge (BA_721) and face (BA_722) has a
    /// geometry type the schema knows.
    fn known_types(&mut self) {
        let b = self.b;
        let unknown = |types: &[CurveType]| types.iter().filter(|t| matches!(t, CurveType::Other(_))).count();
        let faces = b.face_surface_type.iter().filter(|t| matches!(t, SurfaceType::Other(_))).count();
        for (code, what, n) in [
            ("BA_720", "edge(s)", unknown(&b.edge_curve_type)),
            ("BA_721", "wire edge(s)", unknown(&b.wire_edge_curve_type)),
            ("BA_722", "face(s)", faces),
        ] {
            if n > 0 {
                self.fail(code, format!("{n} {what} have an unknown geometry type"));
            }
        }
    }

    /// UV curves stay within half a range (at least 0.5) of their face's
    /// range (BA_750).
    fn uv_curves_near_face(&mut self) {
        let b = self.b;
        let uv = &b.uv_curves;
        let (mut l, mut eu, mut cv) = (0, 0, 0);
        for (f, (&loops, &[lo, hi])) in b.face_loop_count.iter().zip(b.face_range.as_chunks::<2>().0).enumerate() {
            let margin = [0, 1].map(|k| 0.5 * (hi[k] - lo[k]).abs().max(1.0));
            let uses: usize = b.loop_edgeuse_count.iter().skip(l).take(loops as usize).map(|&n| n as usize).sum();
            for i in eu..(eu + uses).min(uv.vertex_count.len()) {
                let n = uv.vertex_count[i] as usize;
                for (j, p) in uv.control_vertices.iter().enumerate().skip(cv).take(n) {
                    if (0..2).any(|k| p[k] < lo[k] - margin[k] || p[k] > hi[k] + margin[k]) {
                        return self.fail("BA_750", format!("face {f}, edgeuse {i}: UV control vertex {j} at {p:?} is far outside the face range {lo:?}..{hi:?}"));
                    }
                }
                cv += n;
            }
            l += loops as usize;
            eu += uses;
        }
    }
}
