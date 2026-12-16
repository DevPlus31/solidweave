//! Solids made by carrying a profile along: a sweep along a route in space, a
//! loft from one outline to the next, and a screw thread.
//!
//! - **Sweep.** The route is straight stretches joined by round bends. A
//!   stretch is an extrusion and a bend a part of a revolution, so every face
//!   is exact. Only their walls are kept, and sewn into one solid.
//! - **Loft.** Between two outlines lie surfaces this kernel has no exact form
//!   for, so it is made of flat facets: a few large ones between polygons of
//!   as many corners, narrow ones between curved outlines. Circles above each
//!   other are the exception: their cones are exact.
//! - **Thread.** A screw's flank is no surface of this kernel either. It is
//!   made of narrow triangles with their corners on the exact thread.

use crate::curved::{Patch, patches, sew};
use crate::local::{ShapeError, Wall, assemble, at, fail, line_arc};
use crate::trim::{Arc, P2};
use crate::{Brep, Corner, Profile, Ring, Surface, Vec3, VertexId, newell_normal, ring};
use std::collections::HashMap;
use std::f64::consts::{PI, TAU};

// ───────────────────────────── Sweep ────────────────────────────

/// A point of a route, and the radius of the bend there (0 at its ends).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoutePoint {
    pub point: Vec3,
    pub round: f64,
}

/// Where the profile is on its way: its origin, and its x, y and forward
/// directions.
#[derive(Debug, Clone, Copy)]
struct Frame {
    o: Vec3,
    x: Vec3,
    y: Vec3,
    d: Vec3,
}

impl Frame {
    /// At the start of a route: y as far up as it can be, so that a profile
    /// keeps its own up. Going straight up or down, x stays x.
    fn start(o: Vec3, d: Vec3) -> Frame {
        let up = Vec3::new(0.0, 0.0, 1.0);
        let y = up - d * up.dot(d);
        if y.length() < 1e-6 {
            let x = Vec3::new(1.0, 0.0, 0.0);
            return Frame { o, x, y: d.cross(x).normalize(), d };
        }
        let y = y.normalize();
        Frame { o, x: y.cross(d), y, d }
    }

    /// A solid made with its origin, x, y and z here at `o`, `x`, `y`, `z`.
    fn place(b: &Brep, o: Vec3, x: Vec3, y: Vec3, z: Vec3) -> Brep {
        let turn = |v: Vec3| x * v.x + y * v.y + z * v.z;
        b.carried(&turn, &|p| o + turn(p))
    }

    fn extruded(&self, profile: &Profile, length: f64) -> Brep {
        Frame::place(&Brep::extrude(profile, length), self.o, self.x, self.y, self.d)
    }
}

/// A patch without its inside and outside.
fn turned_inside_out(p: Patch) -> Patch {
    let back = |loops: Vec<Vec<Arc>>| loops.iter().map(|lp| lp.iter().rev().map(Arc::reversed).collect()).collect();
    match p {
        Patch::Flat { origin, normal, loops } => Patch::Flat { origin, normal: -normal, loops: back(loops) },
        Patch::Curved { surface, sense, rect } => Patch::Curved { surface, sense: !sense, rect },
        Patch::Trimmed { surface, sense, loops, edges } => {
            Patch::Trimmed { surface, sense: !sense, loops: back(loops), edges: edges.iter().map(Arc::reversed).collect() }
        }
    }
}

/// The patches that are walls rather than ends: those ends are flat and
/// square to one of `ways`.
fn walls(b: &Brep, ways: &[Vec3]) -> Vec<Patch> {
    let end = |p: &Patch| matches!(p, Patch::Flat { normal, .. } if ways.iter().any(|w| normal.dot(*w).abs() > 1.0 - 1e-9));
    patches(b).into_iter().filter(|p| !end(p)).collect()
}

impl Brep {
    /// The solid a profile sweeps on its way along a route. The profile's
    /// origin follows the route and its plane stays square to it, without
    /// twisting. At the start its y points as far up (+Z) as it can, and its x
    /// to the right, looking back along the route; going straight up, x and y
    /// are the world's.
    pub fn sweep(profile: &Profile, route: &[RoutePoint]) -> Result<Brep, ShapeError> {
        profile.validate().map_err(|e| ShapeError(format!("invalid profile: {e}")))?;
        let level = profile.outer.corners().map_or(0.0, |c| c[0].point.z);
        let profile = &profile.translated(Vec3::new(0.0, 0.0, -level));
        let n = route.len();
        if n < 2 {
            return fail("a route needs at least 2 points");
        }
        let mut ways = Vec::new();
        for w in route.windows(2) {
            let d = w[1].point - w[0].point;
            if d.length() < 1e-6 {
                return fail(format!("two points of the route are both at {}", at(w[0].point)));
            }
            ways.push((d.normalize(), d.length()));
        }
        // Each bend: how far it starts before its corner, and its angle.
        let mut bends = vec![(0.0, 0.0); n];
        for k in 1..n - 1 {
            let (a, b) = (ways[k - 1].0, ways[k].0);
            let angle = a.cross(b).length().atan2(a.dot(b));
            if angle < 1e-7 {
                continue; // straight on
            }
            let p = route[k].point;
            if angle > PI - 1e-3 {
                return fail(format!("the route turns straight back at {}", at(p)));
            }
            if route[k].round <= 0.0 {
                return fail(format!("the route's corner at {} needs a bend radius: write it as (x, y, z, radius)", at(p)));
            }
            bends[k] = (route[k].round * (angle / 2.0).tan(), angle);
        }
        for k in 0..n - 1 {
            let (long, needed) = (ways[k].1, bends[k].0 + bends[k + 1].0);
            if needed > long + 1e-9 {
                return fail(format!(
                    "from {} to {} the route is {long:.4} long, but its bends take {needed:.4}: make their radius smaller",
                    at(route[k].point),
                    at(route[k + 1].point)
                ));
            }
        }

        let mut f = Frame::start(route[0].point, ways[0].0);
        let cap = |b: &Brep, way: Vec3| patches(b).into_iter().find(|p| matches!(p, Patch::Flat { normal, .. } if normal.dot(way) > 1.0 - 1e-9)).expect("an end");
        let mut all = vec![cap(&f.extruded(profile, 1.0), -f.d)];
        let mut pieces: Vec<Brep> = Vec::new();
        for k in 0..n - 1 {
            let length = ways[k].1 - bends[k].0 - bends[k + 1].0;
            if length > 1e-7 {
                let piece = f.extruded(profile, length);
                all.extend(walls(&piece, &[f.d]));
                pieces.push(piece);
                f.o = f.o + f.d * length;
            }
            let (back, angle) = bends[k + 1];
            if back > 0.0 {
                let next = ways[k + 1].0;
                let radius = route[k + 1].round;
                let side = (next - f.d * next.dot(f.d)).normalize();
                let (bend, end) = bent(profile, f, side, radius, angle).map_err(|e| ShapeError(format!("the bend at {}: {}", at(route[k + 1].point), e.0)))?;
                all.extend(bend.1);
                pieces.push(bend.0);
                f = Frame { d: next, ..end };
            }
        }
        all.push(cap(&Frame { o: f.o - f.d, ..f }.extruded(profile, 1.0), f.d));
        check_apart(&pieces)?;
        let size = pieces.iter().filter_map(Brep::bounding_box).map(|(lo, hi)| (hi - lo).length()).sum::<f64>().max(1.0);
        sew(all, 1e-8 * size).map_err(|e| ShapeError(format!("the sweep does not close: {e}")))
    }
}

type Bend = ((Brep, Vec<Patch>), Frame);

/// A bend towards `side`: its outside as a solid, its walls, and where it ends.
fn bent(profile: &Profile, f: Frame, side: Vec3, radius: f64, angle: f64) -> Result<Bend, ShapeError> {
    let widest = profile.outer.corners().map_or_else(
        || match &profile.outer {
            Ring::Circle { center, radius } => (f.x * center.x + f.y * center.y).dot(side) + radius,
            _ => unreachable!("only circles have no corners"),
        },
        |_| {
            // The profile turned so that its x points to the side.
            let turned = profile.outer.turned(-(side.dot(f.y)).atan2(side.dot(f.x)));
            turned.bounds().1[0]
        },
    );
    if radius <= widest + 1e-6 {
        return fail(format!("its radius of {radius} must be more than {widest:.4}, as far as the profile reaches towards the inside"));
    }
    // Round the bend's axis, outwards from it is x and along it is z; the
    // profile moves towards y.
    let (center, axis) = (f.o + side * radius, f.d.cross(side));
    let flat = |p: Vec3| {
        let q = f.x * p.x + f.y * p.y;
        Vec3::new(radius - q.dot(side), q.dot(axis), 0.0)
    };
    let turned = |r: &Ring| {
        let b = match r {
            Ring::Circle { center, radius } => {
                let c = flat(*center);
                Brep::make_torus_part(Vec3::new(0.0, 0.0, c.y), c.x, *radius, angle)
            }
            r => {
                // Seen this way it is a mirror image: arcs bend the other way.
                let corners: Vec<Corner> = r.corners().expect("not a circle").iter().map(|c| Corner { point: flat(c.point), bulge: -c.bulge }).collect();
                Brep::revolve_path_part(&corners, angle)
            }
        };
        Frame::place(&b, center, -side, f.d, axis)
    };
    let turn = |v: Vec3| v * angle.cos() + axis.cross(v) * angle.sin() + axis * (axis.dot(v) * (1.0 - angle.cos()));
    let end = Frame { o: center + turn(f.o - center), x: turn(f.x), y: turn(f.y), d: turn(f.d) };
    let outside = turned(&profile.outer);
    let mut all = walls(&outside, &[f.d, end.d]);
    for h in &profile.holes {
        all.extend(walls(&turned(h), &[f.d, end.d]).into_iter().map(turned_inside_out));
    }
    Ok(((outside, all), end))
}

/// Pieces of a sweep that do not follow each other must not meet.
fn check_apart(pieces: &[Brep]) -> Result<(), ShapeError> {
    let boxes: Vec<(Vec3, Vec3)> = pieces.iter().map(|p| p.bounding_box().expect("it has faces")).collect();
    for i in 0..pieces.len() {
        for j in i + 2..pieces.len() {
            let ((lo, hi), (lo2, hi2)) = (boxes[i], boxes[j]);
            let apart = |a: f64, b: f64, c: f64, d: f64| a > d || c > b;
            if apart(lo.x, hi.x, lo2.x, hi2.x) || apart(lo.y, hi.y, lo2.y, hi2.y) || apart(lo.z, hi.z, lo2.z, hi2.z) {
                continue;
            }
            let common = pieces[i].boolean(&pieces[j], crate::BooleanOp::Intersection);
            if !common.is_ok_and(|b| b.shells.is_empty()) {
                let middle = (Vec3::new(lo.x.max(lo2.x), lo.y.max(lo2.y), lo.z.max(lo2.z)) + Vec3::new(hi.x.min(hi2.x), hi.y.min(hi2.y), hi.z.min(hi2.z))) * 0.5;
                return fail(format!("the sweep runs into itself near {}", at(middle)));
            }
        }
    }
    Ok(())
}

// ───────────────────────────── Loft ─────────────────────────────

/// How finely curved outlines are cut into facets.
const FACET: f64 = 5.0 * PI / 180.0;

/// A ring as a polygon running counter-clockwise, with whether each corner is
/// one of the outline rather than a point of an arc.
fn as_polygon(r: &Ring) -> Vec<(P2, bool)> {
    let r = r.oriented(true);
    if let Ring::Circle { center, radius } = r {
        let n = (TAU / FACET).round() as usize;
        return (0..n).map(|k| k as f64 * TAU / n as f64).map(|a| ([center.x + radius * a.cos(), center.y + radius * a.sin()], false)).collect();
    }
    let c = r.corners().expect("not a circle");
    let mut out = Vec::new();
    for (i, a) in c.iter().enumerate() {
        out.push(([a.point.x, a.point.y], true));
        if a.bulge != 0.0 {
            let (o, _) = ring::arc_circle(a.point, c[(i + 1) % c.len()].point, a.bulge);
            let turn = 4.0 * a.bulge.atan();
            let pieces = (turn.abs() / FACET).ceil() as usize;
            let w = a.point - o;
            for k in 1..pieces {
                let (s, c) = (turn * k as f64 / pieces as f64).sin_cos();
                out.push(([o.x + w.x * c - w.y * s, o.y + w.x * s + w.y * c], false));
            }
        }
    }
    out
}

fn middle_of(points: &[(P2, bool)]) -> P2 {
    let (mut area, mut c) = (0.0, [0.0; 2]);
    let base = points[0].0;
    for (i, (p, _)) in points.iter().enumerate() {
        let q = points[(i + 1) % points.len()].0;
        let (a, b) = ([p[0] - base[0], p[1] - base[1]], [q[0] - base[0], q[1] - base[1]]);
        let w = a[0] * b[1] - a[1] * b[0];
        area += w;
        c = [c[0] + w * (a[0] + b[0]) / 3.0, c[1] + w * (a[1] + b[1]) / 3.0];
    }
    [base[0] + c[0] / area, base[1] + c[1] / area]
}

/// The outline's points as seen from its middle at rising angles, if every
/// ray from there meets it once.
struct Seen {
    middle: P2,
    /// (angle, point, corner), by angle from 0 to a full turn.
    points: Vec<(f64, P2, bool)>,
}

fn seen(points: &[(P2, bool)]) -> Option<Seen> {
    let m = middle_of(points);
    let angle = |p: P2| (p[1] - m[1]).atan2(p[0] - m[0]);
    let mut turned = 0.0;
    for i in 0..points.len() {
        let step = (angle(points[(i + 1) % points.len()].0) - angle(points[i].0)).rem_euclid(TAU);
        if !(1e-9..PI).contains(&step) {
            return None;
        }
        turned += step;
    }
    let mut out: Vec<(f64, P2, bool)> = points.iter().map(|&(p, corner)| (angle(p).rem_euclid(TAU), p, corner)).collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    ((turned - TAU).abs() < 1e-6).then_some(Seen { middle: m, points: out })
}

impl Seen {
    /// The point in direction `a` from the middle.
    fn at(&self, a: f64) -> P2 {
        let n = self.points.len();
        let next = self.points.partition_point(|p| p.0 < a - 1e-12);
        let (hi, lo) = (self.points[next % n], self.points[(next + n - 1) % n]);
        if (hi.0 - a).abs() < 1e-9 {
            return hi.1;
        }
        let (d, e) = ([a.cos(), a.sin()], [hi.1[0] - lo.1[0], hi.1[1] - lo.1[1]]);
        let w = [lo.1[0] - self.middle[0], lo.1[1] - self.middle[1]];
        // middle + t d = lo + s e
        let t = (w[0] * e[1] - w[1] * e[0]) / (d[0] * e[1] - d[1] * e[0]);
        [self.middle[0] + d[0] * t, self.middle[1] + d[1] * t]
    }
}

/// The same number of points on every outline, in step.
fn in_step(sections: &[(Profile, f64)]) -> Result<Vec<Vec<P2>>, ShapeError> {
    let polygons: Vec<Vec<(P2, bool)>> = sections.iter().map(|s| as_polygon(&s.0.outer)).collect();
    let n = polygons[0].len();
    if polygons.iter().all(|p| p.len() == n && p.iter().all(|q| q.1)) {
        // Polygons of as many corners: corner to corner, those first that lie
        // in the most alike places round the middle.
        let mut out: Vec<Vec<P2>> = vec![polygons[0].iter().map(|p| p.0).collect()];
        for p in &polygons[1..] {
            let last = out.last().expect("the first");
            let (m, o) = (middle_of(&last.iter().map(|&p| (p, true)).collect::<Vec<_>>()), middle_of(p));
            let apart = |by: usize| -> f64 {
                (0..n).map(|i| (last[i][0] - m[0] - p[(i + by) % n].0[0] + o[0]).powi(2) + (last[i][1] - m[1] - p[(i + by) % n].0[1] + o[1]).powi(2)).sum()
            };
            let by = (0..n).min_by(|&a, &b| (apart(a) - 1e-9 * a as f64).total_cmp(&(apart(b) - 1e-9 * b as f64))).expect("it has corners");
            out.push((0..n).map(|i| p[(i + by) % n].0).collect());
        }
        return Ok(out);
    }
    let seen: Vec<Seen> = polygons
        .iter()
        .enumerate()
        .map(|(k, p)| seen(p).ok_or_else(|| ShapeError(format!("outline {} bends in too far: unless all are polygons with as many corners, every point of each must be seen from its middle", k + 1))))
        .collect::<Result<_, _>>()?;
    // Every corner of each, then points between where there is room.
    let mut angles: Vec<f64> = Vec::new();
    let clear = |angles: &[f64], a: f64, gap: f64| angles.iter().all(|b| ((a - b + PI).rem_euclid(TAU) - PI).abs() > gap);
    for (corners, gap) in [(true, 1e-6), (false, 0.6 * FACET)] {
        for &(a, ..) in seen.iter().flat_map(|s| &s.points).filter(|p| p.2 == corners) {
            if clear(&angles, a, gap) {
                angles.push(a);
            }
        }
    }
    angles.sort_by(f64::total_cmp);
    Ok(seen.iter().map(|s| angles.iter().map(|&a| s.at(a)).collect()).collect())
}

impl Brep {
    /// The solid that runs from one outline to the next, each at its own
    /// height, the lowest first. Outlines of polygons with as many corners are
    /// joined corner to corner; others in step as seen from their middles.
    /// Circles above each other give exact cones, all else flat facets that
    /// follow curves to 5°.
    pub fn loft(sections: &[(Profile, f64)]) -> Result<Brep, ShapeError> {
        if sections.len() < 2 {
            return fail("a loft needs at least 2 outlines");
        }
        for (k, (p, _)) in sections.iter().enumerate() {
            p.validate().map_err(|e| ShapeError(format!("outline {}: {e}", k + 1)))?;
            if !p.holes.is_empty() {
                return fail(format!("outline {} has holes; loft the hole as a solid of its own and cut it out", k + 1));
            }
        }
        if let Some(k) = (1..sections.len()).find(|&k| sections[k].1 - sections[k - 1].1 < 1e-6) {
            return fail(format!("outline {} must lie higher than outline {k}: {} and {}", k + 1, sections[k].1, sections[k - 1].1));
        }
        let round: Option<Vec<(Vec3, f64)>> =
            sections.iter().map(|s| if let Ring::Circle { center, radius } = s.0.outer { Some((center, radius)) } else { None }).collect();
        if let Some(c) = round.filter(|c| c.iter().all(|x| (x.0.x - c[0].0.x).hypot(x.0.y - c[0].0.y) < 1e-9)) {
            let side = c.iter().zip(sections).map(|(c, s)| [c.1, s.1]);
            let mut outline = vec![[0.0, sections[0].1]];
            outline.extend(side);
            outline.push([0.0, sections[sections.len() - 1].1]);
            return Ok(Brep::revolve(&outline).translated(Vec3::new(c[0].0.x, c[0].0.y, 0.0)));
        }
        let points = in_step(sections)?;
        let rows: Vec<Vec<Vec3>> = points.iter().zip(sections).map(|(p, s)| p.iter().map(|q| Vec3::new(q[0], q[1], s.1)).collect()).collect();
        let all = rows.iter().flatten();
        let size = all.map(|p| (*p - rows[0][0]).length()).fold(1.0, f64::max);
        let n = rows[0].len();
        let flat = |corners: &[Vec3]| {
            let m = corners.len();
            let arcs = (0..m).map(|i| line_arc(corners[i], corners[(i + 1) % m])).collect();
            Wall { surface: Surface::Plane { origin: corners[0], normal: newell_normal(corners) }, sense: true, arcs }
        };
        let mut all = vec![flat(&rows[0].iter().rev().copied().collect::<Vec<_>>()), flat(&rows[rows.len() - 1])];
        for w in rows.windows(2) {
            for i in 0..n {
                let j = (i + 1) % n;
                let quad = [w[0][i], w[0][j], w[1][j], w[1][i]];
                let normal = newell_normal(&quad);
                if quad.iter().all(|p| (*p - quad[0]).dot(normal).abs() < 1e-9 * size) {
                    all.push(flat(&quad));
                } else if (quad[2] - quad[0]).length() <= (quad[3] - quad[1]).length() {
                    all.extend([flat(&[quad[0], quad[1], quad[2]]), flat(&[quad[0], quad[2], quad[3]])]);
                } else {
                    all.extend([flat(&[quad[0], quad[1], quad[3]]), flat(&[quad[1], quad[2], quad[3]])]);
                }
            }
        }
        let out = assemble(all, size)?;
        if out.volume() <= 0.0 {
            return fail("the outlines do not enclose a solid between them");
        }
        Ok(out)
    }
}

// ───────────────────────────── Thread ───────────────────────────

/// Facets in one turn of a thread.
const THREAD_FACETS: usize = 24;
/// A thread with more turns than this is a mistake, or too slow to use.
const MAX_TURNS: f64 = 100.0;

impl Brep {
    /// A right-handed screw thread with the ISO metric profile, standing on
    /// z = 0 round the Z axis: a rod of `diameter` over its crests with the
    /// groove cut in. `wider` adds to every radius, to make the thread that is
    /// cut out of a nut. Made of flat triangles, 24 to a turn.
    pub fn thread(diameter: f64, pitch: f64, length: f64, wider: f64) -> Result<Brep, ShapeError> {
        let depth = 5.0 / 8.0 * 3f64.sqrt() / 2.0 * pitch;
        let (high, low) = (diameter / 2.0 + wider, diameter / 2.0 + wider - depth);
        if !(pitch > 1e-3 && length > 1e-3) {
            return fail(format!("the pitch and the length must be more than 0, got {pitch} and {length}"));
        }
        if low.is_nan() || low <= 0.05 * diameter {
            return fail(format!("a pitch of {pitch} is too coarse for a diameter of {diameter}"));
        }
        if length / pitch > MAX_TURNS {
            return fail(format!("{:.0} turns are too many; a thread can have {MAX_TURNS}", length / pitch));
        }
        // The four corners of the profile in each turn: the crest is an eighth
        // of the pitch wide, the bottom of the groove a quarter.
        let corner = |q: i64| (q.div_euclid(4) as f64 + [-0.375, -0.0625, 0.0625, 0.375][q.rem_euclid(4) as usize], [low, high, high, low][q.rem_euclid(4) as usize]);
        let n = THREAD_FACETS;
        // Height of corner q beside column j.
        let height = |j: usize, q: i64| (corner(q).0 + j as f64 / n as f64) * pitch;
        let radius = |j: usize, z: f64| {
            let mut q = ((z / pitch - j as f64 / n as f64).floor() as i64) * 4 - 1;
            while height(j, q + 1) < z {
                q += 1;
            }
            let (a, b) = (height(j, q), height(j, q + 1));
            let (r, s) = (corner(q).1, corner(q + 1).1);
            r + (s - r) * ((z - a) / (b - a)).clamp(0.0, 1.0)
        };
        let mut b = Brep::new();
        let mut known: HashMap<(usize, i64), VertexId> = HashMap::new();
        // Each column from the bottom up: the corner's number and its vertex.
        // The last column is the first again, one turn further up.
        let near = 1e-3 * pitch;
        let mut columns: Vec<Vec<(i64, VertexId)>> = Vec::new();
        for j in 0..=n {
            let home = j % n;
            let shift = if j == n { 4 } else { 0 };
            let angle = home as f64 * TAU / n as f64;
            let mut vertex = |b: &mut Brep, key: i64, r: f64, z: f64| {
                *known.entry((home, key)).or_insert_with(|| b.add_vertex(Vec3::new(r * angle.cos(), r * angle.sin(), z)))
            };
            let mut column = vec![(i64::MIN, vertex(&mut b, i64::MIN, radius(home, 0.0), 0.0))];
            let mut q = -12;
            while height(j, q) < length - near {
                if height(j, q) > near {
                    column.push((q, vertex(&mut b, q + shift, corner(q).1, height(j, q))));
                }
                q += 1;
            }
            column.push((i64::MAX, vertex(&mut b, i64::MAX, radius(home, length), length)));
            columns.push(column);
        }
        let mut faces = Vec::new();
        for w in columns.windows(2) {
            let (l, r) = (&w[0], &w[1]);
            let (mut i, mut k) = (0, 0);
            while i + 1 < l.len() || k + 1 < r.len() {
                let next = |c: &[(i64, VertexId)], i: usize| c.get(i + 1).copied();
                let (a, c) = (l[i].1, r[k].1);
                match (next(l, i), next(r, k)) {
                    (Some((x, up)), Some((y, up2))) if x == y => {
                        faces.push(b.add_planar_face(&[a, c, up2], &[]));
                        faces.push(b.add_planar_face(&[a, up2, up], &[]));
                        (i, k) = (i + 1, k + 1);
                    }
                    (Some((x, up)), y) if y.is_none_or(|y| x < y.0) => {
                        faces.push(b.add_planar_face(&[a, c, up], &[]));
                        i += 1;
                    }
                    (_, Some((_, up))) => {
                        faces.push(b.add_planar_face(&[a, c, up], &[]));
                        k += 1;
                    }
                    (_, None) => unreachable!("one of them goes on"),
                }
            }
        }
        let bottom: Vec<VertexId> = columns[..n].iter().rev().map(|c| c[0].1).collect();
        let top: Vec<VertexId> = columns[..n].iter().map(|c| c[c.len() - 1].1).collect();
        faces.push(b.add_planar_face(&bottom, &[]));
        faces.push(b.add_planar_face(&top, &[]));
        b.add_shell(faces);
        b.validate().map_err(|e| ShapeError(format!("the thread is not a valid solid: {e:?}")))?;
        Ok(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BooleanOp;

    fn v(x: f64, y: f64, z: f64) -> Vec3 {
        Vec3::new(x, y, z)
    }
    fn p(x: f64, y: f64, z: f64) -> RoutePoint {
        RoutePoint { point: v(x, y, z), round: 0.0 }
    }
    fn r(x: f64, y: f64, z: f64, round: f64) -> RoutePoint {
        RoutePoint { point: v(x, y, z), round }
    }
    fn disc(x: f64, y: f64, radius: f64) -> Ring {
        Ring::Circle { center: v(x, y, 0.0), radius }
    }
    fn rect(x: f64, y: f64, w: f64, h: f64) -> Ring {
        Ring::Polygon(vec![v(x, y, 0.0), v(x + w, y, 0.0), v(x + w, y + h, 0.0), v(x, y + h, 0.0)])
    }

    fn sound(b: Result<Brep, ShapeError>) -> Brep {
        let b = b.unwrap();
        assert_eq!(b.validate(), Ok(()));
        let mesh: f64 = b.tessellate().iter().map(|[p, q, r]| p.dot(q.cross(*r)) / 6.0).sum();
        assert!((mesh - b.volume()).abs() < 0.02 * b.volume(), "{mesh} {}", b.volume());
        b
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-8 * b.abs().max(1.0)
    }

    #[test]
    fn a_pipe_bends_through_space() {
        // Pappus: area times the way its middle goes.
        let route = [p(0.0, 0.0, 0.0), r(40.0, 0.0, 0.0, 10.0), r(40.0, 30.0, 0.0, 8.0), p(40.0, 30.0, 25.0)];
        let long = 30.0 + PI * 5.0 + 12.0 + PI * 4.0 + 17.0;
        let pipe = sound(Brep::sweep(&Profile { outer: disc(0.0, 0.0, 4.0), holes: vec![disc(0.0, 0.0, 3.0)] }, &route));
        assert!(close(pipe.volume(), 7.0 * PI * long), "{} {}", pipe.volume(), 7.0 * PI * long);
        assert_eq!(pipe.genus(), Some(1));
        // Two walls for each of five pieces, and two ends.
        assert_eq!(pipe.counts().2, 12);
        // A slanting route, with a bend of other than a quarter turn.
        let rod = sound(Brep::sweep(&Profile::new(disc(0.0, 0.0, 2.0)), &[p(0.0, 0.0, 0.0), r(20.0, 5.0, 7.0, 6.0), p(15.0, 30.0, 30.0)]));
        let (a, b) = (v(20.0, 5.0, 7.0), v(-5.0, 25.0, 23.0));
        let w = (a.dot(b) / (a.length() * b.length())).acos();
        let long = a.length() + b.length() - 2.0 * 6.0 * (w / 2.0).tan() + 6.0 * w;
        assert!(close(rod.volume(), 4.0 * PI * long));
    }

    #[test]
    fn profiles_keep_their_up_and_their_corners() {
        // A gutter: an L with one rounded corner, along the ground round a bend.
        let l = Ring::Path(vec![
            Corner { point: v(0.0, 0.0, 0.0), bulge: 0.0 },
            Corner { point: v(5.0, 0.0, 0.0), bulge: (PI / 8.0).tan() },
            Corner { point: v(6.0, 1.0, 0.0), bulge: 0.0 },
            Corner { point: v(6.0, 2.0, 0.0), bulge: 0.0 },
            Corner { point: v(1.0, 2.0, 0.0), bulge: 0.0 },
            Corner { point: v(1.0, 8.0, 0.0), bulge: 0.0 },
            Corner { point: v(0.0, 8.0, 0.0), bulge: 0.0 },
        ]);
        let profile = Profile::new(l);
        let flat = Brep::extrude(&profile, 1.0);
        let b = sound(Brep::sweep(&profile, &[p(0.0, 0.0, 0.0), r(30.0, 0.0, 0.0, 10.0), p(30.0, 30.0, 0.0)]));
        let (lo, hi) = b.bounding_box().unwrap();
        assert!(lo.z.abs() < 1e-9 && (hi.z - 8.0).abs() < 1e-9, "its y points up");
        // Going along x, its x points along y: to the inside of the bend.
        assert!(lo.y.abs() < 1e-9 && lo.x.abs() < 1e-9, "{lo:?}");
        let area = flat.volume();
        let out = {
            let m = flat.tessellate().iter().map(|[p, q, r]| p.dot(q.cross(*r)) / 24.0 * (p.x + q.x + r.x)).sum::<f64>();
            m / area
        };
        let exact = area * (20.0 + 20.0 + PI / 2.0 * (10.0 - out));
        assert!((b.volume() - exact).abs() < 2e-3 * exact, "{} {exact}", b.volume());
        // Straight up it is an extrusion.
        let up = sound(Brep::sweep(&profile, &[p(0.0, 0.0, 0.0), p(0.0, 0.0, 12.0)]));
        assert!(close(up.volume(), 12.0 * area) && (up.bounding_box().unwrap().1.x - 6.0).abs() < 1e-9);
        // A square bar, every way round, goes into booleans.
        let bar = sound(Brep::sweep(
            &Profile::new(rect(-1.0, -1.0, 2.0, 2.0)),
            &[p(0.0, 0.0, 0.0), r(0.0, 0.0, 20.0, 3.0), r(0.0, 20.0, 20.0, 3.0), r(20.0, 20.0, 20.0, 3.0), p(20.0, 20.0, 0.0)],
        ));
        assert!(close(bar.volume(), 4.0 * (80.0 - 18.0 + 4.5 * PI)));
        let cut = bar.boolean(&Brep::make_box(v(-5.0, -5.0, 17.0), 40.0, 40.0, 40.0), BooleanOp::Difference).unwrap();
        assert!(close(cut.volume(), 4.0 * 34.0), "{}", cut.volume());
    }

    #[test]
    fn routes_that_cannot_be_followed_are_refused() {
        let disc = Profile::new(disc(0.0, 0.0, 2.0));
        let says = |route: &[RoutePoint], what: &str| {
            let e = Brep::sweep(&disc, route).map(|b| b.volume()).unwrap_err().0;
            assert!(e.contains(what), "{e}");
        };
        says(&[p(0.0, 0.0, 0.0)], "at least 2 points");
        says(&[p(0.0, 0.0, 0.0), p(9.0, 0.0, 0.0), p(9.0, 9.0, 0.0)], "the route's corner at (9, 0, 0) needs a bend radius");
        says(&[p(0.0, 0.0, 0.0), r(9.0, 0.0, 0.0, 2.0), p(9.0, 9.0, 0.0)], "must be more than 2.0000");
        says(&[p(0.0, 0.0, 0.0), r(9.0, 0.0, 0.0, 12.0), p(9.0, 9.0, 0.0)], "its bends take 12.0000");
        says(&[p(0.0, 0.0, 0.0), r(9.0, 0.0, 0.0, 2.0), p(1.0, 0.0, 0.0)], "straight back");
        says(
            &[p(0.0, 0.0, 0.0), r(30.0, 0.0, 0.0, 4.0), r(30.0, 20.0, 0.0, 4.0), r(15.0, 20.0, 0.0, 4.0), p(15.0, -20.0, 0.0)],
            "runs into itself",
        );
    }

    #[test]
    fn lofts_between_polygons_and_circles() {
        let square = |side: f64, x: f64| Profile::new(rect(x - side / 2.0, -side / 2.0, side, side));
        // A frustum of a pyramid: h/3 (A + √(AB) + B).
        let b = sound(Brep::loft(&[(square(10.0, 0.0), 0.0), (square(6.0, 0.0), 9.0)]));
        assert!(close(b.volume(), 3.0 * (100.0 + 60.0 + 36.0)) && b.counts() == (8, 12, 6));
        // Leaning over, the volume stays.
        let b = sound(Brep::loft(&[(square(10.0, 0.0), 0.0), (square(6.0, 5.0), 9.0)]));
        assert!(close(b.volume(), 3.0 * 196.0));
        // Circles above each other: exact cones.
        let disc = |r: f64, x: f64| Profile::new(disc(x, 0.0, r));
        let b = sound(Brep::loft(&[(disc(5.0, 0.0), 0.0), (disc(3.0, 0.0), 6.0), (disc(3.0, 0.0), 10.0)]));
        assert!(close(b.volume(), PI * (2.0 * (25.0 + 15.0 + 9.0) + 36.0)));
        // Beside each other: facets, within half a percent.
        let b = sound(Brep::loft(&[(disc(5.0, 0.0), 0.0), (disc(3.0, 4.0), 6.0)]));
        let exact = PI * 2.0 * 49.0;
        assert!((b.volume() - exact).abs() < 5e-3 * exact, "{} {exact}", b.volume());
        // A duct from square to round: at height t the distance from the
        // middle is the mix of both, s = 6 / cos θ and 4. Its area is half the
        // integral of its square; that of s over a full turn is 48 ln(1 + √2).
        let b = sound(Brep::loft(&[(square(12.0, 0.0), 0.0), (disc(4.0, 0.0), 10.0)]));
        let exact = 10.0 * (144.0 / 3.0 + 16.0 * PI / 3.0 + 4.0 * 48.0 * (1.0 + 2f64.sqrt()).ln() / 6.0);
        assert!((b.volume() - exact).abs() < 1e-2 * exact, "{} {exact}", b.volume());
        // It can be cut, and stands on a box.
        let on = b.boolean(&Brep::make_box(v(-6.0, -6.0, -2.0), 12.0, 12.0, 2.0), BooleanOp::Union).unwrap();
        assert!(close(on.volume(), b.volume() + 288.0));
        // Concave outlines with as many corners.
        let l = |s: f64| Profile::new(Ring::Polygon([[0.0, 0.0], [6.0, 0.0], [6.0, 2.0], [2.0, 2.0], [2.0, 6.0], [0.0, 6.0]].map(|q| v(q[0] * s, q[1] * s, 0.0)).to_vec()));
        let b = sound(Brep::loft(&[(l(1.0), 0.0), (l(0.5), 4.0)]));
        assert!(close(b.volume(), 4.0 / 3.0 * 20.0 * (1.0 + 0.5 + 0.25)));
        let e = Brep::loft(&[(l(1.0), 0.0), (disc(3.0, 0.0), 4.0)]).map(|b| b.volume());
        assert!(e.is_ok() || e.unwrap_err().0.contains("bends in too far"));
        assert!(Brep::loft(&[(l(1.0), 3.0), (l(1.0), 3.0)]).unwrap_err().0.contains("must lie higher"));
    }

    #[test]
    fn a_bolt_and_its_nut() {
        // M8: the solid lies between its core and its outside, with the mean
        // of r² over the profile.
        let (d, pitch, long) = (8.0, 1.25, 10.0);
        let b = sound(Brep::thread(d, pitch, long, 0.0));
        let (hi, lo) = (4.0, 4.0 - 5.0 / 8.0 * 3f64.sqrt() / 2.0 * pitch);
        let mean = hi * hi / 8.0 + lo * lo / 4.0 + 5.0 / 8.0 * (hi * hi + hi * lo + lo * lo) / 3.0;
        let facets = THREAD_FACETS as f64 / TAU * (TAU / THREAD_FACETS as f64).sin();
        let exact = PI * mean * long * facets;
        assert!((b.volume() - exact).abs() < 2e-3 * exact, "{} {exact}", b.volume());
        let (low, high) = b.bounding_box().unwrap();
        assert!(low.z.abs() < 1e-12 && (high.z - long).abs() < 1e-12 && (high.x - 4.0).abs() < 0.04);
        // A length that ends in mid-profile, and one of less than a turn.
        for long in [0.4, 1.0, 3.333, 6.25, 7.8125] {
            sound(Brep::thread(6.0, 1.0, long, 0.1));
        }
        // With a head on it, and cut out of a nut.
        let head = Brep::make_cylinder(v(0.0, 0.0, 9.5), 6.5, 5.0);
        let bolt = sound(Brep::thread(8.0, 1.25, 10.0, 0.0)).boolean(&head, BooleanOp::Union).unwrap();
        assert!(bolt.piece_counts() == (1, 0));
        let cutter = Brep::thread(8.0, 1.25, 8.0, 0.2).unwrap().translated(v(0.0, 0.0, -1.0));
        let nut = Brep::make_box(v(-7.0, -7.0, 0.0), 14.0, 14.0, 6.0).boolean(&cutter, BooleanOp::Difference).unwrap();
        assert_eq!(nut.genus(), Some(1));
        assert!(Brep::thread(4.0, 4.0, 10.0, 0.0).unwrap_err().0.contains("too coarse"));
    }
}
