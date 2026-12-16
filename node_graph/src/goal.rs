//! Which value of a Slider makes something come out as asked: a part that
//! weighs 200 g, a bottle that holds half a litre.
//!
//! The goal is a formula over the graph's numbers, such as
//! `n9.V * 0.00124` for grams of PLA, and the value it should have. The
//! Slider is tried along its range, on copies of the graph side by side, and
//! then closer and closer where the goal is passed. So a goal that rises and
//! falls again is found too, and the graph changes only once, at the end.

use crate::command::num;
use crate::formula::Formula;
use crate::graph::{Graph, NodeId};
use crate::value::Value;
use mini_brep::parallel::par_map;

/// What to reach.
#[derive(Debug, Clone, PartialEq)]
pub struct Goal {
    pub slider: NodeId,
    /// A formula over number outputs.
    pub measure: String,
    pub target: f64,
    /// Where to look, if not over the Slider's whole range.
    pub range: Option<(f64, f64)>,
}

/// Values tried along the range at first.
const FIRST: usize = 17;
/// Values tried in each narrower stretch after that.
const NEXT: usize = 8;

impl Graph {
    /// The goal's value with the slider at `x`, or why there is none.
    fn measured(&self, goal: &Goal, formula: &Formula, x: f64) -> Result<f64, String> {
        let mut there = self.trial(goal.slider, x);
        there.evaluate();
        if let Some(p) = there.node_problems().into_iter().next() {
            return Err(p);
        }
        there.number(formula)
    }

    /// What a formula comes to now.
    fn number(&self, formula: &Formula) -> Result<f64, String> {
        let mut missing = None;
        let pins: Vec<(NodeId, &str, f64)> = formula
            .pins()
            .into_iter()
            .filter_map(|(id, port)| {
                let found = self.output_port(id, port).and_then(|p| match self.output(id, p) {
                    [Value::Number(n)] => Ok(*n),
                    [] => Err(format!("{} gives nothing", self.title(id))),
                    [_] => Err(format!("n{}.{port} is not a number", id.0)),
                    many => Err(format!("n{}.{port} is a list of {}: add it up with MassAdd", id.0, many.len())),
                });
                found.map_err(|e| missing.get_or_insert(e)).ok().map(|n| (id, port, n))
            })
            .collect();
        if let Some(e) = missing {
            return Err(e);
        }
        let value = formula.value(&|id, port| pins.iter().find(|p| (p.0, p.1) == (id, port)).expect("one of its pins").2);
        if value.is_finite() { Ok(value) } else { Err(format!("{formula} comes out as {value}")) }
    }

    /// Finds the value nearest the Slider's present one that reaches the goal,
    /// sets the Slider to it, and says so. If none does, nothing changes and
    /// the error says how near the goal can be had.
    pub fn reach(&mut self, goal: &Goal) -> Result<String, String> {
        let formula = Formula::parse(&goal.measure)?;
        let ty = self.node_type(goal.slider).ok_or_else(|| format!("there is no node n{}", goal.slider.0))?;
        let (now, range) = ty.number_setting().ok_or_else(|| format!("{} is not a Slider", self.title(goal.slider)))?;
        let (lo, hi) = goal.range.unwrap_or((*range.start(), *range.end()));
        if !(range.contains(&lo) && range.contains(&hi) && lo < hi) {
            return Err(format!("look within the Slider's range {} to {}, not {lo} to {hi}", range.start(), range.end()));
        }
        if !goal.target.is_finite() {
            return Err("the target must be a number".into());
        }
        let below = self.downstream_of(goal.slider);
        if !formula.pins().iter().any(|(id, _)| *id == goal.slider || below.contains(id)) {
            return Err(format!("{formula} does not depend on {}", self.title(goal.slider)));
        }
        self.evaluate();
        let was = self.number(&formula).ok();

        let graph: &Graph = self;
        let try_all = |xs: &[f64]| par_map(xs, xs.len(), |_, &x| (x, graph.measured(goal, &formula, x)));
        let between = |lo: f64, hi: f64, n: usize| -> Vec<f64> { (0..n).map(|k| lo + (hi - lo) * k as f64 / (n - 1) as f64).collect() };
        let first = try_all(&between(lo, hi, FIRST));
        // Good enough: a thousandth of a thousandth of what was asked, or of
        // how far the goal moves at all.
        let values = || first.iter().filter_map(|t| Some((t.0, *t.1.as_ref().ok()?)));
        let spread = values().map(|v| v.1).fold(f64::NEG_INFINITY, f64::max) - values().map(|v| v.1).fold(f64::INFINITY, f64::min);
        if !spread.is_finite() {
            let why = first.into_iter().find_map(|t| t.1.err()).unwrap_or_default();
            return Err(format!("the part fails wherever the Slider is put from {lo} to {hi}: {why}"));
        }
        let close = 1e-7 * goal.target.abs().max(spread).max(1e-12);

        // Where the goal is passed, the place nearest the present value first.
        let mut passed: Vec<[(f64, f64); 2]> = first
            .windows(2)
            .filter_map(|w| Some([(w[0].0, *w[0].1.as_ref().ok()?), (w[1].0, *w[1].1.as_ref().ok()?)]))
            .filter(|[a, b]| (a.1 - goal.target) * (b.1 - goal.target) <= 0.0)
            .collect();
        passed.sort_by(|a, b| {
            let away = |s: &[(f64, f64); 2]| (s[0].0 - now).max(now - s[1].0).max(0.0);
            away(a).total_cmp(&away(b))
        });
        let mut found = None;
        for [mut a, mut b] in passed {
            for _ in 0..12 {
                if (a.1 - goal.target).abs().min((b.1 - goal.target).abs()) <= close || b.0 - a.0 <= 1e-9 * (hi - lo) {
                    break;
                }
                // Where a straight line would reach it, and places around.
                let mut xs = between(a.0, b.0, NEXT);
                let straight = a.0 + (b.0 - a.0) * (goal.target - a.1) / (b.1 - a.1);
                xs.extend([straight, straight - 0.01 * (b.0 - a.0), straight + 0.01 * (b.0 - a.0)].into_iter().filter(|x| *x > a.0 && *x < b.0));
                xs.sort_by(f64::total_cmp);
                let tried: Vec<(f64, f64)> = try_all(&xs).into_iter().filter_map(|t| Some((t.0, t.1.ok()?))).collect();
                let Some(w) = tried.windows(2).find(|w| (w[0].1 - goal.target) * (w[1].1 - goal.target) <= 0.0) else { break };
                (a, b) = (w[0], w[1]);
            }
            let best = if (a.1 - goal.target).abs() <= (b.1 - goal.target).abs() { a } else { b };
            // A jump past the goal is not reaching it.
            if (best.1 - goal.target).abs() <= 1e3 * close {
                found = Some(best.0);
                break;
            }
        }
        let Some(x) = found else {
            let (x, v) = values().min_by(|p, q| (p.1 - goal.target).abs().total_cmp(&(q.1 - goal.target).abs())).expect("some worked");
            let failed = first.iter().filter(|t| t.1.is_err()).count();
            let failed = if failed > 0 { format!(" (the part failed at {failed} of the {FIRST} values tried)") } else { String::new() };
            return Err(format!(
                "{formula} does not reach {} with {} from {lo} to {hi}{failed}: the nearest is {} at {}. Widen its range, or move another Slider first",
                num(goal.target),
                self.title(goal.slider),
                num(v),
                num(x)
            ));
        };
        // As few digits as still do: nobody sets a Slider to 12.499999973.
        let short = (2..=9).map(|d| format!("{x:.d$}").parse::<f64>().expect("a number")).find(|&s| {
            s >= lo && s <= hi && graph.measured(goal, &formula, s).is_ok_and(|v| (v - goal.target).abs() <= 1e-4 * goal.target.abs().max(1e-3 * spread))
        });
        let x = short.unwrap_or(x);
        self.set_number(goal.slider, x)?;
        self.evaluate();
        let v = self.number(&formula)?;
        let was = was.map_or(String::new(), |w| format!(", was {}", num(w)));
        Ok(format!("set {} to {x} (was {now}): {formula} is now {}{was}", self.title(goal.slider), num(v)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cup: outside radius n0, height n1, wall and floor 2; n7.V is what it
    /// holds.
    const CUP: &str = "n0 = Slider(name=\"radius\", value=30, range=10..60)\nn1 = Slider(name=\"height\", value=80, range=20..200)\n\
n2 = Circle(radius=n0.N)\nn3 = Extrude(profile=n2.C, height=n1.N)\nn4 = Circle(radius=n0.N - 2)\nn5 = Extrude(profile=n4.C, height=n1.N - 2)\n\
n6 = MoveSolid(solid=n5.S, z=2)\nn7 = Volume(solid=n5.S)\nn8 = CutAll(name=\"cup\", solid=n3.S, tools=n6.S)\nn9 = Volume(solid=n8.S)\n";

    fn goal(slider: usize, measure: &str, target: f64) -> Goal {
        Goal { slider: NodeId(slider), measure: measure.into(), target, range: None }
    }

    #[test]
    fn a_cup_is_made_to_hold_half_a_litre() {
        let mut g = Graph::from_text(CUP).unwrap();
        let reply = g.reach(&goal(0, "n7.V / 1000", 500.0)).unwrap();
        let r = g.node_type(NodeId(0)).unwrap().number_setting().unwrap().0;
        let exact = 2.0 + (500_000.0 / (std::f64::consts::PI * 78.0)).sqrt();
        assert!((r - exact).abs() < 2e-3 && format!("{r}").len() <= 7, "{r} {exact}");
        assert!(reply.starts_with("set n0 Slider \"radius\" to 47.") && reply.contains("was 30"), "{reply}");
        // A weight, by the other slider.
        g.reach(&goal(1, "n9.V * 0.00124", 60.0)).unwrap();
        g.evaluate();
        assert!((g.output(NodeId(9), 0)[0].as_number().unwrap() * 0.00124 - 60.0).abs() < 0.01);
    }

    #[test]
    fn of_two_answers_the_nearer_is_taken() {
        // x (10 - x) = 16 at 2 and at 8.
        let text = "n0 = Slider(value=VALUE, range=0.5..9.5)\nn1 = Rectangle(x=n0.N, y=10 - n0.N)\nn2 = Extrude(profile=n1.R, height=1)\nn3 = Volume(solid=n2.S)";
        for (value, answer) in [("3", 2.0), ("7", 8.0)] {
            let mut g = Graph::from_text(&text.replace("VALUE", value)).unwrap();
            g.reach(&goal(0, "n3.V", 16.0)).unwrap();
            assert_eq!(g.node_type(NodeId(0)).unwrap().number_setting().unwrap().0, answer);
        }
    }

    #[test]
    fn what_cannot_be_reached_changes_nothing() {
        let mut g = Graph::from_text(CUP).unwrap();
        let text = g.to_text();
        let cases = [
            (goal(0, "n7.V / 1000", 5000.0), "does not reach 5000 with n0 Slider \"radius\" from 10 to 60: the nearest is 824."),
            (goal(0, "n1.N * 2", 3.0), "does not depend on"),
            (goal(2, "n7.V", 3.0), "is not a Slider"),
            (goal(0, "n7.V +", 3.0), "the formula stops"),
            (goal(0, "n3.S", 3.0), "not a number"),
            (Goal { range: Some((5.0, 20.0)), ..goal(0, "n7.V", 3.0) }, "look within"),
        ];
        for (goal, expected) in cases {
            let e = g.reach(&goal).unwrap_err();
            assert!(e.contains(expected), "{e}");
        }
        assert_eq!(g.to_text(), text);
    }

    #[test]
    fn values_where_the_part_fails_are_passed_over() {
        // Below 5 the hole is wider than the disc.
        let text = "n0 = Slider(value=8, range=1..20)\nn1 = Circle(radius=n0.N)\nn2 = Circle(radius=5)\nn3 = Difference(outer=n1.C, holes=n2.C)\n\
n4 = Extrude(profile=n3.P, height=1)\nn5 = Volume(solid=n4.S)";
        let mut g = Graph::from_text(text).unwrap();
        g.reach(&goal(0, "n5.V / pi", 75.0)).unwrap();
        assert!((g.node_type(NodeId(0)).unwrap().number_setting().unwrap().0 - 10.0).abs() < 1e-3);
    }
}
