//! Measures the AI assistant: runs it on a prompt through the same
//! `Assistant` the editor uses, and scores the part it leaves behind.
//!
//! A part is scored by what it is, not by how it was built: its volume,
//! outside size, number of pieces and hollows, and how its material is
//! spread, all compared with the case's reference. None of these changes
//! when a part is moved, turned a quarter turn or mirrored, as a prompt
//! seldom says where the origin is.
//!
//! Failures that say nothing about the assistant (network, key, a busy
//! service) are kept apart from wrong parts and never counted as either.
//! `measure_ai` in `bin/` is the command-line front.

use crate::ai::{Assistant, Entry, Next};
use crate::document::graph_text;
use crate::prompts::Case;
use mini_brep::Vec3;
use node_graph::{Graph, Solid};
use serde_json::{Value, json};
use std::ops::AddAssign;
use std::sync::Arc;
use std::time::{Duration, Instant};

// ─────────────────────────── Scoring a part ───────────────────────────

/// What is compared about a part. Lengths in millimetres.
#[derive(Debug, Clone)]
struct Measures {
    volume: f64,
    /// Outside size, smallest first.
    size: [f64; 3],
    pieces: usize,
    hollows: usize,
    /// How far the material lies from its centre of mass along its three
    /// main directions (root mean square), smallest first.
    spread: [f64; 3],
    /// From the middle of the outside box to the centre of mass along each
    /// axis, without its sign, smallest first. One distance would hide a
    /// small sideways shift in a part that is already heavier at one end.
    offset: [f64; 3],
    /// How far the triangles behind `spread` and `offset` are from the exact
    /// volume, as a fraction: 0 for flat faces.
    mesh_error: f64,
}

impl Measures {
    /// None if there is no solid with a size.
    fn of(solids: &[Arc<dyn Solid>]) -> Option<Self> {
        let boxes: Vec<(Vec3, Vec3)> = solids.iter().filter_map(|s| s.bounding_box()).collect();
        let bound = |pick: fn(f64, f64) -> f64, corner: fn(&(Vec3, Vec3)) -> Vec3| {
            boxes.iter().map(corner).reduce(|a, b| Vec3::new(pick(a.x, b.x), pick(a.y, b.y), pick(a.z, b.z)))
        };
        let (lo, hi) = (bound(f64::min, |b| b.0)?, bound(f64::max, |b| b.1)?);
        let middle = (lo + hi) * 0.5;
        let volume: f64 = solids.iter().map(|s| s.volume()).sum();

        // Sum over the tetrahedra from the middle to each triangle: volume,
        // first moment and second moments, all exact for the mesh.
        let (mut mesh_volume, mut first) = (0.0, Vec3::new(0.0, 0.0, 0.0));
        let mut second = [[0.0; 3]; 3];
        for [a, b, c] in solids.iter().flat_map(|s| s.tessellate()) {
            let (a, b, c) = (a - middle, b - middle, c - middle);
            let det = a.dot(b.cross(c));
            let sum = a + b + c;
            mesh_volume += det / 6.0;
            first = first + sum * (det / 24.0);
            for p in [a, b, c, sum].map(|p| [p.x, p.y, p.z]) {
                for (i, row) in second.iter_mut().enumerate() {
                    for (j, m) in row.iter_mut().enumerate() {
                        *m += det / 120.0 * p[i] * p[j];
                    }
                }
            }
        }
        let centre = first * (1.0 / mesh_volume);
        let c = [centre.x, centre.y, centre.z];
        for (i, row) in second.iter_mut().enumerate() {
            for (j, m) in row.iter_mut().enumerate() {
                *m = *m / mesh_volume - c[i] * c[j];
            }
        }
        let mut size = [hi.x - lo.x, hi.y - lo.y, hi.z - lo.z];
        size.sort_by(f64::total_cmp);
        let mut offset = c.map(f64::abs);
        offset.sort_by(f64::total_cmp);
        let counts = solids.iter().map(|s| s.piece_counts());
        let (pieces, hollows) = counts.fold((0, 0), |(p, h), (q, k)| (p + q, h + k));
        Some(Self {
            volume,
            size,
            pieces,
            hollows,
            spread: eigenvalues(second).map(|v| v.max(0.0).sqrt()),
            offset,
            mesh_error: (mesh_volume / volume - 1.0).abs(),
        })
    }

    /// What is wrong with this part, next to the one that was asked for.
    fn differences(&self, wanted: &Self) -> Vec<String> {
        // Enough for a size typed to four figures, less than any feature.
        const VOLUME: f64 = 1e-3;
        const LENGTH: f64 = 0.02;
        const SPREAD: f64 = 3e-5;
        // Two ways of building one shape give nearly the same triangles, so
        // most of their error cancels: under 1% of it is left in the tests.
        const MESH_LEFT_OVER: f64 = 0.02;
        let mut out = Vec::new();
        if (self.volume / wanted.volume - 1.0).abs() > VOLUME {
            out.push(format!("volume {:.1}, should be {:.1}", self.volume, wanted.volume));
        }
        let differ = |a: &[f64; 3], b: &[f64; 3], tolerance: f64| a.iter().zip(b).any(|(a, b)| (a - b).abs() > tolerance);
        let show = |v: &[f64; 3]| format!("{:.2} x {:.2} x {:.2}", v[0], v[1], v[2]);
        if differ(&self.size, &wanted.size, LENGTH) {
            out.push(format!("size {}, should be {}", show(&self.size), show(&wanted.size)));
        }
        if self.pieces != wanted.pieces {
            out.push(format!("{} pieces, should be {}", self.pieces, wanted.pieces));
        }
        if self.hollows != wanted.hollows {
            out.push(format!("{} closed hollows, should be {}", self.hollows, wanted.hollows));
        }
        // Only worth saying when nothing plainer is wrong.
        let tolerance = wanted.size[2] * (SPREAD + MESH_LEFT_OVER * (self.mesh_error + wanted.mesh_error));
        if out.is_empty() && (differ(&self.spread, &wanted.spread, tolerance) || differ(&self.offset, &wanted.offset, tolerance)) {
            out.push("right size and volume, but a feature is in the wrong place".into());
        }
        out
    }
}

/// The eigenvalues of a symmetric matrix, smallest first.
fn eigenvalues(m: [[f64; 3]; 3]) -> [f64; 3] {
    let mean = (m[0][0] + m[1][1] + m[2][2]) / 3.0;
    let off = m[0][1].powi(2) + m[0][2].powi(2) + m[1][2].powi(2);
    let p = (((m[0][0] - mean).powi(2) + (m[1][1] - mean).powi(2) + (m[2][2] - mean).powi(2) + 2.0 * off) / 6.0).sqrt();
    if p <= 1e-12 * mean.abs() {
        return [mean; 3];
    }
    let d = [0, 1, 2].map(|i| (m[i][i] - mean) / p);
    let (xy, xz, yz) = (m[0][1] / p, m[0][2] / p, m[1][2] / p);
    let det = d[0] * (d[1] * d[2] - yz * yz) - xy * (xy * d[2] - yz * xz) + xz * (xy * yz - d[1] * xz);
    let angle = (det / 2.0).clamp(-1.0, 1.0).acos() / 3.0;
    let turn = std::f64::consts::TAU / 3.0;
    let mut v = [0.0, 1.0, 2.0].map(|k| mean + 2.0 * p * (angle + turn * k).cos());
    v.sort_by(f64::total_cmp);
    v
}

/// The score of the graph as it stands.
#[derive(Debug, Clone, PartialEq)]
pub struct Grade {
    /// What `Graph::check` complains of. The assistant is told about these.
    pub problems: Vec<String>,
    /// How the part differs from the reference. The assistant never sees these.
    pub differences: Vec<String>,
}

impl Grade {
    pub fn of(graph: &mut Graph, reference: &mut Graph) -> Self {
        let problems = graph.check().problems;
        reference.evaluate();
        let measure = |g: &Graph| Measures::of(&g.result_solids().into_iter().map(|(_, s)| s).collect::<Vec<_>>());
        let wanted = measure(reference).expect("references are tested");
        let differences = measure(graph).map_or_else(|| vec!["there is no part".into()], |m| m.differences(&wanted));
        Self { problems, differences }
    }

    pub fn valid(&self) -> bool {
        self.problems.is_empty()
    }

    /// Valid, and the part that was asked for.
    pub fn right(&self) -> bool {
        self.valid() && self.differences.is_empty()
    }
}

// ─────────────────────────── Running a case ───────────────────────────

/// Tokens as the API bills them.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl Usage {
    pub(crate) fn of(reply: &Value) -> Self {
        let n = |key: &str| reply["usage"][key].as_u64().unwrap_or(0);
        Self {
            input: n("input_tokens"),
            cache_write: n("cache_creation_input_tokens"),
            cache_read: n("cache_read_input_tokens"),
            output: n("output_tokens"),
        }
    }

    /// US dollars at list price as of November 2026, for the models whose
    /// four prices are known here.
    pub fn cost(&self, model: &str) -> Option<f64> {
        // Per million tokens: input, cache write, cache read, output.
        let [input, write, read, output] = match model {
            "claude-opus-5-5" => [4.0, 5.0, 0.2, 20.0],
            "claude-sonnet-5-5" => [2.0, 2.5, 0.1, 10.0],
            _ => return None,
        };
        let priced = [(self.input, input), (self.cache_write, write), (self.cache_read, read), (self.output, output)];
        Some(priced.iter().map(|&(tokens, price)| tokens as f64 * price).sum::<f64>() / 1e6)
    }
}

impl AddAssign for Usage {
    fn add_assign(&mut self, o: Self) {
        self.input += o.input;
        self.cache_write += o.cache_write;
        self.cache_read += o.cache_read;
        self.output += o.output;
    }
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Ending {
    /// The assistant said it was done and the check was clean.
    Finished,
    /// It ran out of requests or fix rounds.
    GaveUp,
    /// A reply hit the length limit.
    CutOff,
    /// The model would not do it.
    Declined,
    /// No answer to score: the network, the key or the service failed.
    NoAnswer(String),
}

/// One run of one case.
#[derive(Debug, Clone)]
pub struct Run {
    pub case: &'static str,
    pub ending: Ending,
    /// When the assistant first said it was done, before any fix round.
    /// None if it never did.
    pub first: Option<Grade>,
    /// When the run ended.
    pub last: Grade,
    pub requests: usize,
    pub fix_rounds: usize,
    /// Tool calls the graph refused.
    pub refused: usize,
    pub usage: Usage,
    pub time: Duration,
    /// The graph it left.
    pub graph: String,
    pub log: Vec<Entry>,
    /// Every message both ways, as the API saw them.
    pub messages: Vec<Value>,
}

impl Run {
    pub fn counts(&self) -> bool {
        !matches!(self.ending, Ending::NoAnswer(_))
    }

    pub fn valid_first(&self) -> bool {
        self.first.as_ref().is_some_and(Grade::valid)
    }

    pub fn right_first(&self) -> bool {
        self.first.as_ref().is_some_and(Grade::right)
    }

    pub fn valid(&self) -> bool {
        self.ending == Ending::Finished && self.last.valid()
    }

    pub fn right(&self) -> bool {
        self.ending == Ending::Finished && self.last.right()
    }

    /// Why it does not count as right, in a few words.
    pub fn fault(&self) -> Option<String> {
        let problem = self.last.problems.first().or(self.last.differences.first());
        match &self.ending {
            Ending::NoAnswer(e) => Some(format!("no answer: {e}")),
            Ending::CutOff => Some("a reply was cut off".into()),
            Ending::Declined => Some("the model declined".into()),
            Ending::GaveUp => Some(format!("gave up; {}", problem.map_or("the part itself is right", String::as_str))),
            Ending::Finished => problem.cloned(),
        }
    }

    pub fn to_json(&self) -> Value {
        let grade = |g: &Grade| json!({ "problems": g.problems, "differences": g.differences });
        json!({
            "case": self.case,
            "right": self.counts().then(|| self.right()),
            "ending": format!("{:?}", self.ending),
            "first": self.first.as_ref().map(grade),
            "last": grade(&self.last),
            "requests": self.requests,
            "fix_rounds": self.fix_rounds,
            "refused": self.refused,
            "tokens": {
                "input": self.usage.input, "cache_write": self.usage.cache_write,
                "cache_read": self.usage.cache_read, "output": self.usage.output,
            },
            "seconds": self.time.as_secs_f64(),
            "graph": self.graph,
            "log": self.log.iter().map(|e| format!("{e:?}")).collect::<Vec<_>>(),
            "messages": self.messages,
        })
    }
}

/// Gives the case's prompt to a new assistant and scores what it makes.
/// `post` sends one request body; recorded replies can stand in for it.
pub fn run(case: &Case, model: &str, post: &mut dyn FnMut(&Value) -> Result<Value, String>) -> Run {
    /// A run that is still going after this long has hung somewhere.
    const TIME_LIMIT: Duration = Duration::from_secs(30 * 60);
    let began = Instant::now();
    let mut graph = case.start_graph();
    let mut reference = case.reference_graph();
    let mut ai = Assistant::new(model);
    let mut usage = Usage::default();
    let mut first = None;
    let mut messages = Vec::new();
    let mut ending = None;
    let mut next = ai.start(case.prompt, &mut graph);
    while let Next::Send(body) = next {
        messages = body["messages"].as_array().cloned().unwrap_or_default();
        let answer = if began.elapsed() > TIME_LIMIT { Err("the run took too long".into()) } else { post(&body) };
        let reply = match answer.and_then(|r| usable(r, model)) {
            Ok(reply) => reply,
            Err(e) => {
                ending = Some(Ending::NoAnswer(e));
                break;
            }
        };
        usage += Usage::of(&reply);
        messages.push(json!({ "role": "assistant", "content": reply["content"], "stop_reason": reply["stop_reason"] }));
        ending = match reply["stop_reason"].as_str() {
            Some("max_tokens") => Some(Ending::CutOff),
            Some("refusal") => Some(Ending::Declined),
            _ => None,
        };
        next = ai.receive(&mut graph, &reply);
        // It said it was done: either that is the end, or the check sent it
        // back. Neither changes the graph, so score it now.
        let done = next == Next::Done && matches!(ai.log.last(), Some(Entry::Check(_)));
        if first.is_none() && (done || ai.fix_rounds() > 0) {
            first = Some(Grade::of(&mut graph, &mut reference));
        }
    }
    let gave_up = matches!(ai.log.last(), Some(Entry::Error(_)));
    Run {
        case: case.name,
        ending: ending.unwrap_or(if gave_up { Ending::GaveUp } else { Ending::Finished }),
        first,
        last: Grade::of(&mut graph, &mut reference),
        requests: ai.requests(),
        fix_rounds: ai.fix_rounds(),
        refused: ai.log.iter().filter(|e| matches!(e, Entry::Refused(_))).count(),
        usage,
        time: began.elapsed(),
        graph: graph_text(&graph),
        log: ai.log,
        messages,
    }
}

/// The reply, unless it is an error or another model wrote it.
fn usable(reply: Value, model: &str) -> Result<Value, String> {
    if let Some(e) = reply.get("error") {
        return Err(e["message"].as_str().unwrap_or("unknown API error").to_string());
    }
    match reply["model"].as_str() {
        Some(served) if !served.starts_with(model) => Err(format!("asked for {model} but {served} replied")),
        _ if !reply["content"].is_array() => Err(format!("unexpected reply: {reply}")),
        _ => Ok(reply),
    }
}

/// Posts a request, trying again after a growing wait when the service is
/// busy or the network fails, and not when the request itself is refused.
pub fn post_patiently(
    post: &mut dyn FnMut(&Value) -> Result<Value, String>,
    wait: &mut dyn FnMut(Duration),
    body: &Value,
) -> Result<Value, String> {
    const RETRIES: u32 = 5;
    for attempt in 1..=RETRIES {
        let answer = post(body);
        let passing = match &answer {
            Err(_) => true,
            Ok(reply) => {
                let kind = reply["error"]["type"].as_str();
                matches!(kind, Some("rate_limit_error" | "overloaded_error" | "api_error" | "timeout_error"))
            }
        };
        if !passing {
            return answer;
        }
        wait(Duration::from_secs(1 << attempt));
    }
    post(body)
}

// ─────────────────────────── The results ───────────────────────────

/// The range the true rate plausibly lies in (Wilson's 95% interval), since
/// a few dozen runs are a small sample.
fn plausible(successes: usize, runs: usize) -> (f64, f64) {
    const Z: f64 = 1.96;
    let (n, p) = (runs as f64, successes as f64 / runs as f64);
    let middle = p + Z * Z / (2.0 * n);
    let half = Z * (p * (1.0 - p) / n + Z * Z / (4.0 * n * n)).sqrt();
    let scale = 1.0 + Z * Z / n;
    ((middle - half) / scale, (middle + half) / scale)
}

pub fn summary(runs: &[Run], model: &str) -> String {
    let counted: Vec<&Run> = runs.iter().filter(|r| r.counts()).collect();
    let n = counted.len();
    let mut lines = vec![format!("{model}: {n} runs scored")];
    if n > 0 {
        let percent = |x: f64| (x * 100.0).round();
        type Test = fn(&Run) -> bool;
        let rates: [(&str, Test); 4] = [
            ("valid part at the first finish", Run::valid_first),
            ("valid part after the fix rounds", Run::valid),
            ("the right part at the first finish", Run::right_first),
            ("the right part after the fix rounds", Run::right),
        ];
        for (what, test) in rates {
            let k = counted.iter().filter(|r| test(r)).count();
            let (lo, hi) = plausible(k, n);
            let rate = percent(k as f64 / n as f64);
            lines.push(format!("  {what:<35} {k:>3} of {n}  {rate:>3}%  (likely {} to {}%)", percent(lo), percent(hi)));
        }
        let count = |e: Ending| counted.iter().filter(|r| r.ending == e).count();
        lines.push(format!("  gave up {}, cut off {}, declined {}", count(Ending::GaveUp), count(Ending::CutOff), count(Ending::Declined)));
    }
    if n < runs.len() {
        lines.push(format!("  no answer, not counted: {}", runs.len() - n));
    }
    let mut usage = Usage::default();
    runs.iter().for_each(|r| usage += r.usage);
    let requests: usize = runs.iter().map(|r| r.requests).sum();
    let cost = usage.cost(model).map_or(String::new(), |c| format!(", about ${c:.2} at list price"));
    lines.push(format!(
        "  {requests} requests; tokens: {} in, {} written to cache, {} read from cache, {} out{cost}",
        usage.input, usage.cache_write, usage.cache_read, usage.output
    ));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::CASES;

    fn case(name: &str) -> &'static Case {
        CASES.iter().find(|c| c.name == name).unwrap()
    }

    fn says(stop: &str, content: Value) -> Result<Value, String> {
        Ok(json!({
            "model": "m", "content": content, "stop_reason": stop,
            "usage": { "input_tokens": 10, "cache_creation_input_tokens": 3, "cache_read_input_tokens": 100, "output_tokens": 5 },
        }))
    }

    fn writes(text: &str) -> Result<Value, String> {
        says("tool_use", json!([{ "type": "tool_use", "id": "t", "name": "write_graph", "input": { "text": text } }]))
    }

    fn done() -> Result<Value, String> {
        says("end_turn", json!([{ "type": "text", "text": "Done." }]))
    }

    fn replay(case: &Case, replies: Vec<Result<Value, String>>) -> Run {
        let mut replies = replies.into_iter();
        run(case, "m", &mut |_| replies.next().expect("no more recorded replies"))
    }

    #[test]
    fn the_reference_answer_passes_every_case_and_doing_nothing_fails() {
        for case in CASES {
            let r = replay(case, vec![writes(&graph_text(&case.reference_graph())), done()]);
            assert!(r.right_first() && r.right(), "{}: {:?}", case.name, r.fault());
            let untouched = Grade::of(&mut case.start_graph(), &mut case.reference_graph());
            assert!(!untouched.right(), "{}", case.name);
        }
    }

    #[test]
    fn a_part_passes_only_its_own_case() {
        let mut measured = Vec::new();
        for c in CASES {
            let mut g = c.reference_graph();
            g.evaluate();
            let solids: Vec<_> = g.result_solids().into_iter().map(|(_, s)| s).collect();
            measured.push((c.name, Measures::of(&solids).unwrap()));
        }
        for (a, ma) in &measured {
            for (b, mb) in measured.iter().filter(|(b, _)| b != a) {
                assert!(!ma.differences(mb).is_empty(), "{a} passes as {b}");
            }
        }
    }

    /// Every number in a reference matters: a change of about 5% to any of
    /// them must fail, except those listed.
    #[test]
    fn one_wrong_number_is_noticed() {
        // How far a cutter sticks out, or where the whole part stands.
        const HARMLESS: &str = "round-slot 6, round-slot 6, round-slot 32, round-slot 6, pocket 12, counterbore 8, \
            open-box 37, heat-sink 40, heat-sink 15, two-pins 0, pipe-flange 33, cross-drilled-bar 40, cross-drilled-bar -20, \
            slanted-hole 60, slanted-hole -30, wedge 30, wedge 120, wedge 50, wedge -30, wedge -10, wedge 60, \
            pipe-tee 60, pipe-tee 35, change-branch-angle 60, change-branch-angle 35";
        // A hole through the middle tilted by 4.5 degrees: a known gap, as
        // that changes every measure by next to nothing.
        const GAP: &str = "cross-drilled-bar 90";
        let mut expected: Vec<&str> = HARMLESS.split(", ").map(str::trim).chain([GAP]).collect();
        let mut missed = Vec::new();
        for case in CASES {
            for id in case.reference_graph().node_ids() {
                let mut g = case.reference_graph();
                let Some((value, range)) = g.node_type(id).unwrap().number_setting() else { continue };
                let count = value.fract() == 0.0 && value.abs() < 7.0;
                let wrong = if count { value + 1.0 } else { value * 1.05 };
                g.set_number(id, wrong.clamp(*range.start(), *range.end())).unwrap();
                if Grade::of(&mut g, &mut case.reference_graph()).right() {
                    missed.push(format!("{} {value}", case.name));
                }
            }
        }
        missed.sort();
        expected.sort();
        assert_eq!(missed, expected);
    }

    /// The same curved shapes built so that their triangles fall elsewhere.
    #[test]
    fn another_way_of_building_the_part_passes() {
        let drill = "n100 = Slider(value=12, range=1..90)\nn101 = Slider(value=60, range=1..90)\nn102 = Slider(value=3, range=1..90)
            n103 = Slider(value=40, range=1..90)\nn104 = Slider(value=-20, range=-90..90)\nn105 = Slider(value=90, range=0..90)
            n106 = Slider(value=30, range=0..90)\nn107 = Slider(value=37, range=0..90)
            n0 = Circle(radius=n100.N)\nn1 = Extrude(profile=n0.C, height=n101.N)
            n2 = Circle(radius=n102.N)\nn3 = Extrude(profile=n2.C, height=n103.N)
            n4 = MoveSolid(solid=n3.S, z=n104.N)\nn5 = Rotate(solid=n4.S, x=n105.N, z=n107.N)
            n6 = MoveSolid(solid=n5.S, z=n106.N)\nn7 = SolidDifference(A=n1.S, B=n6.S)";
        let tee = graph_text(&case("pipe-tee").reference_graph()).replace(", y=n1", ", x=n1");
        let ball = "n100 = Slider(value=20, range=1..90)\nn101 = Slider(value=16, range=1..90)\nn102 = Slider(value=50, range=0..90)
            n0 = Sphere(radius=n100.N)\nn1 = Sphere(radius=n101.N)\nn2 = Rotate(solid=n1.S, x=n102.N)\nn3 = SolidDifference(A=n0.S, B=n2.S)";
        let rod = "n100 = Slider(value=30, range=1..90)\nn101 = Slider(value=5, range=1..90)\nn102 = Slider(value=45, range=1..90)
            n103 = Slider(value=50, range=1..90)\nn104 = Slider(value=40, range=0..90)
            n0 = Circle(x=n100.N, radius=n101.N)\nn1 = Revolve(profile=n0.C, angle=n102.N)\nn2 = Revolve(profile=n0.C, angle=n103.N)
            n3 = Rotate(solid=n2.S, z=n104.N)\nn4 = SolidUnion(A=n1.S, B=n3.S)";
        for (name, text) in [("cross-drilled-bar", drill), ("pipe-tee", &tee), ("hollow-ball", ball), ("bent-rod", rod)] {
            assert_ne!(text, graph_text(&case(name).reference_graph()), "{name}");
            let grade = Grade::of(&mut Graph::from_text(text).unwrap(), &mut case(name).reference_graph());
            assert!(grade.right(), "{name}: {grade:?}");
        }
    }

    #[test]
    fn turning_and_moving_a_part_does_not_matter() {
        let case = case("bracket");
        let mut text = graph_text(&case.reference_graph());
        text += "\nn200 = Slider(value=90, range=0..360)\nn201 = Rotate(solid=n6.S, x=n200.N, z=n200.N)\nn202 = MoveSolid(solid=n201.S, y=n200.N)";
        let grade = Grade::of(&mut Graph::from_text(&text).unwrap(), &mut case.reference_graph());
        assert!(grade.right(), "{grade:?}");
    }

    #[test]
    fn eigenvalues_of_a_turned_matrix() {
        // diag(1, 2) turned by a 3-4-5 angle, beside a 5.
        let v = eigenvalues([[5.0, 0.0, 0.0], [0.0, 1.64, 0.48], [0.0, 0.48, 1.36]]);
        assert!(v.iter().zip([1.0, 2.0, 5.0]).all(|(a, b)| (a - b).abs() < 1e-12), "{v:?}");
        assert_eq!(eigenvalues([[3.0, 0.0, 0.0], [0.0, 3.0, 0.0], [0.0, 0.0, 3.0]]), [3.0; 3]);
    }

    #[test]
    fn a_mended_graph_counts_after_the_fix_rounds_but_not_at_first() {
        let case = case("plate");
        let good = graph_text(&case.reference_graph());
        let r = replay(case, vec![writes("n0 = Extrude()"), done(), writes(&good), done()]);
        assert_eq!((r.valid_first(), r.right_first(), r.valid(), r.right()), (false, false, true, true));
        assert_eq!((r.requests, r.fix_rounds, r.ending.clone()), (4, 1, Ending::Finished));
        assert_eq!(r.usage, Usage { input: 40, cache_write: 12, cache_read: 400, output: 20 });
        assert_eq!(r.messages.len(), 8, "four requests and four replies");
    }

    #[test]
    fn a_valid_but_wrong_part_is_not_right() {
        let thick = graph_text(&case("plate").reference_graph()).replace("value=6,", "value=8,");
        let r = replay(case("plate"), vec![writes(&thick), done()]);
        assert!(r.valid() && !r.right());
        assert_eq!(r.fault().unwrap(), "volume 32000.0, should be 24000.0");
    }

    #[test]
    fn endings_are_told_apart() {
        let plate = case("plate");
        let part = || writes(&graph_text(&plate.reference_graph()));
        let gave_up = replay(plate, vec![done(), done(), done(), done()]);
        assert_eq!(gave_up.ending, Ending::GaveUp);
        assert_eq!(replay(plate, vec![part(), says("max_tokens", json!([]))]).ending, Ending::CutOff);
        assert_eq!(replay(plate, vec![says("refusal", json!([]))]).ending, Ending::Declined);
        // Even with the right part built, a failed request is not an answer.
        let error = json!({ "type": "error", "error": { "type": "invalid_request_error", "message": "credit balance is too low" } });
        for reply in [Err("request failed".to_string()), Ok(error), Ok(json!({ "model": "other", "content": [] }))] {
            let r = replay(plate, vec![part(), reply]);
            assert!(!r.counts() && !r.right() && r.first.is_none(), "{:?}", r.ending);
        }
        let text = summary(&[gave_up, replay(plate, vec![part(), done()]), replay(plate, vec![Err("x".into())])], "m");
        assert!(text.contains("2 runs scored") && text.contains("no answer, not counted: 1"), "{text}");
        assert!(text.contains("the right part at the first finish    1 of 2   50%"), "{text}");
    }

    #[test]
    fn only_passing_failures_are_tried_again() {
        let error = |kind: &str| Ok(json!({ "error": { "type": kind, "message": kind } }));
        let tries = |replies: Vec<Result<Value, String>>| {
            let (mut replies, mut waits) = (replies.into_iter(), Vec::new());
            let answer = post_patiently(&mut |_| replies.next().unwrap(), &mut |d| waits.push(d.as_secs()), &json!({}));
            (answer, waits)
        };
        assert_eq!(tries(vec![error("overloaded_error"), Err("reset".into()), done()]), (done(), vec![2, 4]));
        assert_eq!(tries(vec![error("authentication_error")]), (error("authentication_error"), vec![]));
        assert_eq!(tries(vec![error("rate_limit_error"); 6]), (error("rate_limit_error"), vec![2, 4, 8, 16, 32]));
    }

    #[test]
    fn cost_and_interval() {
        let u = Usage { input: 1_000_000, cache_write: 1_000_000, cache_read: 1_000_000, output: 1_000_000 };
        assert!((u.cost("claude-opus-5-5").unwrap() - 29.2).abs() < 1e-9);
        assert_eq!(u.cost("some-other-model"), None);
        let (lo, hi) = plausible(8, 10);
        assert!((lo - 0.490).abs() < 1e-3 && (hi - 0.943).abs() < 1e-3, "{lo} {hi}");
    }
}
