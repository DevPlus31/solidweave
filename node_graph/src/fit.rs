//! Does a part made of several solids fit together, and does it still when the
//! user moves a slider?
//!
//! `Graph::check` looks at each result solid alone. `Graph::check_fit` takes
//! them in pairs: two parts must not fill the same space, though they may
//! touch. Then it sets each slider to either end of its range, the others
//! staying where they are, and reports what is wrong there and was not
//! before. The graph itself does not change: each trial is a copy that shares
//! all that does not depend on the slider, so trials can run side by side.

use crate::command::{NO_SOLID, num};
use crate::graph::{Graph, NodeId};
use crate::kernel::{BooleanOp, EMPTY_RESULT, Solid};
use mini_brep::Vec3;
use mini_brep::parallel::par_map;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One solid: its node, and its place in the node's list.
type Part = (NodeId, usize);

type Bounds = (Vec3, Vec3);

/// What is true of a pair of parts that is not simply apart.
#[derive(Debug, Clone, PartialEq)]
enum Verdict {
    /// The volume both fill, and a box round it.
    Overlap(f64, Option<(Vec3, Vec3)>),
    /// The kernel could not tell, and why.
    Unsure(String),
}

/// What is wrong at one setting of the sliders.
struct Survey {
    parts: BTreeMap<Part, Arc<dyn Solid>>,
    /// Given an earlier survey, not those of solids that are the same as there.
    problems: Vec<String>,
    pairs: BTreeMap<(Part, Part), Verdict>,
}

/// One slider moved to one end of its range.
#[derive(Debug, Clone, PartialEq)]
pub struct Extreme {
    /// Such as `n3 Slider "plate thickness" = 20`.
    pub at: String,
    /// What is wrong there and not at the current values.
    pub findings: Vec<String>,
}

/// What `Graph::check_fit` found.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct FitReport {
    /// How many result solids were compared.
    pub parts: usize,
    /// Problems and overlaps at the current values.
    pub now: Vec<String>,
    /// Pairs the kernel could not decide at the current values.
    pub unsure: Vec<String>,
    /// How many slider ends were tried, and those where something is wrong.
    pub tried: usize,
    pub extremes: Vec<Extreme>,
    /// Slider ends there was no time for.
    pub untried: Vec<String>,
}

impl FitReport {
    /// Nothing wrong was found and everything asked for was tried. Pairs the
    /// kernel was unsure of do not count against it, but are in the report.
    pub fn is_ok(&self) -> bool {
        self.now.is_empty() && self.extremes.is_empty() && self.untried.is_empty()
    }
}

impl Graph {
    /// Compares every two result solids, then tries `sliders` (all that feed
    /// anything, if `None`) at both ends of their ranges, until `budget` is
    /// spent. See the module docs.
    pub fn check_fit(&mut self, sliders: Option<&[NodeId]>, budget: Duration) -> Result<FitReport, String> {
        let start = Instant::now();
        let mut trials = Vec::new();
        let ids = sliders.map_or_else(|| self.node_ids(), <[NodeId]>::to_vec);
        for id in ids {
            let ty = self.node_type(id).ok_or_else(|| format!("there is no node n{}", id.0))?;
            match ty.number_setting() {
                Some((value, range)) => {
                    let ends = [*range.start(), *range.end()];
                    let feeds = !self.downstream_of(id).is_empty();
                    trials.extend(ends.into_iter().filter(|e| feeds && *e != value).map(|end| (id, end)));
                }
                None if sliders.is_some() => return Err(format!("{} is not a Slider", self.title(id))),
                None => {}
            }
        }
        // A range of one value has one end, not two.
        trials.dedup_by(|a, b| a == b);

        self.evaluate();
        let now = self.survey(None);
        let (mut found, mut unsure) = (now.problems.clone(), Vec::new());
        for (pair, verdict) in &now.pairs {
            match verdict {
                Verdict::Overlap(..) => found.push(self.describe_pair(*pair, verdict)),
                Verdict::Unsure(_) => unsure.push(self.describe_pair(*pair, verdict)),
            }
        }
        let mut report = FitReport { parts: now.parts.len(), now: found, unsure, ..Default::default() };

        let graph: &Graph = self;
        // None where there was no time.
        let found = par_map(&trials, trials.len(), |_, &(id, end)| {
            (start.elapsed() <= budget).then(|| {
                let mut there = graph.trial(id, end);
                there.evaluate();
                there.compare(&now, &there.survey(Some((&now, &graph.downstream_of(id)))))
            })
        });
        for ((id, end), findings) in trials.into_iter().zip(found) {
            let at = format!("{} = {end}", self.title(id));
            let Some(findings) = findings else {
                report.untried.push(at);
                continue;
            };
            report.tried += 1;
            if !findings.is_empty() {
                report.extremes.push(Extreme { at, findings });
            }
        }
        Ok(report)
    }

    /// Looks at the graph as last evaluated. Given an earlier survey and the
    /// nodes changed since, unchanged parts are not checked or compared again.
    fn survey(&self, before: Option<(&Survey, &HashSet<NodeId>)>) -> Survey {
        let mut parts = BTreeMap::new();
        let mut seen: BTreeMap<NodeId, usize> = BTreeMap::new();
        for (id, solid) in self.result_solids() {
            let i = seen.entry(id).or_default();
            parts.insert((id, *i), solid);
            *i += 1;
        }
        let same = |id: NodeId| before.is_some_and(|(_, moved)| !moved.contains(&id));
        let mut problems = self.node_problems();
        let changed: Vec<(NodeId, &Arc<dyn Solid>)> = parts.iter().filter(|(p, _)| !same(p.0)).map(|(p, s)| (p.0, s)).collect();
        problems.extend(par_map(&changed, changed.len(), |_, (id, s)| self.solid_problems(*id, s.as_ref())).concat());
        if parts.is_empty() {
            problems.push(NO_SOLID.into());
        }
        let boxes: Vec<(Part, &Arc<dyn Solid>, Bounds)> =
            parts.iter().filter_map(|(&p, s)| Some((p, s, s.bounding_box()?))).collect();
        let mut pairs = BTreeMap::new();
        let mut close = Vec::new();
        for (i, (p, a, box_a)) in boxes.iter().enumerate() {
            for (q, b, box_b) in &boxes[i + 1..] {
                match before {
                    Some((earlier, _)) if same(p.0) && same(q.0) => {
                        pairs.extend(earlier.pairs.get(&(*p, *q)).map(|v| ((*p, *q), v.clone())));
                    }
                    _ if boxes_meet(box_a, box_b) => close.push(((*p, *q), *a, *b)),
                    _ => {}
                }
            }
        }
        let verdicts = par_map(&close, close.len(), |_, (_, a, b)| self.overlap(a.as_ref(), b.as_ref()));
        pairs.extend(close.iter().zip(verdicts).filter_map(|(c, v)| Some((c.0, v?))));
        Survey { parts, problems, pairs }
    }

    /// `None` if the solids are apart or only touch.
    fn overlap(&self, a: &dyn Solid, b: &dyn Solid) -> Option<Verdict> {
        /// Less of the smaller part than this is rounding, not an overlap.
        const LEAST: f64 = 1e-9;
        match self.kernel().boolean(a, b, BooleanOp::Intersection) {
            Ok(common) => {
                let volume = common.volume();
                (volume > LEAST * a.volume().min(b.volume())).then(|| Verdict::Overlap(volume, common.bounding_box()))
            }
            Err(e) if e == EMPTY_RESULT => None,
            Err(e) => Some(Verdict::Unsure(e)),
        }
    }

    /// What is wrong `there` that was not wrong `now`.
    fn compare(&self, now: &Survey, there: &Survey) -> Vec<String> {
        let mut out: Vec<String> = there.problems.iter().filter(|p| !now.problems.contains(p)).cloned().collect();
        for (pair, verdict) in &there.pairs {
            if matches!(verdict, Verdict::Overlap(..)) && !matches!(now.pairs.get(pair), Some(Verdict::Overlap(..))) {
                out.push(self.describe_pair(*pair, verdict));
            }
        }
        for (part, solid) in &there.parts {
            let (Some(old), counts) = (now.parts.get(part).map(|s| s.piece_counts()), solid.piece_counts()) else { continue };
            if old != counts {
                let say = |(pieces, hollows): (usize, usize)| {
                    let s = |n: usize| if n == 1 { "" } else { "s" };
                    format!("{pieces} piece{} with {hollows} enclosed hollow{}", s(pieces), s(hollows))
                };
                out.push(format!("{} changes from {} to {}", self.part_title(*part), say(old), say(counts)));
            }
        }
        out
    }

    fn part_title(&self, (id, i): Part) -> String {
        let many = self.solids_of(id).len() > 1;
        format!("{}{}", self.title(id), if many { format!(" [{i}]") } else { String::new() })
    }

    fn describe_pair(&self, (p, q): (Part, Part), verdict: &Verdict) -> String {
        let (p, q) = (self.part_title(p), self.part_title(q));
        match verdict {
            Verdict::Overlap(volume, bounds) => {
                let at = bounds.map_or(String::new(), |(lo, hi)| {
                    let point = |v: Vec3| format!("({}, {}, {})", num(v.x), num(v.y), num(v.z));
                    format!(", in box {} to {}", point(lo), point(hi))
                });
                format!("{p} and {q} OVERLAP by volume {}{at}", num(*volume))
            }
            Verdict::Unsure(why) => format!("{p} and {q}: {why}"),
        }
    }
}

/// Whether two boxes share more than a face.
fn boxes_meet(a: &(Vec3, Vec3), b: &(Vec3, Vec3)) -> bool {
    let axis = |f: fn(&Vec3) -> f64| f(&a.0).max(f(&b.0)) < f(&a.1).min(f(&b.1)) - 1e-9;
    axis(|v| v.x) && axis(|v| v.y) && axis(|v| v.z)
}

impl fmt::Display for FitReport {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        /// Enough to see what is going on in a large graph.
        const MAX_LINES: usize = 30;
        let list = |f: &mut fmt::Formatter, lines: &[String]| -> fmt::Result {
            for l in lines.iter().take(MAX_LINES) {
                writeln!(f, "  {l}")?;
            }
            if lines.len() > MAX_LINES {
                writeln!(f, "  … and {} more", lines.len() - MAX_LINES)?;
            }
            Ok(())
        };
        writeln!(f, "At the current values ({} solid{} compared):", self.parts, if self.parts == 1 { "" } else { "s" })?;
        list(f, &self.now)?;
        if self.now.is_empty() {
            writeln!(f, "  no problems and no overlaps")?;
        }
        if !self.unsure.is_empty() {
            writeln!(f, "Could not tell whether these overlap (usually they touch):")?;
            list(f, &self.unsure)?;
        }
        writeln!(f, "Sliders at either end of their range ({} tried, one at a time):", self.tried)?;
        if self.extremes.is_empty() {
            writeln!(f, "  {}", if self.tried == 0 { "none" } else { "nothing new goes wrong" })?;
        }
        for e in self.extremes.iter().take(MAX_LINES) {
            writeln!(f, "  {}:", e.at)?;
            for line in e.findings.iter().take(5) {
                writeln!(f, "    {line}")?;
            }
            if e.findings.len() > 5 {
                writeln!(f, "    … and {} more", e.findings.len() - 5)?;
            }
        }
        if self.extremes.len() > MAX_LINES {
            writeln!(f, "  … and {} more", self.extremes.len() - MAX_LINES)?;
        }
        if !self.untried.is_empty() {
            writeln!(f, "NOT TRIED, out of time:")?;
            list(f, &self.untried)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    /// A peg in a 10 x 10 x 10 block's hole of radius 3, and a lid on top.
    const PEG: &str = "\
n0 = Slider(name=\"peg radius\", value=2, range=1..4)
n1 = Rectangle(x=10, y=10)
n2 = Circle(x=5, y=5, radius=3)
n3 = Difference(outer=n1.R, holes=n2.C)
n4 = Extrude(name=\"block\", profile=n3.P, height=10)
n5 = Circle(x=5, y=5, radius=n0.N)
n6 = Extrude(name=\"peg\", profile=n5.C, height=10)
n7 = Extrude(profile=n1.R, height=2)
n8 = Slider(name=\"lid height\", value=10, range=9..20)
n9 = MoveSolid(name=\"lid\", solid=n7.S, z=n8.N)
";

    #[test]
    fn overlaps_are_found_at_the_ends_of_the_ranges() {
        let mut g = Graph::from_text(PEG).unwrap();
        let report = g.check_fit(None, MINUTE).unwrap();
        // The lid lies on the block: touching is not overlapping.
        assert_eq!((report.parts, report.now.len(), report.unsure.len(), report.tried), (3, 0, 0, 4), "{report}");
        // Too thick a peg fills a ring of the block; too low a lid, 1 mm of both.
        let text = report.to_string();
        let ring = std::f64::consts::PI * (16.0 - 9.0) * 10.0;
        assert_eq!(report.extremes.len(), 2, "{text}");
        assert!(text.contains(&format!("n0 Slider \"peg radius\" = 4:\n    n4 Extrude \"block\" and n6 Extrude \"peg\" OVERLAP by volume {}", num(ring))), "{text}");
        assert_eq!(report.extremes[1].findings.len(), 2, "{text}");
        assert!(report.extremes[1].findings[1].contains("in box (3, 3, 9) to (7, 7, 10)"), "{text}");
        assert!(!report.is_ok());
        // The graph is as it was, with nothing left to recompute.
        assert!(Graph::from_text(PEG).unwrap().to_text() == g.to_text() && !g.is_stale());
        assert_eq!(g.solids_of(NodeId(9))[0].bounding_box().unwrap().0.z, 10.0);
    }

    #[test]
    fn a_trial_shares_what_the_slider_does_not_move() {
        let mut g = Graph::from_text(PEG).unwrap();
        g.evaluate();
        let mut there = g.trial(NodeId(0), 4.0);
        there.evaluate();
        assert_eq!(there.last_solve_count, 2, "the circle and the peg");
        let same = |id: usize| Arc::ptr_eq(&g.solids_of(NodeId(id))[0], &there.solids_of(NodeId(id))[0]);
        assert!(same(4) && same(9) && !same(6));
        // As if the slider itself had been moved.
        let volume = |g: &Graph| g.solids_of(NodeId(6))[0].volume();
        let found = volume(&there);
        drop(there);
        g.set_number(NodeId(0), 4.0).unwrap();
        g.evaluate();
        assert_eq!(found, volume(&g));
    }

    #[test]
    fn overlaps_at_the_current_values_are_not_repeated() {
        let mut g = Graph::from_text(&PEG.replace("value=2", "value=3.5")).unwrap();
        let report = g.check_fit(Some(&[NodeId(0)]), MINUTE).unwrap();
        assert!(report.now.len() == 1 && report.now[0].contains("OVERLAP"), "{report}");
        assert!(report.tried == 2 && report.extremes.is_empty(), "{report}");
    }

    #[test]
    fn errors_and_lost_pieces_at_the_ends_are_reported() {
        // A groove that can cut the bar in two, and be too wide for it.
        let text = "\
n0 = Slider(name=\"groove depth\", value=2, range=1..6)
n1 = Slider(name=\"bar length\", value=20, range=0..40)
n2 = Rectangle(x=n1.N, y=5)
n3 = Extrude(profile=n2.R, height=5)
n4 = Rectangle(x=2, y=20)
n5 = Extrude(profile=n4.R, height=10)
n6 = MoveSolid(solid=n5.S, x=9, y=-1, z=5 - n0.N)
n7 = SolidDifference(A=n3.S, B=n6.S)
";
        let report = Graph::from_text(text).unwrap().check_fit(None, MINUTE).unwrap();
        let shown = report.to_string();
        assert!(report.now.is_empty(), "{shown}");
        assert!(shown.contains("\"groove depth\" = 6:\n    n7 SolidDifference changes from 1 piece with 0 enclosed hollows to 2 pieces"), "{shown}");
        assert!(shown.contains("\"bar length\" = 0:\n    n2 Rectangle:") || shown.contains("\"bar length\" = 0:\n    n3 Extrude:"), "{shown}");
    }

    #[test]
    fn what_there_was_no_time_for_is_said() {
        let mut g = Graph::from_text(PEG).unwrap();
        let report = g.check_fit(None, Duration::ZERO).unwrap();
        assert_eq!((report.tried, report.untried.len()), (0, 4));
        assert!(!report.is_ok() && report.to_string().contains("NOT TRIED"));
        assert!(g.check_fit(Some(&[NodeId(4)]), MINUTE).unwrap_err().contains("is not a Slider"));
    }
}
