//! Rounding and bevelling the edges of a finished solid.
//!
//! A ball of the rounding's radius is rolled along the edge, touching both
//! faces: inside the solid along an outer edge, outside it in an inner corner.
//! Where it touches, the faces are cut back, and the strip between is the
//! ball's own surface: a cylinder along a straight edge, a torus round a
//! circular one. A bevel does the same with a flat strip or a cone whose
//! edges lie a given distance from the old one.
//!
//! What happens at a corner depends on how many of its edges are picked:
//! - one of three: the strip runs on to the third face, which is cut by it;
//! - two that run on smoothly, such as round a plate with rounded corners:
//!   the strips meet squarely;
//! - two of three at an angle: the strips meet in a mitre;
//! - all three: a piece of the ball fills the corner, or the bevels meet in a
//!   point.
//!
//! Edges have to be straight with faces that run along them, or circles with
//! faces that run round them. Everything else is refused with a reason.

use crate::curved::patches;
use crate::local::{
    Ends, Offset, Pick, SMOOTH, ShapeError, Wall, arc_through, arcs_meet, assemble, at, crossing_arc, fail, line_arc, plane, settle, size_of, true_edges,
    turned_line,
};
use crate::trim::{Arc, Place};
use crate::{Brep, Curve, EdgeId, FaceId, Surface, Vec3, VertexId};
use std::collections::{BTreeMap, BTreeSet};

/// What replaces an edge.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Round,
    Bevel,
}

/// A cut square across the strip that replaces an edge.
#[derive(Debug, Clone, Copy)]
struct Section {
    /// The middle of the ball; for a bevel, of the strip.
    center: Vec3,
    /// Where the strip meets the faces: that using the edge forwards, then the
    /// other.
    touch: [Vec3; 2],
    /// A point of the strip midway.
    middle: Vec3,
}

/// The strip that replaces an edge.
struct Strip {
    edge: EdgeId,
    sides: [FaceId; 2],
    outer: bool,
    surface: Surface,
    sense: bool,
    /// The curves where it meets the faces, with the edge's own parameter.
    contact: [Curve; 2],
    /// A surface across each face along that curve, to find points on it.
    fence: [Surface; 2],
}

/// Where a strip ends at a vertex: the arcs across it, from its first face to
/// its second.
type Cap = Vec<Arc>;
type Caps = BTreeMap<(EdgeId, bool), Cap>;

struct Rounding<'a> {
    b: &'a Brep,
    sides: Vec<[FaceId; 2]>,
    size: f64,
    tol: f64,
    r: f64,
    kind: Kind,
}

impl Brep {
    /// The solid with the picked edges rounded with radius `r`. Edges that
    /// run on smoothly from a picked one are rounded with it.
    pub fn rounded(&self, edges: &[Pick], r: f64) -> Result<Brep, ShapeError> {
        self.eased(edges, r, Kind::Round)
    }

    /// The solid with the picked edges bevelled: cut flat from `d` before the
    /// edge on one face to `d` beyond it on the other.
    pub fn bevelled(&self, edges: &[Pick], d: f64) -> Result<Brep, ShapeError> {
        self.eased(edges, d, Kind::Bevel)
    }

    fn eased(&self, edges: &[Pick], r: f64, kind: Kind) -> Result<Brep, ShapeError> {
        if !(r > 1e-4 && r.is_finite()) {
            return fail(format!("the {} must be more than 0, got {r}", if kind == Kind::Round { "radius" } else { "distance" }));
        }
        self.validate().map_err(|e| ShapeError(format!("not a valid solid: {e:?}")))?;
        let picked = self.pick_edges(edges);
        if picked.is_empty() {
            return fail("no edge is picked");
        }
        let size = size_of(self);
        let op = Rounding { b: self, sides: self.sides_of_edges(), size, tol: 1e-8 * size, r, kind };
        op.run(picked)
    }
}

impl Rounding<'_> {
    fn too_large(&self, p: Vec3) -> ShapeError {
        let what = if self.kind == Kind::Round { "the radius" } else { "the distance" };
        ShapeError(format!("{what} {} is too large near {}: it must leave something of every face and edge there", self.r, at(p)))
    }

    /// Real edges that end at each vertex, with whether they start there.
    fn stars(&self) -> BTreeMap<VertexId, Vec<(EdgeId, bool)>> {
        let mut stars: BTreeMap<VertexId, Vec<(EdgeId, bool)>> = BTreeMap::new();
        for (e, edge) in self.b.edges.iter().enumerate() {
            if self.sides[e][0] != self.sides[e][1] && edge.start != edge.end {
                stars.entry(edge.start).or_default().push((EdgeId(e), true));
                stars.entry(edge.end).or_default().push((EdgeId(e), false));
            }
        }
        stars
    }

    /// The direction in which an edge leaves its start or end.
    fn leaving(&self, (e, from_start): (EdgeId, bool)) -> Vec3 {
        let arc = self.b.edge_arc(e);
        if from_start { arc.direction(0.0) } else { -arc.direction(1.0) }
    }

    fn run(&self, picked: Vec<EdgeId>) -> Result<Brep, ShapeError> {
        let stars = self.stars();
        let turn = |e: EdgeId| self.b.turn_at(e, self.sides[e.0]);
        // Edges that run on smoothly from a picked one go with it.
        let mut all: BTreeSet<EdgeId> = picked.iter().copied().collect();
        let mut ahead = picked;
        while let Some(e) = ahead.pop() {
            let edge = &self.b.edges[e.0];
            for (v, from_start) in [(edge.start, true), (edge.end, false)] {
                let out = self.leaving((e, from_start));
                for &(o, start) in stars.get(&v).into_iter().flatten() {
                    if o != e && turn(o) * turn(e) > 0.0 && (self.leaving((o, start)) + out).length() < SMOOTH && all.insert(o) {
                        ahead.push(o);
                    }
                }
            }
        }
        let strips: BTreeMap<EdgeId, Strip> = all.iter().map(|&e| Ok((e, self.strip(e, turn(e) > 0.0)?))).collect::<Result<_, ShapeError>>()?;

        let mut ends = Ends::new();
        let mut caps = Caps::new();
        let mut more: Vec<Wall> = Vec::new();
        let mut added: BTreeMap<FaceId, Vec<Arc>> = BTreeMap::new();
        for (&v, star) in &stars {
            let picked: Vec<(EdgeId, bool)> = star.iter().copied().filter(|e| all.contains(&e.0)).collect();
            let others: Vec<(EdgeId, bool)> = star.iter().copied().filter(|e| !all.contains(&e.0)).collect();
            let p = self.b.point(v);
            let straight_on = |a, b| (self.leaving(a) + self.leaving(b)).length() < 1e-3;
            match (&picked[..], &others[..]) {
                ([], _) => {}
                (&[a, b], _) if straight_on(a, b) => self.run_on(&strips, [a, b], &others, p, &mut ends, &mut caps)?,
                (&[a], &[b, c]) => {
                    let (third, cut) = self.run_out(&strips[&a.0], a, [b, c], p, &mut ends)?;
                    // The strip runs along it one way, the third face the other.
                    added.entry(third).or_default().push(if a.1 { cut.reversed() } else { cut.clone() });
                    caps.insert(a, vec![cut]);
                }
                (&[a, b], &[c]) => self.mitre(&strips, [a, b], c, p, &mut ends, &mut caps)?,
                (&[a, b, c], []) => more.extend(self.corner(&strips, [a, b, c], p, &mut ends, &mut caps)?),
                _ => {
                    return fail(format!(
                        "{} edges meet at {}, {} of them picked; this can only be done at corners of three edges",
                        star.len(),
                        at(p),
                        picked.len()
                    ));
                }
            }
        }
        self.build(&strips, &ends, &caps, more, added)
    }

    // ───────────────────────── Along an edge ────────────────────────

    /// The section across an edge at `p`, where it runs along `d`.
    fn section(&self, e: EdgeId, outer: bool, p: Vec3, d: Vec3) -> Option<Section> {
        let faces = self.sides[e.0].map(|f| &self.b.faces[f.0]);
        let n = faces.map(|f| f.outward(p));
        let across = plane(p, d);
        let sign = if outer { -1.0 } else { 1.0 };
        let bisector = n[0] + n[1];
        let section = match self.kind {
            Kind::Round => {
                let start = p + bisector * (sign * self.r / (1.0 + n[0].dot(n[1])).max(0.01));
                let [a, b] = faces.map(|f| Offset::from_face(f, sign * self.r));
                let center = settle(&[a, b, across], start)?;
                let touch = faces.map(|f| center - f.outward(center) * (sign * self.r));
                Section { center, touch, middle: center - bisector.normalize() * (sign * self.r) }
            }
            Kind::Bevel => {
                // Into each face, square to the edge: the first has it on its
                // left going along d, the second going back.
                let into = [n[0].cross(d), n[1].cross(-d)];
                let mut touch = [p; 2];
                for k in 0..2 {
                    let on = [Offset::on(&faces[k].surface), across.clone()];
                    let mut q = p + into[k] * self.r;
                    for _ in 0..40 {
                        q = settle(&on, q)?;
                        q = p + (q - p).normalize() * self.r;
                    }
                    touch[k] = settle(&on, q)?;
                }
                let middle = (touch[0] + touch[1]) * 0.5;
                Section { center: middle, touch, middle }
            }
        };
        // Beyond a curved face's axis the conditions are met on its far side.
        let near = (0..2).all(|k| faces[k].surface.distance(section.touch[k]) <= self.tol && faces[k].outward(section.touch[k]).dot(n[k]) > 0.0);
        near.then_some(section)
    }

    /// The strip along an edge.
    fn strip(&self, e: EdgeId, outer: bool) -> Result<Strip, ShapeError> {
        let arc = self.b.edge_arc(e);
        let sides = self.sides[e.0];
        let faces = sides.map(|f| &self.b.faces[f.0]);
        let (p, d) = (arc.point(0.5), arc.direction(0.5));
        let no = |why: &str| fail(format!("the edge at {} {why}", at(p)));
        if !matches!(arc.curve, Curve::Line { .. } | Curve::Circle { .. }) {
            return no("is neither straight nor a circle");
        }
        let outside = faces[0].outward(p) + faces[1].outward(p);
        if outside.length() < 0.02 {
            return no("is too sharp: its faces lie almost on each other");
        }
        let section = self.section(e, outer, p, d).ok_or_else(|| self.too_large(p))?;
        let [a, b] = section.touch;
        let (surface, contact, fence) = match arc.curve {
            Curve::Line { origin, dir } => {
                // Faces that run along the edge: flat ones and cylinders.
                for s in [0.0, 1.0] {
                    let there = self.section(e, outer, arc.point(s), d);
                    if there.is_none_or(|t| (0..2).any(|k| (t.touch[k] - section.touch[k]).cross(d).length() > self.tol)) {
                        return no("is straight, but its faces do not keep their angle along it");
                    }
                }
                let t = (p - origin).dot(dir);
                let contact = [a, b].map(|q| Curve::Line { origin: q - dir * t, dir });
                let surface = match self.kind {
                    Kind::Round => {
                        Surface::Cylinder { origin: section.center, axis: d, ref_dir: (a - section.center).normalize(), radius: self.r }
                    }
                    Kind::Bevel => Surface::Plane { origin: a, normal: d.cross(b - a).normalize() },
                };
                let fence = [0, 1].map(|k| Surface::Plane { origin: section.touch[k], normal: faces[k].outward(section.touch[k]).cross(d).normalize() });
                (surface, contact, fence)
            }
            Curve::Circle { center, axis, ref_dir, .. } => {
                let round = |s: &Surface| match *s {
                    Surface::Plane { normal, .. } => normal.cross(axis).length() < 1e-9,
                    Surface::Sphere { center: c, .. } => (c - center).cross(axis).length() <= self.tol,
                    _ => s.revolution().is_some_and(|(o, a, _)| a.cross(axis).length() < 1e-9 && (o - center).cross(axis).length() <= self.tol),
                };
                if !faces.iter().all(|f| round(&f.surface)) {
                    return no("is a circle, but its faces do not both run round the same axis");
                }
                let radial = (p - center).normalize();
                let flat = |q: Vec3| [(q - center).dot(radial), (q - center).dot(axis)];
                let [fa, fb, fc] = [a, b, section.center].map(flat);
                if fa[0].min(fb[0]).min(fc[0]) <= 1e3 * self.tol {
                    return Err(self.too_large(p));
                }
                let contact = [fa, fb].map(|q| Curve::Circle { center: center + axis * q[1], axis, ref_dir, radius: q[0] });
                let surface = match self.kind {
                    Kind::Round => Surface::Torus { origin: center + axis * fc[1], axis, ref_dir, major_radius: fc[0], minor_radius: self.r },
                    Kind::Bevel => turned_line(center, axis, ref_dir, fa, fb),
                };
                let fence = [0, 1].map(|k| {
                    let q = [fa, fb][k];
                    if faces[k].outward(section.touch[k]).dot(axis).abs() > 0.7 {
                        Surface::Cylinder { origin: center, axis, ref_dir, radius: q[0] }
                    } else {
                        Surface::Plane { origin: center + axis * q[1], normal: axis }
                    }
                });
                (surface, contact, fence)
            }
            _ => unreachable!("refused above"),
        };
        let sense = surface.normal_at(section.middle).dot(outside) > 0.0;
        Ok(Strip { edge: e, sides, outer, surface, sense, contact, fence })
    }

    /// The section at an edge's start or end.
    fn section_at(&self, strip: &Strip, end: (EdgeId, bool)) -> Result<Section, ShapeError> {
        let arc = self.b.edge_arc(strip.edge);
        let s = if end.1 { 0.0 } else { 1.0 };
        let p = arc.point(s);
        self.section(strip.edge, strip.outer, p, arc.direction(s)).ok_or_else(|| self.too_large(p))
    }

    /// Straight across a strip from its first face to its second.
    fn across(&self, s: &Section) -> Option<Arc> {
        let [a, b] = s.touch;
        if self.kind == Kind::Bevel {
            return Some(line_arc(a, b));
        }
        let x = (a - s.center).normalize();
        let axis = x.cross(s.middle - s.center).normalize();
        arc_through(Curve::Circle { center: s.center, axis, ref_dir: x, radius: self.r }, a, s.middle, b)
    }

    // ───────────────────────── At a corner ──────────────────────────

    /// Two picked edges run on into each other.
    fn run_on(
        &self,
        strips: &BTreeMap<EdgeId, Strip>,
        picked: [(EdgeId, bool); 2],
        others: &[(EdgeId, bool)],
        p: Vec3,
        ends: &mut Ends,
        caps: &mut Caps,
    ) -> Result<(), ShapeError> {
        let [s, t] = [self.section_at(&strips[&picked[0].0], picked[0])?, self.section_at(&strips[&picked[1].0], picked[1])?];
        // One starts where the other ends, or they run head to head.
        let same = |a: Vec3, b: Vec3| (a - b).length() <= 100.0 * self.tol;
        if !(same(s.touch[0], t.touch[0]) && same(s.touch[1], t.touch[1]) || same(s.touch[0], t.touch[1]) && same(s.touch[1], t.touch[0])) {
            return fail(format!("the faces turn sharply at {} between two edges that run on into each other", at(p)));
        }
        for (end, section) in picked.into_iter().zip([s, t]) {
            for k in 0..2 {
                // The very same points for both.
                let q = if same(section.touch[k], s.touch[0]) { s.touch[0] } else { s.touch[1] };
                ends.insert((strips[&end.0].sides[k], end.0, end.1), q);
            }
            caps.insert(end, vec![self.across(&section).ok_or_else(|| self.too_large(p))?]);
        }
        for &(e, start) in others {
            let arc = self.b.edge_arc(e);
            let q = s
                .touch
                .into_iter()
                .find(|&q| arc.curve.distance(q) <= 100.0 * self.tol)
                .ok_or_else(|| ShapeError(format!("an edge that is not picked ends at {} in the middle of one that is", at(p))))?;
            for f in self.sides[e.0] {
                ends.insert((f, e, start), q);
            }
        }
        Ok(())
    }

    /// One picked edge runs out in the face across its end: that face, and
    /// the arc in which the strip cuts it.
    fn run_out(&self, strip: &Strip, end: (EdgeId, bool), others: [(EdgeId, bool); 2], p: Vec3, ends: &mut Ends) -> Result<(FaceId, Arc), ShapeError> {
        let section = self.section_at(strip, end)?;
        let awkward = || ShapeError(format!("the edges at {} meet at too flat an angle; pick the edge that runs on from there too", at(p)));
        // The third face is the one that both other edges border.
        let [c, d] = others.map(|o| self.sides[o.0.0]);
        let third = c.into_iter().find(|f| d.contains(f) && !strip.sides.contains(f)).ok_or_else(awkward)?;
        let face = &self.b.faces[third.0];
        let mut touch = [p; 2];
        for (k, q) in touch.iter_mut().enumerate() {
            let side = strip.sides[k];
            let &(e, start) = others.iter().find(|o| self.sides[o.0.0].contains(&side)).ok_or_else(awkward)?;
            if self.b.turn_at(e, self.sides[e.0]) == 0.0 {
                return Err(awkward());
            }
            let on = [Offset::on(&self.b.faces[side.0].surface), Offset::on(&face.surface), Offset::on(&strip.fence[k])];
            *q = settle(&on, section.touch[k]).ok_or_else(awkward)?;
            ends.insert((side, end.0, end.1), *q);
            for f in self.sides[e.0] {
                ends.insert((f, e, start), *q);
            }
        }
        let cut = crossing_arc(&strip.surface, &face.surface, touch[0], section.middle, touch[1], self.tol).ok_or_else(awkward)?;
        Ok((third, cut))
    }

    /// The face that two strips share, as which side of each it is.
    fn shared(a: &Strip, b: &Strip) -> Option<(usize, usize)> {
        (0..4).map(|i| (i / 2, i % 2)).find(|&(i, j)| a.sides[i] == b.sides[j])
    }

    /// Two picked edges meet at an angle, with a third edge between the faces
    /// they do not share.
    fn mitre(
        &self,
        strips: &BTreeMap<EdgeId, Strip>,
        picked: [(EdgeId, bool); 2],
        other: (EdgeId, bool),
        p: Vec3,
        ends: &mut Ends,
        caps: &mut Caps,
    ) -> Result<(), ShapeError> {
        let [s, t] = [&strips[&picked[0].0], &strips[&picked[1].0]];
        let uneven = || ShapeError(format!("the strips along two edges do not fit together at {}; pick the third edge there too", at(p)));
        let (i, j) = Self::shared(s, t).ok_or_else(uneven)?;
        let surface = |f: FaceId| Offset::on(&self.b.faces[f.0].surface);
        let sections = [self.section_at(s, picked[0])?, self.section_at(t, picked[1])?];
        let guess = p + (sections[0].touch[i] - p) + (sections[1].touch[j] - p);
        let top = settle(&[surface(s.sides[i]), Offset::on(&s.fence[i]), Offset::on(&t.fence[j])], guess).ok_or_else(uneven)?;
        let low = settle(&[surface(s.sides[1 - i]), surface(t.sides[1 - j]), Offset::on(&s.fence[1 - i])], sections[0].touch[1 - i]).ok_or_else(uneven)?;
        if t.fence[1 - j].distance(low) > 100.0 * self.tol || s.outer != t.outer {
            return Err(uneven());
        }
        let by = (sections[0].middle + sections[1].middle) * 0.5;
        let seam = crossing_arc(&s.surface, &t.surface, top, by, low, self.tol).ok_or_else(uneven)?;
        for (strip, end, k) in [(s, picked[0], i), (t, picked[1], j)] {
            ends.insert((strip.sides[k], end.0, end.1), top);
            ends.insert((strip.sides[1 - k], end.0, end.1), low);
            caps.insert(end, vec![if k == 0 { seam.clone() } else { seam.reversed() }]);
        }
        for f in self.sides[other.0.0] {
            ends.insert((f, other.0, other.1), low);
        }
        Ok(())
    }

    /// All three edges of a corner are picked. Returns the piece that fills it.
    fn corner(
        &self,
        strips: &BTreeMap<EdgeId, Strip>,
        picked: [(EdgeId, bool); 3],
        p: Vec3,
        ends: &mut Ends,
        caps: &mut Caps,
    ) -> Result<Option<Wall>, ShapeError> {
        let all = picked.map(|e| &strips[&e.0]);
        if all.iter().any(|s| s.outer != all[0].outer) {
            return fail(format!("outer and inner edges meet at {}; do the inner ones first, then the outer ones", at(p)));
        }
        let uneven = || ShapeError(format!("the strips along three edges do not fit together at {}", at(p)));
        let sections: Vec<Section> = (0..3).map(|k| self.section_at(all[k], picked[k])).collect::<Result<_, _>>()?;
        let face = |f: FaceId| &self.b.faces[f.0];
        // Where two strips meet on the face they share.
        let mut touch: BTreeMap<FaceId, Vec3> = BTreeMap::new();
        for (a, b) in [(0, 1), (1, 2), (2, 0)] {
            let (i, j) = Self::shared(all[a], all[b]).ok_or_else(uneven)?;
            let guess = p + (sections[a].touch[i] - p) + (sections[b].touch[j] - p);
            let on = [Offset::on(&face(all[a].sides[i]).surface), Offset::on(&all[a].fence[i]), Offset::on(&all[b].fence[j])];
            touch.insert(all[a].sides[i], settle(&on, guess).ok_or_else(uneven)?);
        }
        if touch.len() != 3 {
            return Err(uneven());
        }
        for (s, end) in all.iter().zip(picked) {
            for k in 0..2 {
                ends.insert((s.sides[k], end.0, end.1), touch[&s.sides[k]]);
            }
        }
        if self.kind == Kind::Bevel {
            let start = sections.iter().fold(Vec3::new(0.0, 0.0, 0.0), |sum, s| sum + s.middle) * (1.0 / 3.0);
            let tip = settle(&[Offset::on(&all[0].surface), Offset::on(&all[1].surface), Offset::on(&all[2].surface)], start).ok_or_else(uneven)?;
            for k in 0..3 {
                // From the face shared with one neighbour to the tip, and on
                // to the face shared with the other.
                let half = |side: usize| {
                    let other = (0..3).find(|&o| o != k && all[o].sides.contains(&all[k].sides[side])).ok_or_else(uneven)?;
                    let q = touch[&all[k].sides[side]];
                    crossing_arc(&all[k].surface, &all[other].surface, q, (q + tip) * 0.5, tip, self.tol).ok_or_else(uneven)
                };
                caps.insert(picked[k], vec![half(0)?, half(1)?.reversed()]);
            }
            return Ok(None);
        }
        let sign = if all[0].outer { -1.0 } else { 1.0 };
        let off: Vec<Offset> = touch.keys().map(|&f| Offset::from_face(face(f), sign * self.r)).collect();
        let center = settle(&off, sections[0].center).ok_or_else(uneven)?;
        let mut arcs = Vec::new();
        for k in 0..3 {
            let [a, b] = all[k].sides.map(|f| touch[&f]);
            let round = |q: Vec3| ((q - center).length() - self.r).abs() <= 100.0 * self.tol;
            if !round(a) || !round(b) {
                return Err(uneven());
            }
            let middle = center + ((a - center) + (b - center)).normalize() * self.r;
            let arc = self.across(&Section { center, touch: [a, b], middle }).ok_or_else(uneven)?;
            // The ball's piece has the strip on its other side.
            arcs.push(if picked[k].1 { arc.reversed() } else { arc.clone() });
            caps.insert(picked[k], vec![arc]);
        }
        let (x, z) = (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        let surface = Surface::Sphere { center, axis: z, ref_dir: x, radius: self.r };
        Ok(Some(Wall { surface, sense: all[0].outer, arcs }))
    }

    // ───────────────────────── Putting together ─────────────────────

    /// The stretch of `curve` that a face runs along instead of an edge, from
    /// one new end to the other. None if nothing is left of it.
    fn stretch(&self, curve: &Curve, edge: &Arc, from: Option<Vec3>, to: Option<Vec3>) -> Option<Arc> {
        let near = |p: Vec3, t: f64| {
            let x = curve.param_of(p);
            curve.period().map_or(x, |turn| x + ((t - x) / turn).round() * turn)
        };
        let (t0, t1) = (from.map_or(edge.t0, |p| near(p, edge.t0)), to.map_or(edge.t1, |p| near(p, edge.t1)));
        let long = (curve.point_at(t1) - curve.point_at(t0)).length();
        let closed = edge.curve.period().is_some_and(|turn| edge.t1 - edge.t0 > turn - 1e-9);
        (t1 > t0 && (closed || long > 1e3 * self.tol)).then(|| Arc { curve: curve.clone(), t0, t1, forward: true })
    }

    fn build(
        &self,
        strips: &BTreeMap<EdgeId, Strip>,
        ends: &Ends,
        caps: &Caps,
        mut walls: Vec<Wall>,
        mut added: BTreeMap<FaceId, Vec<Arc>>,
    ) -> Result<Brep, ShapeError> {
        let before = patches(self.b);
        let mut contacts: BTreeMap<EdgeId, [Option<Arc>; 2]> = BTreeMap::new();
        for (f, face) in self.b.faces.iter().enumerate() {
            let id = FaceId(f);
            let mut arcs = Vec::new();
            // Those that are new, by place in `arcs`.
            let mut new = Vec::new();
            for (e, forward) in true_edges(self.b, id, &self.sides) {
                let edge = self.b.edge_arc(e);
                let [from, to] = [true, false].map(|start| ends.get(&(id, e, start)).copied());
                let strip = strips.get(&e);
                let k = usize::from(!forward);
                let curve = strip.map_or(&edge.curve, |s| &s.contact[k]);
                let arc = self.stretch(curve, &edge, from, to).ok_or_else(|| self.too_large(edge.point(0.5)))?;
                if let Some(s) = strip {
                    // The ball must touch the face itself, not its surface
                    // beyond the outline or over a hole.
                    if s.outer
                        && let Some(p) = (0..=32).map(|i| arc.point(i as f64 / 32.0)).find(|&p| before[f].place(p, 10.0 * self.tol) == Place::Out)
                    {
                        return Err(self.too_large(p));
                    }
                    contacts.entry(e).or_default()[k] = Some(arc.clone());
                    new.push(arcs.len());
                }
                arcs.push(Arc { forward, ..arc });
            }
            for a in added.remove(&id).unwrap_or_default() {
                new.push(arcs.len());
                arcs.push(a);
            }
            for &i in &new {
                for j in (0..arcs.len()).filter(|&j| j != i && !(new.contains(&j) && j < i)) {
                    if let Some(p) = arcs_meet(&arcs[i], &arcs[j], self.tol) {
                        return Err(self.too_large(p));
                    }
                }
            }
            walls.push(Wall { surface: face.surface.clone(), sense: face.sense, arcs });
        }
        for (e, s) in strips {
            let [a, b] = contacts.remove(e).unwrap_or_default();
            let (Some(a), Some(b)) = (a, b) else { return fail("an edge lacks one of its faces") };
            // The first face runs along it forwards, so the strip backwards.
            let mut arcs = vec![Arc { forward: false, ..a }, Arc { forward: true, ..b }];
            arcs.extend(caps.get(&(*e, true)).into_iter().flatten().cloned());
            arcs.extend(caps.get(&(*e, false)).into_iter().flatten().rev().map(Arc::reversed));
            walls.push(Wall { surface: s.surface.clone(), sense: s.sense, arcs });
        }
        let out = assemble(walls, self.size).map_err(|e| {
            let what = if self.kind == Kind::Round { "radius" } else { "distance" };
            ShapeError(format!("the {what} {} is too large somewhere, or what it makes at two edges runs into each other: {e}", self.r))
        })?;
        // Sound faces can still enclose the wrong thing.
        let (was, now) = (self.b.volume(), out.volume());
        let outer = strips.values().all(|s| s.outer).then_some(now < was);
        let inner = strips.values().all(|s| !s.outer).then_some(now > was);
        if outer.or(inner) == Some(false) || now <= 0.0 {
            return fail("the new faces do not fit together; try a smaller size");
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BooleanOp, Corner, Profile, Ring};
    use std::f64::consts::PI;

    fn v(x: f64, y: f64, z: f64) -> Vec3 {
        Vec3::new(x, y, z)
    }
    const X: Vec3 = Vec3::new(1.0, 0.0, 0.0);
    const Z: Vec3 = Vec3::new(0.0, 0.0, 1.0);

    /// Its volume, if it is valid and its mesh agrees.
    fn sound(b: Result<Brep, ShapeError>) -> f64 {
        let b = b.unwrap();
        assert_eq!(b.validate(), Ok(()));
        let mesh: f64 = b.tessellate().iter().map(|[p, q, r]| p.dot(q.cross(*r)) / 6.0).sum();
        assert!((mesh - b.volume()).abs() < 0.01 * b.volume(), "{mesh} {}", b.volume());
        b.volume()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9 * b.abs().max(1.0)
    }

    /// What a rounding takes off along one unit of a square edge.
    fn off(r: f64) -> f64 {
        (1.0 - PI / 4.0) * r * r
    }

    /// How far the middle of that piece lies from either face.
    fn middle(r: f64) -> f64 {
        r * (10.0 - 3.0 * PI) / (12.0 - 3.0 * PI)
    }

    #[test]
    fn a_box_is_rounded_all_over() {
        let (a, b, c, r) = (30.0, 20.0, 10.0, 2.0);
        let block = Brep::make_box(v(1.0, 2.0, 3.0), a, b, c);
        let (x, y, z) = (a - 2.0 * r, b - 2.0 * r, c - 2.0 * r);
        let exact = x * y * z + 2.0 * r * (x * y + y * z + z * x) + PI * r * r * (x + y + z) + 4.0 / 3.0 * PI * r.powi(3);
        let out = block.rounded(&[Pick::All], r);
        assert_eq!(out.as_ref().unwrap().counts().2, 26);
        assert!(close(sound(out), exact));
    }

    #[test]
    fn a_box_is_bevelled_all_over() {
        let d = 2.0;
        let block = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 20.0, 10.0);
        let out = block.bevelled(&[Pick::All], d);
        assert_eq!(out.as_ref().unwrap().counts().2, 18);
        // Along each edge a prism of d²/2 as long as the edge. At a corner
        // the three prisms overlap: d³/3 each two, d³/4 all three.
        let exact = 6000.0 - d * d / 2.0 * 4.0 * 60.0 + 8.0 * d.powi(3) * (3.0 / 3.0 - 1.0 / 4.0);
        assert!(close(sound(out), exact));
    }

    #[test]
    fn some_edges_run_out_or_meet_in_a_mitre() {
        let block = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 20.0, 10.0);
        let r = 3.0;
        // Four upright edges run out in the top and bottom.
        assert!(close(sound(block.rounded(&[Pick::Along(Z)], r)), 6000.0 - 4.0 * 10.0 * off(r)));
        assert!(close(sound(block.bevelled(&[Pick::Along(Z)], r)), 6000.0 - 4.0 * 10.0 * r * r / 2.0));
        // Round the top: at each corner two pieces share what they take off,
        // at depth h a square of side r − √(r² − (r−h)²).
        let n = 20_000;
        let side = |h: f64| r - (r * r - (r - h) * (r - h)).sqrt();
        let shared: f64 = (0..n).map(|i| side(r * (i as f64 + 0.5) / n as f64).powi(2) * r / n as f64).sum();
        let exact = 6000.0 - 100.0 * off(r) + 4.0 * shared;
        let got = sound(block.rounded(&[Pick::Side(Z)], r));
        assert!((got - exact).abs() < 1e-3, "{got} {exact}");
        let exact = 6000.0 - 100.0 * r * r / 2.0 + 4.0 * r.powi(3) / 3.0;
        assert!(close(sound(block.bevelled(&[Pick::Side(Z)], r)), exact));
    }

    #[test]
    fn rims_of_rods_and_holes() {
        let rod = Brep::make_cylinder(v(3.0, 0.0, 1.0), 5.0, 8.0);
        // Pappus: the corner piece's area times the way its middle goes.
        let ring = |r: f64, at: f64| 2.0 * PI * at * off(r);
        let exact = PI * 25.0 * 8.0 - 2.0 * ring(1.5, 5.0 - middle(1.5));
        assert!(close(sound(rod.rounded(&[Pick::Round], 1.5)), exact));
        let exact = PI * 25.0 * 8.0 - 2.0 * PI * (5.0 - 0.5) * 1.5 * 1.5 / 2.0;
        assert!(close(sound(rod.bevelled(&[Pick::Side(Z)], 1.5)), exact));

        let plate = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 20.0, 5.0);
        let hole = Brep::make_cylinder(v(15.0, 10.0, -1.0), 4.0, 9.0);
        let drilled = plate.boolean(&hole, BooleanOp::Difference).unwrap();
        let exact = 3000.0 - PI * 16.0 * 5.0 - 2.0 * ring(1.0, 4.0 + middle(1.0));
        assert!(close(sound(drilled.rounded(&[Pick::Round], 1.0)), exact));
        // A boss: its foot is filled, its top rounded.
        let boss = plate.boolean(&Brep::make_cylinder(v(15.0, 10.0, 2.0), 4.0, 9.0), BooleanOp::Union).unwrap();
        let whole = 3000.0 + PI * 16.0 * 6.0;
        let filled = boss.rounded(&[Pick::Inner], 2.0);
        assert!(close(sound(filled.clone()), whole + ring(2.0, 4.0 + middle(2.0))));
        let both = filled.unwrap().rounded(&[Pick::Side(Z)], 1.0);
        assert!(close(sound(both), whole + ring(2.0, 4.0 + middle(2.0)) - ring(1.0, 4.0 - middle(1.0))));
        let both = boss.rounded(&[Pick::Round], 1.0);
        assert!(close(sound(both), whole + ring(1.0, 4.0 + middle(1.0)) - ring(1.0, 4.0 - middle(1.0))));
    }

    #[test]
    fn a_rounding_follows_smooth_corners() {
        // A plate with two rounded corners and a half-round end.
        let (b, q) = ((PI / 8.0).tan(), |x, y, bulge| Corner { point: v(x, y, 0.0), bulge });
        let outline = vec![q(0.0, 0.0, 0.0), q(26.0, 0.0, b), q(30.0, 4.0, 0.0), q(30.0, 16.0, b), q(26.0, 20.0, 0.0), q(0.0, 20.0, 1.0)];
        let plate = Brep::extrude(&Profile::new(Ring::Path(outline)), 6.0);
        let r = 1.5;
        let arcs = PI * (4.0 - middle(r)) + PI * (10.0 - middle(r));
        let exact = plate.volume() - off(r) * (26.0 + 12.0 + 26.0 + arcs);
        // One edge picked: the rest of the rim comes along.
        assert!(close(sound(plate.rounded(&[Pick::Near(v(15.0, 0.0, 6.0))], r)), exact));
        assert!(close(sound(plate.rounded(&[Pick::Side(Z)], r)), exact));
        // The same in two steps: upright corners first, then both rims.
        let block = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 20.0, 6.0);
        let soft = block.rounded(&[Pick::Along(Z)], 4.0).unwrap();
        let exact = soft.volume() - 2.0 * off(r) * (2.0 * (22.0 + 12.0) + 2.0 * PI * (4.0 - middle(r)));
        assert!(close(sound(soft.rounded(&[Pick::All], r)), exact));
        sound(soft.bevelled(&[Pick::All], r));
    }

    #[test]
    fn inner_corners_of_a_pocket() {
        let block = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 20.0, 10.0);
        let pocket = block.boolean(&Brep::make_box(v(5.0, 5.0, 4.0), 20.0, 10.0, 10.0), BooleanOp::Difference).unwrap();
        let r = 1.0;
        let out = pocket.rounded(&[Pick::Inner], r);
        // Four upright edges, four round the floor, four corners of a ball.
        let corner = r.powi(3) * (1.0 - PI / 6.0);
        let straight = 4.0 * 5.0 + 2.0 * (18.0 + 8.0);
        assert!(close(sound(out.clone()), pocket.volume() + off(r) * straight + 4.0 * corner));
        // Then the rim above, which now runs round smoothly.
        sound(out.unwrap().rounded(&[Pick::Near(v(15.0, 5.0, 10.0))], 0.5));
    }

    #[test]
    fn slanting_faces() {
        // A prism with three unlike angles, then with a slanted end.
        let roof = Brep::extrude(&Profile::new(Ring::Polygon(vec![v(0.0, 0.0, 0.0), v(20.0, 0.0, 0.0), v(8.0, 9.0, 0.0)])), 30.0);
        let r = 1.0;
        let angles = [(20.0_f64, 0.0_f64, 8.0_f64, 9.0_f64), (-20.0, 0.0, -12.0, 9.0), (-8.0, -9.0, 12.0, -9.0)]
            .map(|(a, b, c, d)| ((a * c + b * d) / (a.hypot(b) * c.hypot(d))).acos());
        let exact: f64 = angles.iter().map(|w| r * r * (1.0 / (w / 2.0).tan() - (PI - w) / 2.0)).sum();
        assert!(close(sound(roof.rounded(&[Pick::Along(Z)], r)), roof.volume() - 30.0 * exact));
        let end = Brep::make_box(v(-20.0, -20.0, 20.0), 60.0, 60.0, 40.0).rotated(v(0.0, 0.0, 20.0), X, 0.3);
        let cut = roof.boolean(&end, BooleanOp::Difference).unwrap();
        assert!(sound(cut.rounded(&[Pick::Along(Z)], r)) < cut.volume());
        sound(cut.bevelled(&[Pick::Along(Z)], r));
        // All of it: corners of unlike angles are still filled by a ball.
        sound(cut.rounded(&[Pick::All], r));
    }

    #[test]
    fn rounded_solids_go_into_booleans() {
        let block = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 20.0, 10.0).rounded(&[Pick::All], 2.0).unwrap();
        let hole = Brep::make_cylinder(v(15.0, 10.0, -1.0), 4.0, 19.0);
        let out = block.boolean(&hole, BooleanOp::Difference).unwrap();
        assert!((out.volume() - (block.volume() - PI * 160.0)).abs() < 1e-6);
        // And through the rounding itself.
        let slanted = Brep::make_cylinder(v(0.0, 0.0, -9.0), 1.0, 40.0).rotated(v(0.0, 0.0, 0.0), v(1.0, 1.0, 0.0).normalize(), 0.5);
        let (cut, common) = (block.boolean(&slanted, BooleanOp::Difference).unwrap(), block.boolean(&slanted, BooleanOp::Intersection).unwrap());
        assert!((cut.volume() + common.volume() - block.volume()).abs() < 1e-5);
    }

    #[test]
    fn what_cannot_be_done_is_refused_with_the_place() {
        let block = Brep::make_box(v(0.0, 0.0, 0.0), 30.0, 20.0, 10.0);
        let says = |r: Result<Brep, ShapeError>, what: &str| {
            let e = r.map(|b| b.volume()).unwrap_err().0;
            assert!(e.contains(what), "{e}");
        };
        says(block.rounded(&[Pick::All], 5.0), "too large near");
        says(block.rounded(&[Pick::All], 7.0), "too large near");
        // Both rims of a wall that is thinner than two radii.
        let tube = Brep::revolve(&[[8.0, 0.0], [10.0, 0.0], [10.0, 9.0], [8.0, 9.0]]);
        says(tube.rounded(&[Pick::Side(v(0.0, 0.0, 1.0))], 1.5), "the radius 1.5 is too large");
        says(block.rounded(&[Pick::All], 0.0), "must be more than 0");
        says(block.rounded(&[Pick::Inner], 1.0), "no edge is picked");
        says(Brep::make_cylinder(v(0.0, 0.0, 0.0), 2.0, 9.0).rounded(&[Pick::All], 2.0), "too large near");
        // A rounding that would run into a hole beside it.
        let plate = block.boolean(&Brep::make_cylinder(v(4.0, 10.0, -1.0), 2.0, 19.0), BooleanOp::Difference).unwrap();
        says(plate.rounded(&[Pick::Along(v(0.0, 1.0, 0.0))], 3.0), "too large near");
        sound(plate.rounded(&[Pick::Side(Z)], 0.9));
        // A saddle-shaped edge.
        let (a, b) = (Brep::make_cylinder(v(0.0, 0.0, -9.0), 4.0, 18.0), Brep::make_cylinder(v(0.0, 0.0, 0.0), 2.0, 9.0).rotated(v(0.0, 0.0, 0.0), X, PI / 2.0));
        says(a.boolean(&b, BooleanOp::Union).unwrap().rounded(&[Pick::Inner], 0.5), "neither straight nor a circle");
        // Four edges meet where two walls cross a floor's edge.
        let mut tip = Brep::make_box(v(-9.0, -9.0, 0.0), 18.0, 18.0, 9.0);
        for k in 0..4 {
            // The half-space x + z > 9, turned to each side.
            let side = Brep::make_box(v(0.0, -40.0, -40.0), 80.0, 80.0, 80.0).rotated(v(0.0, 0.0, 0.0), v(0.0, 1.0, 0.0), -PI / 4.0);
            tip = tip.boolean(&side.translated(v(9.0, 0.0, 0.0)).rotated(v(0.0, 0.0, 0.0), Z, k as f64 * PI / 2.0), BooleanOp::Difference).unwrap();
        }
        assert!((tip.volume() - 18.0 * 18.0 * 9.0 / 3.0).abs() < 1e-6, "{}", tip.volume());
        says(tip.rounded(&[Pick::All], 1.0), "4 edges meet at (0, 0, 9)");
    }
}
