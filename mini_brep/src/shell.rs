//! Hollowing a solid to walls of one thickness.
//!
//! Every face is moved into the solid by the wall's thickness, the open ones
//! a little out of it instead, and the solid that the moved faces enclose is
//! cut away. Moving keeps each face's kind: a plane shifts, a cylinder, cone,
//! ball or ring gets another radius. Their edges and corners are worked out
//! anew from where the moved surfaces meet.
//!
//! The moved faces have to meet in the same way as before. Where they do not,
//! because the wall is thicker than a rounding or than half of a thin place,
//! the solid is refused with the place.

use crate::local::{Offset, Pick, ShapeError, Wall, arc_through, assemble, at, crossing_arc, curve_through, fail, line_arc, plane, settle, size_of, true_edges, turned_line};
use crate::trim::Arc;
use crate::{BooleanOp, Brep, Curve, EdgeId, FaceId, Surface, Vec3, VertexId};
use std::collections::{BTreeMap, BTreeSet};

impl Surface {
    /// The surface at distance `d` from this one, on the side its normal
    /// points to. None if nothing is left of it.
    pub(crate) fn moved_out(&self, d: f64) -> Option<Surface> {
        let mut s = self.clone();
        match &mut s {
            Surface::Plane { origin, normal } => *origin = *origin + *normal * d,
            Surface::Cylinder { radius, .. } | Surface::Sphere { radius, .. } => *radius += d,
            Surface::Torus { minor_radius, .. } => *minor_radius += d,
            Surface::Cone { origin, axis, radius, semi_angle, .. } => {
                // Along the normal: out from the axis, and back towards the tip.
                *origin = *origin - *axis * (d * semi_angle.sin());
                *radius += d * semi_angle.cos();
                if *radius < 0.0 {
                    // Up to the tip, so that the radius there is none.
                    *origin = *origin - *axis * (*radius / semi_angle.tan());
                    *radius = 0.0;
                }
            }
        }
        match s {
            Surface::Cylinder { radius, .. } | Surface::Sphere { radius, .. } | Surface::Torus { minor_radius: radius, .. } if radius < 1e-4 => None,
            s => Some(s),
        }
    }
}

struct Hollow<'a> {
    b: &'a Brep,
    sides: Vec<[FaceId; 2]>,
    /// How far out of the solid each face moves, and where to.
    by: Vec<f64>,
    moved: Vec<Surface>,
    tol: f64,
}

impl Brep {
    /// The solid with everything taken out of it but a wall of the given
    /// thickness inside its faces. The picked faces get no wall: there it is
    /// open. With none picked the hollow is closed all round.
    pub fn hollowed(&self, open: &[Pick], wall: f64) -> Result<Brep, ShapeError> {
        if !(wall > 1e-4 && wall.is_finite()) {
            return fail(format!("the wall must be thicker than 0, got {wall}"));
        }
        self.validate().map_err(|e| ShapeError(format!("not a valid solid: {e:?}")))?;
        let picked: BTreeSet<FaceId> = self.pick_faces(open).into_iter().collect();
        if picked.is_empty() && !open.is_empty() {
            return fail("no face is picked to be open");
        }
        if picked.len() == self.faces.len() {
            return fail("every face is open, so no wall is left");
        }
        let inside = Hollow::new(self, (0..self.faces.len()).map(|f| if picked.contains(&FaceId(f)) { wall } else { -wall }).collect())?.solid()?;
        let out = self.boolean(&inside, BooleanOp::Difference).map_err(|e| ShapeError(format!("the hollow cannot be cut out: {e}")))?;
        if out.volume() >= self.volume() {
            return fail("the hollow lies outside the solid; make the wall thinner");
        }
        Ok(out)
    }
}

impl Brep {
    /// The solid with every face moved out by `d`, or in if it is negative.
    /// Sharp edges stay sharp.
    pub fn grown(&self, d: f64) -> Result<Brep, ShapeError> {
        self.validate().map_err(|e| ShapeError(format!("not a valid solid: {e:?}")))?;
        if d == 0.0 {
            return Ok(self.clone());
        }
        Hollow::new(self, vec![d; self.faces.len()])?.solid()
    }

    /// The solid with the shape of each stamp pressed `depth` deep into its
    /// surface, or raised as high above it if `depth` is negative. The bottom
    /// of the mark follows the surface. A stamp has to reach through the
    /// surface only where the mark is wanted.
    pub fn stamped(&self, stamps: &[&Brep], depth: f64) -> Result<Brep, ShapeError> {
        let cut = |a: &Brep, b: &Brep, op| a.boolean(b, op).map_err(|e| ShapeError(e.to_string()));
        if depth.abs() < 1e-4 {
            return fail("the depth must not be 0");
        }
        let level = self.sunk_near(stamps, depth).or_else(|_| self.grown(-depth))?;
        // Stamps well apart, such as the letters of a word, go in together.
        let gap = 1e-6 * size_of(self);
        let boxes: Vec<(Vec3, Vec3)> = stamps.iter().filter_map(|s| s.bounding_box()).collect();
        if boxes.len() != stamps.len() {
            return fail("a stamp is empty");
        }
        let apart = |a: usize, b: usize| {
            let ((lo, hi), (low, high)) = (boxes[a], boxes[b]);
            [(lo.x, high.x), (lo.y, high.y), (lo.z, high.z), (low.x, hi.x), (low.y, hi.y), (low.z, hi.z)].iter().any(|(from, to)| from > &(to + gap))
        };
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for k in 0..stamps.len() {
            match groups.iter_mut().find(|g| g.iter().all(|&j| apart(j, k))) {
                Some(g) => g.push(k),
                None => groups.push(vec![k]),
            }
        }
        let near = |a: Vec3, b: Vec3| (a - b).length() < gap;
        let mut out = self.clone();
        for group in groups {
            let stamp = Brep::gathered(&group.iter().map(|&k| stamps[k]).collect::<Vec<_>>());
            let marked = if depth > 0.0 {
                let mark = cut(&stamp, &level, BooleanOp::Difference)?;
                // A stamp that ends inside a wall, close to its far side,
                // passes the level there too. That part is no mark, and all it
                // makes is a hollow of its own.
                cut(&out, &mark, BooleanOp::Difference)?.without_hollows(|p| !out.vertices.iter().any(|v| near(v.point, p)))
            } else {
                cut(&out, &cut(&stamp, &level, BooleanOp::Intersection)?, BooleanOp::Union)?
            };
            // Where there is a mark there are new corners.
            let new: Vec<Vec3> = marked.vertices.iter().map(|v| v.point).filter(|p| !out.vertices.iter().any(|v| near(v.point, *p))).collect();
            for &k in &group {
                let (lo, hi) = boxes[k];
                let within = |p: &Vec3| [(lo.x, p.x, hi.x), (lo.y, p.y, hi.y), (lo.z, p.z, hi.z)].iter().all(|(a, x, b)| *x > a - gap && *x < b + gap);
                if !new.iter().any(within) {
                    return fail(format!("stamp {} of {} does not reach through the surface", k + 1, stamps.len()));
                }
            }
            out = marked;
        }
        Ok(out)
    }
}

impl Brep {
    /// The solid with the faces near the stamps moved in by `depth`, and those
    /// they run on into smoothly. The others can stay: so it does not matter
    /// whether a fine detail elsewhere would survive it.
    fn sunk_near(&self, stamps: &[&Brep], depth: f64) -> Result<Brep, ShapeError> {
        let sides = self.sides_of_edges();
        let more = depth.abs() + 1e-3 * size_of(self);
        let meets = |(lo, hi): (Vec3, Vec3), (low, high): (Vec3, Vec3)| {
            [(lo.x, high.x), (lo.y, high.y), (lo.z, high.z), (low.x, hi.x), (low.y, hi.y), (low.z, hi.z)].iter().all(|(from, to)| from <= &(to + more))
        };
        let round: Vec<(Vec3, Vec3)> = stamps.iter().filter_map(|s| s.bounding_box()).collect();
        let near = |f: &crate::Face| {
            let all = f64::INFINITY;
            let points = self.tessellate_face(f).into_iter().flatten();
            let own = points.fold((Vec3::new(all, all, all), Vec3::new(-all, -all, -all)), |(lo, hi), p| {
                (Vec3::new(lo.x.min(p.x), lo.y.min(p.y), lo.z.min(p.z)), Vec3::new(hi.x.max(p.x), hi.y.max(p.y), hi.z.max(p.z)))
            });
            round.iter().any(|s| meets(own, *s))
        };
        let mut moves: Vec<bool> = self.faces.iter().map(near).collect();
        let smooth: Vec<[FaceId; 2]> = (0..self.edges.len()).filter(|&e| self.turn_at(EdgeId(e), sides[e]) == 0.0).map(|e| sides[e]).collect();
        while let Some([a, b]) = smooth.iter().find(|[a, b]| moves[a.0] != moves[b.0]) {
            (moves[a.0], moves[b.0]) = (true, true);
        }
        Hollow::new(self, moves.iter().map(|m| if *m { -depth } else { 0.0 }).collect())?.solid()
    }
}

fn too_thick(wall: f64, p: Vec3) -> ShapeError {
    ShapeError(format!("a wall of {wall} is too thick near {}: there is no room left inside it there", at(p)))
}

impl<'a> Hollow<'a> {
    /// `by`: how far out of the solid each face is to move.
    fn new(b: &'a Brep, by: Vec<f64>) -> Result<Hollow<'a>, ShapeError> {
        let wall = by.iter().fold(0.0_f64, |m, d| m.max(d.abs()));
        let mut moved = Vec::new();
        for (f, d) in b.faces.iter().zip(&by) {
            let p = b.edge_arc(f.outer.coedges[0].edge).point(0.5);
            let to = f.surface.moved_out(if f.sense { *d } else { -d });
            moved.push(to.ok_or_else(|| {
                ShapeError(format!("a wall of {wall} is not thinner than the rounding near {}; hollow the solid first and round it after", at(p)))
            })?);
        }
        Ok(Hollow { b, sides: b.sides_of_edges(), by, moved, tol: 1e-8 * size_of(b) })
    }

    /// The surface that the normals along an edge lie in, where its faces run
    /// on smoothly. The edge moves within it.
    fn fence(&self, e: EdgeId) -> Option<Surface> {
        let arc = self.b.edge_arc(e);
        let (p, d) = (arc.point(0.5), arc.direction(0.5));
        let n = self.b.faces[self.sides[e.0][0].0].outward(p);
        match arc.curve {
            Curve::Line { .. } => Some(Surface::Plane { origin: p, normal: n.cross(d).normalize() }),
            Curve::Circle { center, axis, ref_dir, radius } => {
                let h = n.dot(axis);
                let out = n.dot((p - center).normalize());
                // Long enough to be a fence on both sides of the edge.
                let reach = 0.5 * radius;
                Some(turned_line(center, axis, ref_dir, [radius - reach * out, -reach * h], [radius + reach * out, reach * h]))
            }
            _ => None,
        }
    }

    fn smooth(&self, e: EdgeId) -> bool {
        self.b.turn_at(e, self.sides[e.0]) == 0.0
    }

    /// Where the moved faces round a vertex meet.
    fn corner(&self, v: VertexId, edges: &[EdgeId]) -> Result<Vec3, ShapeError> {
        let p = self.b.point(v);
        let faces: BTreeSet<FaceId> = edges.iter().flat_map(|e| self.sides[e.0]).collect();
        let mut on: Vec<Offset> = faces.iter().map(|f| Offset::on(&self.moved[f.0])).collect();
        on.extend(edges.iter().filter(|e| self.smooth(**e)).filter_map(|&e| self.fence(e)).map(|s| Offset::on(&s)));
        settle(&on, p).ok_or_else(|| {
            ShapeError(if faces.iter().any(|f| self.by[f.0] > 0.0) {
                format!("the rim of an open face cannot be drawn out at {}; if it is rounded, hollow the solid first and round it after", at(p))
            } else {
                format!("the faces round {} do not meet in one point any more once they are moved in", at(p))
            })
        })
    }

    /// An edge between its moved faces.
    fn edge(&self, e: EdgeId, places: &BTreeMap<VertexId, Vec3>) -> Result<Arc, ShapeError> {
        let wall = self.by.iter().fold(0.0_f64, |m, d| m.max(d.abs()));
        let old = self.b.edge_arc(e);
        let edge = &self.b.edges[e.0];
        let [a, b] = self.sides[e.0].map(|f| &self.moved[f.0]);
        let middle = old.point(0.5);
        let lost = || too_thick(wall, middle);
        let fence = self.smooth(e).then(|| self.fence(e)).flatten();
        let moved = |s: f64| {
            let mut on = vec![Offset::on(a), Offset::on(b), plane(old.point(s), old.direction(s))];
            on.extend(fence.iter().map(Offset::on));
            settle(&on, old.point(s))
        };
        let on_both = |c: &Curve, points: &[Vec3]| points.iter().all(|&p| c.distance(p) <= 10.0 * self.tol);
        // A circle stays one about the same axis, if it is one at all.
        let circle = |points: &[Vec3]| {
            let Curve::Circle { center, axis, ref_dir, .. } = old.curve else { return None };
            let w = points[0] - center;
            let h = w.dot(axis);
            let radius = (w - axis * h).length();
            let c = Curve::Circle { center: center + axis * h, axis, ref_dir, radius };
            (radius > 1e3 * self.tol && on_both(&c, points)).then_some(c)
        };
        let new = if edge.start == edge.end {
            let points: Option<Vec<Vec3>> = (0..32).map(|k| moved(k as f64 / 32.0)).collect();
            let points = points.ok_or_else(lost)?;
            let curve = circle(&points).or_else(|| curve_through(a, b, &points, true, self.tol)).ok_or_else(lost)?;
            let (t0, t1) = match &curve {
                Curve::Traced(t) => t.range(),
                c => (0.0, c.period().ok_or_else(lost)?),
            };
            let forward = (t1 > t0) && curve_runs_with(&curve, t0, t1, points[0], points[1]);
            Arc { curve, t0, t1, forward }
        } else {
            let (p, q) = (places[&edge.start], places[&edge.end]);
            if (q - p).length() <= 1e3 * self.tol {
                return Err(lost());
            }
            let guess = moved(0.5).ok_or_else(lost)?;
            match old.curve {
                Curve::Line { .. } if on_both(&line_arc(p, q).curve, &[guess]) => line_arc(p, q),
                _ => match circle(&[guess, p, q]) {
                    Some(c) => arc_through(c, p, guess, q),
                    None => crossing_arc(a, b, p, guess, q, self.tol),
                }
                .ok_or_else(lost)?,
            }
        };
        // Faces that have passed each other leave their edge running backwards.
        let s = 0.5;
        let with = new.direction_at(new.nearest(new.point(s)).t).dot(old.direction_at(old.nearest(new.point(s)).t)) > 0.0;
        if !with {
            return Err(lost());
        }
        Ok(new)
    }

    fn solid(&self) -> Result<Brep, ShapeError> {
        let mut round: BTreeMap<VertexId, Vec<EdgeId>> = BTreeMap::new();
        for (e, edge) in self.b.edges.iter().enumerate() {
            if self.sides[e][0] != self.sides[e][1] && edge.start != edge.end {
                round.entry(edge.start).or_default().push(EdgeId(e));
                round.entry(edge.end).or_default().push(EdgeId(e));
            }
        }
        let places: BTreeMap<VertexId, Vec3> = round.iter().map(|(&v, edges)| Ok((v, self.corner(v, edges)?))).collect::<Result<_, ShapeError>>()?;
        let mut arcs: BTreeMap<EdgeId, Arc> = BTreeMap::new();
        for e in (0..self.b.edges.len()).map(EdgeId).filter(|e| self.sides[e.0][0] != self.sides[e.0][1]) {
            arcs.insert(e, self.edge(e, &places)?);
        }
        let walls = self.b.faces.iter().enumerate().map(|(f, face)| {
            let round = true_edges(self.b, FaceId(f), &self.sides);
            let arcs = round.into_iter().map(|(e, forward)| if forward { arcs[&e].clone() } else { arcs[&e].reversed() }).collect();
            Wall { surface: self.moved[f].clone(), sense: face.sense, arcs }
        });
        let wall = self.by.iter().fold(0.0_f64, |m, d| m.max(d.abs()));
        let inside = assemble(walls.collect(), size_of(self.b))
            .map_err(|e| ShapeError(format!("a wall of {wall} is too thick somewhere, or its faces get in each other's way: {e}")))?;
        if inside.volume() <= 0.0 {
            return fail(format!("a wall of {wall} leaves no room inside"));
        }
        Ok(inside)
    }
}

/// Whether a closed curve runs from `p` the short way to `q`.
fn curve_runs_with(curve: &Curve, t0: f64, t1: f64, p: Vec3, q: Vec3) -> bool {
    let turn = t1 - t0;
    (curve.param_of(q) - curve.param_of(p)).rem_euclid(turn) < turn / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Profile, Ring};
    use std::f64::consts::PI;

    fn v(x: f64, y: f64, z: f64) -> Vec3 {
        Vec3::new(x, y, z)
    }
    const Z: Vec3 = Vec3::new(0.0, 0.0, 1.0);

    fn sound(b: Result<Brep, ShapeError>) -> f64 {
        let b = b.unwrap();
        assert_eq!(b.validate(), Ok(()));
        let mesh: f64 = b.tessellate().iter().map(|[p, q, r]| p.dot(q.cross(*r)) / 6.0).sum();
        assert!((mesh - b.volume()).abs() < 0.02 * b.volume(), "{mesh} {}", b.volume());
        b.volume()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9 * b.abs().max(1.0)
    }

    #[test]
    fn boxes_open_and_closed() {
        let b = Brep::make_box(v(1.0, 2.0, 3.0), 30.0, 20.0, 10.0);
        assert!(close(sound(b.hollowed(&[], 2.0)), 6000.0 - 26.0 * 16.0 * 6.0));
        assert!(close(sound(b.hollowed(&[Pick::Side(Z)], 2.0)), 6000.0 - 26.0 * 16.0 * 8.0));
        assert!(close(sound(b.hollowed(&[Pick::Along(Z)], 2.0)), 6000.0 - 26.0 * 16.0 * 10.0));
        // Two open sides that meet.
        assert!(close(sound(b.hollowed(&[Pick::Side(Z), Pick::Side(v(1.0, 0.0, 0.0))], 2.0)), 6000.0 - 28.0 * 16.0 * 8.0));
    }

    #[test]
    fn round_solids() {
        let cup = Brep::make_cylinder(v(0.0, 0.0, 0.0), 10.0, 30.0);
        assert!(close(sound(cup.hollowed(&[Pick::Side(Z)], 2.0)), PI * (100.0 * 30.0 - 64.0 * 28.0)));
        let ball = Brep::make_sphere(v(0.0, 0.0, 0.0), 5.0);
        assert!(close(sound(ball.hollowed(&[], 1.0)), 4.0 / 3.0 * PI * (125.0 - 64.0)));
        let ring = Brep::make_torus(v(0.0, 0.0, 0.0), 9.0, 3.0);
        assert!(close(sound(ring.hollowed(&[], 1.0)), 2.0 * PI * 9.0 * PI * (9.0 - 4.0)));
        // A cone's wall is as thick square to its side.
        let bucket = Brep::revolve(&[[0.0, 0.0], [6.0, 0.0], [10.0, 20.0], [0.0, 20.0]]);
        let slope = (4.0_f64 / 20.0).atan();
        let side = |z: f64| 6.0 + z / 5.0 - 1.0 / slope.cos();
        let (low, high) = (side(1.0), side(20.0));
        let frustum = |r: f64, s: f64, h: f64| PI * h / 3.0 * (r * r + r * s + s * s);
        assert!(close(sound(bucket.hollowed(&[Pick::Side(Z)], 1.0)), frustum(6.0, 10.0, 20.0) - frustum(low, high, 19.0)));
    }

    #[test]
    fn a_rounded_case_keeps_its_wall_round_the_corners() {
        let (r, w) = (4.0, 1.5);
        let block = Brep::make_box(v(0.0, 0.0, 0.0), 40.0, 30.0, 20.0);
        let rounded = |a: f64, b: f64, c: f64, r: f64| {
            let (x, y, z) = (a - 2.0 * r, b - 2.0 * r, c - 2.0 * r);
            x * y * z + 2.0 * r * (x * y + y * z + z * x) + PI * r * r * (x + y + z) + 4.0 / 3.0 * PI * r.powi(3)
        };
        let soft = block.rounded(&[Pick::All], r).unwrap();
        let exact = rounded(40.0, 30.0, 20.0, r) - rounded(37.0, 27.0, 17.0, r - w);
        assert!(close(sound(soft.hollowed(&[], w)), exact));
        // Upright edges and the bottom rounded, the top open.
        let tray = block.rounded(&[Pick::Along(Z)], r).unwrap().rounded(&[Pick::Side(-Z)], 3.0).unwrap();
        let open = tray.hollowed(&[Pick::Side(Z)], w);
        let filled = tray.volume() - sound(open);
        let inner = Brep::make_box(v(w, w, w), 37.0, 27.0, 18.5).rounded(&[Pick::Along(Z)], r - w).unwrap().rounded(&[Pick::Side(-Z)], 3.0 - w).unwrap();
        assert!(close(filled, inner.volume()), "{filled} {}", inner.volume());
        // A wall as thick as the rounding: the other order works.
        let e = soft.hollowed(&[], 4.0).unwrap_err().0;
        assert!(e.contains("hollow the solid first"), "{e}");
        let first = block.hollowed(&[Pick::Side(Z)], 4.0).unwrap();
        let after = first.rounded(&[Pick::Both(vec![Pick::Along(Z), Pick::Outer])], 4.0);
        assert!(close(sound(after), first.volume() - 4.0 * 20.0 * 16.0 * (1.0 - PI / 4.0)));
    }

    #[test]
    fn inner_corners_and_bosses() {
        // An L: the wall follows round its inner corner.
        let l = vec![v(0.0, 0.0, 0.0), v(30.0, 0.0, 0.0), v(30.0, 10.0, 0.0), v(10.0, 10.0, 0.0), v(10.0, 25.0, 0.0), v(0.0, 25.0, 0.0)];
        let b = Brep::extrude(&Profile::new(Ring::Polygon(l)), 12.0);
        let inner = 28.0 * 8.0 + 8.0 * 15.0;
        let outer = 30.0 * 10.0 + 10.0 * 15.0;
        // Moved in by 1: 28 by 8 below, 8 wide above up to 24.
        assert!(close(sound(b.hollowed(&[Pick::Side(Z)], 1.0)), outer * 12.0 - inner * 11.0));
        // A boss on a plate, open below: its wall goes up into the boss.
        let plate = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 30.0, 5.0);
        let boss = plate.boolean(&Brep::make_cylinder(v(15.0, 15.0, 2.0), 6.0, 13.0), BooleanOp::Union).unwrap();
        let exact = 4500.0 + PI * 36.0 * 10.0 - 28.0 * 28.0 * 4.0 - PI * 25.0 * 10.0;
        assert!(close(sound(boss.hollowed(&[Pick::Side(-Z)], 1.0)), exact));
        let filled = boss.rounded(&[Pick::Inner], 2.0).unwrap();
        sound(filled.hollowed(&[Pick::Side(-Z)], 1.0));
    }

    #[test]
    fn a_slanted_cut_moves_along() {
        // A rod cut slantwise: its rim is an ellipse, and the hollow's is too.
        let rod = Brep::make_cylinder(v(0.0, 0.0, 0.0), 10.0, 30.0);
        let side = Brep::make_box(v(-40.0, -40.0, 0.0), 80.0, 80.0, 60.0).rotated(v(0.0, 0.0, 0.0), v(1.0, 0.0, 0.0), 0.4);
        let cut = rod.boolean(&side.translated(v(0.0, 0.0, 20.0)), BooleanOp::Difference).unwrap();
        assert!(close(cut.volume(), PI * 100.0 * 20.0));
        // The hollow's middle height: up to the moved plane, 2 square to it.
        let exact = PI * 100.0 * 20.0 - PI * 64.0 * (20.0 - 2.0 / 0.4_f64.cos() - 2.0);
        assert!(close(sound(cut.hollowed(&[], 2.0)), exact));
        let opened = PI * 100.0 * 20.0 - PI * 64.0 * 18.0;
        assert!(close(sound(cut.hollowed(&[Pick::Both(vec![Pick::Straight, Pick::Near(v(0.0, 0.0, 20.0))])], 2.0)), opened));
    }

    #[test]
    fn solids_grow_and_take_marks() {
        let b = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 20.0, 10.0);
        assert!(close(sound(b.grown(1.0)), 32.0 * 22.0 * 12.0) && close(sound(b.grown(-1.0)), 28.0 * 18.0 * 8.0));
        let rod = Brep::make_cylinder(v(0.0, 0.0, 0.0), 10.0, 30.0);
        assert!(close(sound(rod.grown(2.0)), PI * 144.0 * 34.0));
        // A square patch on a round wall, pressed in and raised: from angle
        // −a to a, the area between two circles and y = ±4.
        let stamp = Brep::make_box(v(5.0, -4.0, 10.0), 20.0, 8.0, 8.0);
        let under = |r: f64| 4.0 * (r * r - 16.0).sqrt() + r * r * (4.0 / r).asin();
        let exact = 8.0 * (under(10.0) - under(9.0));
        let solid = PI * 100.0 * 30.0;
        assert!((sound(rod.stamped(&[&stamp], 1.0)) - solid + exact).abs() < 1e-6);
        let exact = 8.0 * (under(11.0) - under(10.0));
        assert!((sound(rod.stamped(&[&stamp], -1.0)) - solid - exact).abs() < 1e-6);
        let away = stamp.translated(v(20.0, 0.0, 0.0));
        assert!(rod.stamped(&[&away], 1.0).unwrap_err().0.contains("does not reach"));
        // Two at once, and the second one misses.
        assert!(rod.stamped(&[&stamp, &away], 1.0).unwrap_err().0.contains("stamp 2 of 2 does not reach"));
        // Ending inside a wall, a stamp leaves no gap behind the mark.
        let wall = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 2.0, 20.0);
        let [a, b] = [5.0, 15.0].map(|x| Brep::make_box(v(x, -1.0, 5.0), 4.0, 2.8, 6.0));
        // A thin pin on the far side would not survive being moved in.
        let wall = wall.boolean(&Brep::make_cylinder(v(25.0, 1.0, 20.0), 0.4, 5.0), BooleanOp::Union).unwrap();
        let marked = wall.stamped(&[&a, &b], 0.6).unwrap();
        assert_eq!((marked.validate(), marked.piece_counts()), (Ok(()), (1, 0)));
        assert!((marked.volume() - (1200.0 + PI * 0.16 * 5.0 - 2.0 * 4.0 * 6.0 * 0.6)).abs() < 1e-9);
    }

    #[test]
    fn walls_too_thick_are_refused() {
        let says = |r: Result<Brep, ShapeError>, what: &str| {
            let e = r.map(|b| b.volume()).unwrap_err().0;
            assert!(e.contains(what), "{e}");
        };
        let b = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 20.0, 10.0);
        says(b.hollowed(&[], 5.0), "too thick");
        says(b.hollowed(&[], 6.0), "too thick");
        says(b.hollowed(&[], 0.0), "thicker than 0");
        says(b.hollowed(&[Pick::All], 1.0), "every face is open");
        says(b.hollowed(&[Pick::Round], 1.0), "no face is picked");
        // Two blocks joined by a thin rib: no room in the rib.
        let rib = b.boolean(&Brep::make_box(v(29.0, 8.0, 0.0), 30.0, 3.0, 10.0), BooleanOp::Union).unwrap();
        says(rib.hollowed(&[Pick::Side(Z)], 1.5), "too thick");
        sound(rib.hollowed(&[Pick::Side(Z)], 1.0));
    }
}
