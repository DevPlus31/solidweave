//! Nodes that rework a finished solid (rounded and bevelled edges, hollowing,
//! marks in its surface) or carry a profile along (sweep, loft, thread), and
//! lettering.

use crate::kernel::{Kernel, Solid};
use crate::letters::letters;
use crate::nodes::{NodeType, Port, num, port};
use crate::pick::{Picks, Route, Stop};
use crate::value::{Data, Kind, Value};
use mini_brep::Profile;
use std::sync::Arc;

fn picks(name: &'static str, word: &str) -> Port {
    Port { name: name.into(), kind: Kind::Pick, default: Some(Value::Pick(Arc::new(Picks::word(word)))) }
}

pub struct Fillet;
impl NodeType for Fillet {
    fn name(&self) -> &str { "Fillet" }
    fn description(&self) -> &str {
        "Rounds edges of a finished solid with `radius`: outer ones are taken off, inner corners filled. `edges` picks them: [all], or a list of words joined with &, such as [top & outer], [vertical], [bottom, inner & round], [near(10, 0, 5)]. Sides: top, bottom, left (-x), right (+x), front (-y), back (+y); directions: vertical, x, y; kinds: straight, round, outer, inner. Edges that run on smoothly from a picked one are rounded with it. Works on straight edges and circles; at a corner pick one, or all three edges. Do it last, after cutting and joining."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid), num("radius", 1.0), picks("edges", "all")] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        Ok(vec![Value::Solid(kernel.round_edges(i[0].as_solid()?, &i[2].as_picks()?.to_kernel(), i[1].as_number()?)?)])
    }
}

pub struct Chamfer;
impl NodeType for Chamfer {
    fn name(&self) -> &str { "Chamfer" }
    fn description(&self) -> &str {
        "Bevels edges of a finished solid: cuts them flat, `size` back on both faces. `edges` picks them as in Fillet."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid), num("size", 1.0), picks("edges", "all")] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        Ok(vec![Value::Solid(kernel.bevel_edges(i[0].as_solid()?, &i[2].as_picks()?.to_kernel(), i[1].as_number()?)?)])
    }
}

/// What `Shell` takes as "leave nothing open".
const CLOSED: &str = "inner";

pub struct Shell;
impl NodeType for Shell {
    fn name(&self) -> &str { "Shell" }
    fn description(&self) -> &str {
        "Hollows a solid, leaving a `wall` of one thickness inside its faces. `open` picks the faces that get no wall: [top] for a cup or case, [top, bottom] for a tube, [near(0, 0, 40)] for the face nearest to a point, [inner] for none, a closed hollow. Rounded edges must have a larger radius than the wall; otherwise make the Shell first and the Fillet after."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid), num("wall", 2.0), picks("open", "top")] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let open = i[2].as_picks()?;
        let open = if *open == Picks::word(CLOSED) { Vec::new() } else { open.to_kernel() };
        Ok(vec![Value::Solid(kernel.hollow(i[0].as_solid()?, &open, i[1].as_number()?)?)])
    }
}

pub struct Engrave;
impl NodeType for Engrave {
    fn name(&self) -> &str { "Engrave" }
    fn description(&self) -> &str {
        "Presses the shape of `stamps` (one solid or a list, such as extruded Text) into the surface of a solid, `depth` deep; a negative depth raises it instead. On a round surface the mark's bottom follows the curve. Put the stamps where they reach through the surface only where the mark belongs."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid), port("stamps", Kind::Solid), num("depth", 0.5)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, kernel: &dyn Kernel, i: &[Data]) -> Result<Vec<Data>, String> {
        let [depth] = i[2].as_slice() else { return Err("depth takes one number".into()) };
        let stamps: Vec<&dyn Solid> = i[1].iter().map(Value::as_solid).collect::<Result<_, _>>()?;
        let mark = |s: &Value| Ok(Value::Solid(kernel.stamp(s.as_solid()?, &stamps, depth.as_number()?)?));
        Ok(vec![i[0].iter().map(mark).collect::<Result<_, String>>()?])
    }
}

pub struct Sweep;
impl NodeType for Sweep {
    fn name(&self) -> &str { "Sweep" }
    fn description(&self) -> &str {
        "Carries a profile along a `route` in space: pipes, handles, rails, wires. The route is a list of points (x, y, z); at every corner give the radius of the bend, (x, y, z, r), more than the profile reaches inwards. The profile's origin follows the route, so draw it round (0, 0); its y stays up. Holes in the profile make a pipe. Numbers may be formulas."
    }
    fn inputs(&self) -> Vec<Port> {
        let stop = |z| Stop { at: [0.0, 0.0, z], round: None };
        let route = Value::Route(Arc::new(Route(vec![stop(0.0), stop(20.0)])));
        vec![port("profile", Kind::Profile), Port { name: "route".into(), kind: Kind::Route, default: Some(route) }]
    }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        Ok(vec![Value::Solid(kernel.sweep(i[0].as_profile()?, &i[1].as_route()?.to_kernel())?)])
    }
}

pub struct Loft;
impl NodeType for Loft {
    fn name(&self) -> &str { "Loft" }
    fn description(&self) -> &str {
        "One solid that runs from outline to outline, for shapes that change on the way up: a duct from square to round, a wing, a hull. `profiles` is a list, the lowest first: from ProfileList, or one Outline or Circle fed with lists of numbers. `heights` is one height for each, or a single total height to spread them evenly. Polygons with as many corners are joined corner to corner. Curved sides become flat facets of 5 degrees (circles above each other stay exact). No holes: loft those too and cut them out."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("profiles", Kind::Profile), num("heights", 10.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, kernel: &dyn Kernel, i: &[Data]) -> Result<Vec<Data>, String> {
        let profiles: Vec<&Profile> = i[0].iter().map(Value::as_profile).collect::<Result<_, _>>()?;
        let heights: Vec<f64> = i[1].iter().map(Value::as_number).collect::<Result<_, _>>()?;
        let n = profiles.len();
        if n < 2 {
            return Err(format!("a loft needs a list of at least 2 profiles, got {n}; join them with ProfileList"));
        }
        let heights = match heights[..] {
            [total] => (0..n).map(|k| total * k as f64 / (n - 1) as f64).collect(),
            _ if heights.len() == n => heights,
            _ => return Err(format!("{} heights for {n} profiles; give one for each, or a single total height", heights.len())),
        };
        let sections: Vec<(Profile, f64)> = profiles.into_iter().cloned().zip(heights).collect();
        Ok(vec![vec![Value::Solid(kernel.loft(&sections)?)]])
    }
}

pub struct ProfileList;
impl NodeType for ProfileList {
    fn name(&self) -> &str { "ProfileList" }
    fn description(&self) -> &str { "Joins two profiles, or lists of them, into one list: a's, then b's. For Loft; chain several for more." }
    fn inputs(&self) -> Vec<Port> { vec![port("a", Kind::Profile), port("b", Kind::Profile)] }
    fn outputs(&self) -> Vec<Port> { vec![port("P", Kind::Profile)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, _: &dyn Kernel, i: &[Data]) -> Result<Vec<Data>, String> { Ok(vec![i.concat()]) }
}

pub struct Thread;
impl NodeType for Thread {
    fn name(&self) -> &str { "Thread" }
    fn description(&self) -> &str {
        "A threaded rod with the ISO metric profile, standing on z = 0: M8 has diameter=8, pitch=1.25 (MetricSize gives the pitch). Join a head to it for a bolt. For a nut or a threaded hole, cut it out with a `clearance` of 0.1 to 0.3 added all round, sticking out at both ends. It has hundreds of facets, so it is slow: use it only where the thread itself is to be printed, and a plain hole (TapHole, ClearanceHole) otherwise."
    }
    fn inputs(&self) -> Vec<Port> { vec![num("diameter", 8.0), num("pitch", 1.25), num("length", 10.0), num("clearance", 0.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let n = |k: usize| i[k].as_number();
        Ok(vec![Value::Solid(kernel.thread(n(0)?, n(1)?, n(2)?, n(3)?)?)])
    }
}

pub struct Text;
impl NodeType for Text {
    fn name(&self) -> &str { "Text" }
    fn description(&self) -> &str {
        "The letters of a `text` in double quotes as a list of profiles, capitals `size` high, the line starting at (0, 0); W is its width, to centre it. Extrude them and join them to a part with Fuse and SolidUnion, or use Engrave. Strokes are about a sixth as thick as the letters are high."
    }
    fn inputs(&self) -> Vec<Port> {
        vec![Port { name: "text".into(), kind: Kind::Text, default: Some(Value::Text(Arc::new("Text".into()))) }, num("size", 10.0)]
    }
    fn outputs(&self) -> Vec<Port> { vec![port("P", Kind::Profile), port("W", Kind::Number)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, _: &dyn Kernel, i: &[Data]) -> Result<Vec<Data>, String> {
        let ([text], [size]) = (i[0].as_slice(), i[1].as_slice()) else { return Err("Text takes one text and one size".into()) };
        let all = letters(text.as_text()?, size.as_number()?)?;
        let right = all.iter().map(|p| p.outer.bounds().1[0]).fold(0.0, f64::max);
        Ok(vec![all.into_iter().map(|p| Value::Profile(Arc::new(p))).collect(), vec![Value::Number(right)]])
    }
}

#[cfg(test)]
mod tests {
    use crate::{Graph, NodeId};
    use std::f64::consts::PI;

    fn graph(text: &str) -> Graph {
        let mut g = Graph::from_text(text).unwrap();
        g.evaluate();
        // What is written reads back.
        assert_eq!(Graph::from_text(&g.to_text()).unwrap().to_text(), g.to_text().split("   # ERROR").next().unwrap().trim_end().to_string() + "\n");
        g
    }
    fn volume(g: &Graph, id: usize) -> f64 {
        assert!(g.node_problems().is_empty(), "{:?}", g.node_problems());
        g.solids_of(NodeId(id)).iter().map(|s| s.volume()).sum()
    }
    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-8 * b.abs().max(1.0)
    }

    const CASE: &str = "n0 = Slider(value=30, range=10..60)\nn1 = Rectangle(x=n0.N, y=20)\nn2 = Extrude(profile=n1.R, height=10)\n";

    #[test]
    fn a_case_is_hollowed_rounded_and_bevelled() {
        let g = graph(&format!(
            "{CASE}n3 = Shell(solid=n2.S, wall=2)\nn4 = Fillet(solid=n3.S, radius=1.5, edges=[vertical & outer])\nn5 = Chamfer(solid=n2.S, edges=[near(n0.N / 2, 0, 10)])\nn6 = Shell(solid=n2.S, open=[inner])"
        ));
        let box_ = 6000.0 - 26.0 * 16.0 * 8.0;
        assert!(close(volume(&g, 3), box_));
        assert!(close(volume(&g, 4), box_ - 4.0 * 10.0 * (1.0 - PI / 4.0) * 2.25));
        assert!(close(volume(&g, 5), 6000.0 - 15.0));
        assert!(close(volume(&g, 6), 6000.0 - 26.0 * 16.0 * 6.0));
        assert!(g.to_text().contains("edges=[near(n0.N / 2, 0, 10)])"), "{}", g.to_text());
        // The picks follow the Slider, and errors name the place.
        let mut g = graph(&format!("{CASE}n3 = Fillet(solid=n2.S, radius=10.5, edges=[top])"));
        assert!(g.error(NodeId(3)).unwrap().contains("too large near"));
        let e = g.set_input(NodeId(3), 2, "[upper]").unwrap_err();
        assert!(e.contains("unknown pick 'upper'"), "{e}");
    }

    #[test]
    fn pipes_lofts_and_threads() {
        let g = graph(
            "n0 = Circle(radius=4)\nn1 = Circle(radius=3)\nn2 = Difference(outer=n0.C, holes=n1.C)\nn3 = Slider(value=10, range=5..12)\n\
n4 = Sweep(profile=n2.P, route=[(0, 0, 0), (30, 0, 0, n3.N), (30, 0, 40)])\n\
n5 = Rectangle(x=10, y=10)\nn6 = Rectangle(x=6, y=6)\nn7 = ProfileList(a=n5.R, b=n6.R)\nn8 = Loft(profiles=n7.P, heights=9)\n\
n9 = Thread(length=5)\nn10 = Series(start=5, step=-1, count=3)\nn11 = Circle(radius=n10.S)\nn12 = Loft(profiles=n11.C, heights=n10.S * -3 + 15)",
        );
        assert!(close(volume(&g, 4), 7.0 * PI * (20.0 + 30.0 + 5.0 * PI)));
        assert!(close(volume(&g, 8), 3.0 * 196.0));
        let rod = volume(&g, 9);
        assert!(rod > PI * 3.3 * 3.3 * 5.0 && rod < PI * 16.0 * 5.0);
        assert!(close(volume(&g, 12), PI * (25.0 + 20.0 + 16.0 + 16.0 + 12.0 + 9.0)));
    }

    #[test]
    fn a_name_is_engraved_and_raised() {
        let text = format!(
            "{CASE}n3 = Text(text=\"Ab 1, (2)\", size=3)\nn4 = Move(profile=n3.P, x=n0.N / 2 - n3.W / 2, y=8)\nn5 = Extrude(profile=n4.P, height=5)\n\
n6 = MoveSolid(solid=n5.S, z=8)\nn7 = Engrave(solid=n2.S, stamps=n6.S, depth=0.6)\nn8 = Engrave(solid=n2.S, stamps=n6.S, depth=-0.6)"
        );
        let g = graph(&text);
        let flat = volume(&g, 5) / 5.0;
        let (sunk, raised) = (volume(&g, 7), volume(&g, 8));
        assert!(flat > 10.0 && close(sunk, 6000.0 - 0.6 * flat) && close(raised, 6000.0 + 0.6 * flat), "{flat} {sunk} {raised}");
        assert!(g.to_text().contains("Text(text=\"Ab 1, (2)\", size=3)"));
        let mut g = g;
        assert!(g.set_input(NodeId(3), 0, "Ab").unwrap_err().contains("in double quotes"));
        assert!(g.set_input(NodeId(3), 0, "\"a # b\"").unwrap_err().contains("cannot hold"));
    }
}
