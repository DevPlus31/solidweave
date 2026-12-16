//! The edits an AI (or a script) makes, and the report it reads back.
//!
//! An AI never touches geometry. It sends `Command`s, which name nodes and
//! ports the way the text form does (`n2.R`, `n4.profile`). Each command is
//! applied whole or refused with a message that says what would work: the
//! node types, ports or range that are valid. After a batch of edits it
//! calls `Graph::check`, which evaluates the graph, validates every result
//! solid as NVIDIA's BrepArray validator would, and lists what the graph
//! makes and what is wrong. That report is the feedback loop: the AI fixes
//! its own mistakes from it.

use crate::goal::Goal;
use crate::graph::{Graph, NodeId};
use crate::kernel::Solid;
use crate::nodes::{NODE_NAMES, NodeType, Port, library};
use crate::part::PartNode;
use crate::standard::library_parts;
use crate::value::Value;
use mini_brep::Ring;
use std::fmt::{self, Write as _};
use std::sync::Arc;

/// One edit, as an AI tool call describes it.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// A new node of a type in `NODE_NAMES`, or a part. The reply gives its id.
    AddNode { name: String },
    /// Removes a node and every wire to or from it.
    RemoveNode { node: NodeId },
    /// Wires `from.output` into `to.input`, replacing any wire already there.
    Connect { from: NodeId, output: String, to: NodeId, input: String },
    /// Sets an input to what the text form would say: a constant (`90`), a
    /// formula (`n0.N / 2 - 5`) or another node's output.
    SetInput { node: NodeId, input: String, value: String },
    /// Removes the wire or formula of `node.input`, which goes back to its default.
    Disconnect { node: NodeId, input: String },
    /// Sets a Slider's value and, if given, its (min, max) range first.
    SetSlider { node: NodeId, value: f64, range: Option<(f64, f64)> },
    /// Names a node for its readers; an empty name removes it.
    SetName { node: NodeId, name: String },
    /// Defines a reusable part, or redefines it everywhere it is used; see
    /// `part`. `body` is a graph's text.
    DefinePart { name: String, about: String, body: String },
    RemovePart { name: String },
    /// Finds and sets the slider value that reaches a goal.
    Reach(Goal),
}

/// The problem of a graph without results.
pub(crate) const NO_SOLID: &str = "the graph makes no solid";

impl Graph {
    /// Applies one command. `Ok` says what changed; `Err` says why nothing
    /// did and what would work instead. A refused command leaves the graph
    /// as it was.
    pub fn apply(&mut self, command: &Command) -> Result<String, String> {
        match command {
            Command::AddNode { name } => {
                let ty = self.create(name).ok_or_else(|| {
                    let own = library_parts().iter().chain(self.parts()).map(|p| p.name());
                    let names: Vec<&str> = NODE_NAMES.into_iter().chain(own).collect();
                    format!("there is no node type '{name}'; the types are: {}", names.join(", "))
                })?;
                let summary = signature(ty.as_ref());
                let id = self.add_node(ty);
                Ok(format!("added n{} = {summary}", id.0))
            }
            Command::RemoveNode { node } => {
                let name = self.type_of(*node)?.name().to_string();
                self.remove_node(*node)?;
                Ok(format!("removed n{} ({name})", node.0))
            }
            Command::Connect { from, output, to, input } => {
                let out = port_index(&self.type_of(*from)?.outputs(), output, *from, "output")?;
                let inp = port_index(&self.type_of(*to)?.inputs(), input, *to, "input")?;
                self.connect(*from, out, *to, inp).map_err(|e| format!("cannot wire n{}.{output} into n{}.{input}: {e}", from.0, to.0))?;
                Ok(format!("wired n{}.{output} into n{}.{input}", from.0, to.0))
            }
            Command::SetInput { node, input, value } => {
                let inp = port_index(&self.type_of(*node)?.inputs(), input, *node, "input")?;
                self.set_input(*node, inp, value).map_err(|e| format!("cannot set n{}.{input} to {value}: {e}", node.0))?;
                Ok(format!("set n{}.{input} = {}", node.0, self.formula(*node, inp).unwrap_or_else(|| value.trim().to_string())))
            }
            Command::Disconnect { node, input } => {
                let inp = port_index(&self.type_of(*node)?.inputs(), input, *node, "input")?;
                if !self.is_set(*node, inp) {
                    return Ok(format!("n{}.{input} had no wire", node.0));
                }
                self.disconnect(*node, inp);
                Ok(format!("unwired n{}.{input}", node.0))
            }
            Command::SetSlider { node, value, range } => {
                let ty = self.type_of(*node)?;
                let (_, current) = ty
                    .number_setting()
                    .ok_or_else(|| format!("n{} is a {}, not a Slider; only Sliders hold numbers", node.0, ty.name()))?;
                let (lo, hi) = range.unwrap_or((*current.start(), *current.end()));
                if !(value.is_finite() && lo.is_finite() && hi.is_finite()) {
                    return Err("slider numbers must be finite".into());
                }
                if lo > hi {
                    return Err(format!("range {lo}..{hi} is reversed"));
                }
                if !(lo..=hi).contains(value) {
                    return Err(format!("value {value} is outside n{}'s range {lo}..{hi}; give a range that includes it", node.0));
                }
                if range.is_some() {
                    self.set_state(*node, "range", &format!("{lo}..{hi}"))?;
                }
                self.set_number(*node, *value)?;
                let name = self.label(*node).map_or(String::new(), |l| format!("name=\"{l}\", "));
                Ok(format!("n{} = Slider({name}value={value}, range={lo}..{hi})", node.0))
            }
            Command::DefinePart { name, about, body } => {
                let was_there = self.parts().iter().any(|p| p.name() == name);
                self.define_part(name, about, body).map_err(|e| format!("cannot define {name}: {e}"))?;
                let made = signature(self.create(name).expect("just defined").as_ref());
                let users = self.node_ids().into_iter().filter(|id| self.node_type(*id).is_some_and(|t| t.name() == name)).count();
                Ok(if was_there { format!("redefined {made}; used by {users} nodes") } else { format!("defined {made}") })
            }
            Command::RemovePart { name } => {
                self.remove_part(name).map_err(|e| format!("cannot remove part {name}: {e}; remove the nodes that use it first"))?;
                Ok(format!("removed part {name}"))
            }
            Command::Reach(goal) => self.reach(goal),
            Command::SetName { node, name } => {
                self.type_of(*node)?;
                self.set_label(*node, name)?;
                Ok(match self.label(*node) {
                    Some(l) => format!("n{} is now named \"{l}\"", node.0),
                    None => format!("n{} has no name now", node.0),
                })
            }
        }
    }

    /// Evaluates the graph and reports what it makes and what is wrong.
    pub fn check(&mut self) -> Report {
        self.evaluate();
        let mut report = Report { problems: self.node_problems(), ..Default::default() };
        for (id, solid) in self.result_solids() {
            report.results.push(format!("{}: {}", self.title(id), describe_solid(solid.as_ref())));
            report.problems.extend(self.solid_problems(id, solid.as_ref()));
        }
        if report.results.is_empty() {
            report.problems.push(NO_SOLID.into());
        }
        let mut results: Vec<NodeId> = self.result_solids().into_iter().map(|(id, _)| id).collect();
        results.dedup();
        let (named, unnamed): (Vec<NodeId>, Vec<NodeId>) = results.into_iter().partition(|id| self.label(*id).is_some());
        if !named.is_empty() && !unnamed.is_empty() {
            let unnamed: Vec<String> = unnamed.into_iter().map(|id| self.title(id)).collect();
            report.notes.push(format!(
                "without a name, though other results have one: {}. If that is a step left over from a lost wire or node, put it back; if it is a part, name it",
                unnamed.join(", ")
            ));
        }
        report
    }

    /// Node errors and unconnected inputs, as of the last `evaluate`.
    pub(crate) fn node_problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for id in self.node_ids() {
            let ty = self.node_type(id).expect("live node");
            let at = self.title(id);
            // A node downstream of a failure only says "upstream failed";
            // the failure itself is reported where it happens.
            if let Some(e) = self.error(id).filter(|e| !e.starts_with("upstream")) {
                problems.push(format!("{at}: {e}"));
            }
            // Some nodes treat a loose input as an empty list and still
            // produce output (Difference cuts no holes), so only warn when
            // the node really made nothing.
            let made_nothing = (0..ty.outputs().len()).all(|o| self.output(id, o).is_empty());
            for p in ty.inputs().iter().filter(|p| made_nothing && p.default.is_none()) {
                let port = ty.inputs().iter().position(|q| q.name == p.name).expect("own port");
                if !self.is_set(id, port) {
                    problems.push(format!("{at}: input '{}' is not connected, so the node makes nothing", p.name));
                }
            }
        }
        problems
    }

    /// What is wrong with a result solid: its exchange form must pass NVIDIA's
    /// rules (BA_xxx codes).
    pub(crate) fn solid_problems(&self, id: NodeId, solid: &dyn Solid) -> Vec<String> {
        let issues = usd_brep::validate(&solid.to_brep_array("Solid"));
        let failures = issues.into_iter().filter(|i| i.severity == usd_brep::Severity::Failure);
        failures.map(|i| format!("{}: BrepArray check {i}", self.title(id))).collect()
    }

    /// What one node makes, step or result: its line of the text form (with
    /// its error, if any), then every output's values. `check` covers only
    /// the final solids; this is how to find the step where a part goes wrong.
    pub fn inspect(&mut self, id: NodeId) -> Result<String, String> {
        const MAX_ITEMS: usize = 12;
        self.evaluate();
        let outputs = self.type_of(id)?.outputs();
        let name = format!("n{} = ", id.0);
        let text = self.to_text();
        let mut s = format!("{}\n", text.lines().find(|l| l.starts_with(&name)).expect("live nodes have a line"));
        for (o, port) in outputs.iter().enumerate() {
            let data = self.output(id, o);
            let _ = writeln!(s, "{} ({:?}): {} item{}", port.name, port.kind, data.len(), if data.len() == 1 { "" } else { "s" });
            for (i, v) in data.iter().take(MAX_ITEMS).enumerate() {
                let _ = writeln!(s, "  [{i}] {}", describe(v));
            }
            if data.len() > MAX_ITEMS {
                let _ = writeln!(s, "  … and {} more", data.len() - MAX_ITEMS);
            }
        }
        Ok(s)
    }

    /// How reports call a live node: `n4 Extrude`, or `n4 Extrude "hull"`.
    pub(crate) fn title(&self, id: NodeId) -> String {
        let ty = self.node_type(id).expect("live node").name();
        self.label(id).map_or_else(|| format!("n{} {ty}", id.0), |l| format!("n{} {ty} \"{l}\"", id.0))
    }

    fn type_of(&self, id: NodeId) -> Result<&dyn NodeType, String> {
        self.node_type(id).ok_or_else(|| {
            let ids: Vec<String> = self.node_ids().iter().map(|n| format!("n{}", n.0)).collect();
            format!("there is no node n{}; the nodes are: {}", id.0, if ids.is_empty() { "none".into() } else { ids.join(", ") })
        })
    }
}

/// What `Graph::check` found.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Report {
    /// One line per result solid: node, volume, area, bounding box, counts.
    pub results: Vec<String>,
    /// Node errors, unconnected inputs, failed BrepArray checks.
    pub problems: Vec<String>,
    /// What may be meant but seldom is. They do not make a graph fail.
    pub notes: Vec<String>,
}

impl Report {
    pub fn is_ok(&self) -> bool {
        self.problems.is_empty()
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        writeln!(f, "Results:")?;
        if self.results.is_empty() {
            writeln!(f, "  none")?;
        }
        for r in &self.results {
            writeln!(f, "  {r}")?;
        }
        writeln!(f, "Problems:")?;
        if self.problems.is_empty() {
            writeln!(f, "  none")?;
        }
        for p in &self.problems {
            writeln!(f, "  {p}")?;
        }
        if !self.notes.is_empty() {
            writeln!(f, "Notes:")?;
        }
        for n in &self.notes {
            writeln!(f, "  {n}")?;
        }
        Ok(())
    }
}

/// Every node type with its ports and description, then the library's parts:
/// what an AI is shown so it knows what it can build.
pub fn catalog() -> String {
    let mut s = String::new();
    let parts = || library_parts().iter().map(|p| Box::new(PartNode(Arc::clone(p))) as Box<dyn NodeType>);
    for ty in library().into_iter().chain(parts()) {
        let _ = writeln!(s, "{}\n    {}", signature(ty.as_ref()), ty.description());
    }
    s
}

/// `Rectangle(x: Number = 10, y: Number = 5) -> R: Profile`
fn signature(ty: &dyn NodeType) -> String {
    let input = |p: &Port| match &p.default {
        Some(d) => format!("{}: {:?} = {d}", p.name, p.kind),
        None => format!("{}: {:?}", p.name, p.kind),
    };
    let ins: Vec<String> = ty.inputs().iter().map(input).collect();
    let outs: Vec<String> = ty.outputs().iter().map(|p| format!("{}: {:?}", p.name, p.kind)).collect();
    let state = ty.state().map_or(String::new(), |s| format!(" [{s}]"));
    format!("{}({}) -> {}{state}", ty.name(), ins.join(", "), outs.join(", "))
}

/// A value with the measurements that show whether it is the right size and
/// in the right place.
fn describe(value: &Value) -> String {
    match value {
        Value::Number(n) => n.to_string(),
        Value::Solid(s) => describe_solid(s.as_ref()),
        Value::Profile(p) => {
            let ring = |r: &Ring| match r {
                Ring::Circle { center, radius } => format!("circle at ({}, {}) radius {}", num(center.x), num(center.y), num(*radius)),
                r => {
                    let corners = r.corners().expect("not a circle");
                    let arcs = match corners.iter().filter(|c| c.bulge != 0.0).count() {
                        0 => String::new(),
                        n => format!(" and {n} arc{}", if n == 1 { "" } else { "s" }),
                    };
                    let ([x0, y0], [x1, y1]) = r.bounds();
                    format!("{} corners{arcs}, x {} to {}, y {} to {}", corners.len(), num(x0), num(x1), num(y0), num(y1))
                }
            };
            let mut s = format!("profile: {}", ring(&p.outer));
            for h in &p.holes {
                let _ = write!(s, "; hole: {}", ring(h));
            }
            s
        }
        other => other.to_string(),
    }
}

pub(crate) fn describe_solid(solid: &dyn Solid) -> String {
    let (v, e, f) = solid.counts();
    let mut s = format!("solid, volume {}, area {}", num(solid.volume()), num(solid.surface_area()));
    if let Some((lo, hi)) = solid.bounding_box() {
        let _ = write!(s, ", box ({}, {}, {}) to ({}, {}, {})", num(lo.x), num(lo.y), num(lo.z), num(hi.x), num(hi.y), num(hi.z));
    }
    let _ = write!(s, ", {v} vertices, {e} edges, {f} faces");
    // Seldom meant, so say so: a cut that went right through, or a pocket
    // that does not reach the outside.
    let (pieces, hollows) = solid.piece_counts();
    if pieces > 1 {
        let _ = write!(s, ", in {pieces} SEPARATE PIECES");
    }
    if hollows > 0 {
        let _ = write!(s, ", with {hollows} enclosed hollow{}", if hollows == 1 { "" } else { "s" });
    }
    s
}

fn port_index(ports: &[Port], name: &str, node: NodeId, what: &str) -> Result<usize, String> {
    ports.iter().position(|p| p.name == name).ok_or_else(|| {
        let names: Vec<&str> = ports.iter().map(|p| p.name.as_ref()).collect();
        let list = if names.is_empty() { "none".to_string() } else { names.join(", ") };
        format!("n{} has no {what} '{name}'; its {what}s are: {list}", node.0)
    })
}

/// A number with at most 4 decimals and no trailing zeros.
pub(crate) fn num(x: f64) -> String {
    let s = format!("{x:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(g: &mut Graph, name: &str) -> NodeId {
        let reply = g.apply(&Command::AddNode { name: name.into() }).unwrap();
        NodeId(reply.strip_prefix("added n").unwrap().split(' ').next().unwrap().parse().unwrap())
    }

    fn wire(g: &mut Graph, from: NodeId, output: &str, to: NodeId, input: &str) -> Result<String, String> {
        g.apply(&Command::Connect { from, output: output.into(), to, input: input.into() })
    }

    fn set(g: &mut Graph, node: NodeId, value: f64, range: Option<(f64, f64)>) -> Result<String, String> {
        g.apply(&Command::SetSlider { node, value, range })
    }

    /// A 20 x 10 x 4 block, built the way an AI would: command by command.
    fn block() -> (Graph, [NodeId; 3]) {
        let mut g = Graph::new();
        let rect = add(&mut g, "Rectangle");
        let ext = add(&mut g, "Extrude");
        let h = add(&mut g, "Slider");
        let (w, d) = (add(&mut g, "Slider"), add(&mut g, "Slider"));
        set(&mut g, w, 20.0, Some((1.0, 100.0))).unwrap();
        set(&mut g, d, 10.0, Some((1.0, 100.0))).unwrap();
        set(&mut g, h, 4.0, None).unwrap();
        wire(&mut g, w, "N", rect, "x").unwrap();
        wire(&mut g, d, "N", rect, "y").unwrap();
        wire(&mut g, rect, "R", ext, "profile").unwrap();
        wire(&mut g, h, "N", ext, "height").unwrap();
        (g, [rect, ext, h])
    }

    #[test]
    fn commands_build_a_part_and_check_reports_it() {
        let (mut g, [_, ext, _]) = block();
        let report = g.check();
        assert!(report.is_ok(), "{report}");
        assert_eq!(
            report.results,
            [format!("n{} Extrude: solid, volume 800, area 640, box (0, 0, 0) to (20, 10, 4), 8 vertices, 12 edges, 6 faces", ext.0)]
        );
    }

    #[test]
    fn names_show_in_replies_and_reports() {
        let (mut g, [rect, ext, h]) = block();
        let name = |g: &mut Graph, node, name: &str| g.apply(&Command::SetName { node, name: name.into() });
        assert_eq!(name(&mut g, ext, "base plate"), Ok(format!("n{} is now named \"base plate\"", ext.0)));
        name(&mut g, h, "thickness").unwrap();
        assert_eq!(set(&mut g, h, 5.0, None), Ok(format!("n{} = Slider(name=\"thickness\", value=5, range=0..10)", h.0)));
        let report = g.check();
        assert!(report.results[0].starts_with(&format!("n{} Extrude \"base plate\": solid, volume 1000,", ext.0)), "{report}");
        // Problems use it too.
        name(&mut g, rect, "outline").unwrap();
        let w = add(&mut g, "Slider");
        set(&mut g, w, 0.0, None).unwrap();
        wire(&mut g, w, "N", rect, "x").unwrap();
        assert!(g.check().problems[0].starts_with(&format!("n{} Rectangle \"outline\": ", rect.0)));
        assert_eq!(name(&mut g, ext, ""), Ok(format!("n{} has no name now", ext.0)));
        // A refused name leaves the old one.
        assert!(name(&mut g, h, "a # b").unwrap_err().contains("cannot contain"));
        assert!(name(&mut g, h, &"x".repeat(61)).unwrap_err().contains("at most 60"));
        assert_eq!(g.label(h), Some("thickness"));
        assert!(name(&mut g, NodeId(99), "x").unwrap_err().contains("there is no node n99"));
    }

    #[test]
    fn an_unnamed_result_among_named_ones_is_noted() {
        let text = "n0 = Sphere(name=\"ball\")\nn1 = Sphere(x=9)";
        let report = Graph::from_text(text).unwrap().check();
        assert!(report.is_ok() && report.notes.len() == 1 && report.notes[0].contains("have one: n1 Sphere."), "{report}");
        // All named, or none: nothing to say.
        for text in [text.replace("x=9", "name=\"other\", x=9"), text.replace("name=\"ball\"", "")] {
            let report = Graph::from_text(&text).unwrap().check();
            assert!(report.notes.is_empty() && !report.to_string().contains("Notes"), "{report}");
        }
    }

    #[test]
    fn parts_are_defined_changed_and_removed() {
        let mut g = Graph::new();
        let define = |g: &mut Graph, body: &str| g.apply(&Command::DefinePart { name: "Peg".into(), about: "a pin".into(), body: body.into() });
        let body = "n0 = Slider(name=\"length\", value=5, range=1..20)\nn1 = Circle(radius=2)\nn2 = Extrude(profile=n1.C, height=n0.N)";
        assert_eq!(define(&mut g, body), Ok("defined Peg(length: Number = 5) -> S: Solid".into()));
        let peg = add(&mut g, "Peg");
        g.apply(&Command::SetInput { node: peg, input: "length".into(), value: "10".into() }).unwrap();
        let volume = |g: &mut Graph| {
            g.evaluate();
            g.solids_of(peg)[0].volume() / std::f64::consts::PI
        };
        assert!((volume(&mut g) - 40.0).abs() < 1e-9);
        // Every use follows a new definition.
        let reply = define(&mut g, &body.replace("radius=2", "radius=3")).unwrap();
        assert!(reply.starts_with("redefined Peg(") && reply.ends_with("used by 1 nodes"), "{reply}");
        assert!((volume(&mut g) - 90.0).abs() < 1e-9);
        // One that no longer fits is refused whole, and so is a removal.
        let text = g.to_text();
        let e = define(&mut g, &body.replace("length", "height")).unwrap_err();
        assert!(e.contains("Peg has no setting 'length'"), "{e}");
        assert!(g.apply(&Command::RemovePart { name: "Peg".into() }).unwrap_err().contains("remove the nodes that use it first"));
        assert!(define(&mut g, "end\nn0 = Sphere()").unwrap_err().contains("only the lines between"));
        assert_eq!(g.to_text(), text);
        g.apply(&Command::RemoveNode { node: peg }).unwrap();
        g.apply(&Command::RemovePart { name: "Peg".into() }).unwrap();
        assert_eq!(g.to_text(), "");
    }

    #[test]
    fn replies_say_what_changed() {
        let mut g = Graph::new();
        assert_eq!(
            g.apply(&Command::AddNode { name: "Rectangle".into() }),
            Ok("added n0 = Rectangle(x: Number = 10, y: Number = 5) -> R: Profile".into())
        );
        let s = add(&mut g, "Slider");
        assert_eq!(set(&mut g, s, 7.0, Some((0.0, 50.0))), Ok("n1 = Slider(value=7, range=0..50)".into()));
        assert_eq!(wire(&mut g, s, "N", NodeId(0), "y"), Ok("wired n1.N into n0.y".into()));
        let unwire = |g: &mut Graph| g.apply(&Command::Disconnect { node: NodeId(0), input: "y".into() });
        assert_eq!(unwire(&mut g), Ok("unwired n0.y".into()));
        assert_eq!(unwire(&mut g), Ok("n0.y had no wire".into()));
        assert_eq!(g.apply(&Command::RemoveNode { node: s }), Ok("removed n1 (Slider)".into()));
    }

    #[test]
    fn refusals_say_what_would_work_and_change_nothing() {
        let (mut g, [rect, ext, h]) = block();
        let before = g.to_text();
        let cases = [
            (Command::AddNode { name: "Cube".into() }, "there is no node type 'Cube'; the types are: Slider, Series"),
            (Command::RemoveNode { node: NodeId(42) }, "there is no node n42; the nodes are: n0, n1, n2, n3, n4"),
            (
                Command::Connect { from: rect, output: "P".into(), to: ext, input: "profile".into() },
                "n0 has no output 'P'; its outputs are: R",
            ),
            (
                Command::Connect { from: rect, output: "R".into(), to: ext, input: "length".into() },
                "n1 has no input 'length'; its inputs are: profile, height",
            ),
            (
                Command::Connect { from: rect, output: "R".into(), to: ext, input: "height".into() },
                "cannot wire n0.R into n1.height: type mismatch",
            ),
            (Command::Disconnect { node: h, input: "x".into() }, "n2 has no input 'x'; its inputs are: none"),
            (Command::SetSlider { node: rect, value: 3.0, range: None }, "n0 is a Rectangle, not a Slider"),
            (Command::SetSlider { node: h, value: 12.0, range: None }, "value 12 is outside n2's range 0..10"),
            (Command::SetSlider { node: h, value: 1.0, range: Some((5.0, 2.0)) }, "range 5..2 is reversed"),
            (Command::SetSlider { node: h, value: f64::NAN, range: None }, "slider numbers must be finite"),
        ];
        for (command, expected) in cases {
            let err = g.apply(&command).unwrap_err();
            assert!(err.starts_with(expected), "{command:?}: got {err:?}");
        }
        assert_eq!(g.to_text(), before);
    }

    #[test]
    fn a_wider_range_lets_a_slider_go_further() {
        let (mut g, [_, ext, h]) = block();
        set(&mut g, h, 12.0, Some((0.0, 50.0))).unwrap();
        assert!(g.check().results[0].starts_with(&format!("n{} Extrude: solid, volume 2400,", ext.0)));
    }

    #[test]
    fn a_loose_input_that_still_gives_output_is_no_problem() {
        // Difference with no holes wired passes the outline through, so
        // check must not claim it makes nothing.
        let (mut g, [rect, ext, _]) = block();
        let cut = add(&mut g, "Difference");
        wire(&mut g, rect, "R", cut, "outer").unwrap();
        wire(&mut g, cut, "P", ext, "profile").unwrap();
        let report = g.check();
        assert!(report.is_ok(), "{report}");
        assert!(report.results[0].contains("volume 800,"), "{report}");
    }

    #[test]
    fn check_finds_root_causes_and_loose_inputs() {
        let (mut g, [rect, ext, _]) = block();
        let vol = add(&mut g, "Volume");
        wire(&mut g, ext, "S", vol, "solid").unwrap();
        // A zero-width rectangle fails; Extrude and Volume downstream only
        // say "upstream failed", which the report leaves out.
        let w = add(&mut g, "Slider");
        set(&mut g, w, 0.0, None).unwrap();
        wire(&mut g, w, "N", rect, "x").unwrap();
        let loose = add(&mut g, "Revolve");
        let report = g.check();
        assert_eq!(
            report.problems,
            [
                "n0 Rectangle: rectangle size must be positive, got 0 x 10".to_string(),
                format!("n{} Revolve: input 'profile' is not connected, so the node makes nothing", loose.0),
                "the graph makes no solid".to_string(),
            ]
        );
        assert!(report.to_string().contains("Results:\n  none\nProblems:\n  n0 Rectangle"), "{report}");
    }

    #[test]
    fn check_says_when_a_cut_goes_right_through() {
        let (mut g, [_, ext, _]) = block();
        // A wall across the block splits it in two.
        let (r, m, e, cut) = (add(&mut g, "Rectangle"), add(&mut g, "Move"), add(&mut g, "Extrude"), add(&mut g, "SolidDifference"));
        let (w, d, x, y, h) = (add(&mut g, "Slider"), add(&mut g, "Slider"), add(&mut g, "Slider"), add(&mut g, "Slider"), add(&mut g, "Slider"));
        set(&mut g, w, 2.0, None).unwrap();
        set(&mut g, d, 14.0, Some((0.0, 20.0))).unwrap();
        set(&mut g, x, 9.0, None).unwrap();
        set(&mut g, y, -2.0, Some((-5.0, 5.0))).unwrap();
        set(&mut g, h, 6.0, None).unwrap();
        for (from, out, to, inp) in [(w, "N", r, "x"), (d, "N", r, "y"), (r, "R", m, "profile"), (x, "N", m, "x"), (y, "N", m, "y")] {
            wire(&mut g, from, out, to, inp).unwrap();
        }
        for (from, out, to, inp) in [(m, "P", e, "profile"), (h, "N", e, "height"), (ext, "S", cut, "A"), (e, "S", cut, "B")] {
            wire(&mut g, from, out, to, inp).unwrap();
        }
        let report = g.check();
        assert!(report.is_ok(), "{report}");
        assert!(report.results[0].starts_with(&format!("n{} SolidDifference: solid, volume 720,", cut.0)), "{report}");
        assert!(report.results[0].ends_with("16 vertices, 24 edges, 12 faces, in 2 SEPARATE PIECES"), "{report}");
    }

    #[test]
    fn inspect_shows_steps_that_check_leaves_out() {
        let text = "
            n0 = Slider(value=20, range=0..100)
            n1 = Rectangle(x=n0.N)
            n2 = Slider(value=3, range=0..20)
            n3 = Series(start=n2.N, count=n2.N)
            n4 = Circle()
            n5 = Move(profile=n4.C, x=n3.S, y=n2.N)
            n6 = Difference(outer=n1.R, holes=n5.P)
            n7 = Extrude(profile=n6.P)
            n8 = Rectangle(x=n9.N)
            n9 = Slider(value=0, range=0..1)
        ";
        let mut g = Graph::from_text(text).unwrap();
        let mut inspect = |n: usize| g.inspect(NodeId(n)).unwrap_or_else(|e| e);
        // The holes overlap (1 apart, radius 1): the failure is at n6, and
        // the step before shows why.
        assert!(inspect(6).starts_with("n6 = Difference(outer=n1.R, holes=n5.P)   # ERROR:"), "{}", inspect(6));
        assert_eq!(
            inspect(5),
            "n5 = Move(profile=n4.C, x=n3.S, y=n2.N)\nP (Profile): 3 items\n  [0] profile: circle at (3, 3) radius 1\n  \
[1] profile: circle at (4, 3) radius 1\n  [2] profile: circle at (5, 3) radius 1\n"
        );
        assert!(inspect(1).ends_with("R (Profile): 1 item\n  [0] profile: 4 corners, x 0 to 20, y 0 to 5\n"), "{}", inspect(1));
        assert!(inspect(7).contains("ERROR: upstream Difference failed\nS (Solid): 0 items\n"), "{}", inspect(7));
        assert!(inspect(42).starts_with("there is no node n42"));
    }

    #[test]
    fn inspect_cuts_long_lists_short() {
        let mut g = Graph::from_text("n0 = Slider(value=40, range=0..100)\nn1 = Series(count=n0.N)").unwrap();
        let s = g.inspect(NodeId(1)).unwrap();
        assert!(s.contains("S (Number): 40 items") && s.ends_with("  [11] 11\n  … and 28 more\n"), "{s}");
    }

    #[test]
    fn every_result_passes_the_brep_array_checks() {
        // The turned-parts mix: cylinders, cones, tori and spheres all export.
        let text = "
            n0 = Polygon(radius=n1.N, sides=n2.N)
            n1 = Slider(value=4, range=0..10)
            n2 = Slider(value=3, range=3..10)
            n3 = Move(profile=n0.P, x=n4.N, y=n4.N)
            n4 = Slider(value=6, range=0..10)
            n5 = Revolve(profile=n3.P)
            n6 = Sphere(x=0, y=0, z=0, radius=n1.N)
        ";
        let report = Graph::from_text(text).unwrap().check();
        assert!(report.is_ok(), "{report}");
        assert_eq!(report.results.len(), 2);
    }

    #[test]
    fn catalog_lists_every_node_type_with_ports() {
        let c = catalog();
        assert_eq!(c.lines().count(), 2 * (NODE_NAMES.len() + library_parts().len()));
        assert!(c.contains("Extrude(profile: Profile, height: Number = 1) -> S: Solid\n    Extrude a profile"));
        assert!(c.contains("Slider() -> N: Number [value=1, range=0..10]"));
        assert!(c.contains("Volume(solid: Solid) -> V: Number, A: Number"));
    }

    #[test]
    fn numbers_print_short() {
        assert_eq!([num(800.0), num(2.5), num(1.0 / 3.0), num(-0.00001)], ["800", "2.5", "0.3333", "0"]);
    }
}
