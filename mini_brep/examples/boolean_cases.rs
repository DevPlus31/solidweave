//! Writes a set of boolean results as JSON (name, volume, area, V/E/F,
//! shells), so tools/compare_with_nvidia/smlib_boolean.py can run the same
//! operations in NVIDIA's SMLib and compare.
//!
//! Shapes are a kind and its numbers, matching SMLib's builders: box
//! [x, y, z, dx, dy, dz], cylinder [x, y, z, radius, height], sphere
//! [x, y, z, radius], torus [x, y, z, major, minor], cone [x, y, z, base
//! radius, top radius, height] (x = y = 0 here, as `revolve` is round Z).
//! Then, if the shape is turned: degrees round the X axis and round the Y
//! axis, in that order, both through the origin.

use mini_brep::BooleanOp::{self, *};
use mini_brep::{Brep, Vec3};

type Shape = (&'static str, &'static [f64], [f64; 2]);

fn build((kind, p, [about_x, about_y]): Shape) -> Brep {
    let at = Vec3::new(p[0], p[1], p[2]);
    let solid = match kind {
        "box" => Brep::make_box(at, p[3], p[4], p[5]),
        "cylinder" => Brep::make_cylinder(at, p[3], p[4]),
        "sphere" => Brep::make_sphere(at, p[3]),
        "torus" => Brep::make_torus(at, p[3], p[4]),
        "cone" => Brep::revolve(&[[0.0, p[2]], [p[3], p[2]], [p[4], p[2] + p[5]], [0.0, p[2] + p[5]]]),
        _ => panic!("no shape {kind}"),
    };
    let o = Vec3::new(0.0, 0.0, 0.0);
    [(Vec3::new(1.0, 0.0, 0.0), about_x), (Vec3::new(0.0, 1.0, 0.0), about_y)]
        .into_iter()
        .filter(|t| t.1 != 0.0)
        .fold(solid, |s, (axis, angle)| s.rotated(o, axis, angle.to_radians()))
}

fn main() {
    const NO: [f64; 2] = [0., 0.];
    const BLOCK: Shape = ("box", &[0., 0., 0., 10., 8., 4.], NO);
    const BIG: Shape = ("box", &[0., 0., 0., 4., 4., 4.], NO);
    const SMALL: Shape = ("box", &[0., 0., 0., 2., 2., 2.], NO);
    const ROD: Shape = ("cylinder", &[0., 0., 0., 2., 3.], NO);
    const LONG: Shape = ("cylinder", &[0., 0., -5., 2., 10.], NO);
    const CONE: Shape = ("cone", &[0., 0., 0., 4., 1., 5.], NO);
    const RING: Shape = ("torus", &[0., 0., 0., 5., 1.], NO);
    let cases: [(&str, Shape, Shape, BooleanOp); 39] = [
        ("overlap_union", SMALL, ("box", &[1., 1., 1., 2., 2., 2.], NO), Union),
        ("overlap_difference", SMALL, ("box", &[1., 1., 1., 2., 2., 2.], NO), Difference),
        ("overlap_intersection", SMALL, ("box", &[1., 1., 1., 2., 2., 2.], NO), Intersection),
        ("shared_face_union", SMALL, ("box", &[2., 0., 0., 2., 2., 2.], NO), Union),
        ("flush_pocket", BIG, ("box", &[1., 1., 2., 2., 2., 2.], NO), Difference),
        ("through_hole", BIG, ("box", &[1., 1., -1., 2., 2., 6.], NO), Difference),
        ("drilled", BLOCK, ("cylinder", &[5., 4., -1., 2., 6.], NO), Difference),
        ("blind_hole", BLOCK, ("cylinder", &[5., 4., 2., 2., 6.], NO), Difference),
        ("boss", BLOCK, ("cylinder", &[5., 4., 4., 2., 3.], NO), Union),
        ("notched_edge", BLOCK, ("cylinder", &[5., 0., -1., 2., 6.], NO), Difference),
        ("scooped_corner", BLOCK, ("cylinder", &[0., 0., -1., 2., 6.], NO), Difference),
        ("rod_through_side", BLOCK, ("cylinder", &[9., 4., 1., 2.5, 6.], NO), Union),
        ("two_rods", ROD, ("cylinder", &[2., 0., 0., 2., 3.], NO), Union),
        ("lens", ROD, ("cylinder", &[2., 0., 0., 2., 3.], NO), Intersection),
        ("moon", ROD, ("cylinder", &[2., 0., 0., 2., 3.], NO), Difference),
        ("pipe", ROD, ("cylinder", &[0., 0., -1., 1., 5.], NO), Difference),
        ("ball_pocket", BLOCK, ("sphere", &[5., 4., 4., 2.], NO), Difference),
        ("ball_pocket_in_side", BLOCK, ("sphere", &[10., 4., 2., 1.5], NO), Difference),
        ("two_balls", ("sphere", &[0., 0., 0., 1.], NO), ("sphere", &[0.6, 0., 0.8, 1.], NO), Union),
        ("countersink", BLOCK, ("cone", &[0., 0., 2., 1., 3., 2.], NO), Difference),
        ("rod_through_cone", ("cone", &[0., 0., 0., 3., 1., 4.], NO), ("cylinder", &[0., 0., 1., 2., 6.], NO), Union),
        ("half_ring", ("torus", &[0., 0., 0., 5., 1.], NO), ("box", &[-9., -9., 0., 18., 18., 9.], NO), Intersection),
        // Slanted cuts and crossing curved faces.
        ("slanted_cut", LONG, ("box", &[-9., -9., 0., 18., 18., 9.], [35., 0.]), Difference),
        ("slanted_hole", ("box", &[-4., -4., -1., 8., 8., 2.], NO), ("cylinder", &[0., 0., -5., 1., 10.], [30., 0.]), Difference),
        ("tee", LONG, ("cylinder", &[0., 0., -5., 1., 10.], [0., 90.]), Union),
        ("cross_hole", LONG, ("cylinder", &[0., 0., -5., 1., 10.], [0., 90.]), Difference),
        ("cross_hole_off_axis", LONG, ("cylinder", &[0.3, 0.8, -5., 1., 10.], [0., 90.]), Difference),
        ("slanted_branch", LONG, ("cylinder", &[0., 0., 0., 1., 6.], [0., 50.]), Union),
        ("equal_pipes", LONG, ("cylinder", &[0., 0., -5., 2., 10.], [0., 90.]), Union),
        ("equal_pipes_middle", LONG, ("cylinder", &[0., 0., -5., 2., 10.], [90., 0.]), Intersection),
        ("ball_drilled_off_axis", ("sphere", &[0., 0., 0., 3.], NO), ("cylinder", &[1., 0.5, -5., 1., 10.], NO), Difference),
        ("ball_corner", ("sphere", &[0., 0., 0., 3.], NO), ("box", &[0.5, 0.25, 0.75, 9., 9., 9.], NO), Intersection),
        ("ball_on_rod", LONG, ("sphere", &[1.5, 0.4, 1., 1.5], NO), Union),
        ("cone_cut_slanted", CONE, ("box", &[-9., -9., 2., 18., 18., 9.], [20., 0.]), Difference),
        ("cone_cut_upright", CONE, ("box", &[1., -9., -9., 18., 18., 18.], NO), Difference),
        ("cone_drilled", CONE, ("cylinder", &[-1.5, 0., -6., 0.7, 12.], [0., 90.]), Difference),
        ("ring_drilled", RING, ("cylinder", &[4.8, 0., -5., 0.5, 10.], NO), Difference),
        ("ring_cut_slanted", RING, ("box", &[-9., -9., 0., 18., 18., 9.], [55., 0.]), Difference),
        ("ring_and_rod", RING, ("cylinder", &[0., 0.3, -9., 0.5, 18.], [0., 90.]), Union),
    ];
    let mut rows = Vec::new();
    for (name, a, b, op) in cases {
        let r = build(a).boolean(&build(b), op).expect(name);
        let (v, e, f) = r.counts();
        let shape = |(kind, p, turn): Shape| format!("{{\"kind\": \"{kind}\", \"p\": {p:?}, \"turn\": {turn:?}}}");
        rows.push(format!(
            "  {{\"name\": \"{name}\", \"a\": {}, \"b\": {}, \"op\": \"{op:?}\", \"volume\": {:.12}, \"area\": {:.12}, \"V\": {v}, \"E\": {e}, \"F\": {f}, \"shells\": {}}}",
            shape(a),
            shape(b),
            r.volume(),
            r.surface_area(),
            r.shells.len()
        ));
    }
    println!("[\n{}\n]", rows.join(",\n"));
}
