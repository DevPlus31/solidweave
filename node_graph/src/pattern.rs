//! Copies of solids in rows and rings, mirror images, and booleans that take
//! a whole list at once.
//!
//! A pattern turns every solid it is given into `count` copies, all in one
//! list, so one pattern can feed another: a row of a row is a grid.

use crate::kernel::{BooleanOp, Kernel, Solid};
use crate::nodes::{NodeType, Port, num, port};
use crate::value::{Data, Kind, Value};
use mini_brep::Vec3;
use mini_brep::parallel::par_map;
use std::sync::Arc;

/// More copies than this is a mistake in a formula rather than a part.
const MAX_COPIES: f64 = 2000.0;

/// The one number an input of a pattern holds.
fn one(inputs: &[Data], i: usize, name: &str) -> Result<f64, String> {
    match inputs[i].as_slice() {
        [v] => v.as_number(),
        d => Err(format!("{name} takes one number, got a list of {}", d.len())),
    }
}

fn copies(inputs: &[Data], i: usize) -> Result<usize, String> {
    let n = one(inputs, i, "count")?.round();
    if (1.0..=MAX_COPIES).contains(&n) { Ok(n as usize) } else { Err(format!("count must be 1 to {MAX_COPIES}, got {n}")) }
}

fn solids(data: &Data) -> Result<Vec<&dyn Solid>, String> {
    data.iter().map(Value::as_solid).collect()
}

pub struct LinearPattern;
impl NodeType for LinearPattern {
    fn name(&self) -> &str { "LinearPattern" }
    fn description(&self) -> &str {
        "`count` copies of a solid in a row, each (x, y, z) further than the last; the first stays where it is. Feed one into another for a grid. The copies are separate solids: join them with Fuse, or cut them all out of a part with CutAll."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid), num("x", 10.0), num("y", 0.0), num("z", 0.0), num("count", 3.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, kernel: &dyn Kernel, i: &[Data]) -> Result<Vec<Data>, String> {
        let step = Vec3::new(one(i, 1, "x")?, one(i, 2, "y")?, one(i, 3, "z")?);
        let count = copies(i, 4)?;
        let mut out = Vec::new();
        for s in &i[0] {
            out.push(s.clone());
            for k in 1..count {
                out.push(Value::Solid(kernel.translate(s.as_solid()?, step * k as f64)?));
            }
        }
        Ok(vec![out])
    }
}

pub struct CircularPattern;
impl NodeType for CircularPattern {
    fn name(&self) -> &str { "CircularPattern" }
    fn description(&self) -> &str {
        "`count` copies of a solid, turned round the vertical axis through (x, y); the first stays where it is. angle=360 spreads them over a full turn, the last one short of the first; a smaller angle goes from the first to the last. The copies are separate solids: join them with Fuse, or cut them all out of a part with CutAll."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid), num("count", 6.0), num("angle", 360.0), num("x", 0.0), num("y", 0.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, kernel: &dyn Kernel, i: &[Data]) -> Result<Vec<Data>, String> {
        let (count, angle) = (copies(i, 1)?, one(i, 2, "angle")?);
        if angle.abs() > 360.0 {
            return Err(format!("the angle can be at most 360 degrees, got {angle}"));
        }
        let gaps = if angle.abs() == 360.0 { count } else { (count - 1).max(1) };
        let center = Vec3::new(one(i, 3, "x")?, one(i, 4, "y")?, 0.0);
        let mut out = Vec::new();
        for s in &i[0] {
            out.push(s.clone());
            let home = kernel.translate(s.as_solid()?, -center)?;
            for k in 1..count {
                // Multiplied first, so that quarter turns are exact.
                let turn = (angle * k as f64 / gaps as f64).to_radians();
                let turned = kernel.rotate(home.as_ref(), Vec3::new(0.0, 0.0, 1.0), turn)?;
                out.push(Value::Solid(kernel.translate(turned.as_ref(), center)?));
            }
        }
        Ok(vec![out])
    }
}

pub struct Mirror;
impl NodeType for Mirror {
    fn name(&self) -> &str { "Mirror" }
    fn description(&self) -> &str {
        "The mirror image of a solid, across the plane square to (x, y, z) at distance `at` from the origin: as it stands, the plane x = 0; with x=0, y=1, at=10 the plane y = 10. Only the image comes out: join it to the original with SolidUnion for a symmetric part."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid), num("x", 1.0), num("y", 0.0), num("z", 0.0), num("at", 0.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let n = Vec3::new(i[1].as_number()?, i[2].as_number()?, i[3].as_number()?);
        if n.length() < 1e-9 {
            return Err("the plane needs a direction: one of x, y and z must not be 0".into());
        }
        let n = n.normalize();
        Ok(vec![Value::Solid(kernel.mirror(i[0].as_solid()?, n * i[4].as_number()?, n)?)])
    }
}

pub struct Fuse;
impl NodeType for Fuse {
    fn name(&self) -> &str { "Fuse" }
    fn description(&self) -> &str {
        "All the solids of a list joined into one, such as the copies from a pattern. They may overlap, share a face, or stand apart, but not merely touch."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solids", Kind::Solid)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, kernel: &dyn Kernel, i: &[Data]) -> Result<Vec<Data>, String> {
        let mut all: Vec<Arc<dyn Solid>> = Vec::new();
        for v in &i[0] {
            let Value::Solid(s) = v else { return Err("Fuse takes solids".into()) };
            all.push(Arc::clone(s));
        }
        // In pairs, then pairs of pairs: the solids stay small for longest.
        while all.len() > 1 {
            let pairs: Vec<&[Arc<dyn Solid>]> = all.chunks(2).collect();
            let joined = par_map(&pairs, pairs.len(), |_, pair| match pair {
                [a, b] => kernel.boolean(a.as_ref(), b.as_ref(), BooleanOp::Union),
                one => Ok(Arc::clone(&one[0])),
            });
            all = joined.into_iter().collect::<Result<_, _>>()?;
        }
        Ok(vec![all.into_iter().map(Value::Solid).collect()])
    }
}

pub struct CutAll;
impl NodeType for CutAll {
    fn name(&self) -> &str { "CutAll" }
    fn description(&self) -> &str {
        "Each solid with every one of `tools` cut away from it: a plate with a whole pattern of holes. (SolidDifference pairs the lists up instead, giving one result per tool.) Tools that miss the solid do nothing."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid), port("tools", Kind::Solid)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, kernel: &dyn Kernel, i: &[Data]) -> Result<Vec<Data>, String> {
        let tools = solids(&i[1])?;
        let mut out = Vec::new();
        for s in &i[0] {
            let Value::Solid(s) = s else { return Err("CutAll takes solids".into()) };
            let mut s = Arc::clone(s);
            for (k, t) in tools.iter().enumerate() {
                let what = |e: String| if tools.len() > 1 { format!("tool {} of {}: {e}", k + 1, tools.len()) } else { e };
                s = kernel.boolean(s.as_ref(), *t, BooleanOp::Difference).map_err(what)?;
            }
            out.push(Value::Solid(s));
        }
        Ok(vec![out])
    }
}

pub struct Turn;
impl NodeType for Turn {
    fn name(&self) -> &str { "Turn" }
    fn description(&self) -> &str {
        "Turns a profile by `angle` degrees round the origin, counter-clockwise. Move it out first and feed a list of angles to spread copies round a circle."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("profile", Kind::Profile), num("angle", 0.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("P", Kind::Profile)] }
    fn solve(&self, _: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        Ok(vec![Value::Profile(Arc::new(i[0].as_profile()?.turned(i[1].as_number()?.to_radians())))])
    }
}

#[cfg(test)]
mod tests {
    use crate::{Graph, NodeId};
    use std::f64::consts::PI;

    fn made(text: &str, id: usize) -> Vec<(f64, (usize, usize))> {
        let mut g = Graph::from_text(text).unwrap();
        g.evaluate();
        assert!(g.node_problems().is_empty(), "{:?}", g.node_problems());
        g.solids_of(NodeId(id)).iter().map(|s| (s.volume(), s.piece_counts())).collect()
    }

    #[test]
    fn a_grid_of_holes_and_a_ring_of_them() {
        let text = "n0 = Rectangle(x=60, y=40)\nn1 = Extrude(profile=n0.R, height=5)\nn2 = Circle(x=10, y=10, radius=2)\n\
n3 = Extrude(profile=n2.C, height=20)\nn4 = MoveSolid(solid=n3.S, z=-5)\nn5 = LinearPattern(solid=n4.S, x=13, count=4)\n\
n6 = LinearPattern(solid=n5.S, x=0, y=20, count=2)\nn7 = CutAll(solid=n1.S, tools=n6.S)\n\
n10 = MoveSolid(solid=n4.S, x=10, y=10)\nn8 = CircularPattern(solid=n10.S, count=5, x=30, y=20)\nn9 = CutAll(solid=n1.S, tools=n8.S)\n";
        let hole = PI * 4.0 * 5.0;
        for (id, holes) in [(7, 8.0), (9, 5.0)] {
            let plate = made(text, id);
            assert!(plate.len() == 1 && (plate[0].0 - (12000.0 - holes * hole)).abs() < 1e-6 && plate[0].1 == (1, 0), "{plate:?}");
        }
    }

    #[test]
    fn rings_spread_over_a_turn_or_to_both_ends() {
        let text = "n0 = Sphere(x=10, radius=1)\nn1 = CircularPattern(solid=n0.S, count=4)\nn2 = CircularPattern(solid=n0.S, count=3, angle=180)\n\
n3 = Fuse(solids=n1.S)";
        let mut g = Graph::from_text(text).unwrap();
        g.evaluate();
        let at = |id: usize, k: usize| {
            let (lo, hi) = g.solids_of(NodeId(id))[k].bounding_box().unwrap();
            [((lo.x + hi.x) / 2.0).round(), ((lo.y + hi.y) / 2.0).round()]
        };
        assert_eq!([at(1, 0), at(1, 1), at(1, 2), at(1, 3)], [[10.0, 0.0], [0.0, 10.0], [-10.0, 0.0], [0.0, -10.0]]);
        assert_eq!([at(2, 1), at(2, 2)], [[0.0, 10.0], [-10.0, 0.0]]);
        // Standing apart, they are one solid in four pieces.
        let all = made(text, 3);
        assert!(all.len() == 1 && all[0].1 == (4, 0) && (all[0].0 - 4.0 * 4.0 / 3.0 * PI).abs() < 1e-9);
    }

    #[test]
    fn a_mirrored_half_makes_a_whole() {
        // Half a slotted link: 0..20 wide, its image 0..-20.
        let text = "n0 = Outline(path=[(0, 0), (12, 0), arc(20, 8), (12, 16), (0, 16)])\nn1 = Extrude(profile=n0.P, height=4)\n\
n2 = Mirror(solid=n1.S)\nn3 = SolidUnion(A=n1.S, B=n2.S)\nn4 = Mirror(solid=n1.S, x=0, z=2, at=10)";
        let whole = made(text, 3);
        assert!((whole[0].0 - (24.0 * 16.0 + PI * 64.0) * 4.0).abs() < 1e-6, "{whole:?}");
        let mut g = Graph::from_text(text).unwrap();
        g.evaluate();
        let (lo, hi) = g.solids_of(NodeId(4))[0].bounding_box().unwrap();
        assert!((lo.z - 16.0).abs() < 1e-9 && (hi.z - 20.0).abs() < 1e-9 && lo.x.abs() < 1e-9);
    }

    #[test]
    fn slots_are_turned_as_profiles() {
        let text = "n0 = Outline(path=[(20, -2), (30, -2), arc(32, 0), (30, 2), (20, 2), arc(18, 0)])\nn1 = Series(start=0, step=72, count=5)\n\
n2 = Turn(profile=n0.P, angle=n1.S)\nn3 = Circle(radius=40)\nn4 = Difference(outer=n3.C, holes=n2.P)\nn5 = Extrude(profile=n4.P, height=3)";
        let disc = made(text, 5);
        assert!((disc[0].0 - (PI * 1600.0 - 5.0 * (40.0 + PI * 4.0)) * 3.0).abs() < 1e-6, "{disc:?}");
    }

    #[test]
    fn bad_counts_and_planes_are_refused() {
        for (line, expected) in [
            ("LinearPattern(solid=n0.S, count=0)", "count must be 1 to 2000, got 0"),
            ("CircularPattern(solid=n0.S, angle=400)", "at most 360"),
            ("Mirror(solid=n0.S, x=0)", "needs a direction"),
        ] {
            let mut g = Graph::from_text(&format!("n0 = Sphere()\nn1 = {line}")).unwrap();
            g.evaluate();
            assert!(g.error(NodeId(1)).unwrap().contains(expected), "{:?}", g.error(NodeId(1)));
        }
    }
}
