//! What an edit did to the results.
//!
//! `Graph::check` judges the graph as it is, so it cannot tell that a part is
//! missing: remove the last cut of a hull and the steps before it become the
//! results, each a sound solid. Comparing the results before and after an
//! edit shows it: "hull" is gone and two steps have taken its place.

use crate::command::{describe_solid, num};
use crate::graph::{Graph, NodeId};
use crate::kernel::Solid;
use mini_brep::Vec3;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Results that only changed in size or place, listed at most; the rest are
/// counted. Those that came or went are always listed.
const MAX_CHANGED: usize = 20;
/// Results made again with nothing to show for it, named at most.
const MAX_ALIKE: usize = 5;

/// The result solids at one moment, by the node that makes them.
pub struct Results(BTreeMap<NodeId, Made>);

struct Made {
    type_name: String,
    title: String,
    solids: Vec<Arc<dyn Solid>>,
}

impl Made {
    fn volume(&self) -> f64 {
        self.solids.iter().map(|s| s.volume()).sum()
    }

    fn bounds(&self) -> Option<(Vec3, Vec3)> {
        self.solids.iter().filter_map(|s| s.bounding_box()).reduce(|(a, b), (c, d)| {
            (Vec3::new(a.x.min(c.x), a.y.min(c.y), a.z.min(c.z)), Vec3::new(b.x.max(d.x), b.y.max(d.y), b.z.max(d.z)))
        })
    }

    fn pieces(&self) -> usize {
        self.solids.iter().map(|s| s.piece_counts().0).sum()
    }

    /// How this differs from `before`; `None` if it was not made again.
    fn change(&self, before: &Made) -> Option<String> {
        let same = |(a, b): (&Arc<dyn Solid>, &Arc<dyn Solid>)| Arc::ptr_eq(a, b);
        if self.solids.len() == before.solids.len() && self.solids.iter().zip(&before.solids).all(same) {
            return None;
        }
        let mut parts = Vec::new();
        if self.solids.len() != before.solids.len() {
            parts.push(format!("{} solids, was {}", self.solids.len(), before.solids.len()));
        }
        let (now, was) = (self.volume(), before.volume());
        if (now - was).abs() > 1e-9 * was.abs() {
            parts.push(format!("volume {}, was {} ({:+.1}%)", num(now), num(was), 100.0 * (now - was) / was.abs()));
        }
        let corners = |b: Option<(Vec3, Vec3)>| {
            b.map_or("none".into(), |(lo, hi)| {
                format!("({}, {}, {}) to ({}, {}, {})", num(lo.x), num(lo.y), num(lo.z), num(hi.x), num(hi.y), num(hi.z))
            })
        };
        let (now, was) = (corners(self.bounds()), corners(before.bounds()));
        if now != was {
            parts.push(format!("box {now}, was {was}"));
        }
        let (now, was) = (self.pieces(), before.pieces());
        if now != was && self.solids.len() == before.solids.len() {
            parts.push(format!("in {now} SEPARATE PIECES, was {was}"));
        }
        Some(parts.join("; "))
    }
}

impl Graph {
    /// The results now, to compare with after an edit.
    pub fn results_now(&mut self) -> Results {
        self.evaluate();
        let mut made: BTreeMap<NodeId, Made> = BTreeMap::new();
        for (id, solid) in self.result_solids() {
            let type_name = self.node_type(id).expect("live node").name().to_string();
            made.entry(id).or_insert_with(|| Made { type_name, title: self.title(id), solids: Vec::new() }).solids.push(solid);
        }
        Results(made)
    }

    /// How the results differ from `before`, a line each: first those that
    /// are gone, then new ones, then those of another size or place. Empty if
    /// nothing was made again.
    pub fn changes_since(&mut self, before: &Results) -> Vec<String> {
        let now = self.results_now();
        let (mut gone, mut new, mut changed, mut alike) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (&id, was) in &before.0 {
            if now.0.get(&id).is_none_or(|n| n.type_name != was.type_name) {
                gone.push(self.why_gone(id, was));
            }
        }
        for (id, made) in &now.0 {
            match before.0.get(id).filter(|was| was.type_name == made.type_name) {
                None => new.extend(made.solids.iter().map(|s| format!("NEW: {}: {}", made.title, describe_solid(s.as_ref())))),
                Some(was) => match made.change(was) {
                    None => {}
                    Some(how) if how.is_empty() => alike.push(made.title.as_str()),
                    Some(how) => changed.push(format!("{}: {how}", made.title)),
                },
            }
        }
        let more = changed.len().saturating_sub(MAX_CHANGED);
        changed.truncate(MAX_CHANGED);
        let mut out = [gone, new, changed].concat();
        if more > 0 {
            out.push(format!("and {more} more changed in size or place"));
        }
        if !alike.is_empty() {
            let more = alike.len().saturating_sub(MAX_ALIKE);
            alike.truncate(MAX_ALIKE);
            let rest = if more > 0 { format!(" and {more} more") } else { String::new() };
            out.push(format!("made again, with the same volume and box: {}{rest}", alike.join(", ")));
        }
        out
    }

    fn why_gone(&self, id: NodeId, was: &Made) -> String {
        let why = match self.node_type(id) {
            None => "it was removed".into(),
            Some(ty) if ty.name() != was.type_name => format!("n{} is a {} now", id.0, ty.name()),
            Some(_) if self.solids_of(id).is_empty() => "it makes nothing now".into(),
            // Not lost, so not called gone: building on a solid does this.
            Some(_) => {
                let users: std::collections::BTreeSet<NodeId> = self.wires().iter().filter(|w| w.from == id).map(|w| w.to).collect();
                let users: Vec<String> = users.into_iter().map(|u| self.title(u)).collect();
                return format!("{} is now a step of {}", was.title, users.join(", "));
            }
        };
        format!("GONE: {} is no longer a result: {why}", was.title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Command;

    const PLATE: &str = "n0 = Slider(value=5, range=1..20)\nn1 = Rectangle(x=30, y=20)\nn2 = Extrude(profile=n1.R, height=n0.N)\n\
n3 = Circle(x=8, y=10, radius=3)\nn4 = Extrude(profile=n3.C, height=40)\nn5 = SolidDifference(name=\"plate\", A=n2.S, B=n4.S)\n\
n6 = Sphere(name=\"ball\", x=100, radius=1)";

    /// The lines reported for one command on `PLATE`.
    fn after(command: Command) -> Vec<String> {
        let mut g = Graph::from_text(PLATE).unwrap();
        let before = g.results_now();
        g.apply(&command).unwrap();
        g.changes_since(&before)
    }

    fn set(node: usize, input: &str, value: &str) -> Command {
        Command::SetInput { node: NodeId(node), input: input.into(), value: value.into() }
    }

    #[test]
    fn a_lost_part_is_noticed_though_the_check_is_clean() {
        let lines = after(Command::RemoveNode { node: NodeId(5) });
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(lines[0], "GONE: n5 SolidDifference \"plate\" is no longer a result: it was removed");
        assert!(lines[1].starts_with("NEW: n2 Extrude: solid, volume 3000,"), "{lines:?}");
        assert!(lines[2].starts_with("NEW: n4 Extrude: solid,"), "{lines:?}");
    }

    #[test]
    fn only_what_changed_is_listed() {
        // Twice as thick; the ball is not mentioned.
        let lines = after(Command::SetSlider { node: NodeId(0), value: 10.0, range: None });
        assert_eq!(lines, ["n5 SolidDifference \"plate\": volume 5717.2567, was 2858.6283 (+100.0%); box (0, 0, 0) to (30, 20, 10), was (0, 0, 0) to (30, 20, 5)"]);
        // A hole that moved leaves the volume and box as they were: say so,
        // rather than that nothing happened.
        assert_eq!(after(set(3, "x", "12")), ["made again, with the same volume and box: n5 SolidDifference \"plate\""]);
        assert_eq!(after(Command::SetName { node: NodeId(0), name: "t".into() }), [] as [&str; 0]);
        assert_eq!(after(Command::AddNode { name: "Circle".into() }), [] as [&str; 0]);
    }

    #[test]
    fn a_result_that_failed_split_or_became_a_step_says_so() {
        let lines = after(set(1, "x", "0"));
        assert!(lines.contains(&"GONE: n5 SolidDifference \"plate\" is no longer a result: it makes nothing now".to_string()), "{lines:?}");
        // A hole wider than the plate leaves its two ends.
        let mut g = Graph::from_text(&PLATE.replace("n3 = Circle(x=8, y=10, radius=3)", "n3 = Circle(x=15, y=10, radius=3)")).unwrap();
        let before = g.results_now();
        g.apply(&set(3, "radius", "11")).unwrap();
        let lines = g.changes_since(&before);
        assert!(lines.len() == 1 && lines[0].contains("in 2 SEPARATE PIECES, was 1"), "{lines:?}");
        let mut g = Graph::from_text(PLATE).unwrap();
        let before = g.results_now();
        g.apply(&Command::AddNode { name: "MoveSolid".into() }).unwrap();
        g.apply(&Command::Connect { from: NodeId(6), output: "S".into(), to: NodeId(7), input: "solid".into() }).unwrap();
        let lines = g.changes_since(&before);
        assert_eq!(lines[0], "n6 Sphere \"ball\" is now a step of n7 MoveSolid");
        assert!(lines.len() == 2 && lines[1].starts_with("NEW: n7 MoveSolid: solid,"), "{lines:?}");
    }

    #[test]
    fn a_rewritten_graph_is_compared_by_node() {
        let mut g = Graph::from_text(PLATE).unwrap();
        let before = g.results_now();
        let mut g = Graph::from_text("n5 = Sphere(radius=2)").unwrap();
        let lines = g.changes_since(&before);
        assert_eq!(lines[0], "GONE: n5 SolidDifference \"plate\" is no longer a result: n5 is a Sphere now");
        assert_eq!(lines[1], "GONE: n6 Sphere \"ball\" is no longer a result: it was removed");
        assert!(lines.len() == 3 && lines[2].starts_with("NEW: n5 Sphere: solid,"), "{lines:?}");
    }

    #[test]
    fn a_long_list_is_cut_short() {
        let balls: String = (1..=MAX_CHANGED + 5).map(|i| format!("n{i} = Sphere(x={}, radius=n0.N)\n", i * 50)).collect();
        let mut g = Graph::from_text(&format!("n0 = Slider(value=2, range=1..9)\n{balls}")).unwrap();
        let before = g.results_now();
        g.apply(&Command::SetSlider { node: NodeId(0), value: 3.0, range: None }).unwrap();
        let lines = g.changes_since(&before);
        assert_eq!(lines.len(), MAX_CHANGED + 1);
        assert_eq!(lines.last().unwrap(), "and 5 more changed in size or place");
    }
}
