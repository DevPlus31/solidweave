//! End-to-end demo:
//!   1. build solids with mini_brep and export them as BrepArray .usda files
//!   2. read NVIDIA sample files, validate them, and import the planar ones
//!
//! Usage: cargo run --example demo -- <output dir> [NVIDIA .usda files...]

use mini_brep::{BooleanOp, Brep, Corner, Profile, Ring, Vec3};
use usd_brep::convert::{ExportOptions, from_mini_brep, to_mini_brep};
use usd_brep::validate::{is_valid, validate};
use usd_brep::BrepArray;

/// A block with a flush pocket, a square through-hole and a boss on top,
/// built by booleans.
fn machined_block() -> Brep {
    let cube = |x, y, z, dx, dy, dz| Brep::make_box(Vec3::new(x, y, z), dx, dy, dz);
    let block = cube(0.0, 0.0, 0.0, 60.0, 40.0, 20.0);
    let pocket = block.boolean(&cube(5.0, 5.0, 12.0, 20.0, 30.0, 8.0), BooleanOp::Difference).unwrap();
    let hole = pocket.boolean(&cube(40.0, 15.0, -5.0, 10.0, 10.0, 30.0), BooleanOp::Difference).unwrap();
    hole.boolean(&cube(32.0, 5.0, 20.0, 24.0, 6.0, 10.0), BooleanOp::Union).unwrap()
}

/// Booleans with curved faces: a counterbored hole, a slot with round ends
/// through the plate, a ball pocket, a boss, and a post that sticks out of
/// the side, so that its wall is cut to less than a whole turn part way up.
fn drilled_block() -> Brep {
    let at = Vec3::new;
    let rod = |x, y, z, r, h| Brep::make_cylinder(at(x, y, z), r, h);
    let slot = Brep::make_box(at(35.0, 8.0, -1.0), 12.0, 6.0, 30.0)
        .boolean(&rod(35.0, 11.0, -1.0, 3.0, 30.0), BooleanOp::Union)
        .and_then(|s| s.boolean(&rod(47.0, 11.0, -1.0, 3.0, 30.0), BooleanOp::Union))
        .unwrap();
    let steps = [
        (rod(12.0, 12.0, -1.0, 3.0, 30.0), BooleanOp::Difference),
        (rod(12.0, 12.0, 14.0, 6.0, 30.0), BooleanOp::Difference),
        (slot, BooleanOp::Difference),
        (Brep::make_sphere(at(45.0, 28.0, 20.0), 6.0), BooleanOp::Difference),
        (rod(15.0, 30.0, 20.0, 5.0, 8.0), BooleanOp::Union),
        (rod(60.0, 25.0, 5.0, 4.0, 20.0), BooleanOp::Union),
    ];
    let block = Brep::make_box(at(0.0, 0.0, 0.0), 60.0, 40.0, 20.0);
    steps.iter().fold(block, |b, (tool, op)| b.boolean(tool, *op).unwrap())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let out_dir = args.next().unwrap_or_else(|| ".".into());
    std::fs::create_dir_all(&out_dir).unwrap();

    // ── 1. Export ──
    let p = |x, y| Vec3::new(x, y, 0.0);
    let hexagon: Vec<Vec3> = (0..6)
        .map(|k| {
            let a = std::f64::consts::TAU * k as f64 / 6.0;
            Vec3::new(20.0 * a.cos(), 20.0 * a.sin(), 0.0)
        })
        .collect();
    let cube = |min: f64, size: f64| Brep::make_box(Vec3::new(min, min, min), size, size, size);
    let hollow = cube(0.0, 20.0).boolean(&cube(4.0, 12.0), BooleanOp::Difference).unwrap();
    // Half cross-sections to spin: (x, y, how the side after it bends).
    let corner = |x, y, bulge| mini_brep::Corner { point: p(x, y), bulge };
    let quarter = 2f64.sqrt() - 1.0;
    let knob = [corner(0.0, 0.0, 0.0), corner(6.0, 0.0, 0.0), corner(6.0, 4.0, -quarter), corner(8.0, 6.0, 0.0), corner(10.0, 6.0, 0.0), corner(10.0, 8.0, quarter), corner(4.0, 14.0, 0.0), corner(0.0, 14.0, 0.0)];
    let barrel = [corner(0.0, 0.0, 0.0), corner(15.0, 0.0, 0.2), corner(15.0, 30.0, 0.0), corner(12.0, 30.0, -0.2), corner(12.0, 2.0, 0.0), corner(0.0, 2.0, 0.0)];
    let solids = [
        ("Box", Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 20.0, 10.0, 5.0)),
        ("LBracket", Brep::extrude_polygon(&[p(0.0, 0.0), p(30.0, 0.0), p(30.0, 5.0), p(5.0, 5.0), p(5.0, 25.0), p(0.0, 25.0)], 12.0)),
        ("HexPrism", Brep::extrude_polygon(&hexagon, 8.0)),
        ("Cylinder", Brep::make_cylinder(Vec3::new(0.0, 0.0, 0.0), 10.0, 15.0)),
        ("HolePlate", Brep::extrude(
            &Profile {
                outer: Ring::Polygon(vec![p(0.0, 0.0), p(40.0, 0.0), p(40.0, 20.0), p(0.0, 20.0)]),
                holes: vec![
                    Ring::Circle { center: p(12.0, 10.0), radius: 5.0 },
                    Ring::Polygon(vec![p(25.0, 6.0), p(33.0, 6.0), p(33.0, 14.0), p(25.0, 14.0)]),
                ],
            },
            6.0,
        )),
        // Arcs bulging out and in, rounded corners, and a slot.
        ("ArcPlate", {
            let c = |x, y, bulge| Corner { point: p(x, y), bulge };
            let q = (std::f64::consts::PI / 8.0).tan(); // a quarter turn
            let outer = vec![c(5.0, 0.0, 0.0), c(35.0, 0.0, q), c(40.0, 5.0, 0.0), c(40.0, 20.0, 0.5), c(20.0, 20.0, -0.6), c(0.0, 20.0, 0.0), c(0.0, 5.0, q)];
            let slot = vec![c(12.0, 4.0, 0.0), c(28.0, 4.0, 1.0), c(28.0, 9.0, 0.0), c(12.0, 9.0, 1.0)];
            Brep::extrude(&Profile { outer: Ring::Path(outer), holes: vec![Ring::Path(slot)] }, 6.0)
        }),
        ("Cone", Brep::revolve(&[[0.0, 0.0], [10.0, 0.0], [0.0, 25.0]])),
        ("Sphere", Brep::make_sphere(Vec3::new(0.0, 0.0, 0.0), 10.0)),
        ("Torus", Brep::make_torus(Vec3::new(0.0, 0.0, 0.0), 20.0, 5.0)),
        // A turned part: shaft, chamfered collar and a bored hole (genus 1).
        ("TurnedPart", Brep::revolve(&[[4.0, 0.0], [12.0, 0.0], [12.0, 6.0], [10.0, 8.0], [7.0, 8.0], [7.0, 30.0], [4.0, 30.0]])),
        ("MachinedBlock", machined_block()),
        ("DrilledBlock", drilled_block()),
        ("Lens", {
            let rod = |x| Brep::make_cylinder(Vec3::new(x, 0.0, 0.0), 10.0, 5.0);
            rod(0.0).boolean(&rod(12.0), BooleanOp::Intersection).unwrap()
        }),
        ("TwoBalls", {
            let ball = |x| Brep::make_sphere(Vec3::new(x, 0.0, 0.0), 10.0);
            ball(0.0).boolean(&ball(12.0), BooleanOp::Union).unwrap()
        }),
        // Ellipses, and edges where curved faces cross.
        ("SlantedHole", {
            let drill = Brep::make_cylinder(Vec3::new(0.0, 0.0, -30.0), 4.0, 60.0).rotated(Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), 0.5);
            Brep::make_box(Vec3::new(-15.0, -15.0, -5.0), 30.0, 30.0, 10.0).boolean(&drill, BooleanOp::Difference).unwrap()
        }),
        ("PipeTee", {
            let rod = |r| Brep::make_cylinder(Vec3::new(0.0, 0.0, -20.0), r, 40.0);
            let across = |r| rod(r).rotated(Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), std::f64::consts::FRAC_PI_2);
            let cut = |a: Brep, b, op| a.boolean(&b, op).unwrap();
            cut(cut(cut(rod(8.0), across(5.0), BooleanOp::Union), rod(6.0), BooleanOp::Difference), across(3.5), BooleanOp::Difference)
        }),
        ("DrilledBall", {
            let drill = Brep::make_cylinder(Vec3::new(3.0, 2.0, -20.0), 3.0, 40.0);
            Brep::make_sphere(Vec3::new(0.0, 0.0, 0.0), 10.0).boolean(&drill, BooleanOp::Difference).unwrap()
        }),
        ("DrilledRing", {
            let drill = Brep::make_cylinder(Vec3::new(19.0, 0.0, -20.0), 2.0, 40.0);
            Brep::make_torus(Vec3::new(0.0, 0.0, 0.0), 20.0, 5.0).boolean(&drill, BooleanOp::Difference).unwrap()
        }),
        ("CutCone", {
            let half = Brep::make_box(Vec3::new(3.0, -50.0, -50.0), 100.0, 100.0, 100.0);
            Brep::revolve(&[[0.0, 0.0], [10.0, 0.0], [0.0, 25.0]]).boolean(&half, BooleanOp::Difference).unwrap()
        }),
        ("HalfRing", {
            let half_space = Brep::make_box(Vec3::new(-50.0, 0.0, -50.0), 100.0, 100.0, 100.0);
            Brep::make_torus(Vec3::new(0.0, 0.0, 0.0), 20.0, 5.0).boolean(&half_space, BooleanOp::Intersection).unwrap()
        }),
        // Arcs spun round the axis: balls, tori, and tori whose tube reaches
        // the axis or has its centre beyond it.
        ("Knob", Brep::revolve_path(&knob)),
        ("KnobPart", Brep::revolve_path_part(&knob, 4.0)),
        ("KnobDrilled", {
            let drill = Brep::make_cylinder(Vec3::new(6.0, 1.0, -20.0), 2.0, 60.0);
            let across = Brep::make_cylinder(Vec3::new(0.5, -5.0, -20.0), 1.5, 40.0).rotated(Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), std::f64::consts::FRAC_PI_2);
            Brep::revolve_path(&knob).boolean(&drill, BooleanOp::Difference).unwrap().boolean(&across, BooleanOp::Difference).unwrap()
        }),
        ("Barrel", Brep::revolve_path(&barrel)),
        ("BarrelPart", Brep::revolve_path_part(&barrel, 2.0)),
        ("BarrelDrilled", {
            let drill = Brep::make_cylinder(Vec3::new(1.0, -15.0, -40.0), 4.0, 80.0).rotated(Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), std::f64::consts::FRAC_PI_2);
            let side = Brep::make_box(Vec3::new(14.0, -50.0, -50.0), 100.0, 100.0, 100.0);
            Brep::revolve_path(&barrel).boolean(&drill, BooleanOp::Difference).unwrap().boolean(&side, BooleanOp::Difference).unwrap()
        }),
        ("Dome", Brep::revolve_path(&[corner(0.0, 0.0, 0.0), corner(10.0, 0.0, 2f64.sqrt() - 1.0), corner(0.0, 10.0, 0.0)])),
        ("HollowBox", hollow.clone()),
        // Two pieces: the hollow box, and a hollow box inside its hollow.
        ("NestedBoxes", hollow.boolean(&cube(6.0, 8.0).boolean(&cube(8.0, 4.0), BooleanOp::Difference).unwrap(), BooleanOp::Union).unwrap()),
        ("ConeWedge", Brep::revolve_part(&[[0.0, 0.0], [10.0, 0.0], [0.0, 25.0]], 1.0)),
        ("TurnedPart270", Brep::revolve_part(&[[4.0, 0.0], [12.0, 0.0], [12.0, 6.0], [10.0, 8.0], [7.0, 8.0], [7.0, 30.0], [4.0, 30.0]], 1.5 * std::f64::consts::PI)),
        ("Elbow", Brep::make_torus_part(Vec3::new(0.0, 0.0, 0.0), 20.0, 5.0, std::f64::consts::FRAC_PI_2)),
        ("DiamondCut", {
            let s = 20.0 * 2.0_f64.sqrt();
            let diamond = Brep::extrude_polygon(&[p(0.0, -s), p(s, 0.0), p(0.0, s), p(-s, 0.0)], 30.0);
            Brep::make_box(Vec3::new(-20.0, -20.0, 5.0), 40.0, 40.0, 20.0).boolean(&diamond, BooleanOp::Intersection).unwrap()
        }),
    ];
    println!("Export");
    for (name, solid) in &solids {
        let b = from_mini_brep(solid, name, &ExportOptions::default());
        let path = format!("{out_dir}/{name}.usda");
        std::fs::write(&path, b.to_usda()).unwrap();
        // Validate what is on disk, not the in-memory value.
        let back = BrepArray::read_all(&std::fs::read_to_string(&path).unwrap()).unwrap().remove(0);
        let issues = validate(&back);
        let (v, e, f) = solid.counts();
        println!(
            "  {name:<9} V{v:<3} E{e:<3} F{f:<3} volume {:>8.1}  -> {path}  [{}]",
            solid.volume(),
            if issues.is_empty() { "valid".to_string() } else { format!("{} issues", issues.len()) }
        );
        for i in issues {
            println!("      {i}");
        }
    }

    // ── 2. Read, validate and import NVIDIA files ──
    let files: Vec<String> = args.collect();
    if !files.is_empty() {
        println!("\nImport");
    }
    for path in files {
        let name = path.rsplit('/').next().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        for b in BrepArray::read_all(&text).unwrap() {
            let issues = validate(&b);
            let verdict = if is_valid(&issues) { "valid" } else { "INVALID" };
            print!("  {name:<28} {} breps, {} faces, {} edges: {verdict}", b.brep_count(), b.face_loop_count.len(), b.edge_curve_type.len());
            match to_mini_brep(&b, 0) {
                Ok(solid) => {
                    let (v, e, f) = solid.counts();
                    println!(" -> mini_brep V{v} E{e} F{f}, volume {:.4}, area {:.4}", solid.volume(), solid.surface_area());
                }
                Err(err) => println!(" -> not imported ({err})"),
            }
        }
    }
}
