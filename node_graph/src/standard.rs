//! Standard sizes, and the library: ready-made parts in the same text form as
//! any part an AI or a user defines (see `part`), in `library.txt`.
//!
//! The sizes are the nominal ones of the ISO standards named below, in
//! millimetres.

use crate::kernel::Kernel;
use crate::nodes::{NodeType, Port, num, port};
use crate::part::Part;
use crate::value::{Kind, Value};
use std::sync::{Arc, LazyLock};

/// Columns of `METRIC` after the size: pitch (ISO 261 coarse); head diameter,
/// head height, key and key depth of a socket head screw (ISO 4762); width
/// across flats, hexagon screw head height (ISO 4017), nut height (ISO 4032);
/// washer inner and outer diameter and thickness (ISO 7089); clearance hole
/// (ISO 273 medium); tapping drill.
const METRIC_PORTS: [&str; 13] =
    ["pitch", "head_d", "head_h", "key", "key_depth", "hex", "hex_head_h", "nut_h", "washer_id", "washer_d", "washer_h", "clearance", "tap"];
const METRIC: [(f64, [f64; 13]); 11] = [
    (2.0, [0.4, 3.8, 2.0, 1.5, 1.0, 4.0, 1.4, 1.6, 2.2, 5.0, 0.3, 2.4, 1.6]),
    (2.5, [0.45, 4.5, 2.5, 2.0, 1.1, 5.0, 1.7, 2.0, 2.7, 6.0, 0.5, 2.9, 2.05]),
    (3.0, [0.5, 5.5, 3.0, 2.5, 1.3, 5.5, 2.0, 2.4, 3.2, 7.0, 0.5, 3.4, 2.5]),
    (4.0, [0.7, 7.0, 4.0, 3.0, 2.0, 7.0, 2.8, 3.2, 4.3, 9.0, 0.8, 4.5, 3.3]),
    (5.0, [0.8, 8.5, 5.0, 4.0, 2.5, 8.0, 3.5, 4.7, 5.3, 10.0, 1.0, 5.5, 4.2]),
    (6.0, [1.0, 10.0, 6.0, 5.0, 3.0, 10.0, 4.0, 5.2, 6.4, 12.0, 1.6, 6.6, 5.0]),
    (8.0, [1.25, 13.0, 8.0, 6.0, 4.0, 13.0, 5.3, 6.8, 8.4, 16.0, 1.6, 9.0, 6.8]),
    (10.0, [1.5, 16.0, 10.0, 8.0, 5.0, 16.0, 6.4, 8.4, 10.5, 20.0, 2.0, 11.0, 8.5]),
    (12.0, [1.75, 18.0, 12.0, 10.0, 6.0, 18.0, 7.5, 10.8, 13.0, 24.0, 2.5, 13.5, 10.2]),
    (16.0, [2.0, 24.0, 16.0, 14.0, 8.0, 24.0, 10.0, 14.8, 17.0, 30.0, 3.0, 17.5, 14.0]),
    (20.0, [2.5, 30.0, 20.0, 17.0, 10.0, 30.0, 12.5, 18.0, 21.0, 37.0, 3.0, 22.0, 17.5]),
];

/// Deep groove ball bearings (ISO 15): number, then bore, outer diameter, width.
const BEARINGS: [(f64, [f64; 3]); 17] = [
    (623.0, [3.0, 10.0, 4.0]),
    (624.0, [4.0, 13.0, 5.0]),
    (625.0, [5.0, 16.0, 5.0]),
    (626.0, [6.0, 19.0, 6.0]),
    (608.0, [8.0, 22.0, 7.0]),
    (6000.0, [10.0, 26.0, 8.0]),
    (6001.0, [12.0, 28.0, 8.0]),
    (6002.0, [15.0, 32.0, 9.0]),
    (6003.0, [17.0, 35.0, 10.0]),
    (6004.0, [20.0, 42.0, 12.0]),
    (6005.0, [25.0, 47.0, 12.0]),
    (6200.0, [10.0, 30.0, 9.0]),
    (6201.0, [12.0, 32.0, 10.0]),
    (6202.0, [15.0, 35.0, 11.0]),
    (6203.0, [17.0, 40.0, 12.0]),
    (6204.0, [20.0, 47.0, 14.0]),
    (6205.0, [25.0, 52.0, 15.0]),
];

fn look_up<const N: usize>(table: &[(f64, [f64; N])], key: f64, what: &str) -> Result<Vec<Value>, String> {
    let row = table.iter().find(|r| (r.0 - key).abs() < 1e-6);
    row.map(|r| r.1.into_iter().map(Value::Number).collect()).ok_or_else(|| {
        let known: Vec<String> = table.iter().map(|r| r.0.to_string()).collect();
        format!("no {what} {key}; there are {}", known.join(", "))
    })
}

pub struct MetricSize;
impl NodeType for MetricSize {
    fn name(&self) -> &str { "MetricSize" }
    fn description(&self) -> &str {
        "Standard dimensions for a metric thread, size=3 for M3: thread pitch; socket head screw's head diameter and height, its key and key depth; width across flats of nuts and hexagon heads, hexagon head height, nut height; washer inner and outer diameter and thickness; clearance hole diameter; tapping drill diameter. Sizes 2, 2.5, 3, 4, 5, 6, 8, 10, 12, 16, 20."
    }
    fn inputs(&self) -> Vec<Port> { vec![num("size", 3.0)] }
    fn outputs(&self) -> Vec<Port> { METRIC_PORTS.map(|p| port(p, Kind::Number)).to_vec() }
    fn solve(&self, _: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        look_up(&METRIC, i[0].as_number()?, "metric size M")
    }
}

pub struct BearingSize;
impl NodeType for BearingSize {
    fn name(&self) -> &str { "BearingSize" }
    fn description(&self) -> &str {
        "Bore, outer diameter and width of a ball bearing by its number: 623 to 626, 608, 6000 to 6005, 6200 to 6205."
    }
    fn inputs(&self) -> Vec<Port> { vec![num("code", 608.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("bore", Kind::Number), port("outer", Kind::Number), port("width", Kind::Number)] }
    fn solve(&self, _: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        look_up(&BEARINGS, i[0].as_number()?, "bearing")
    }
}

/// The library's parts. A graph can use them without defining them, and may
/// define its own part of the same name, which then goes first.
pub fn library_parts() -> &'static [Arc<Part>] {
    static PARTS: LazyLock<Vec<Arc<Part>>> = LazyLock::new(|| crate::text::parts(include_str!("library.txt")).expect("the library is tested"));
    &PARTS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Graph, NodeId, catalog};
    use std::f64::consts::PI;

    fn solid(text: &str) -> (f64, [f64; 3], [f64; 3]) {
        let mut g = Graph::from_text(text).unwrap();
        assert!(g.check().is_ok(), "{text}: {}", g.check());
        let s = &g.solids_of(NodeId(0))[0];
        let (lo, hi) = s.bounding_box().unwrap();
        (s.volume(), [lo.x, lo.y, lo.z], [hi.x, hi.y, hi.z])
    }

    #[test]
    fn every_part_works_at_every_size() {
        for p in library_parts() {
            let node = Graph::new().create(p.name()).unwrap();
            let sized = node.inputs().first().is_some_and(|i| i.name == "size");
            let sizes: Vec<String> = if sized { METRIC.iter().map(|m| format!("size={}", m.0)).collect() } else { vec![String::new()] };
            for size in sizes {
                assert!(solid(&format!("n0 = {}({size})", p.name())).0 > 0.0);
            }
            assert!(catalog().contains(&format!("{}(", p.name())));
        }
        for b in BEARINGS {
            let (volume, lo, hi) = solid(&format!("n0 = Bearing(code={})", b.0));
            assert!((hi[0] - lo[0] - b.1[1]).abs() < 1e-9 && (hi[2] - b.1[2]).abs() < 1e-9 && volume > 0.0);
        }
    }

    #[test]
    fn an_m3_screw_and_its_nut_measure_as_they_should() {
        let (volume, lo, hi) = solid("n0 = SocketScrew(size=3, length=10)");
        assert!((lo[2] + 10.0).abs() < 1e-9 && (hi[2] - 3.0).abs() < 1e-9 && (hi[0] - 2.75).abs() < 1e-9);
        // Shank, head less the rounding of its rim, less the hexagon.
        let (r, big) = (0.3, 2.75);
        let rim = 2.0 * PI * ((1.0 - PI / 4.0) * r * r) * (big - r * (10.0 - 3.0 * PI) / (12.0 - 3.0 * PI));
        let hexagon = 2.5 * 2.5 * 3f64.sqrt() / 2.0 * 1.3;
        let exact = PI * 2.25 * 10.0 + PI * big * big * 3.0 - rim - hexagon;
        assert!((volume - exact).abs() < 1e-6, "{volume} {exact}");
        let (volume, ..) = solid("n0 = HexNut(size=3)");
        assert!((volume - (5.5 * 5.5 * 3f64.sqrt() / 2.0 - PI * 1.25 * 1.25) * 2.4).abs() < 1e-9);
    }

    #[test]
    fn a_screwed_down_plate_fits_together() {
        // Two plates, four sunk M4 screws through one into nuts in the other.
        let text = "n0 = Slider(name=\"size\", value=4, range=3..5)\nn1 = Rectangle(x=50, y=40)\nn2 = Extrude(profile=n1.R, height=8)\n\
n3 = CounterboreHole(size=n0.N, depth=20)\nn4 = MoveSolid(solid=n3.S, x=10, y=10, z=8)\nn5 = LinearPattern(solid=n4.S, x=30, count=2)\n\
n6 = LinearPattern(solid=n5.S, x=0, y=20, count=2)\nn7 = CutAll(name=\"plate\", solid=n2.S, tools=n6.S)\n\
n8 = MetricSize(size=n0.N)\nn9 = SocketScrew(size=n0.N, length=12)\nn10 = MoveSolid(solid=n9.S, x=10, y=10, z=8 - n8.head_h - 0.4)\n\
n11 = LinearPattern(solid=n10.S, x=30, count=2)\nn12 = LinearPattern(name=\"screws\", solid=n11.S, x=0, y=20, count=2)";
        let mut g = Graph::from_text(text).unwrap();
        assert!(g.check().is_ok(), "{}", g.check());
        let report = g.check_fit(Some(&[]), std::time::Duration::from_secs(60)).unwrap();
        assert!(report.parts == 5 && report.now.is_empty(), "{report}");
    }

    #[test]
    fn unknown_sizes_list_the_known_ones() {
        let mut g = Graph::from_text("n0 = SocketScrew(size=7)\nn1 = BearingSize(code=607)").unwrap();
        g.evaluate();
        assert!(g.error(NodeId(0)).unwrap().contains("no metric size M 7; there are 2, 2.5, 3,"), "{:?}", g.error(NodeId(0)));
        assert!(g.error(NodeId(1)).unwrap().contains("no bearing 607"));
    }

    #[test]
    fn a_graphs_own_part_goes_before_the_librarys() {
        let text = "part Washer\n  n0 = Sphere(x=0, y=0, z=0, radius=2)\nend\nn0 = Washer()\n";
        let mut g = Graph::from_text(text).unwrap();
        g.evaluate();
        assert_eq!(g.solids_of(NodeId(0))[0].counts().2, 1);
        assert_eq!(g.to_text(), text);
    }
}
