//! The fixed prompts the AI assistant is measured on, each with a graph that
//! answers it. `measure` compares what the assistant makes with that graph.
//!
//! The prompts say what a person would say, not which nodes to use, and give
//! every size and position that the comparison looks at. A new case needs a
//! volume worked out by hand in the tests below, so that a wrong reference
//! cannot pass unnoticed.

use node_graph::Graph;

/// One prompt and its answer, as graph text in the short form of `expand`.
pub struct Case {
    pub name: &'static str,
    pub prompt: &'static str,
    /// The part to change; None starts from an empty graph.
    pub start: Option<&'static str>,
    pub reference: &'static str,
}

impl Case {
    pub fn start_graph(&self) -> Graph {
        self.start.map_or_else(Graph::new, |text| Graph::from_text(&expand(text)).expect("cases are tested"))
    }

    pub fn reference_graph(&self) -> Graph {
        Graph::from_text(&expand(self.reference)).expect("cases are tested")
    }
}

/// Graph text where numbers may be written in place: `Rectangle(x=60, y=40)`
/// becomes a Rectangle with two Sliders wired in.
fn expand(text: &str) -> String {
    const FIRST_SLIDER: usize = 100; // above every id written in a case
    let mut sliders = Vec::new();
    let mut lines = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (head, args) = line.trim_end_matches(')').split_once('(').expect("a node has brackets");
        let args: Vec<String> = args
            .split(',')
            .map(|arg| {
                let (key, value) = arg.trim().split_once('=').expect("an argument is key=value");
                let Ok(number) = value.parse::<f64>() else { return format!("{key}={value}") };
                let id = FIRST_SLIDER + sliders.len();
                let (lo, hi) = (2.0 * number.min(0.0), 2.0 * number.max(5.0));
                sliders.push(format!("n{id} = Slider(value={number}, range={lo}..{hi})"));
                format!("{key}=n{id}.N")
            })
            .collect();
        lines.push(format!("{head}({})", args.join(", ")));
    }
    sliders.extend(lines);
    sliders.join("\n")
}

const PLATE: &str = "
    n0 = Rectangle(x=80, y=50)
    n1 = Extrude(profile=n0.R, height=6)";

const PLATE_FOUR_HOLES: &str = "
    n0 = Rectangle(x=100, y=60)
    n1 = Series(start=10, step=80, count=2)
    n2 = Circle(x=n1.S, y=10, radius=3)
    n3 = Circle(x=n1.S, y=50, radius=3)
    n4 = Difference(outer=n0.R, holes=n2.C)
    n5 = Difference(outer=n4.P, holes=n3.C)
    n6 = Extrude(profile=n5.P, height=8)";

const BRACKET: &str = "
    n0 = Rectangle(x=60, y=40)
    n1 = Circle(x=40, y=20, radius=4)
    n2 = Difference(outer=n0.R, holes=n1.C)
    n3 = Extrude(profile=n2.P, height=5)
    n4 = Rectangle(x=5, y=40)
    n5 = Extrude(profile=n4.R, height=50)
    n6 = SolidUnion(A=n3.S, B=n5.S)";

const HOLE_ROW: &str = "
    n0 = Rectangle(x=40, y=20)
    n1 = Series(start=8, step=12, count=3)
    n2 = Circle(x=n1.S, y=10, radius=3)
    n3 = Difference(outer=n0.R, holes=n2.C)
    n4 = Extrude(profile=n3.P, height=6)";

const PIPE_TEE: &str = "
    n0 = Circle(radius=10)
    n1 = Extrude(profile=n0.C, height=60)
    n2 = Circle(radius=8)
    n3 = Extrude(profile=n2.C, height=60)
    n4 = Circle(radius=7)
    n5 = Extrude(profile=n4.C, height=35)
    n6 = Rotate(solid=n5.S, y=70)
    n7 = MoveSolid(solid=n6.S, z=25)
    n8 = Circle(radius=5)
    n9 = Extrude(profile=n8.C, height=35)
    n10 = Rotate(solid=n9.S, y=70)
    n11 = MoveSolid(solid=n10.S, z=25)
    n12 = SolidUnion(A=n1.S, B=n7.S)
    n13 = SolidDifference(A=n12.S, B=n3.S)
    n14 = SolidDifference(A=n13.S, B=n11.S)";

pub const CASES: &[Case] = &[
    // ── Flat parts ──
    Case { name: "plate", prompt: "A plate 80 mm long, 50 mm wide and 6 mm thick.", start: None, reference: PLATE },
    Case {
        name: "plate-four-holes",
        prompt: "A 100 x 60 mm plate, 8 mm thick, with four 6 mm diameter holes, one near each corner. Each hole's centre is 10 mm in from both edges.",
        start: None,
        reference: PLATE_FOUR_HOLES,
    },
    Case {
        name: "washer",
        prompt: "A flat washer: 24 mm outside diameter, 13 mm hole, 2.5 mm thick.",
        start: None,
        reference: "
            n0 = Circle(radius=12)
            n1 = Circle(radius=6.5)
            n2 = Difference(outer=n0.C, holes=n1.C)
            n3 = Extrude(profile=n2.P, height=2.5)",
    },
    Case {
        name: "hex-standoff",
        prompt: "A hexagonal standoff, 10 mm across the flats and 25 mm long, with a 4 mm diameter hole right through it along its length.",
        start: None,
        reference: "
            n0 = Polygon(radius=5.773502691896258, sides=6)
            n1 = Circle(radius=2)
            n2 = Difference(outer=n0.P, holes=n1.C)
            n3 = Extrude(profile=n2.P, height=25)",
    },
    Case {
        name: "bolt-circle",
        prompt: "A round flange 90 mm in diameter and 10 mm thick, with a 30 mm bore in the centre and six 8 mm diameter bolt holes evenly spaced on a 65 mm diameter bolt circle.",
        start: None,
        reference: "
            n0 = Circle(radius=45)
            n1 = Circle(radius=15)
            n2 = Series(start=-32.5, step=65, count=2)
            n3 = Circle(x=n2.S, radius=4)
            n4 = Series(start=-16.25, step=32.5, count=2)
            n5 = Circle(x=n4.S, y=28.145825622994256, radius=4)
            n6 = Circle(x=n4.S, y=-28.145825622994256, radius=4)
            n7 = Difference(outer=n0.C, holes=n1.C)
            n8 = Difference(outer=n7.P, holes=n3.C)
            n9 = Difference(outer=n8.P, holes=n5.C)
            n10 = Difference(outer=n9.P, holes=n6.C)
            n11 = Extrude(profile=n10.P, height=10)",
    },
    Case {
        name: "round-slot",
        prompt: "A bar 120 mm long, 25 mm wide and 6 mm thick with a slot right through its middle, running along the bar. The slot has round ends, is 8 mm wide and 40 mm long overall.",
        start: None,
        reference: "
            n0 = Rectangle(x=120, y=25)
            n1 = Extrude(profile=n0.R, height=6)
            n2 = Circle(x=44, y=12.5, radius=4)
            n3 = Extrude(profile=n2.C, height=6)
            n4 = Circle(x=76, y=12.5, radius=4)
            n5 = Extrude(profile=n4.C, height=6)
            n6 = Rectangle(x=32, y=8)
            n7 = Move(profile=n6.R, x=44, y=8.5)
            n8 = Extrude(profile=n7.P, height=6)
            n9 = SolidDifference(A=n1.S, B=n3.S)
            n10 = SolidDifference(A=n9.S, B=n5.S)
            n11 = SolidDifference(A=n10.S, B=n8.S)",
    },
    // ── Blocks put together and cut ──
    Case {
        name: "pocket",
        prompt: "A 70 x 50 x 20 mm block with a rectangular pocket in the middle of its top face. The pocket is 50 x 30 mm, its long side along the block's long side, and 12 mm deep.",
        start: None,
        reference: "
            n0 = Rectangle(x=70, y=50)
            n1 = Extrude(profile=n0.R, height=20)
            n2 = Rectangle(x=50, y=30)
            n3 = Move(profile=n2.R, x=10, y=10)
            n4 = Extrude(profile=n3.P, height=12)
            n5 = MoveSolid(solid=n4.S, z=8)
            n6 = SolidDifference(A=n1.S, B=n5.S)",
    },
    Case {
        name: "counterbore",
        prompt: "A 40 x 40 mm block, 15 mm thick, with a counterbored hole through its centre: 9 mm diameter all the way through, and a 15 mm diameter counterbore 8 mm deep from the top.",
        start: None,
        reference: "
            n0 = Rectangle(x=40, y=40)
            n1 = Circle(x=20, y=20, radius=4.5)
            n2 = Difference(outer=n0.R, holes=n1.C)
            n3 = Extrude(profile=n2.P, height=15)
            n4 = Circle(x=20, y=20, radius=7.5)
            n5 = Extrude(profile=n4.C, height=8)
            n6 = MoveSolid(solid=n5.S, z=7)
            n7 = SolidDifference(A=n3.S, B=n6.S)",
    },
    Case {
        name: "bracket",
        prompt: "An L-shaped bracket, 40 mm wide and 5 mm thick throughout. The base is 60 mm long and the upright, at one end of the base, stands 50 mm tall measured from the underside. The base has one 8 mm diameter hole through it, halfway across the width and 40 mm from the outer face of the upright.",
        start: None,
        reference: BRACKET,
    },
    Case {
        name: "open-box",
        prompt: "An open-topped box, 80 x 60 mm and 40 mm tall on the outside, with walls and floor 3 mm thick.",
        start: None,
        reference: "
            n0 = Rectangle(x=80, y=60)
            n1 = Extrude(profile=n0.R, height=40)
            n2 = Rectangle(x=74, y=54)
            n3 = Move(profile=n2.R, x=3, y=3)
            n4 = Extrude(profile=n3.P, height=37)
            n5 = MoveSolid(solid=n4.S, z=3)
            n6 = SolidDifference(A=n1.S, B=n5.S)",
    },
    Case {
        name: "heat-sink",
        prompt: "A heat sink with a 60 x 40 mm base, 4 mm thick, and five upright fins on top. Each fin is 2 mm thick, 15 mm tall above the base and runs the full 40 mm. The fins are evenly spaced along the 60 mm side, the outer two flush with the ends.",
        start: None,
        reference: "
            n0 = Rectangle(x=60, y=40)
            n1 = Extrude(profile=n0.R, height=19)
            n2 = Rectangle(x=12.5, y=40)
            n3 = Extrude(profile=n2.R, height=15)
            n4 = MoveSolid(solid=n3.S, x=2, z=4)
            n5 = MoveSolid(solid=n3.S, x=16.5, z=4)
            n6 = MoveSolid(solid=n3.S, x=31, z=4)
            n7 = MoveSolid(solid=n3.S, x=45.5, z=4)
            n8 = SolidDifference(A=n1.S, B=n4.S)
            n9 = SolidDifference(A=n8.S, B=n5.S)
            n10 = SolidDifference(A=n9.S, B=n6.S)
            n11 = SolidDifference(A=n10.S, B=n7.S)",
    },
    Case {
        name: "two-pins",
        prompt: "Two separate round pins standing side by side, each 6 mm in diameter and 40 mm tall, 20 mm apart centre to centre.",
        start: None,
        reference: "
            n0 = Series(start=0, step=20, count=2)
            n1 = Circle(x=n0.S, radius=3)
            n2 = Extrude(profile=n1.C, height=40)",
    },
    // ── Round parts ──
    Case {
        name: "stepped-shaft",
        prompt: "A solid stepped shaft with three sections end to end on one axis: 20 mm diameter for 30 mm, then 14 mm diameter for 25 mm, then 8 mm diameter for 15 mm.",
        start: None,
        reference: "
            n0 = Circle(radius=10)
            n1 = Extrude(profile=n0.C, height=30)
            n2 = Circle(radius=7)
            n3 = Extrude(profile=n2.C, height=55)
            n4 = Circle(radius=4)
            n5 = Extrude(profile=n4.C, height=70)
            n6 = SolidUnion(A=n1.S, B=n3.S)
            n7 = SolidUnion(A=n6.S, B=n5.S)",
    },
    Case {
        name: "pipe-flange",
        prompt: "A pipe flange: a disc 80 mm in diameter and 8 mm thick, with a round neck 30 mm in diameter rising 25 mm above the disc. A 20 mm bore runs through the disc and the neck. The disc has four 9 mm diameter holes evenly spaced on a 60 mm diameter bolt circle.",
        start: None,
        reference: "
            n0 = Circle(radius=40)
            n1 = Series(start=-30, step=60, count=2)
            n2 = Circle(x=n1.S, radius=4.5)
            n3 = Circle(y=n1.S, radius=4.5)
            n4 = Difference(outer=n0.C, holes=n2.C)
            n5 = Difference(outer=n4.P, holes=n3.C)
            n6 = Extrude(profile=n5.P, height=8)
            n7 = Circle(radius=15)
            n8 = Extrude(profile=n7.C, height=33)
            n9 = SolidUnion(A=n6.S, B=n8.S)
            n10 = Circle(radius=10)
            n11 = Extrude(profile=n10.C, height=33)
            n12 = SolidDifference(A=n9.S, B=n11.S)",
    },
    Case {
        name: "o-ring",
        prompt: "An O-ring with a 40 mm inside diameter and a round cross-section 5 mm in diameter.",
        start: None,
        reference: "
            n0 = Circle(x=22.5, radius=2.5)
            n1 = Revolve(profile=n0.C)",
    },
    Case {
        name: "bent-rod",
        prompt: "A solid round rod, 10 mm in diameter, bent through a quarter circle. The bend radius is 30 mm, measured to the rod's centre line. No straight ends.",
        start: None,
        reference: "
            n0 = Circle(x=30, radius=5)
            n1 = Revolve(profile=n0.C, angle=90)",
    },
    Case {
        name: "hollow-ball",
        prompt: "A hollow ball, 40 mm outside diameter with a wall 4 mm thick, closed all round.",
        start: None,
        reference: "
            n0 = Sphere(radius=20)
            n1 = Sphere(radius=16)
            n2 = SolidDifference(A=n0.S, B=n1.S)",
    },
    Case {
        name: "dished-block",
        prompt: "A 50 x 50 mm block, 25 mm thick, with a hemispherical dish 30 mm in diameter sunk into the middle of its top face.",
        start: None,
        reference: "
            n0 = Rectangle(x=50, y=50)
            n1 = Extrude(profile=n0.R, height=25)
            n2 = Sphere(x=25, y=25, z=25, radius=15)
            n3 = SolidDifference(A=n1.S, B=n2.S)",
    },
    Case {
        name: "ball-knob",
        prompt: "A knob: a solid ball 20 mm in diameter on the end of a round stem 8 mm in diameter. The stem's axis goes through the ball's centre, and the whole knob is 40 mm long from the far side of the ball to the end of the stem.",
        start: None,
        reference: "
            n0 = Sphere(radius=10)
            n1 = Circle(radius=4)
            n2 = Extrude(profile=n1.C, height=30)
            n3 = SolidUnion(A=n0.S, B=n2.S)",
    },
    // ── Parts at an angle and crossing ──
    Case {
        name: "cross-drilled-bar",
        prompt: "A round bar 24 mm in diameter and 60 mm long with a 6 mm diameter hole drilled straight across it, through its axis, halfway along.",
        start: None,
        reference: "
            n0 = Circle(radius=12)
            n1 = Extrude(profile=n0.C, height=60)
            n2 = Circle(radius=3)
            n3 = Extrude(profile=n2.C, height=40)
            n4 = MoveSolid(solid=n3.S, z=-20)
            n5 = Rotate(solid=n4.S, y=90)
            n6 = MoveSolid(solid=n5.S, z=30)
            n7 = SolidDifference(A=n1.S, B=n6.S)",
    },
    Case {
        name: "crossing-bars",
        prompt: "A plus shape made of two solid round bars joined into one part. One is 20 mm in diameter and 80 mm long, the other 12 mm in diameter and 70 mm long. They cross at right angles with their middles at the same point.",
        start: None,
        reference: "
            n0 = Circle(radius=10)
            n1 = Extrude(profile=n0.C, height=80)
            n2 = Circle(radius=6)
            n3 = Extrude(profile=n2.C, height=70)
            n4 = MoveSolid(solid=n3.S, z=-35)
            n5 = Rotate(solid=n4.S, y=90)
            n6 = MoveSolid(solid=n5.S, z=40)
            n7 = SolidUnion(A=n1.S, B=n6.S)",
    },
    Case {
        name: "slanted-hole",
        prompt: "A 60 x 40 mm block, 20 mm thick, with an 8 mm diameter hole drilled right through from the top face to the bottom face. The hole goes through the middle of the block but is tilted 30 degrees from vertical, leaning along the 60 mm direction.",
        start: None,
        reference: "
            n0 = Rectangle(x=60, y=40)
            n1 = Extrude(profile=n0.R, height=20)
            n2 = Circle(radius=4)
            n3 = Extrude(profile=n2.C, height=60)
            n4 = MoveSolid(solid=n3.S, z=-30)
            n5 = Rotate(solid=n4.S, y=30)
            n6 = MoveSolid(solid=n5.S, x=30, y=20, z=10)
            n7 = SolidDifference(A=n1.S, B=n6.S)",
    },
    Case {
        name: "wedge",
        prompt: "A block with a sloping top: 60 mm long and 30 mm wide with a flat bottom, 30 mm tall at one end and falling in a straight slope to 10 mm tall at the other end of the 60 mm length.",
        start: None,
        reference: "
            n0 = Rectangle(x=60, y=30)
            n1 = Extrude(profile=n0.R, height=30)
            n2 = Rectangle(x=120, y=50)
            n3 = Move(profile=n2.R, x=-30, y=-10)
            n4 = Extrude(profile=n3.P, height=60)
            n5 = Rotate(solid=n4.S, y=18.43494882292201)
            n6 = MoveSolid(solid=n5.S, z=30)
            n7 = SolidDifference(A=n1.S, B=n6.S)",
    },
    Case {
        name: "pipe-tee",
        prompt: "A pipe tee. The main pipe is 60 mm long, 20 mm outside diameter and 16 mm inside. A branch pipe, 14 mm outside diameter and 10 mm inside, leaves its side at 70 degrees to the main pipe's axis, leaning towards the far end. The two centre lines meet 25 mm from the near end, and the branch ends square, 35 mm from that point along its own centre line. The bores are open to each other, and nothing of the branch sticks into the main bore.",
        start: None,
        reference: PIPE_TEE,
    },
    // ── Changes to a part that is already there ──
    Case {
        name: "change-thickness",
        prompt: "Make it 12 mm thick.",
        start: Some(PLATE_FOUR_HOLES),
        reference: "
            n0 = Rectangle(x=100, y=60)
            n1 = Series(start=10, step=80, count=2)
            n2 = Circle(x=n1.S, y=10, radius=3)
            n3 = Circle(x=n1.S, y=50, radius=3)
            n4 = Difference(outer=n0.R, holes=n2.C)
            n5 = Difference(outer=n4.P, holes=n3.C)
            n6 = Extrude(profile=n5.P, height=12)",
    },
    Case {
        name: "change-add-hole",
        prompt: "Add a 20 mm diameter hole through the middle.",
        start: Some(PLATE),
        reference: "
            n0 = Rectangle(x=80, y=50)
            n1 = Circle(x=40, y=25, radius=10)
            n2 = Difference(outer=n0.R, holes=n1.C)
            n3 = Extrude(profile=n2.P, height=6)",
    },
    Case {
        name: "change-remove-hole",
        prompt: "Take the hole out and make the upright 70 mm tall.",
        start: Some(BRACKET),
        reference: "
            n0 = Rectangle(x=60, y=40)
            n3 = Extrude(profile=n0.R, height=5)
            n4 = Rectangle(x=5, y=40)
            n5 = Extrude(profile=n4.R, height=70)
            n6 = SolidUnion(A=n3.S, B=n5.S)",
    },
    Case {
        name: "change-more-holes",
        prompt: "Make the plate 80 mm long and have six holes in the row. Keep the spacing, the hole size and the first hole's place as they are.",
        start: Some(HOLE_ROW),
        reference: "
            n0 = Rectangle(x=80, y=20)
            n1 = Series(start=8, step=12, count=6)
            n2 = Circle(x=n1.S, y=10, radius=3)
            n3 = Difference(outer=n0.R, holes=n2.C)
            n4 = Extrude(profile=n3.P, height=6)",
    },
    Case {
        name: "change-branch-angle",
        prompt: "Turn the branch so that it leaves square to the main pipe, from the same point.",
        start: Some(PIPE_TEE),
        reference: "
            n0 = Circle(radius=10)
            n1 = Extrude(profile=n0.C, height=60)
            n2 = Circle(radius=8)
            n3 = Extrude(profile=n2.C, height=60)
            n4 = Circle(radius=7)
            n5 = Extrude(profile=n4.C, height=35)
            n6 = Rotate(solid=n5.S, y=90)
            n7 = MoveSolid(solid=n6.S, z=25)
            n8 = Circle(radius=5)
            n9 = Extrude(profile=n8.C, height=35)
            n10 = Rotate(solid=n9.S, y=90)
            n11 = MoveSolid(solid=n10.S, z=25)
            n12 = SolidUnion(A=n1.S, B=n7.S)
            n13 = SolidDifference(A=n12.S, B=n3.S)
            n14 = SolidDifference(A=n13.S, B=n11.S)",
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    /// Midpoint rule.
    fn integrate(lo: f64, hi: f64, n: usize, f: impl Fn(f64) -> f64) -> f64 {
        let h = (hi - lo) / n as f64;
        (0..n).map(|i| f(lo + h * (i as f64 + 0.5))).sum::<f64>() * h
    }

    /// What two round bars of radius `r` <= `big`, crossing at right angles, share.
    fn crossing(r: f64, big: f64) -> f64 {
        integrate(-r, r, 200_000, |y| 4.0 * (r * r - y * y).sqrt() * (big * big - y * y).sqrt())
    }

    /// The pipe tee's volume by testing points: along each line parallel to
    /// the main axis, count the length that is in metal.
    fn tee(degrees: f64) -> f64 {
        let (s, c) = degrees.to_radians().sin_cos();
        let inside = |x: f64, y: f64, z: f64| {
            let main = x.hypot(y);
            let along = x * s + (z - 25.0) * c;
            let off = (x * c - (z - 25.0) * s).hypot(y);
            let in_branch = |r: f64| (0.0..=35.0).contains(&along) && off <= r;
            let in_main = |r: f64| main <= r && (0.0..=60.0).contains(&z);
            (in_main(10.0) || in_branch(7.0)) && !in_main(8.0) && !in_branch(5.0)
        };
        let step = 0.1;
        let cells = |lo: f64, hi: f64| (0..((hi - lo) / step) as usize).map(move |i| lo + step * (i as f64 + 0.5));
        let mut n = 0usize;
        for x in cells(-10.0, 36.0) {
            for y in cells(-10.0, 10.0) {
                n += cells(0.0, 60.0).filter(|&z| inside(x, y, z)).count();
            }
        }
        n as f64 * step.powi(3)
    }

    /// Each reference's volume, worked out without the kernel.
    fn volume(name: &str) -> f64 {
        match name {
            "plate" => 80.0 * 50.0 * 6.0,
            "plate-four-holes" => 8.0 * (6000.0 - 4.0 * PI * 9.0),
            "washer" => 2.5 * PI * (144.0 - 42.25),
            "hex-standoff" => 25.0 * (2.0 * 3f64.sqrt() * 25.0 - PI * 4.0),
            "bolt-circle" => 10.0 * PI * (2025.0 - 225.0 - 6.0 * 16.0),
            "round-slot" => 6.0 * (3000.0 - 32.0 * 8.0 - PI * 16.0),
            "pocket" => 70_000.0 - 18_000.0,
            "counterbore" => 24_000.0 - PI * (20.25 * 7.0 + 56.25 * 8.0),
            "bracket" => 40.0 * (60.0 * 5.0 + 45.0 * 5.0) - PI * 16.0 * 5.0,
            "open-box" => 80.0 * 60.0 * 40.0 - 74.0 * 54.0 * 37.0,
            "heat-sink" => 9600.0 + 5.0 * 2.0 * 40.0 * 15.0,
            "two-pins" => 2.0 * PI * 9.0 * 40.0,
            "stepped-shaft" => PI * (100.0 * 30.0 + 49.0 * 25.0 + 16.0 * 15.0),
            "pipe-flange" => PI * (1600.0 * 8.0 + 225.0 * 25.0 - 100.0 * 33.0 - 4.0 * 20.25 * 8.0),
            "o-ring" => 2.0 * PI * 22.5 * PI * 6.25,
            "bent-rod" => PI / 2.0 * 30.0 * PI * 25.0,
            "hollow-ball" => 4.0 / 3.0 * PI * (8000.0 - 4096.0),
            "dished-block" => 62_500.0 - 2.0 / 3.0 * PI * 3375.0,
            "ball-knob" => {
                let flat = 84f64.sqrt(); // where the stem leaves the ball
                let cap = 10.0 - flat;
                4.0 / 3.0 * PI * 1000.0 + PI * 16.0 * (30.0 - flat) - PI * cap * cap * (30.0 - cap) / 3.0
            }
            "cross-drilled-bar" => PI * 144.0 * 60.0 - crossing(3.0, 12.0),
            "crossing-bars" => PI * (100.0 * 80.0 + 36.0 * 70.0) - crossing(6.0, 10.0),
            "slanted-hole" => 48_000.0 - PI * 16.0 * 20.0 / 30f64.to_radians().cos(),
            "wedge" => 30.0 * 60.0 * 20.0,
            "pipe-tee" => tee(70.0),
            "change-thickness" => 12.0 * (6000.0 - 4.0 * PI * 9.0),
            "change-add-hole" => 6.0 * (4000.0 - PI * 100.0),
            "change-remove-hole" => 40.0 * (60.0 * 5.0 + 65.0 * 5.0),
            "change-more-holes" => 6.0 * (1600.0 - 6.0 * PI * 9.0),
            "change-branch-angle" => tee(90.0),
            _ => panic!("work out the volume of '{name}' by hand and add it here"),
        }
    }

    #[test]
    fn every_reference_is_valid_and_has_the_volume_worked_out_by_hand() {
        for case in CASES {
            let mut g = case.reference_graph();
            let report = g.check();
            assert!(report.is_ok(), "{}: {report}", case.name);
            let made: f64 = g.result_solids().iter().map(|(_, s)| s.volume()).sum();
            let expected = volume(case.name);
            // Counting points is good to about one part in a thousand.
            let tolerance = if case.reference.contains("n14") { 2e-3 } else { 1e-8 };
            assert!((made / expected - 1.0).abs() < tolerance, "{}: {made}, by hand {expected}", case.name);
        }
    }

    #[test]
    fn names_are_unique_and_starting_parts_are_valid() {
        for (i, case) in CASES.iter().enumerate() {
            assert!(CASES[..i].iter().all(|c| c.name != case.name), "{} is used twice", case.name);
            if case.start.is_some() {
                let report = case.start_graph().check();
                assert!(report.is_ok(), "{}: {report}", case.name);
            }
        }
    }
}
