//! node_graph — a tiny Grasshopper-style visual-programming engine over mini_brep.
//!
//!   value.rs : data on wires (every port carries a list)
//!   nodes.rs : node types + longest-list matching
//!   pattern.rs: rows, rings and mirror images of solids; joining and cutting lists
//!   graph.rs : wiring, type/cycle checks, cached incremental evaluation, text form
//!   kernel.rs: the geometry backend behind every node (mini_brep by default)
//!   formula.rs: constants and arithmetic on number inputs
//!   part.rs  : reusable parts, which are graphs themselves
//!   text.rs  : reading a graph back from its text form
//!   fit.rs   : do the parts overlap, now and over the sliders' ranges
//!   goal.rs  : the slider value that gives a part a wanted weight, volume or size
//!   standard.rs: sizes of metric screws, nuts and bearings, and a library of parts
//!   command.rs: named edits for an AI, and the check report it reads back

pub mod changes;
pub mod command;
pub mod fit;
mod formula;
mod goal;
pub mod graph;
pub mod kernel;
pub mod letters;
pub mod nodes;
pub mod part;
mod pattern;
pub mod path;
pub mod pick;
mod shape;
pub mod standard;
pub mod text;
pub mod value;

pub use changes::Results;
pub use command::{Command, Report, catalog};
pub use fit::FitReport;
pub use goal::Goal;
pub use graph::{Graph, NodeId, Wire};
pub use kernel::{BooleanOp, Kernel, MiniBrep, Solid};
pub use nodes::*;
pub use part::Part;
pub use standard::library_parts;
pub use pattern::*;
pub use shape::*;
pub use path::{Path, PathPoint};
pub use value::{Data, Kind, Value};

/// Convenience for building sliders.
pub fn slider(value: f64, min: f64, max: f64) -> Box<NumberSlider> {
    Box::new(NumberSlider { value, min, max })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(d: &[Value]) -> Vec<f64> {
        d.iter().map(|v| v.as_number().unwrap()).collect()
    }

    /// width, depth sliders → Rectangle → Extrude by Series heights → Volume → Sum
    fn tower() -> (Graph, [NodeId; 7]) {
        let mut g = Graph::new();
        let w = g.add_node(slider(2.0, 0.0, 10.0));
        let d = g.add_node(slider(3.0, 0.0, 10.0));
        let rect = g.add_node(Box::new(Rectangle));
        let heights = g.add_node(Box::new(Series));
        let ext = g.add_node(Box::new(Extrude));
        let vol = g.add_node(Box::new(Volume));
        let sum = g.add_node(Box::new(MassAddition));
        g.connect(w, 0, rect, 0).unwrap();
        g.connect(d, 0, rect, 1).unwrap();
        // Series heights 1, 2, 3, 4 (start and count from sliders, step default 1)
        let start = g.add_node(slider(1.0, 0.0, 10.0));
        let count = g.add_node(slider(4.0, 0.0, 20.0));
        g.connect(start, 0, heights, 0).unwrap();
        g.connect(count, 0, heights, 2).unwrap();
        g.connect(rect, 0, ext, 0).unwrap();
        g.connect(heights, 0, ext, 1).unwrap();
        g.connect(ext, 0, vol, 0).unwrap();
        g.connect(vol, 0, sum, 0).unwrap();
        g.evaluate();
        (g, [w, d, rect, heights, ext, vol, sum])
    }

    #[test]
    fn longest_list_matching() {
        let (g, [.., ext, vol, sum]) = tower();
        // 1 rectangle × 4 heights → 4 solids
        assert_eq!(g.output(ext, 0).len(), 4);
        assert_eq!(numbers(g.output(vol, 0)), vec![6.0, 12.0, 18.0, 24.0]);
        assert_eq!(numbers(g.output(sum, 0)), vec![60.0]);
    }

    #[test]
    fn only_downstream_recomputes() {
        let (mut g, [w, .., sum]) = tower();
        g.evaluate();
        assert_eq!(g.last_solve_count, 0, "nothing changed → nothing recomputed");
        g.set_number(w, 4.0).unwrap();
        g.evaluate();
        // width slider, Rectangle, Extrude, Volume, MassAdd = 5 (not depth, Series, its sliders)
        assert_eq!(g.last_solve_count, 5);
        assert_eq!(numbers(g.output(sum, 0)), vec![120.0]);
    }

    #[test]
    fn a_clone_is_evaluated_apart_and_adopted() {
        let (mut g, [w, .., sum]) = tower();
        g.set_number(w, 4.0).unwrap();
        let mut copy = g.clone();
        assert!(std::thread::scope(|s| s.spawn(|| copy.evaluate_while(|| true)).join().unwrap()));
        assert!(g.is_stale() && copy.stamp() == g.stamp());
        g.adopt(copy);
        assert!(!g.is_stale());
        assert_eq!(numbers(g.output(sum, 0)), vec![120.0]);
        g.evaluate();
        assert_eq!(g.last_solve_count, 0);
    }

    #[test]
    fn nothing_out_of_date_is_adopted() {
        let (mut g, [w, .., sum]) = tower();
        let mut copy = g.clone();
        copy.evaluate();
        // Edited while the clone was being evaluated, with the clone still there.
        g.set_number(w, 4.0).unwrap();
        assert!(copy.stamp() != g.stamp());
        g.adopt(copy.clone());
        assert!(g.is_stale());
        assert_eq!(numbers(g.output(sum, 0)), vec![60.0], "the old result until the new one is there");
        g.evaluate();
        assert_eq!(g.last_solve_count, 5, "the rest was adopted");
        assert_eq!(numbers(g.output(sum, 0)), vec![120.0]);
        // Nor does the clone see the edit, or another graph take its results.
        copy.evaluate();
        assert_eq!(numbers(copy.output(sum, 0)), vec![60.0]);
        let mut other = Graph::from_text(&g.to_text()).unwrap();
        other.adopt(g);
        assert!(other.node_ids().iter().all(|&id| other.output(id, 0).is_empty()));
    }

    #[test]
    fn an_evaluation_can_be_stopped_and_taken_up_again() {
        let (mut g, [.., sum]) = tower();
        for id in g.node_ids() {
            let _ = g.set_number(id, 2.0); // the sliders take it, the rest refuse
        }
        let mut all = g.clone();
        all.evaluate();
        let left = std::cell::Cell::new(3u32);
        assert!(!g.evaluate_while(|| left.replace(left.get().saturating_sub(1)) > 0));
        assert!(g.is_stale() && g.last_solve_count == 3);
        g.evaluate();
        assert_eq!(g.last_solve_count, all.last_solve_count - 3);
        assert_eq!(g.output(sum, 0).len(), 1);
    }

    #[test]
    fn the_stamp_tells_edits_that_can_change_results() {
        let (mut g, [w, .., sum]) = tower();
        let mut last = g.stamp();
        let mut changed = |g: &Graph| std::mem::replace(&mut last, g.stamp()) != g.stamp();
        g.set_label(w, "width").unwrap();
        g.evaluate();
        assert!(g.set_number(sum, 1.0).is_err());
        assert!(!changed(&g));
        g.set_number(w, 4.0).unwrap();
        assert!(changed(&g));
        g.evaluate();
        // Nothing needs recomputing, but the results are others.
        g.remove_node(sum).unwrap();
        assert!(changed(&g) && !g.is_stale());
        g.add_node(create("Sphere").unwrap());
        assert!(changed(&g));
    }

    #[test]
    fn rejects_type_mismatch_and_cycles() {
        let (mut g, [w, _, rect, _, ext, vol, _]) = tower();
        assert!(g.connect(rect, 0, vol, 0).unwrap_err().contains("type mismatch"));
        assert!(g.connect(w, 0, w, 0).is_err());
        // Volume output feeding back into extrude height would form a loop.
        assert!(g.connect(vol, 0, ext, 1).unwrap_err().contains("cycle"));
    }

    #[test]
    fn errors_stay_local_and_propagate_as_empty() {
        let (mut g, [w, _, rect, _, ext, _, sum]) = tower();
        g.set_number(w, 0.0).unwrap(); // zero-width rectangle is invalid
        g.evaluate();
        assert!(g.error(rect).unwrap().contains("positive"));
        assert!(g.error(ext).unwrap().contains("upstream"));
        assert!(g.output(sum, 0).is_empty());
        g.set_number(w, 1.0).unwrap(); // fixing it heals the whole chain
        g.evaluate();
        assert!(g.error(ext).is_none());
        assert_eq!(numbers(g.output(sum, 0)), vec![30.0]);
    }

    fn exported(g: &Graph, export: NodeId) -> Vec<usd_brep::BrepArray> {
        let text = g.output(export, 0)[0].as_text().unwrap();
        usd_brep::BrepArray::read_all(text).unwrap()
    }

    #[test]
    fn usd_export_writes_one_valid_prim_per_solid() {
        let (mut g, [.., ext, vol, _]) = tower();
        let export = g.add_node(Box::new(UsdExport));
        g.connect(ext, 0, export, 0).unwrap();
        g.evaluate();
        assert!(g.error(export).is_none(), "{:?}", g.error(export));
        assert_eq!(g.output(export, 0).len(), 1, "all solids go into one layer");
        let breps = exported(&g, export);
        let names: Vec<_> = breps.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["Solid_0", "Solid_1", "Solid_2", "Solid_3"]);
        // Each prim imports back to the solid it came from.
        let volumes: Vec<f64> =
            breps.iter().map(|b| usd_brep::convert::to_mini_brep(b, 0).unwrap().volume()).collect();
        assert_eq!(volumes, numbers(g.output(vol, 0)));
        // Only Solid inputs are accepted.
        assert!(g.connect(vol, 0, export, 0).unwrap_err().contains("type mismatch"));
    }

    #[test]
    fn usd_export_follows_upstream_edits_and_errors() {
        let (mut g, [w, .., ext, _, _]) = tower();
        let export = g.add_node(Box::new(UsdExport));
        g.connect(ext, 0, export, 0).unwrap();
        g.evaluate();
        g.set_number(w, 0.0).unwrap(); // invalid rectangle upstream
        g.evaluate();
        assert!(g.error(export).unwrap().contains("upstream"));
        assert!(g.output(export, 0).is_empty());
        g.set_number(w, 4.0).unwrap();
        g.evaluate();
        assert!(g.error(export).is_none());
        let first = usd_brep::convert::to_mini_brep(&exported(&g, export)[0], 0).unwrap();
        assert!((first.volume() - 12.0).abs() < 1e-9, "4 x 3 x 1 after the edit");
    }

    /// A backend that cannot build anything, to show nodes only use the kernel.
    struct NoGeometry;
    impl Kernel for NoGeometry {
        fn name(&self) -> &'static str { "none" }
        fn extrude(&self, _: &mini_brep::Profile, _: f64) -> Result<std::sync::Arc<dyn Solid>, String> {
            Err("this kernel cannot extrude".into())
        }
    }

    #[test]
    fn kernel_can_be_swapped_and_back() {
        let (mut g, [_, _, rect, _, ext, _, sum]) = tower();
        assert_eq!(g.kernel().name(), "mini_brep");
        g.set_kernel(NoGeometry);
        g.evaluate();
        assert_eq!(g.last_solve_count, 9, "a new kernel recomputes every node");
        assert_eq!(g.error(ext), Some("this kernel cannot extrude"));
        assert!(g.error(rect).is_none(), "profiles do not need a kernel");
        assert!(g.output(sum, 0).is_empty());
        g.set_kernel(MiniBrep);
        g.evaluate();
        assert!(g.error(ext).is_none());
        assert_eq!(numbers(g.output(sum, 0)), vec![60.0]);
    }

    #[test]
    fn graph_built_on_a_kernel_uses_it_from_the_start() {
        let mut g = Graph::with_kernel(NoGeometry);
        let ext = g.add_node(Box::new(Extrude));
        let rect = g.add_node(Box::new(Rectangle));
        g.connect(rect, 0, ext, 0).unwrap();
        g.evaluate();
        assert_eq!(g.kernel().name(), "none");
        assert_eq!(g.error(ext), Some("this kernel cannot extrude"));
    }

    /// 10 x 4 plate, 1 thick, with a row of `count` holes of radius 0.5 along
    /// y = 2, at x = 2, 2 + spacing, …
    fn drilled_plate(count: f64, spacing: f64) -> (Graph, [NodeId; 5]) {
        let mut g = Graph::new();
        let plate = g.add_node(Box::new(Rectangle));
        let w = g.add_node(slider(10.0, 1.0, 50.0));
        let d = g.add_node(slider(4.0, 1.0, 50.0));
        g.connect(w, 0, plate, 0).unwrap();
        g.connect(d, 0, plate, 1).unwrap();
        let hole = g.add_node(Box::new(Circle));
        let r = g.add_node(slider(0.5, 0.1, 5.0));
        g.connect(r, 0, hole, 2).unwrap();
        // x positions 2, 2 + spacing, …: a Series into Move gives one hole per x.
        let xs = g.add_node(Box::new(Series));
        let (start, step, n) = (g.add_node(slider(2.0, 0.0, 50.0)), g.add_node(slider(spacing, 0.0, 50.0)), g.add_node(slider(count, 0.0, 20.0)));
        g.connect(start, 0, xs, 0).unwrap();
        g.connect(step, 0, xs, 1).unwrap();
        g.connect(n, 0, xs, 2).unwrap();
        let moved = g.add_node(Box::new(Move));
        let y = g.add_node(slider(2.0, 0.0, 50.0));
        g.connect(hole, 0, moved, 0).unwrap();
        g.connect(xs, 0, moved, 1).unwrap();
        g.connect(y, 0, moved, 2).unwrap();
        let cut = g.add_node(Box::new(Difference));
        g.connect(plate, 0, cut, 0).unwrap();
        g.connect(moved, 0, cut, 1).unwrap();
        let ext = g.add_node(Box::new(Extrude));
        g.connect(cut, 0, ext, 0).unwrap();
        let vol = g.add_node(Box::new(Volume));
        g.connect(ext, 0, vol, 0).unwrap();
        g.evaluate();
        (g, [step, cut, ext, vol, n])
    }

    #[test]
    fn drilled_plate_from_a_row_of_moved_circles() {
        let (mut g, [_, cut, ext, vol, n]) = drilled_plate(3.0, 3.0);
        assert!(g.error(ext).is_none(), "{:?}", g.error(ext));
        assert_eq!(g.output(cut, 0)[0].as_profile().unwrap().holes.len(), 3);
        let pi = std::f64::consts::PI;
        assert!((numbers(g.output(vol, 0))[0] - (40.0 - 3.0 * pi * 0.25)).abs() < 1e-9);
        // One more hole: only the hole count's downstream recomputes.
        g.set_number(n, 2.0).unwrap();
        g.evaluate();
        assert!((numbers(g.output(vol, 0))[0] - (40.0 - 2.0 * pi * 0.25)).abs() < 1e-9);
        // The drilled solid exports and passes the BrepArray checks.
        let export = g.add_node(Box::new(UsdExport));
        g.connect(ext, 0, export, 0).unwrap();
        g.evaluate();
        assert!(g.error(export).is_none(), "{:?}", g.error(export));
    }

    #[test]
    fn bad_hole_layouts_fail_at_the_difference_node() {
        // Spacing 0.8 < diameter 1: neighbouring holes overlap.
        let (mut g, [step, cut, ext, vol, n]) = drilled_plate(3.0, 0.8);
        assert!(g.error(cut).unwrap().contains("overlap"), "{:?}", g.error(cut));
        assert!(g.error(ext).unwrap().contains("upstream"));
        assert!(g.output(vol, 0).is_empty());
        // Spacing 4 with 3 holes puts the last at x = 10, on the plate's edge.
        g.set_number(step, 4.0).unwrap();
        g.evaluate();
        assert!(g.error(cut).unwrap().contains("not strictly inside"), "{:?}", g.error(cut));
        // Two holes fit: the error clears.
        g.set_number(n, 2.0).unwrap();
        g.evaluate();
        assert!(g.error(cut).is_none() && g.error(ext).is_none());
    }

    fn solid_volume(g: &Graph, id: NodeId) -> f64 {
        g.output(id, 0)[0].as_solid().unwrap().volume()
    }

    #[test]
    fn revolve_turns_profiles_into_tubes_cones_and_tori() {
        let pi = std::f64::consts::PI;
        let mut g = Graph::new();
        // A 2 x 3 rectangle moved 1 off the axis: a tube, inner radius 1, outer 3.
        let rect = g.add_node(Box::new(Rectangle));
        let (w, h) = (g.add_node(slider(2.0, 0.1, 10.0)), g.add_node(slider(3.0, 0.1, 10.0)));
        g.connect(w, 0, rect, 0).unwrap();
        g.connect(h, 0, rect, 1).unwrap();
        let moved = g.add_node(Box::new(Move));
        let dx = g.add_node(slider(1.0, -5.0, 5.0));
        g.connect(rect, 0, moved, 0).unwrap();
        g.connect(dx, 0, moved, 1).unwrap();
        let tube = g.add_node(Box::new(Revolve));
        g.connect(moved, 0, tube, 0).unwrap();
        // A circle of radius 1 at x = 4: a torus.
        let ring = g.add_node(Box::new(Circle));
        let cx = g.add_node(slider(4.0, -10.0, 10.0));
        g.connect(cx, 0, ring, 0).unwrap();
        let torus = g.add_node(Box::new(Revolve));
        g.connect(ring, 0, torus, 0).unwrap();
        g.evaluate();
        assert!((solid_volume(&g, tube) - pi * (9.0 - 1.0) * 3.0).abs() < 1e-9);
        assert!((solid_volume(&g, torus) - 2.0 * pi * pi * 4.0).abs() < 1e-9);
        // Moving the rectangle across the axis is refused at the Revolve node.
        g.set_number(dx, -1.0).unwrap();
        g.evaluate();
        assert!(g.error(tube).unwrap().contains("crosses the axis"), "{:?}", g.error(tube));
        // As is a circle that touches the axis.
        g.set_number(cx, 0.5).unwrap();
        g.evaluate();
        assert!(g.error(torus).unwrap().contains("clear of the axis"), "{:?}", g.error(torus));
    }

    /// Extruded rectangle w x d x h, moved by (x, y). Returns the Extrude node.
    fn block(g: &mut Graph, [w, d, h, x, y]: [f64; 5]) -> NodeId {
        let rect = g.add_node(Box::new(Rectangle));
        let moved = g.add_node(Box::new(Move));
        let ext = g.add_node(Box::new(Extrude));
        for (value, to, port) in [(w, rect, 0), (d, rect, 1), (x, moved, 1), (y, moved, 2), (h, ext, 1)] {
            let s = g.add_node(slider(value, -100.0, 100.0));
            g.connect(s, 0, to, port).unwrap();
        }
        g.connect(rect, 0, moved, 0).unwrap();
        g.connect(moved, 0, ext, 0).unwrap();
        ext
    }

    fn boolean_node(g: &mut Graph, name: &str, a: NodeId, b: NodeId) -> NodeId {
        let n = g.add_node(create(name).unwrap());
        g.connect(a, 0, n, 0).unwrap();
        g.connect(b, 0, n, 1).unwrap();
        n
    }

    #[test]
    fn solid_boolean_nodes() {
        let mut g = Graph::new();
        let plate = block(&mut g, [10.0, 4.0, 1.0, 0.0, 0.0]);
        // A 2 x 2 x 3 cutter standing on the plate's bottom plane (coplanar).
        let cutter = block(&mut g, [2.0, 2.0, 3.0, 4.0, 1.0]);
        let cut = boolean_node(&mut g, "SolidDifference", plate, cutter);
        let joined = boolean_node(&mut g, "SolidUnion", plate, cutter);
        let common = boolean_node(&mut g, "SolidIntersection", plate, cutter);
        g.evaluate();
        assert!((solid_volume(&g, cut) - (40.0 - 4.0)).abs() < 1e-9, "{:?}", g.error(cut));
        assert!((solid_volume(&g, joined) - (40.0 + 12.0 - 4.0)).abs() < 1e-9);
        assert!((solid_volume(&g, common) - 4.0).abs() < 1e-9);
        // The cut plate exports and passes the BrepArray checks.
        let export = g.add_node(Box::new(UsdExport));
        g.connect(cut, 0, export, 0).unwrap();
        g.evaluate();
        assert!(g.error(export).is_none(), "{:?}", g.error(export));
    }

    #[test]
    fn a_solid_in_two_pieces_can_be_measured_exported_and_rejoined() {
        let mut g = Graph::new();
        let plate = block(&mut g, [10.0, 4.0, 1.0, 0.0, 0.0]);
        let wall = block(&mut g, [1.0, 4.0, 1.0, 4.0, 0.0]);
        let split = boolean_node(&mut g, "SolidDifference", plate, wall);
        let whole = boolean_node(&mut g, "SolidUnion", split, wall);
        let export = g.add_node(Box::new(UsdExport));
        g.connect(split, 0, export, 0).unwrap();
        g.evaluate();
        assert!((solid_volume(&g, split) - 36.0).abs() < 1e-9, "{:?}", g.error(split));
        assert_eq!(g.solids_of(split)[0].piece_counts(), (2, 0));
        assert_eq!(g.solids_of(whole)[0].piece_counts(), (1, 0));
        assert!((solid_volume(&g, whole) - 40.0).abs() < 1e-9);
        // One prim holding two Breps.
        assert!(g.error(export).is_none(), "{:?}", g.error(export));
        let breps = usd_brep::BrepArray::read_all(g.output(export, 0)[0].as_text().unwrap()).unwrap();
        assert_eq!((breps.len(), breps[0].brep_count()), (1, 2));
    }

    #[test]
    fn revolve_takes_outlines_with_arcs_and_rounded_corners() {
        let pi = std::f64::consts::PI;
        // A knob whose rim and dome follow sliders. The dome is a cap of a
        // ball of radius b, as the description of Revolve says.
        let b = "(n0.N * n0.N + n1.N * n1.N) / (2 * n1.N)";
        let text = format!(
            "n0 = Slider(value=20, range=5..40)\nn1 = Slider(value=8, range=1..20)\n\
             n2 = Outline(path=[(0, -6), (n0.N, -6, 2), (n0.N, 0), arc(n0.N / 2, n1.N - {b} + sqrt({b} * {b} - n0.N * n0.N / 4)), (0, n1.N)])\n\
             n3 = Revolve(profile=n2.P)"
        );
        let mut g = Graph::from_text(&text).unwrap();
        // Pappus: the rounded edge takes off a square less a quarter disc,
        // whose centre of area is r (10 - 3 pi) / (12 - 3 pi) from its corner.
        let edge = |r: f64| (4.0 - pi) * 2.0 * pi * (r - 2.0 * (10.0 - 3.0 * pi) / (12.0 - 3.0 * pi));
        let knob = |r: f64, h: f64| pi * r * r * 6.0 - edge(r) + pi * h * (3.0 * r * r + h * h) / 6.0;
        for (r, h) in [(20.0, 8.0), (11.0, 11.0), (33.0, 1.5), (7.0, 4.0)] {
            g.set_number(NodeId(0), r).unwrap();
            g.set_number(NodeId(1), h).unwrap();
            g.evaluate();
            assert_eq!(g.error(NodeId(3)), None);
            let volume = solid_volume(&g, NodeId(3));
            assert!((volume - knob(r, h)).abs() < 1e-8 * volume, "{r} {h}: {volume} not {}", knob(r, h));
        }
        // An arc that arrives at a slant makes a point: between this dome and
        // the cone of the same height.
        let dome = |arc: &str| {
            let mut g = Graph::from_text(&format!("n0 = Outline(path=[(0, 0), (20, 0), {arc}, (0, 8)])\nn1 = Revolve(profile=n0.P)")).unwrap();
            g.evaluate();
            g
        };
        let g = dome("arc(11, 5)");
        assert_eq!(g.error(NodeId(1)), None);
        let (cone, cap) = (pi * 400.0 * 8.0 / 3.0, pi * 8.0 * (1200.0 + 64.0) / 6.0);
        assert!((cone + 1.0..cap).contains(&solid_volume(&g, NodeId(1))));
    }

    #[test]
    fn revolve_takes_an_angle_in_degrees() {
        let build = |angle: f64| {
            let text = format!("n0 = Rectangle()\nn1 = Slider(value={angle}, range=-10..400)\nn2 = Revolve(profile=n0.R, angle=n1.N)");
            let mut g = Graph::from_text(&text).unwrap();
            g.evaluate();
            g
        };
        let volume = |angle: f64| solid_volume(&build(angle), NodeId(2));
        let full = std::f64::consts::PI * 100.0 * 5.0;
        assert!((volume(360.0) - full).abs() < 1e-9);
        assert!((volume(90.0) - full / 4.0).abs() < 1e-9);
        for bad in [0.0, -10.0, 361.0] {
            assert!(build(bad).error(NodeId(2)).unwrap().contains("at most 360 degrees"), "{bad}");
        }
        // Graphs saved before the input existed still mean a full turn.
        let mut old = Graph::from_text("n0 = Rectangle()\nn2 = Revolve(profile=n0.R)").unwrap();
        old.evaluate();
        assert!((solid_volume(&old, NodeId(2)) - full).abs() < 1e-9);
    }

    #[test]
    fn solid_booleans_report_what_they_cannot_do() {
        let mut g = Graph::new();
        let plate = block(&mut g, [10.0, 4.0, 1.0, 0.0, 0.0]);
        // A cutter over the whole plate leaves nothing.
        let cover = block(&mut g, [12.0, 6.0, 3.0, -1.0, -1.0]);
        let gone = boolean_node(&mut g, "SolidDifference", plate, cover);
        // A ball that rests on the plate touches it at one point.
        let ball = g.add_node(Box::new(Sphere));
        let r = g.add_node(slider(0.5, 0.0, 10.0));
        let at = [5.0, 2.0, 1.5].map(|v| g.add_node(slider(v, 0.0, 10.0)));
        g.connect(r, 0, ball, 3).unwrap();
        for (port, s) in at.into_iter().enumerate() {
            g.connect(s, 0, ball, port).unwrap();
        }
        let resting = boolean_node(&mut g, "SolidUnion", plate, ball);
        g.evaluate();
        assert!(g.error(gone).unwrap().contains("empty"), "{:?}", g.error(gone));
        assert!(g.error(resting).unwrap().contains("touch"), "{:?}", g.error(resting));
    }

    #[test]
    fn turned_solids_cross_at_any_angle() {
        // A drill of radius 1 leaning 30 degrees, through a 10 x 5 x 2 plate.
        let text = "n0 = Slider(value=2, range=0..20)\nn1 = Rectangle()\nn2 = Extrude(profile=n1.R, height=n0.N)\n\
            n3 = Slider(value=1, range=0..5)\nn4 = Slider(value=20, range=0..50)\nn5 = Circle(radius=n3.N)\n\
            n6 = Extrude(profile=n5.C, height=n4.N)\nn7 = Slider(value=-10, range=-50..50)\nn8 = MoveSolid(solid=n6.S, z=n7.N)\n\
            n9 = Slider(value=30, range=-90..90)\nn10 = Rotate(solid=n8.S, y=n9.N)\nn11 = Slider(value=4, range=0..50)\n\
            n12 = Slider(value=2.5, range=0..50)\nn13 = MoveSolid(solid=n10.S, x=n11.N, y=n12.N)\n\
            n14 = SolidDifference(A=n2.S, B=n13.S)";
        let mut g = Graph::from_text(text).unwrap_or_else(|e| panic!("{e}"));
        g.evaluate();
        assert_eq!(g.error(NodeId(14)), None);
        // Every level slice of the hole is an ellipse of area pi / cos 30.
        let hole = 2.0 * std::f64::consts::PI / 30f64.to_radians().cos();
        let left = solid_volume(&g, NodeId(14));
        assert!((left - (100.0 - hole)).abs() < 1e-9, "{left}");
        assert_eq!(g.solids_of(NodeId(14))[0].counts().2, 7);
    }

    #[test]
    fn rotate_turns_about_x_then_y_then_z() {
        // A 10 x 5 x 1 block. x=90 takes it to y in -1..0, z in 0..5; then
        // z=90 takes (x, y) to (-y, x).
        let text = "n0 = Rectangle()\nn1 = Extrude(profile=n0.R)\nn2 = Slider(value=90, range=0..360)\n\
            n3 = Rotate(solid=n1.S, x=n2.N, z=n2.N)\nn4 = MoveSolid(solid=n3.S, z=n2.N)";
        let mut g = Graph::from_text(text).unwrap_or_else(|e| panic!("{e}"));
        g.evaluate();
        let (lo, hi) = g.solids_of(NodeId(4))[0].bounding_box().unwrap();
        let close = |p: mini_brep::Vec3, x, y, z| (p - mini_brep::Vec3::new(x, y, z)).length() < 1e-12;
        assert!(close(lo, 0.0, 0.0, 90.0) && close(hi, 1.0, 10.0, 95.0), "{lo:?} {hi:?}");
    }

    #[test]
    fn solid_booleans_drill_round_holes() {
        let text = "n0 = Rectangle()\nn1 = Extrude(profile=n0.R)\nn2 = Slider(value=1, range=0..5)\n\
            n3 = Circle(radius=n2.N)\nn4 = Extrude(profile=n3.C)\nn5 = SolidDifference(A=n1.S, B=n4.S)";
        let mut g = Graph::from_text(text).unwrap_or_else(|e| panic!("{e}"));
        g.evaluate();
        assert_eq!(g.error(NodeId(5)), None);
        // The circle's centre is the rectangle's corner: a quarter is cut.
        let left = solid_volume(&g, NodeId(1)) - solid_volume(&g, NodeId(5));
        assert!((left - solid_volume(&g, NodeId(4)) / 4.0).abs() < 1e-9, "{left}");
    }

    #[test]
    fn sphere_node_builds_exact_spheres() {
        let mut g = Graph::new();
        let s = g.add_node(Box::new(Sphere));
        let r = g.add_node(slider(2.0, 0.0, 10.0));
        g.connect(r, 0, s, 3).unwrap();
        g.evaluate();
        assert!((solid_volume(&g, s) - 4.0 / 3.0 * std::f64::consts::PI * 8.0).abs() < 1e-9);
        g.set_number(r, 0.0).unwrap();
        g.evaluate();
        assert!(g.error(s).unwrap().contains("positive"));
    }

    #[test]
    fn output_of_an_unevaluated_or_removed_node_is_empty() {
        let mut g = Graph::new();
        let rect = g.add_node(Box::new(Rectangle));
        assert!(g.output(rect, 0).is_empty(), "not evaluated yet");
        g.evaluate();
        assert_eq!(g.output(rect, 0).len(), 1);
        assert!(g.output(rect, 7).is_empty(), "no such port");
        g.remove_node(rect).unwrap();
        assert!(g.output(rect, 0).is_empty());
    }

    #[test]
    fn registry_creates_every_listed_node_by_name() {
        for name in NODE_NAMES {
            assert!(create(name).is_some_and(|n| n.name() == name), "{name}");
        }
        assert!(create("Teleport").is_none());
        assert_eq!(library().len(), NODE_NAMES.len());
    }

    #[test]
    fn graph_lists_nodes_wires_and_slider_settings() {
        let (g, [w, _, rect, ..]) = tower();
        assert_eq!(g.node_ids().len(), 9);
        assert!(g.wires().iter().any(|wire| wire.from == w && wire.to == rect && wire.in_port == 0));
        assert_eq!(g.node_type(w).unwrap().number_setting(), Some((2.0, 0.0..=10.0)));
        assert_eq!(g.node_type(rect).unwrap().number_setting(), None);
    }

    #[test]
    fn text_form_lists_every_node() {
        let (g, _) = tower();
        let t = g.to_text();
        assert_eq!(t.lines().count(), 9);
        assert!(t.contains("Extrude(profile=n2.R, height=n3.S)"));
    }
}
