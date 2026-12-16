//! Parts that use the finishing nodes (Fillet, Chamfer, Shell, Engrave), the
//! ones that carry a profile along (Sweep, Loft, Thread), pointed and smooth
//! outlines, patterns and the part library. Writes each to a .usda file, for
//! the checks against NVIDIA's tools.
//!
//! Usage: cargo run -p node_graph --example shapes_demo -- <output dir>

use node_graph::{Graph, UsdExport};

/// The last node of each is the part.
const PARTS: [(&str, &str); 18] = [
    ("RoundedBox", "n0 = Rectangle(x=40, y=30)\nn1 = Extrude(profile=n0.R, height=15)\nn2 = Fillet(solid=n1.S, radius=3)"),
    ("RoundedTop", "n0 = Rectangle(x=40, y=30)\nn1 = Extrude(profile=n0.R, height=15)\nn2 = Fillet(solid=n1.S, radius=6, edges=[vertical])\nn3 = Fillet(solid=n2.S, radius=2, edges=[top])"),
    ("BevelledBox", "n0 = Rectangle(x=40, y=30)\nn1 = Extrude(profile=n0.R, height=15)\nn2 = Chamfer(solid=n1.S, size=2, edges=[top, vertical])"),
    ("BevelledPin", "n0 = Circle(radius=6)\nn1 = Extrude(profile=n0.C, height=20)\nn2 = Chamfer(solid=n1.S, size=1, edges=[top])\nn3 = Fillet(solid=n2.S, radius=2, edges=[bottom])"),
    ("Flange", "n0 = Circle(radius=20)\nn1 = Extrude(profile=n0.C, height=6)\nn2 = Circle(radius=9)\nn3 = Extrude(profile=n2.C, height=25)\nn4 = SolidUnion(A=n1.S, B=n3.S)\nn5 = Fillet(solid=n4.S, radius=3, edges=[inner])"),
    ("Cup", "n0 = Circle(radius=20)\nn1 = Extrude(profile=n0.C, height=40)\nn2 = Fillet(solid=n1.S, radius=6, edges=[bottom])\nn3 = Shell(solid=n2.S, wall=2)"),
    ("Duct", "n0 = Rectangle(x=30, y=20)\nn1 = Extrude(profile=n0.R, height=50)\nn2 = Shell(solid=n1.S, wall=2, open=[top, bottom])"),
    ("ClosedHollow", "n0 = Rectangle(x=30, y=20)\nn1 = Extrude(profile=n0.R, height=10)\nn2 = Shell(solid=n1.S, wall=2, open=[inner])"),
    ("Pipe", "n0 = Circle(radius=6)\nn1 = Circle(radius=4.5)\nn2 = Difference(outer=n0.C, holes=n1.C)\nn3 = Sweep(profile=n2.P, route=[(0, 0, 0), (50, 0, 0, 14), (50, 40, 0, 14), (50, 40, 45)])"),
    ("Rail", "n0 = Outline(path=[(-5, -3), (5, -3), (2, 4), (-2, 4)])\nn1 = Sweep(profile=n0.P, route=[(0, 0, 0), (40, 0, 0, 12), (60, 30, 0, 12), (60, 70, 10)])"),
    ("Hood", "n0 = Circle(radius=6)\nn1 = Rectangle(x=24, y=24)\nn2 = Move(profile=n1.R, x=-12, y=-12)\nn3 = ProfileList(a=n0.C, b=n2.P)\nn4 = Loft(profiles=n3.P, heights=25)"),
    ("Thread", "n0 = Thread(diameter=8, pitch=1.25, length=8)"),
    ("Nut", "n0 = Polygon(radius=7.5, sides=6)\nn1 = Extrude(profile=n0.P, height=6.5)\nn2 = Thread(diameter=8, pitch=1.25, length=8.5, clearance=0.15)\nn3 = MoveSolid(solid=n2.S, z=-1)\nn4 = SolidDifference(A=n1.S, B=n3.S)"),
    ("Bullet", "n0 = Outline(path=[(0, 0), (8, 0, 1), (8, 20), arc(5.4, 34), (0, 46)])\nn1 = Revolve(profile=n0.P)"),
    ("BulletDrilled", "n0 = Outline(path=[(0, 0), (8, 0, 1), (8, 20), arc(5.4, 34), (0, 46)])\nn1 = Revolve(profile=n0.P)\nn2 = Circle(radius=2)\nn3 = Extrude(profile=n2.C, height=40)\nn4 = Rotate(solid=n3.S, x=90)\nn5 = MoveSolid(solid=n4.S, y=20, z=28)\nn6 = SolidDifference(A=n1.S, B=n5.S)"),
    ("Vase", "n0 = Outline(path=[(0, 0), (14, 0), smooth(18, 12), smooth(10, 28), smooth(12, 38), (16, 44), (14, 44), smooth(10, 38), smooth(8, 28), smooth(15.5, 12), (12, 3), (0, 3)])\nn1 = Revolve(profile=n0.P)"),
    ("NamePlate", "n0 = Outline(path=[smooth(0, 10), smooth(25, 0), smooth(50, 10), smooth(25, 20)])\nn1 = Extrude(profile=n0.P, height=4)\nn2 = Text(text=\"Ro&8\", size=8)\nn3 = Move(profile=n2.P, x=25 - n2.W / 2, y=6)\nn4 = Extrude(profile=n3.P, height=5)\nn5 = MoveSolid(solid=n4.S, z=2)\nn6 = Engrave(solid=n1.S, stamps=n5.S, depth=-0.8)"),
    ("EngravedRod", "n0 = Circle(radius=15)\nn1 = Extrude(profile=n0.C, height=24)\nn2 = Text(text=\"M8\", size=10)\nn3 = Move(profile=n2.P, x=-n2.W / 2, y=7)\nn4 = Extrude(profile=n3.P, height=12)\nn5 = Rotate(solid=n4.S, x=90)\nn6 = MoveSolid(solid=n5.S, y=-8)\nn7 = Engrave(solid=n1.S, stamps=n6.S, depth=1)"),
];

/// Every part of the library, as it is.
const LIBRARY: [&str; 10] =
    ["SocketScrew", "HexScrew", "HexNut", "Washer", "Bearing", "ClearanceHole", "CounterboreHole", "TapHole", "NutPocket", "ScrewBoss"];

fn main() {
    let dir = std::env::args().nth(1).expect("usage: shapes_demo <output dir>");
    std::fs::create_dir_all(&dir).expect("the folder can be made");
    let library = LIBRARY.map(|name| (name, format!("n0 = {name}()")));
    for (name, text) in PARTS.map(|(name, text)| (name, text.to_string())).into_iter().chain(library) {
        let mut g = Graph::from_text(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let part = *g.node_ids().last().expect("it has nodes");
        // Writing also checks the file against NVIDIA's rules.
        let export = g.add_node(Box::new(UsdExport));
        g.connect(part, 0, export, 0).expect("it is a solid");
        g.evaluate();
        for id in g.node_ids() {
            assert_eq!(g.error(id), None, "{name}");
        }
        let solids = g.solids_of(part);
        let usda = g.output(export, 0)[0].as_text().expect("a text").replace("Solid_0", name);
        std::fs::write(format!("{dir}/{name}.usda"), usda).expect("the file can be written");
        println!("{name:<16} volume {:.6}  area {:.6}", solids[0].volume(), solids[0].surface_area());
    }
}
