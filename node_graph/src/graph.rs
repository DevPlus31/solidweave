//! The graph: nodes + wires, with incremental, cached evaluation.
//!
//! Every edit (UI, script or AI) goes through these few methods:
//!   add_node · connect · disconnect · set_input · set_number · set_state ·
//!   set_label · remove_node · set_kernel
//! An AI reaches them through `command::Command`, which names ports instead
//! of numbering them and explains every refusal.

use crate::formula::{Formula, Setting};
use crate::kernel::{Kernel, MiniBrep};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use crate::nodes::NodeType;
use crate::part::{Part, PartNode};
use crate::path::Path;
use crate::pick::{Picks, Route};
use crate::kernel::Solid;
use crate::value::{Data, Kind, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wire {
    pub from: NodeId,
    pub out_port: usize,
    pub to: NodeId,
    pub in_port: usize,
}

#[derive(Clone)]
pub struct Node {
    /// Shared with copies of the graph, so never changed in place.
    ty: Arc<dyn NodeType>,
    /// What the user or an AI calls this node ("board width"), if anything.
    label: Option<String>,
    /// Number inputs set by a formula, by port. Each output a formula reads
    /// is also a wire into that port, so dependencies are all in the wires.
    formulas: BTreeMap<usize, Setting>,
    /// Cached output lists, valid while `dirty` is false.
    pub outputs: Vec<Data>,
    pub error: Option<String>,
    dirty: bool,
    /// The last edit that this node's outputs depend on, see `next_stamp`.
    /// Two copies of a node with the same stamp give the same outputs.
    stamp: u64,
}

impl Node {
    fn new(ty: Box<dyn NodeType>) -> Self {
        Self { ty: ty.into(), label: None, formulas: BTreeMap::new(), outputs: Vec::new(), error: None, dirty: true, stamp: next_stamp() }
    }
}

/// A clone is cheap: it shares settings and outputs, solids included, and
/// neither graph sees the other's later edits. So a clone can be evaluated on
/// another thread, and the original `adopt` what it finds.
#[derive(Clone)]
pub struct Graph {
    nodes: Vec<Option<Node>>, // None = removed (keeps ids stable)
    wires: Vec<Wire>,
    /// The parts defined in this graph, each after those it uses.
    parts: Vec<Arc<Part>>,
    /// The one geometry backend every node in this graph uses.
    kernel: Arc<dyn Kernel>,
    /// How many node solves the last evaluate() performed (shows caching).
    pub last_solve_count: usize,
    /// The stamp of the last edit that can change any result.
    stamp: u64,
}

/// A number for an edit that no other edit in this process has, whichever
/// graph it is made to.
fn next_stamp() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

impl Default for Graph {
    fn default() -> Self {
        Self::with_kernel(MiniBrep)
    }
}

impl Graph {
    /// An empty graph on the default mini_brep kernel.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_kernel(kernel: impl Kernel + 'static) -> Self {
        Self { nodes: Vec::new(), wires: Vec::new(), parts: Vec::new(), kernel: Arc::new(kernel), last_solve_count: 0, stamp: next_stamp() }
    }

    pub fn kernel(&self) -> &dyn Kernel {
        self.kernel.as_ref()
    }

    // ───────────────────────── Editing ─────────────────────────

    /// Swap the geometry backend. Every node recomputes on the next evaluate,
    /// since any of them may hold solids from the old kernel.
    pub fn set_kernel(&mut self, kernel: impl Kernel + 'static) {
        self.kernel = Arc::new(kernel);
        self.mark_all_dirty(self.node_ids());
    }

    /// The parts defined in this graph, each after those it uses.
    pub fn parts(&self) -> &[Arc<Part>] {
        &self.parts
    }

    pub(crate) fn set_parts(&mut self, parts: Vec<Arc<Part>>) {
        self.parts = parts;
    }

    /// A new node of the type called `name`: a built-in one, one of the
    /// library's parts or one defined in this graph.
    pub fn create(&self, name: &str) -> Option<Box<dyn NodeType>> {
        let own = self.parts.iter().find(|p| p.name() == name);
        own.map(|p| Box::new(PartNode(Arc::clone(p))) as _).or_else(|| crate::nodes::create(name))
    }

    /// Defines a part, or replaces the one of that name, wherever it is used.
    /// `body` is a graph's text. Refused, and nothing changed, if any use of
    /// the part would no longer fit.
    pub fn define_part(&mut self, name: &str, about: &str, body: &str) -> Result<(), String> {
        if body.lines().any(|l| matches!(l.split_whitespace().next(), Some("part" | "end"))) {
            return Err("give only the lines between 'part' and 'end'; define one part at a time".into());
        }
        let about = if about.is_empty() { String::new() } else { format!(" \"{about}\"") };
        self.rewrite_parts(name, &format!("part {name}{about}\n{body}\nend\n"))
    }

    pub fn remove_part(&mut self, name: &str) -> Result<(), String> {
        if !self.parts.iter().any(|p| p.name() == name) {
            return Err(format!("no part is called '{name}'"));
        }
        self.rewrite_parts(name, "")
    }

    /// Reads the graph again with another text for one part.
    fn rewrite_parts(&mut self, name: &str, block: &str) -> Result<(), String> {
        let mut blocks: Vec<String> = self.parts.iter().map(|p| if p.name() == name { block.to_string() } else { p.to_text() }).collect();
        if !self.parts.iter().any(|p| p.name() == name) {
            blocks.push(block.to_string());
        }
        // The part comes first, so that the lines an error names are its own.
        blocks.sort_by_key(|b| b != block);
        let mut new = Graph::from_text(&format!("{}{}", blocks.concat(), self.nodes_text()))?;
        new.kernel = Arc::clone(&self.kernel);
        *self = new;
        Ok(())
    }

    pub fn add_node(&mut self, ty: Box<dyn NodeType>) -> NodeId {
        self.nodes.push(Some(Node::new(ty)));
        self.stamp = next_stamp();
        NodeId(self.nodes.len() - 1)
    }

    /// Adds a node under a chosen id, for reading a graph back from text with
    /// its ids unchanged.
    pub(crate) fn place_node(&mut self, id: NodeId, ty: Box<dyn NodeType>) -> Result<(), String> {
        if self.nodes.get(id.0).is_some_and(Option::is_some) {
            return Err(format!("n{} is defined twice", id.0));
        }
        if self.nodes.len() <= id.0 {
            self.nodes.resize_with(id.0 + 1, || None);
        }
        self.nodes[id.0] = Some(Node::new(ty));
        self.stamp = next_stamp();
        Ok(())
    }

    pub fn remove_node(&mut self, id: NodeId) -> Result<(), String> {
        self.node(id)?;
        let fed: Vec<(NodeId, usize)> = self.wires.iter().filter(|w| w.from == id).map(|w| (w.to, w.in_port)).collect();
        for (to, in_port) in fed {
            self.disconnect(to, in_port);
        }
        self.wires.retain(|w| w.to != id);
        self.nodes[id.0] = None;
        // What fed it may now be a result.
        self.stamp = next_stamp();
        Ok(())
    }

    /// Wire an output port to an input port. An input accepts one wire or one
    /// formula; connecting again replaces it.
    pub fn connect(&mut self, from: NodeId, out_port: usize, to: NodeId, in_port: usize) -> Result<(), String> {
        let out_kind = self.node(from)?.ty.outputs().get(out_port)
            .ok_or_else(|| format!("{from:?} has no output port {out_port}"))?.kind;
        let in_spec = self.node(to)?.ty.inputs().get(in_port).cloned()
            .ok_or_else(|| format!("{to:?} has no input port {in_port}"))?;
        if out_kind != in_spec.kind {
            return Err(format!("type mismatch: {out_kind:?} output → {:?} input '{}'", in_spec.kind, in_spec.name));
        }
        if from == to || self.downstream_of(to).contains(&from) {
            return Err("connection would create a cycle".into());
        }
        self.disconnect(to, in_port);
        self.wires.push(Wire { from, out_port, to, in_port });
        Ok(())
    }

    /// Puts an input back to its default: no wire and no formula.
    pub fn disconnect(&mut self, to: NodeId, in_port: usize) {
        self.wires.retain(|w| !(w.to == to && w.in_port == in_port));
        if let Some(node) = self.nodes.get_mut(to.0).and_then(Option::as_mut) {
            node.formulas.remove(&in_port);
        }
        self.mark_dirty(to);
    }

    /// Sets an input from text, as the text form writes it: another node's
    /// output (`n2.R`), which wires it; for a number also a constant (`90`) or
    /// a formula (`n0.N / 2 - 5`); for an outline a list of points (see
    /// `path`); or the input's default, which clears it.
    /// Lists in a formula pair up as they do in a node: the shorter ones repeat
    /// their last item. A refused text leaves the input as it was.
    pub fn set_input(&mut self, to: NodeId, in_port: usize, text: &str) -> Result<(), String> {
        let spec = self.node(to)?.ty.inputs().get(in_port).cloned().ok_or_else(|| format!("{to:?} has no input port {in_port}"))?;
        let text = text.trim();
        if text == spec.default.as_ref().map_or("∅".to_string(), Value::to_string) {
            self.disconnect(to, in_port);
            return Ok(());
        }
        let formula = match (Formula::parse(text), spec.kind) {
            (Ok(Formula::Pin(from, output)), _) => return self.connect(from, self.output_port(from, &output)?, to, in_port),
            (parsed, Kind::Number) => Setting::Number(parsed?),
            (_, Kind::Path) => Setting::Path(Path::parse(text)?),
            (_, Kind::Pick) => Setting::Pick(Picks::parse(text)?),
            (_, Kind::Route) => Setting::Route(Route::parse(text)?),
            (_, Kind::Text) => {
                let inside = text.strip_prefix('"').and_then(|t| t.strip_suffix('"'));
                let inside = inside.ok_or_else(|| format!("input '{}' takes a text in double quotes, not {text}", spec.name))?;
                if inside.contains(['"', '#', '\n', '\r']) {
                    return Err("a text cannot hold a double quote, a # or a new line".into());
                }
                Setting::Text(inside.to_string())
            }
            _ => return Err(format!("input '{}' takes a {:?}, so wire it from a node's output, such as n2.S; '{text}' is not one", spec.name, spec.kind)),
        };
        // The default, written another way.
        if spec.default.is_some_and(|d| d.to_string() == formula.to_string()) {
            self.disconnect(to, in_port);
            return Ok(());
        }
        let downstream = self.downstream_of(to);
        let mut wires = Vec::new();
        for (from, output) in formula.pins() {
            let out_port = self.output_port(from, output)?;
            let kind = self.node(from)?.ty.outputs()[out_port].kind;
            if kind != Kind::Number {
                return Err(format!("type mismatch: n{}.{output} is a {kind:?}, and formulas work on numbers", from.0));
            }
            if from == to || downstream.contains(&from) {
                return Err("connection would create a cycle".into());
            }
            wires.push(Wire { from, out_port, to, in_port });
        }
        self.disconnect(to, in_port);
        self.wires.extend(wires);
        self.nodes[to.0].as_mut().expect("checked above").formulas.insert(in_port, formula);
        Ok(())
    }

    pub(crate) fn output_port(&self, id: NodeId, name: &str) -> Result<usize, String> {
        let node = self.nodes.get(id.0).and_then(Option::as_ref).ok_or_else(|| format!("no node n{}", id.0))?;
        node.ty.outputs().iter().position(|p| p.name == name).ok_or_else(|| format!("n{} has no output '{name}'", id.0))
    }

    /// Change a slider. Only it and nodes downstream of it will recompute.
    pub fn set_number(&mut self, id: NodeId, value: f64) -> Result<(), String> {
        let node = self.nodes.get_mut(id.0).and_then(Option::as_mut).ok_or("no such node")?;
        node.ty = node.ty.with_number(value).ok_or_else(|| format!("{} has no settable value", node.ty.name()))?.into();
        self.mark_dirty(id);
        Ok(())
    }

    /// Change one `key=value` setting of a node, as its text form writes it
    /// (a Slider's `value` or `range`). The node and its downstream recompute.
    pub fn set_state(&mut self, id: NodeId, key: &str, value: &str) -> Result<(), String> {
        let node = self.nodes.get_mut(id.0).and_then(Option::as_mut).ok_or_else(|| format!("no node n{}", id.0))?;
        node.ty = node.ty.with_state(key, value)?.into();
        self.mark_dirty(id);
        Ok(())
    }

    /// Names a node, so that a reader can tell one Slider from another; an
    /// empty name removes it. Names are only for reading: wires use ids, two
    /// nodes may share a name, and nothing recomputes.
    pub fn set_label(&mut self, id: NodeId, label: &str) -> Result<(), String> {
        const MAX_CHARS: usize = 60;
        let node = self.nodes.get_mut(id.0).and_then(Option::as_mut).ok_or_else(|| format!("no node n{}", id.0))?;
        let label = label.trim();
        // The text form quotes names and starts comments with '#'.
        if label.chars().any(|c| matches!(c, '"' | '#') || c.is_control()) {
            return Err("a name cannot contain \", # or a line break".into());
        }
        if label.chars().count() > MAX_CHARS {
            return Err(format!("a name can have at most {MAX_CHARS} characters"));
        }
        node.label = (!label.is_empty()).then(|| label.to_string());
        Ok(())
    }

    // ─────────────────────── Evaluation ────────────────────────

    /// Whether an edit since the last `evaluate` left something to recompute.
    pub fn is_stale(&self) -> bool {
        self.nodes.iter().flatten().any(|n| n.dirty)
    }

    /// Which edit the results depend on. Equal stamps mean equal results, even
    /// for a clone or after the graph was replaced by another; names and
    /// refused edits leave it alone.
    pub fn stamp(&self) -> u64 {
        self.stamp
    }

    /// Takes over what `from`, a clone of this graph, has evaluated. A node
    /// that an edit on either side has reached since the clone was made stays
    /// as it is, to be recomputed.
    pub fn adopt(&mut self, from: Graph) {
        self.last_solve_count = from.last_solve_count;
        for (mine, theirs) in self.nodes.iter_mut().zip(from.nodes) {
            if let (Some(mine), Some(theirs)) = (mine, theirs)
                && mine.dirty
                && !theirs.dirty
                && mine.stamp == theirs.stamp
            {
                (mine.outputs, mine.error, mine.dirty) = (theirs.outputs, theirs.error, false);
            }
        }
    }

    /// Recompute dirty nodes in dependency order. Errors stay local to the
    /// failing node; its downstream nodes receive empty data (like Grasshopper's
    /// red/orange components) instead of the whole graph failing.
    pub fn evaluate(&mut self) {
        self.evaluate_while(|| true);
    }

    /// `evaluate`, but stops before the next node once `go_on` says no; true
    /// if it finished. What is done by then is kept.
    pub fn evaluate_while(&mut self, go_on: impl Fn() -> bool) -> bool {
        let kernel = Arc::clone(&self.kernel);
        self.evaluate_on(kernel.as_ref(), go_on)
    }

    pub(crate) fn evaluate_on(&mut self, kernel: &dyn Kernel, go_on: impl Fn() -> bool) -> bool {
        self.last_solve_count = 0;
        for id in self.topological_order() {
            if !self.nodes[id.0].as_ref().unwrap().dirty {
                continue;
            }
            if !go_on() {
                return false;
            }
            let target = self.nodes[id.0].as_ref().unwrap();
            let specs = target.ty.inputs();
            let mut inputs: Vec<Data> = Vec::with_capacity(specs.len());
            // Why the node cannot run: a failed source, or else a formula.
            let failed = self.wires.iter().filter(|w| w.to == id).filter_map(|w| self.nodes[w.from.0].as_ref()).find(|n| n.error.is_some());
            let mut error = failed.map(|src| format!("upstream {} failed", src.ty.name()));
            for (p, spec) in specs.iter().enumerate() {
                inputs.push(match (target.formulas.get(&p), self.wires.iter().find(|w| w.to == id && w.in_port == p)) {
                    (Some(formula), _) => self.formula_values(formula).unwrap_or_else(|e| {
                        error.get_or_insert(format!("{} = {formula} {e}", spec.name));
                        Vec::new()
                    }),
                    (None, Some(w)) => self.output(w.from, w.out_port).to_vec(),
                    (None, None) => spec.default.clone().into_iter().collect(),
                });
            }

            let node = self.nodes[id.0].as_mut().unwrap();
            node.dirty = false;
            self.last_solve_count += 1;
            let n_out = node.ty.outputs().len();
            match error {
                Some(e) => {
                    node.outputs = vec![Vec::new(); n_out];
                    node.error = Some(e);
                }
                None => match node.ty.solve_lists(kernel, &inputs) {
                    Ok(out) => {
                        node.outputs = out;
                        node.error = None;
                    }
                    Err(e) => {
                        node.outputs = vec![Vec::new(); n_out];
                        node.error = Some(e);
                    }
                },
            }
        }
        true
    }

    /// A formula's value for each item of the lists it reads.
    fn formula_values(&self, formula: &Setting) -> Result<Data, String> {
        let lists: Vec<(NodeId, &str, Vec<f64>)> = formula
            .pins()
            .into_iter()
            .map(|(id, name)| {
                let port = self.output_port(id, name)?;
                let numbers = self.output(id, port).iter().map(Value::as_number).collect::<Result<_, _>>()?;
                Ok((id, name, numbers))
            })
            .collect::<Result<_, String>>()?;
        if lists.iter().any(|l| l.2.is_empty()) {
            return Ok(Vec::new());
        }
        (0..lists.iter().map(|l| l.2.len()).max().unwrap_or(1))
            .map(|i| {
                let pin = |id: NodeId, name: &str| {
                    let (_, _, numbers) = lists.iter().find(|l| (l.0, l.1) == (id, name)).expect("one of its own pins");
                    numbers[i.min(numbers.len() - 1)]
                };
                formula.value(&pin)
            })
            .collect()
    }

    /// A copy in which the slider `id` gives `value`, to see what would
    /// happen; what depends on it is recomputed on `evaluate`. The copy is
    /// for reading results: its text still has the slider's own value.
    pub(crate) fn trial(&self, id: NodeId, value: f64) -> Graph {
        let mut copy = self.clone();
        copy.force(id, value);
        copy
    }

    /// Makes the slider `id` give `value` until it is next recomputed, whatever
    /// its own value and range say.
    pub(crate) fn force(&mut self, id: NodeId, value: f64) {
        self.mark_dirty(id);
        if let Some(slider) = self.nodes[id.0].as_mut() {
            (slider.outputs, slider.error, slider.dirty) = (vec![vec![Value::Number(value)]], None, false);
        }
    }

    /// A node's output list; empty for a node not evaluated yet, a removed
    /// node or a missing port.
    pub fn output(&self, id: NodeId, port: usize) -> &[Value] {
        self.nodes.get(id.0).and_then(Option::as_ref).and_then(|n| n.outputs.get(port)).map_or(&[], Vec::as_slice)
    }

    pub fn error(&self, id: NodeId) -> Option<&str> {
        self.nodes.get(id.0)?.as_ref()?.error.as_deref()
    }

    // ─────────────────────────── Reading ───────────────────────────

    /// Live nodes in id order.
    pub fn node_ids(&self) -> Vec<NodeId> {
        (0..self.nodes.len()).filter(|&i| self.nodes[i].is_some()).map(NodeId).collect()
    }

    pub fn node_type(&self, id: NodeId) -> Option<&dyn NodeType> {
        Some(self.nodes.get(id.0)?.as_ref()?.ty.as_ref())
    }

    /// The node's name, if it was given one.
    pub fn label(&self, id: NodeId) -> Option<&str> {
        self.nodes.get(id.0)?.as_ref()?.label.as_deref()
    }

    /// The formula or constant an input is set to, if it is.
    pub fn formula(&self, id: NodeId, in_port: usize) -> Option<String> {
        self.nodes.get(id.0)?.as_ref()?.formulas.get(&in_port).map(Setting::to_string)
    }

    /// Whether an input has a wire or a formula rather than its default.
    pub fn is_set(&self, id: NodeId, in_port: usize) -> bool {
        self.wires.iter().any(|w| w.to == id && w.in_port == in_port)
            || self.nodes.get(id.0).and_then(Option::as_ref).is_some_and(|n| n.formulas.contains_key(&in_port))
    }

    /// Every wire, including one for each output a formula reads: several may
    /// then lead into the same input.
    pub fn wires(&self) -> &[Wire] {
        &self.wires
    }

    /// The graph's results: solids that no other solid-making node consumes.
    /// A boolean's inputs (the block and the cutter) are steps, not results.
    pub fn result_solids(&self) -> Vec<(NodeId, Arc<dyn Solid>)> {
        let mut out = Vec::new();
        for id in self.node_ids() {
            if !self.wires.iter().any(|w| w.from == id && self.makes_solids(w.to)) {
                out.extend(self.solids_of(id).into_iter().map(|s| (id, s)));
            }
        }
        out
    }

    /// Whether a node is of a type that makes solids.
    pub(crate) fn makes_solids(&self, id: NodeId) -> bool {
        self.node_type(id).is_some_and(|t| t.outputs().iter().any(|p| p.kind == Kind::Solid))
    }

    /// Every solid on a node's outputs.
    pub fn solids_of(&self, id: NodeId) -> Vec<Arc<dyn Solid>> {
        let ports = self.node_type(id).map_or(0, |t| t.outputs().len());
        (0..ports)
            .flat_map(|p| self.output(id, p))
            .filter_map(|v| if let Value::Solid(s) = v { Some(Arc::clone(s)) } else { None })
            .collect()
    }

    // ─────────────────── Text form (for AI / diff / save) ───────────────────

    /// A compact, readable description of the whole graph — what an LLM
    /// reads before editing it, and what a reviewer sees as a diff.
    pub fn to_text(&self) -> String {
        self.parts.iter().map(|p| p.to_text()).collect::<String>() + &self.nodes_text()
    }

    fn nodes_text(&self) -> String {
        let mut s = String::new();
        for id in self.topological_order() {
            let node = self.nodes[id.0].as_ref().unwrap();
            let args: Vec<String> = node.ty.inputs().iter().enumerate().map(|(p, spec)| {
                let src = match (node.formulas.get(&p), self.wires.iter().find(|w| w.to == id && w.in_port == p)) {
                    (Some(formula), _) => formula.to_string(),
                    (None, Some(w)) => {
                        let from = self.nodes[w.from.0].as_ref().unwrap();
                        format!("n{}.{}", w.from.0, from.ty.outputs()[w.out_port].name)
                    }
                    (None, None) => match &spec.default {
                        Some(v) => v.to_string(),
                        None => "∅".into(),
                    },
                };
                format!("{}={src}", spec.name)
            }).collect();
            let name = node.label.as_ref().map(|l| format!("name=\"{l}\""));
            let args = name.into_iter().chain(node.ty.state()).chain(args).collect::<Vec<_>>().join(", ");
            let _ = write!(s, "n{} = {}({args})", id.0, node.ty.name());
            if let Some(e) = &node.error {
                let _ = write!(s, "   # ERROR: {e}");
            }
            s.push('\n');
        }
        s
    }

    // ───────────────────────── Internals ─────────────────────────

    fn node(&self, id: NodeId) -> Result<&Node, String> {
        self.nodes.get(id.0).and_then(Option::as_ref).ok_or_else(|| format!("no node {id:?}"))
    }

    pub(crate) fn downstream_of(&self, start: NodeId) -> HashSet<NodeId> {
        let mut seen = HashSet::new();
        let mut queue = VecDeque::from([start]);
        while let Some(n) = queue.pop_front() {
            for w in self.wires.iter().filter(|w| w.from == n) {
                if seen.insert(w.to) {
                    queue.push_back(w.to);
                }
            }
        }
        seen
    }

    fn mark_dirty(&mut self, id: NodeId) {
        self.mark_all_dirty(std::iter::once(id).chain(self.downstream_of(id)).collect());
    }

    fn mark_all_dirty(&mut self, ids: Vec<NodeId>) {
        self.stamp = next_stamp();
        for id in ids {
            if let Some(node) = self.nodes.get_mut(id.0).and_then(Option::as_mut) {
                (node.dirty, node.stamp) = (true, self.stamp);
            }
        }
    }

    /// Kahn's algorithm. Cycles are rejected in `connect`, so this always
    /// covers every live node.
    fn topological_order(&self) -> Vec<NodeId> {
        let live: Vec<NodeId> =
            (0..self.nodes.len()).filter(|&i| self.nodes[i].is_some()).map(NodeId).collect();
        let mut indegree = vec![0usize; self.nodes.len()];
        for w in &self.wires {
            indegree[w.to.0] += 1;
        }
        let mut queue: VecDeque<NodeId> = live.iter().copied().filter(|n| indegree[n.0] == 0).collect();
        let mut order = Vec::with_capacity(live.len());
        while let Some(n) = queue.pop_front() {
            order.push(n);
            for w in self.wires.iter().filter(|w| w.from == n) {
                indegree[w.to.0] -= 1;
                if indegree[w.to.0] == 0 {
                    queue.push_back(w.to);
                }
            }
        }
        order
    }
}
