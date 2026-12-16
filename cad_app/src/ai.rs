//! The AI assistant: Claude edits the graph through node_graph's commands.
//!
//! The model is given the node catalog, the graph's text form and a set of
//! tools that map one to one onto `node_graph::Command` (plus `patch`, several
//! of them applied together or not at all; `write_graph`, which replaces the
//! graph through `Graph::from_text`; `check`; `check_fit`; and `render`, a
//! picture). It never edits geometry. When it says it is done, the graph is
//! checked; if anything is wrong the report goes back to it to fix, a few
//! times at most. That loop is `Assistant::receive`.
//!
//! This module holds the conversation logic only, free of network and UI
//! code, so recorded replies can test it. `send` does the HTTP request, on
//! a background thread in the app.

use crate::document::graph_text;
use crate::render::{self, Options};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use node_graph::{Command, Goal, Graph, NodeId, Report, Results, catalog};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;

/// Read from the environment, never stored.
pub const KEY_VAR: &str = "ANTHROPIC_API_KEY";
/// Overrides the model.
pub const MODEL_VAR: &str = "SOLIDWEAVE_MODEL";
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
/// Requests per prompt, so a confused model cannot loop forever.
const MAX_REQUESTS: usize = 25;
/// Times a failed check is sent back before giving up.
const MAX_FIX_ROUNDS: usize = 3;
/// Room for one reply. The model's thinking counts towards it, so a limit
/// that only fits the graph would cut replies off.
const MAX_TOKENS: usize = 16_000;
/// How long one request may take before it counts as failed.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// Seconds `check_fit` may take unless told otherwise, and at most. Someone is
/// waiting for the answer, so the first is short.
const FIT_SECONDS: (f64, f64) = (20.0, 300.0);

/// One line of the assistant panel.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// What the user asked.
    Prompt(String),
    /// The model's own words.
    Reply(String),
    /// A command that changed the graph.
    Edit(String),
    /// A command the graph refused, with why.
    Refused(String),
    /// A check the model asked for, or the one run when it finished.
    Check(String),
    /// The request failed or the loop was cut short.
    Error(String),
}

/// What the app should do after `start` or `receive`.
#[derive(Debug, PartialEq)]
pub enum Next {
    /// Post this body to the Messages API and pass the reply to `receive`.
    Send(Value),
    Done,
}

/// One conversation with the model.
#[derive(Clone)]
pub struct Assistant {
    model: String,
    messages: Vec<Value>,
    pub log: Vec<Entry>,
    requests: usize,
    fix_rounds: usize,
}

impl Assistant {
    pub fn new(model: impl Into<String>) -> Self {
        Self { model: model.into(), messages: Vec::new(), log: Vec::new(), requests: 0, fix_rounds: 0 }
    }

    /// Requests made for the current prompt.
    pub fn requests(&self) -> usize {
        self.requests
    }

    /// Times the current prompt's graph went back to the model to be fixed.
    pub fn fix_rounds(&self) -> usize {
        self.fix_rounds
    }

    /// Begins work on a prompt. Earlier prompts stay in the conversation, so
    /// "make it taller" refers to the last part.
    pub fn start(&mut self, prompt: &str, graph: &mut Graph) -> Next {
        self.log.push(Entry::Prompt(prompt.to_string()));
        self.requests = 0;
        self.fix_rounds = 0;
        let state = state(graph);
        self.messages.push(json!({ "role": "user", "content": format!("{prompt}\n\n{state}") }));
        self.next_request()
    }

    /// Handles one API reply: applies the tool calls it makes and says what
    /// to send next, if anything.
    pub fn receive(&mut self, graph: &mut Graph, reply: &Value) -> Next {
        if let Some(e) = reply.get("error") {
            let msg = e.get("message").and_then(Value::as_str).unwrap_or("unknown error");
            return self.fail(format!("API error: {msg}"));
        }
        let Some(content) = reply.get("content").and_then(Value::as_array) else {
            return self.fail(format!("unexpected reply: {reply}"));
        };
        // Neither of these is a finished answer, and a tool call in a reply
        // that was cut off may be missing its end, so run nothing from it.
        match reply.get("stop_reason").and_then(Value::as_str) {
            Some("max_tokens") => return self.fail("the reply was cut off because it was too long; try asking for less at once".into()),
            Some("refusal") => return self.fail("the model declined this request".into()),
            _ => {}
        }
        self.messages.push(json!({ "role": "assistant", "content": content }));
        let mut results = Vec::new();
        let before = graph.results_now();
        let mut last_edit = None;
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block["text"].as_str().unwrap_or("").trim();
                    if !text.is_empty() {
                        self.log.push(Entry::Reply(text.to_string()));
                    }
                }
                Some("tool_use") => {
                    let name = block["name"].as_str().unwrap_or("");
                    let ToolReply { entry, text, png } = run_tool(graph, name, &block["input"]);
                    let ok = !matches!(entry, Entry::Refused(_));
                    if matches!(entry, Entry::Edit(_)) {
                        last_edit = Some(results.len());
                    }
                    self.log.push(entry);
                    let content = match png {
                        None => json!(text),
                        Some(png) => json!([
                            { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": base64(&png) } },
                            { "type": "text", "text": text },
                        ]),
                    };
                    results.push(json!({
                        "type": "tool_result",
                        "tool_use_id": block["id"],
                        "content": content,
                        "is_error": !ok,
                    }));
                }
                _ => {}
            }
        }
        // Once for all the edits of a reply: each comparison evaluates the graph.
        if let Some(i) = last_edit {
            let text = format!("{}\n{}", results[i]["content"].as_str().unwrap_or(""), changes(graph, &before));
            results[i]["content"] = json!(text.trim_end());
        }
        if !results.is_empty() {
            self.messages.push(json!({ "role": "user", "content": results }));
            return self.next_request();
        }
        // The model has finished: check its work.
        let report = graph.check();
        self.log.push(Entry::Check(report.to_string()));
        if report.is_ok() {
            return Next::Done;
        }
        if self.fix_rounds == MAX_FIX_ROUNDS {
            return self.fail(format!("the graph still has problems after {MAX_FIX_ROUNDS} attempts to fix them"));
        }
        self.fix_rounds += 1;
        let text = format!("The check found problems. Fix them, or say why you cannot.\n\n{}", state(graph));
        self.messages.push(json!({ "role": "user", "content": text }));
        self.next_request()
    }

    /// Records that the request itself failed (network, key), and stops.
    pub fn failed(&mut self, error: String) {
        self.fail(error);
    }

    fn fail(&mut self, error: String) -> Next {
        self.log.push(Entry::Error(error));
        // A conversation must alternate and end with a reply, so drop the
        // turn that never got one.
        self.messages.clear();
        Next::Done
    }

    fn next_request(&mut self) -> Next {
        if self.requests == MAX_REQUESTS {
            return self.fail(format!("stopped after {MAX_REQUESTS} requests"));
        }
        self.requests += 1;
        Next::Send(json!({
            "model": self.model,
            "max_tokens": MAX_TOKENS,
            // Each request repeats the conversation so far; cached, the
            // repeated part costs a fraction of the price.
            "cache_control": { "type": "ephemeral" },
            "system": system_prompt(),
            "tools": tools(),
            "messages": self.messages,
        }))
    }
}

/// What a tool call gives back: the log entry for people, the text for the
/// model, and for `render` a PNG picture.
pub struct ToolReply {
    pub entry: Entry,
    pub text: String,
    pub png: Option<Vec<u8>>,
}

/// What edits made since `before` did to the results, for the model to read.
pub fn changes(graph: &mut Graph, before: &Results) -> String {
    let lines = graph.changes_since(before);
    if lines.is_empty() { "Results: unchanged\n".into() } else { format!("Results changed:\n  {}\n", lines.join("\n  ")) }
}

pub fn base64(bytes: &[u8]) -> String {
    BASE64_STANDARD.encode(bytes)
}

/// Runs one tool call on the graph. A `Refused` entry means the call failed
/// and changed nothing. Shared by the in-app assistant and the MCP server.
pub fn run_tool(graph: &mut Graph, name: &str, input: &Value) -> ToolReply {
    if name == "render" {
        return match picture_options(input).and_then(|o| render::render(graph, &o)) {
            Ok(p) => ToolReply { entry: Entry::Check(format!("looked at the part\n{}", p.legend)), text: p.legend, png: Some(p.png) },
            Err(e) => ToolReply { entry: Entry::Refused(e.clone()), text: e, png: None },
        };
    }
    let (entry, text) = run_text_tool(graph, name, input);
    ToolReply { entry, text, png: None }
}

/// An optional list of node ids.
fn node_list(input: &Value, key: &str) -> Result<Option<Vec<NodeId>>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let wrong = || format!("'{key}' must be a list of node ids such as [\"n3\"], got {v}");
            v.as_array().ok_or_else(wrong)?.iter().map(|n| n.as_str().ok_or_else(wrong).and_then(node_id)).collect::<Result<_, _>>().map(Some)
        }
    }
}

fn picture_options(input: &Value) -> Result<Options, String> {
    let text = |key: &str| match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().map(|s| Some(s.to_string())).ok_or_else(|| format!("'{key}' must be a string, got {v}")),
    };
    let nodes = |key: &str| node_list(input, key).map(Option::unwrap_or_default);
    Ok(Options { view: text("view")?, section: text("section")?, nodes: nodes("nodes")?, hide: nodes("hide")?, focus: nodes("focus")? })
}

fn check_fit(graph: &mut Graph, input: &Value) -> Result<String, String> {
    let seconds = match input.get("max_seconds") {
        None | Some(Value::Null) => FIT_SECONDS.0,
        Some(v) => v.as_f64().filter(|s| *s >= 0.0).ok_or_else(|| format!("'max_seconds' must be a number, got {v}"))?.min(FIT_SECONDS.1),
    };
    let sliders = node_list(input, "sliders")?;
    graph.check_fit(sliders.as_deref(), Duration::from_secs_f64(seconds)).map(|r| r.to_string())
}

/// The tools that answer in words alone.
fn run_text_tool(graph: &mut Graph, name: &str, input: &Value) -> (Entry, String) {
    if name == "check_fit" {
        return match check_fit(graph, input) {
            Ok(text) => (Entry::Check(text.clone()), text),
            Err(e) => (Entry::Refused(e.clone()), e),
        };
    }
    if name == "check" {
        let report = graph.check();
        return (Entry::Check(report.to_string()), report.to_string());
    }
    if name == "get_graph" {
        return (Entry::Check("read the graph".into()), state(graph));
    }
    if name == "inspect" {
        let id = input.get("node").and_then(Value::as_str).ok_or_else(|| "inspect needs a string 'node'".to_string()).and_then(node_id);
        return match id.and_then(|id| graph.inspect(id)) {
            Ok(text) => (Entry::Check(text.clone()), text),
            Err(e) => (Entry::Refused(e.clone()), e),
        };
    }
    if name == "write_graph" {
        let text = input["text"].as_str().unwrap_or("");
        return match Graph::from_text(text) {
            Ok(g) => {
                *graph = g;
                let n = graph.node_ids().len();
                (Entry::Edit(format!("wrote a new graph of {n} nodes")), format!("the graph now has {n} nodes"))
            }
            Err(e) => (Entry::Refused(e.clone()), e),
        };
    }
    if name == "patch" {
        return match patch(graph, input) {
            Ok(done) => {
                // Not the whole report: what changed is told by `changes`.
                let Report { problems, notes, .. } = graph.check();
                let list = |title: &str, lines: Vec<String>| if lines.is_empty() { String::new() } else { format!("\n{title}:\n  {}", lines.join("\n  ")) };
                let problems = if problems.is_empty() { vec!["none".to_string()] } else { problems };
                (Entry::Edit(done.clone()), format!("{done}{}{}", list("Problems", problems), list("Notes", notes)))
            }
            Err(e) => (Entry::Refused(e.clone()), e),
        };
    }
    match command(name, input).and_then(|c| graph.apply(&c)) {
        Ok(msg) => (Entry::Edit(msg.clone()), msg),
        Err(e) => (Entry::Refused(e.clone()), e),
    }
}

/// Applies a list of commands together: if one is refused, the graph goes
/// back to how it was. `add_node` may name its node with `as`, and later
/// commands in the list use that name as a node id, since the real id is not
/// known until the patch is applied.
fn patch(graph: &mut Graph, input: &Value) -> Result<String, String> {
    let ops = input.get("ops").and_then(Value::as_array).filter(|o| !o.is_empty()).ok_or("patch needs a non-empty list 'ops'")?;
    let before = graph_text(graph);
    let mut names = HashMap::new();
    let mut done = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        match patch_op(graph, op, &mut names) {
            Ok(msg) => done.push(msg),
            Err(e) => {
                *graph = Graph::from_text(&before).map_err(|e| format!("could not undo a refused patch: {e}"))?;
                return Err(format!("op {} of {}: {e}. Nothing was changed.", i + 1, ops.len()));
            }
        }
    }
    Ok(done.join("\n"))
}

fn patch_op(graph: &mut Graph, op: &Value, names: &mut HashMap<String, NodeId>) -> Result<String, String> {
    let kind = op.get("op").and_then(Value::as_str).ok_or("it needs a string 'op'")?;
    let mut input = op.clone();
    for key in ["node", "from", "to", "input"] {
        let Some(text) = op.get(key).and_then(Value::as_str) else { continue };
        let (node, port) = text.split_once('.').map_or((text, None), |(n, p)| (n, Some(p)));
        if let Some(id) = names.get(node.trim()) {
            input[key] = json!(port.map_or(format!("n{}", id.0), |p| format!("n{}.{p}", id.0)));
        }
    }
    if let Some(formula) = op.get("formula").and_then(Value::as_str) {
        input["formula"] = json!(with_node_ids(formula, names));
    }
    let name = match op.get("as") {
        None | Some(Value::Null) => None,
        Some(_) if kind != "add_node" => return Err("only add_node takes 'as'".into()),
        Some(v) => {
            let name = v.as_str().map(str::trim).filter(|n| !n.is_empty() && !n.contains('.') && node_id(n).is_err());
            let name = name.ok_or_else(|| format!("'as' must be a name such as width, not a node id, got {v}"))?;
            if names.contains_key(name) {
                return Err(format!("the name '{name}' is already used in this patch"));
            }
            Some(name.to_string())
        }
    };
    if kind == "find_slider" {
        return Err("find_slider cannot be part of a patch; call it by itself".into());
    }
    let msg = graph.apply(&command(kind, &input)?)?;
    if let (Some(name), Some(id)) = (name, graph.node_ids().last()) {
        names.insert(name, *id); // a new node always gets the highest id
    }
    Ok(msg)
}

/// A formula with the names given in a patch replaced by node ids:
/// `width.N / 2` becomes `n7.N / 2`.
fn with_node_ids(formula: &str, names: &HashMap<String, NodeId>) -> String {
    if formula.trim_start().starts_with('"') {
        return formula.to_string(); // a text, not a formula
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = String::new();
    let mut rest = formula;
    while !rest.is_empty() {
        let end = rest.find(|c| !word(c)).unwrap_or(rest.len());
        let (name, after) = rest.split_at(end);
        match names.get(name).filter(|_| after.starts_with('.')) {
            Some(id) => out.push_str(&format!("n{}", id.0)),
            None => out.push_str(name),
        }
        let next = after.find(word).unwrap_or(after.len());
        out.push_str(&after[..next]);
        rest = &after[next..];
        // What follows a point is a port, or the digits of a number.
        if out.ends_with('.') {
            let end = rest.find(|c| !word(c)).unwrap_or(rest.len());
            out.push_str(&rest[..end]);
            rest = &rest[end..];
        }
    }
    out
}

/// The graph's text form and its check report, as the model reads them.
pub fn state(graph: &mut Graph) -> String {
    let report = graph.check();
    let text = graph.to_text();
    let text = if text.is_empty() { "(empty)\n".to_string() } else { text };
    format!("Current graph:\n{text}\nCheck:\n{report}")
}

pub fn system_prompt() -> String {
    format!(
        "You design mechanical parts in Solidweave, a parametric CAD system. A part is a dataflow graph of \
nodes; you edit the graph with the tools, never geometry directly.

How graphs work:
- Each line of the text form is one node: `n4 = Extrude(profile=n2.R, height=n3.N)`. An input is either \
wired from another node's output (`n2.R`), set to a number or a formula, or left at its default.
- Give every number the user may want to adjust a Slider, with a sensible range over which the part still works. \
Numbers that follow from others are formulas, right in the input: `x=n0.N / 2 - 5`, `radius=min(n1.N, 4)`. They know \
+ - * / and brackets, pi, sqrt, abs, round, floor, ceil, min, max, and sin, cos, tan, asin, acos, atan in degrees. \
Numbers that never change are constants: `y=90`. So a part that must stay centred, flush or clear of another does so by \
formula, not by two Sliders that happen to agree.
- Name every Slider after what it sets, and each finished part after what it is, with set_name or in the text form: \
`n3 = Slider(name=\"plate thickness\", value=6, range=1..20)`. The user sees the names in the editor. Wires always use ids.
- Lengths are in millimetres. Profiles lie on the XY plane; Extrude goes up along +Z.
- Draw a shape that is not a plain rectangle, circle or regular polygon with one Outline rather than by joining and \
cutting simple solids: rounded plates, slots, brackets, levers, gussets, ribs. Its points can be formulas, so it follows \
the Sliders. Keep a rounding within its sides with min(), such as `(n0.N, 0, min(n2.N, n0.N / 2))`.
- Anything round about one axis (knobs, domes, bottles, pulleys, bushings) is one Outline of half its cross-section, \
wall and hollow included, fed to Revolve: x is the distance from the axis, y the height. Flowing outlines (handles, \
bottles, vases) use smooth(x, y) points.
- Finish a solid the way it would be made: Shell hollows it to one wall, Fillet rounds edges and Chamfer bevels them. Cut and \
join first, then Shell, then round. Say which edges by where they are, such as edges=[vertical & outer] or [near(10, 0, 5)], \
never by number. If a radius is refused as too large, the message names the place: make it smaller with a formula, \
such as min(n0.N, n1.N / 3). For a case with rounded corners, round the vertical edges with a radius larger than the wall, \
then Shell it, or Shell first and round after.
- Pipes, handles and rails are a Sweep along a route; shapes that change on the way up are a Loft; letters are Text, extruded \
and then joined, cut or pressed in with Engrave. Real threads (Thread) are slow: use them only if the thread is to be printed.
- A building block used more than once (a screw boss, a hinge leaf, a foot) is a part: lines `part Name \"what it is\"` … \
`end` before the nodes in the text form, or define_part. Between them stands a graph of its own, with its own ids. Its \
named Sliders are the part's inputs: the value is the default, the range what it accepts. What it makes and does not use \
itself is its output: `S`, or if it makes several things, the name of each. Use it like any node type, `n7 = \
Boss(hole=2.5, height=n3.N)`, as often as needed, and place it with MoveSolid. Let it have its natural origin at 0, 0, 0. \
Parts for screws, nuts, washers, bearings and the holes they need are there already, at the end of the node types.
- To reach a weight, a volume or a size, do not guess at a Slider: find_slider works out its value.
- Every port carries a list. Feeding a list (from Series) into an input makes one result per item. Rows, grids and rings of \
solids come from LinearPattern and CircularPattern, then Fuse or CutAll; symmetric parts from Mirror and SolidUnion.
- Booleans (SolidUnion, SolidDifference, SolidIntersection) work on flat and \
curved faces at any angle: holes, counterbores, bosses, slots, ball pockets, slanted cuts, crossing pipes. \
Extrude and Revolve build upright solids; turn them with Rotate and place them with MoveSolid. \
Solids that only touch along a line or at a point cannot be joined: overlap them. A cut that goes right through \
gives a solid in separate pieces; the check says so, as it is seldom what is wanted.

Work like this: build the part with the tools (write_graph is quickest for a new part; patch for a \
change that takes several edits; the other tools for a single edit). Each edit's reply says how the results changed: one that is GONE, or a NEW one you \
did not mean to make, is usually a wire or node lost by mistake. Then call check and fix every problem it lists. \
Then look at it with render, from more than one side, and with a section if it has an inside: check cannot tell a wrong \
shape from a right one. If there are several parts, or Sliders with ranges that could break it, call check_fit. \
When a size or position is not what you meant, inspect the nodes that lead to it. Keep node ids stable when editing. When \
the check is clean, reply with one or two sentences saying what you made and which sliders matter.

Node types:
{}",
        catalog()
    )
}

pub fn tools() -> Value {
    let node = json!({ "type": "string", "description": "A node id such as n3" });
    let pin = |what: &str| json!({ "type": "string", "description": format!("{what}, written node.port, such as n2.R") });
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name": name,
            "description": description,
            "input_schema": { "type": "object", "properties": properties, "required": required },
        })
    };
    json!([
        tool(
            "write_graph",
            "Replace the whole graph with one written in the text form, one node per line. Best for building a new part.",
            json!({ "text": { "type": "string", "description": "The graph's text form" } }),
            &["text"],
        ),
        tool(
            "patch",
            "Apply several edits together: all of them, or none if one is refused. Returns every problem and how the results changed. \
Each op has the fields of the tool it is named after. add_node can also name its node with 'as'; later ops \
in the same patch use that name as the node id, e.g. {op: add_node, type: Slider, as: h}, {op: connect, from: h.N, to: n4.height}.",
            json!({ "ops": { "type": "array", "minItems": 1, "items": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["add_node", "remove_node", "connect", "set_input", "disconnect", "set_slider", "set_name", "define_part", "remove_part"] },
                    "type": { "type": "string", "description": "add_node: a node type from the catalog" },
                    "as": { "type": "string", "description": "add_node: a name for the new node within this patch" },
                    "node": node,
                    "from": pin("connect: the output"),
                    "to": pin("connect: the input"),
                    "input": pin("set_input, disconnect: the input"),
                    "formula": { "type": "string", "description": "set_input: a number or formula, or a path, picks, a route or a \"text\" as the node type shows; names given with 'as' work in it, e.g. h.N / 2" },
                    "value": { "type": "number" },
                    "min": { "type": "number" },
                    "max": { "type": "number" },
                    "name": { "type": "string", "description": "set_name: the node's name; define_part, remove_part: the part's" },
                    "about": { "type": "string", "description": "define_part" },
                    "text": { "type": "string", "description": "define_part" },
                },
                "required": ["op"],
            } } }),
            &["ops"],
        ),
        tool(
            "define_part",
            "Define a reusable part, or change its definition everywhere it is used. Then add nodes of that type.",
            json!({
                "name": { "type": "string", "description": "Letters and digits, starting with a capital, such as HingeLeaf" },
                "about": { "type": "string", "description": "One sentence: what it is, where its origin is" },
                "text": { "type": "string", "description": "A graph's text form, with ids of its own: named Sliders are the inputs, what it makes are the outputs" },
            }),
            &["name", "text"],
        ),
        tool("remove_part", "Remove the definition of a part that nothing uses.", json!({ "name": { "type": "string" } }), &["name"]),
        tool(
            "find_slider",
            "Find and set the value of a Slider at which a measure reaches a target, such as a weight, the volume a container \
holds, or a distance. Put a Volume node on the solid first; for what a container holds, on the solid cut out of it. Says how \
near it can get if it cannot reach it.",
            json!({
                "slider": node,
                "measure": { "type": "string", "description": "A formula over number outputs, such as n9.V / 1000 (cm3 from mm3) or n9.V * 0.00124 (grams of PLA)" },
                "target": { "type": "number" },
                "min": { "type": "number", "description": "Only look from here, not over the Slider's whole range" },
                "max": { "type": "number" },
            }),
            &["slider", "measure", "target"],
        ),
        tool("add_node", "Add a node. The reply gives its id and ports.", json!({ "type": { "type": "string", "description": "A node type from the catalog" } }), &["type"]),
        tool("remove_node", "Remove a node and its wires.", json!({ "node": node }), &["node"]),
        tool("connect", "Wire an output into an input, replacing any wire there.", json!({ "from": pin("The output"), "to": pin("The input") }), &["from", "to"]),
        tool(
            "set_input",
            "Set an input to a constant or a formula, or to what its kind takes: an Outline's path, a Fillet's edges, a Sweep's route, a Text's \"text\". Replaces any wire there.",
            json!({ "input": pin("The input"), "formula": { "type": "string", "description": "Such as 90, n0.N / 2 - 5 or max(n1.N, 3); for a path [(0, 0), (n0.N, 0, 5), (0, 20)], for edges [top & outer]" } }),
            &["input", "formula"],
        ),
        tool("disconnect", "Remove the wire or formula of an input, which goes back to its default.", json!({ "input": pin("The input") }), &["input"]),
        tool(
            "set_slider",
            "Set a Slider's value, and its range if min and max are given.",
            json!({ "node": node, "value": { "type": "number" }, "min": { "type": "number" }, "max": { "type": "number" } }),
            &["node", "value"],
        ),
        tool(
            "set_name",
            "Name a node after what it is or sets, such as 'plate thickness', for the user to read. An empty name removes it.",
            json!({ "node": node, "name": { "type": "string" } }),
            &["node", "name"],
        ),
        tool("check", "Evaluate the graph. Returns the solids it makes and every problem.", json!({}), &[]),
        tool("get_graph", "The whole graph in its text form, then what check returns. Long for a large part: after your own edits, check is enough.", json!({}), &[]),
        tool("inspect", "What one node makes, with sizes and positions: also steps that check does not list, such as a profile, a boolean's cutter or a list of numbers.", json!({ "node": node }), &["node"]),
        tool(
            "check_fit",
            "Check a part of several solids, and the Sliders' ranges: which solids overlap (touching is fine), then what goes \
wrong with each Slider at either end of its range, the others staying as they are. The graph is not changed.",
            json!({
                "sliders": { "type": "array", "items": node, "description": "Only try these Sliders; an empty list tries none. Default: all" },
                "max_seconds": { "type": "number", "description": "Stop trying Sliders after this long (default 20, at most 300); the report says which were not tried" },
            }),
            &[],
        ),
        tool(
            "render",
            "Look at the part: a picture, each node in its own colour, with a legend. No perspective, so sizes can be compared.",
            json!({
                "view": { "type": "string", "enum": render::view_names(), "description": "Where to look from; front is from -y, right from +x. Default: iso, from the front right and above" },
                "section": { "type": "string", "description": "Cut the part open at a plane such as y=0 and take away the viewer's side, to see inside" },
                "nodes": { "type": "array", "items": node, "description": "Draw only these nodes; also steps, such as a boolean's cutter. Default: all results" },
                "hide": { "type": "array", "items": node, "description": "Leave these nodes out" },
                "focus": { "type": "array", "items": node, "description": "Fill the picture with these nodes, to see a detail" },
            }),
            &[],
        ),
    ])
}

/// A tool call as a graph command.
pub fn command(name: &str, input: &Value) -> Result<Command, String> {
    let text = |key: &str| input.get(key).and_then(Value::as_str).ok_or_else(|| format!("{name} needs a string '{key}'"));
    let number = |key: &str| input.get(key).and_then(Value::as_f64);
    Ok(match name {
        "add_node" => Command::AddNode { name: text("type")?.to_string() },
        "remove_node" => Command::RemoveNode { node: node_id(text("node")?)? },
        "connect" => {
            let (from, output) = pin(text("from")?)?;
            let (to, input) = pin(text("to")?)?;
            Command::Connect { from, output, to, input }
        }
        "set_input" => {
            let (node, input) = pin(text("input")?)?;
            // A plain number is as good as its text.
            let value = number("formula").map_or_else(|| text("formula").map(str::to_string), |n| Ok(n.to_string()))?;
            Command::SetInput { node, input, value }
        }
        "disconnect" => {
            let (node, input) = pin(text("input")?)?;
            Command::Disconnect { node, input }
        }
        "set_slider" => Command::SetSlider {
            node: node_id(text("node")?)?,
            value: number("value").ok_or("set_slider needs a number 'value'")?,
            range: match (number("min"), number("max")) {
                (Some(lo), Some(hi)) => Some((lo, hi)),
                (None, None) => None,
                _ => return Err("give both min and max, or neither".into()),
            },
        },
        "define_part" => Command::DefinePart {
            name: text("name")?.to_string(),
            about: input.get("about").and_then(Value::as_str).unwrap_or("").to_string(),
            body: text("text")?.to_string(),
        },
        "remove_part" => Command::RemovePart { name: text("name")?.to_string() },
        "find_slider" => Command::Reach(Goal {
            slider: node_id(text("slider")?)?,
            measure: text("measure")?.to_string(),
            target: number("target").ok_or("find_slider needs a number 'target'")?,
            range: match (number("min"), number("max")) {
                (Some(lo), Some(hi)) => Some((lo, hi)),
                (None, None) => None,
                _ => return Err("give both min and max, or neither".into()),
            },
        }),
        "set_name" => Command::SetName { node: node_id(text("node")?)?, name: text("name")?.to_string() },
        _ => return Err(format!("there is no tool '{name}'")),
    })
}

fn node_id(s: &str) -> Result<NodeId, String> {
    let s = s.trim();
    s.strip_prefix('n').unwrap_or(s).parse().map(NodeId).map_err(|_| format!("'{s}' is not a node id like n3"))
}

/// `n2.R` → (n2, "R")
fn pin(s: &str) -> Result<(NodeId, String), String> {
    let (node, port) = s.split_once('.').ok_or_else(|| format!("'{s}' should be node.port, such as n2.R"))?;
    Ok((node_id(node)?, port.trim().to_string()))
}

/// Posts a request body to the Messages API. Blocking; run it off the UI thread.
pub fn send(key: &str, body: &Value) -> Result<Value, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build().into();
    let mut response = agent
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", key)
        .header("anthropic-version", "2023-06-01")
        .send_json(body)
        .map_err(|e| format!("request failed: {e}"))?;
    response.body_mut().read_json::<Value>().map_err(|e| format!("could not read the reply: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_use(id: &str, name: &str, input: Value) -> Value {
        json!({ "type": "tool_use", "id": id, "name": name, "input": input })
    }

    fn reply(content: Vec<Value>) -> Value {
        json!({ "role": "assistant", "content": content, "stop_reason": if content.iter().any(|b| b["type"] == "tool_use") { "tool_use" } else { "end_turn" } })
    }

    fn text(t: &str) -> Value {
        json!({ "type": "text", "text": t })
    }

    fn last_message(next: &Next) -> &Value {
        let Next::Send(body) = next else { panic!("expected a request, got {next:?}") };
        body["messages"].as_array().unwrap().last().unwrap()
    }

    const PLATE: &str = "n0 = Slider(value=30, range=1..100)\nn1 = Slider(value=20, range=1..100)\n\
n2 = Rectangle(x=n0.N, y=n1.N)\nn3 = Slider(value=5, range=1..20)\nn4 = Extrude(profile=n2.R, height=n3.N)";

    #[test]
    fn tool_calls_become_commands() {
        let ok = [
            ("add_node", json!({ "type": "Circle" }), Command::AddNode { name: "Circle".into() }),
            ("remove_node", json!({ "node": "n3" }), Command::RemoveNode { node: NodeId(3) }),
            (
                "connect",
                json!({ "from": "n2.R", "to": "4.profile" }),
                Command::Connect { from: NodeId(2), output: "R".into(), to: NodeId(4), input: "profile".into() },
            ),
            ("disconnect", json!({ "input": "n4.height" }), Command::Disconnect { node: NodeId(4), input: "height".into() }),
            ("set_input", json!({ "input": "n1.x", "formula": "n0.N / 2" }), Command::SetInput { node: NodeId(1), input: "x".into(), value: "n0.N / 2".into() }),
            ("set_input", json!({ "input": "n1.x", "formula": 90 }), Command::SetInput { node: NodeId(1), input: "x".into(), value: "90".into() }),
            (
                "find_slider",
                json!({ "slider": "n0", "measure": "n5.V", "target": 20, "min": 1, "max": 9 }),
                Command::Reach(Goal { slider: NodeId(0), measure: "n5.V".into(), target: 20.0, range: Some((1.0, 9.0)) }),
            ),
            ("define_part", json!({ "name": "Peg", "text": "n0 = Sphere()" }), Command::DefinePart { name: "Peg".into(), about: String::new(), body: "n0 = Sphere()".into() }),
            ("set_name", json!({ "node": "n0", "name": "width" }), Command::SetName { node: NodeId(0), name: "width".into() }),
            ("set_slider", json!({ "node": "n0", "value": 3 }), Command::SetSlider { node: NodeId(0), value: 3.0, range: None }),
            (
                "set_slider",
                json!({ "node": "n0", "value": 3, "min": 0, "max": 9.5 }),
                Command::SetSlider { node: NodeId(0), value: 3.0, range: Some((0.0, 9.5)) },
            ),
        ];
        for (name, input, expected) in ok {
            assert_eq!(command(name, &input), Ok(expected));
        }
        let bad = [
            ("connect", json!({ "from": "n2", "to": "n4.profile" }), "'n2' should be node.port"),
            ("remove_node", json!({ "node": "block" }), "'block' is not a node id"),
            ("set_slider", json!({ "node": "n0", "value": 3, "min": 0 }), "give both min and max"),
            ("set_slider", json!({ "node": "n0" }), "set_slider needs a number 'value'"),
            ("teleport", json!({}), "there is no tool 'teleport'"),
        ];
        for (name, input, expected) in bad {
            let err = command(name, &input).unwrap_err();
            assert!(err.starts_with(expected), "{name}: {err}");
        }
    }

    #[test]
    fn a_patch_builds_with_names_and_reports_problems() {
        let mut g = Graph::from_text(PLATE).unwrap();
        let ops = json!({ "ops": [
            { "op": "add_node", "type": "Slider", "as": "r" },
            { "op": "set_slider", "node": "r", "value": 3 },
            { "op": "add_node", "type": "Sphere", "as": "ball" },
            { "op": "connect", "from": "r.N", "to": "ball.radius" },
            { "op": "set_slider", "node": "n3", "value": 8 },
        ] });
        let ToolReply { entry, text, .. } = run_tool(&mut g, "patch", &ops);
        assert!(matches!(entry, Entry::Edit(_)), "{entry:?}");
        assert!(text.contains("wired n5.N into n6.radius") && text.ends_with("Problems:\n  none"), "{text}");
    }

    #[test]
    fn inspect_reads_one_node_and_is_not_an_edit() {
        let mut g = Graph::from_text(PLATE).unwrap();
        let ToolReply { entry, text, .. } = run_tool(&mut g, "inspect", &json!({ "node": "n2" }));
        assert!(matches!(entry, Entry::Check(_)) && text.contains("4 corners, x 0 to 30, y 0 to 20"), "{text}");
        assert!(matches!(run_tool(&mut g, "inspect", &json!({})).entry, Entry::Refused(_)));
    }

    #[test]
    fn a_refused_patch_changes_nothing() {
        let add = json!({ "op": "add_node", "type": "Slider", "as": "h" });
        let cases = [
            (json!([add, { "op": "remove_node", "node": "n4" }, { "op": "connect", "from": "h.N", "to": "n4.height" }]), "op 3 of 3: there is no node n4"),
            (json!([add, add]), "op 2 of 2: the name 'h' is already used"),
            (json!([{ "op": "add_node", "type": "Slider", "as": "n3" }]), "op 1 of 1: 'as' must be a name"),
            (json!([{ "op": "remove_node", "node": "n3", "as": "x" }]), "op 1 of 1: only add_node takes 'as'"),
            (json!([{ "op": "write_graph", "text": "" }]), "op 1 of 1: there is no tool 'write_graph'"),
            (json!([]), "patch needs a non-empty list"),
        ];
        for (ops, expected) in cases {
            let mut g = Graph::from_text(PLATE).unwrap();
            let before = g.to_text();
            let ToolReply { entry, text, .. } = run_tool(&mut g, "patch", &json!({ "ops": ops }));
            assert!(matches!(entry, Entry::Refused(_)) && text.starts_with(expected), "{text}");
            assert_eq!(g.to_text(), before);
        }
    }

    #[test]
    fn first_request_carries_the_catalog_tools_and_graph() {
        let mut g = Graph::from_text(PLATE).unwrap();
        let next = Assistant::new("test-model").start("make it 8 thick", &mut g);
        let Next::Send(body) = &next else { panic!() };
        assert_eq!(body["model"], "test-model");
        assert!(body["system"].as_str().unwrap().contains("Extrude(profile: Profile, height: Number = 1) -> S: Solid"));
        let tools: Vec<&str> = body["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(tools, ["write_graph", "patch", "define_part", "remove_part", "find_slider", "add_node", "remove_node", "connect", "set_input", "disconnect", "set_slider", "set_name", "check", "get_graph", "inspect", "check_fit", "render"]);
        let prompt = last_message(&next)["content"].as_str().unwrap();
        assert!(prompt.starts_with("make it 8 thick\n\nCurrent graph:\nn0 = Slider"), "{prompt}");
        assert!(prompt.contains("n4 Extrude: solid, volume 3000"), "{prompt}");
    }

    /// A recorded exchange: the model builds a plate, checks it, finishes.
    #[test]
    fn a_recorded_session_builds_a_part() {
        let mut g = Graph::new();
        let mut ai = Assistant::new("m");
        ai.start("a 30 x 20 x 5 plate", &mut g);
        let next = ai.receive(&mut g, &reply(vec![text("Building it."), tool_use("t1", "write_graph", json!({ "text": PLATE }))]));
        let result = &last_message(&next)["content"][0];
        assert_eq!((result["tool_use_id"].as_str(), result["is_error"].as_bool()), (Some("t1"), Some(false)));
        let next = ai.receive(&mut g, &reply(vec![tool_use("t2", "set_slider", json!({ "node": "n3", "value": 8 })), tool_use("t3", "check", json!({}))]));
        let results = last_message(&next)["content"].as_array().unwrap();
        assert_eq!(results.len(), 2, "one result per call, in one message");
        assert!(results[0]["content"].as_str().unwrap().ends_with("(+60.0%); box (0, 0, 0) to (30, 20, 8), was (0, 0, 0) to (30, 20, 5)"), "{}", results[0]);
        assert!(results[1]["content"].as_str().unwrap().contains("volume 4800"));
        assert_eq!(ai.receive(&mut g, &reply(vec![text("A 30 x 20 x 8 plate.")])), Next::Done);
        assert_eq!(g.result_solids()[0].1.volume(), 4800.0);
        assert!(matches!(&ai.log[..], [
            Entry::Prompt(_), Entry::Reply(_), Entry::Edit(_), Entry::Edit(_), Entry::Check(_), Entry::Reply(_), Entry::Check(_)
        ]), "{:#?}", ai.log);
    }

    #[test]
    fn a_reply_with_several_edits_is_told_once_what_they_did() {
        let mut g = Graph::from_text(PLATE).unwrap();
        let mut ai = Assistant::new("m");
        ai.start("another", &mut g);
        let next = ai.receive(&mut g, &reply(vec![
            tool_use("t1", "remove_node", json!({ "node": "n4" })),
            tool_use("t2", "add_node", json!({ "type": "Sphere" })),
            tool_use("t3", "set_slider", json!({ "node": "n9", "value": 1 })),
        ]));
        let results = last_message(&next)["content"].as_array().unwrap();
        let text = |i: usize| results[i]["content"].as_str().unwrap();
        assert!(!text(0).contains("Results") && !text(2).contains("Results"), "{results:?}");
        assert!(text(1).contains("GONE: n4 Extrude") && text(1).contains("NEW: n5 Sphere"), "{results:?}");
    }

    #[test]
    fn a_picture_goes_to_the_model_as_an_image() {
        let mut g = Graph::from_text(PLATE).unwrap();
        let mut ai = Assistant::new("m");
        ai.start("does it look right?", &mut g);
        let next = ai.receive(&mut g, &reply(vec![tool_use("t1", "render", json!({ "view": "top" }))]));
        let content = &last_message(&next)["content"][0]["content"];
        assert_eq!((content[0]["type"].as_str(), content[0]["source"]["media_type"].as_str()), (Some("image"), Some("image/png")));
        assert!(content[1]["text"].as_str().unwrap().contains("View top: right is +x, up is +y"), "{}", content[1]);
        assert!(matches!(ai.log.last(), Some(Entry::Check(t)) if !t.contains("iVBOR")));
    }

    #[test]
    fn a_patch_can_draw_an_outline() {
        let mut g = Graph::new();
        let ops = json!({ "ops": [
            { "op": "add_node", "type": "Slider", "as": "w" },
            { "op": "set_slider", "node": "w", "value": 30, "min": 10, "max": 60 },
            { "op": "add_node", "type": "Outline", "as": "shape" },
            { "op": "set_input", "input": "shape.path", "formula": "[(0, 0, 3), (w.N, 0, 3), (w.N, 10), arc(w.N / 2, 14), (0, 10)]" },
            { "op": "add_node", "type": "Extrude", "as": "plate" },
            { "op": "connect", "from": "shape.P", "to": "plate.profile" },
        ] });
        let reply = run_tool(&mut g, "patch", &ops);
        assert!(reply.text.contains("Problems:\n  none"), "{}", reply.text);
        assert!(g.to_text().contains("path=[(0, 0, 3), (n0.N, 0, 3), (n0.N, 10), arc(n0.N / 2, 14), (0, 10)]"), "{}", g.to_text());
        // A point that cannot be read changes nothing and says which it is.
        let reply = run_tool(&mut g, "set_input", &json!({ "input": "n1.path", "formula": "[(0, 0), (w, 0), (0, 5)]" }));
        assert!(matches!(reply.entry, Entry::Refused(_)) && reply.text.contains("point 2: 'w' is not known"), "{}", reply.text);
    }

    #[test]
    fn a_patch_can_use_its_own_names_in_formulas() {
        let mut g = Graph::from_text(PLATE).unwrap();
        let ops = json!([
            { "op": "add_node", "type": "Slider", "as": "w" },
            { "op": "add_node", "type": "Circle", "as": "hole" },
            { "op": "set_input", "input": "hole.x", "formula": "w.N / 2 - (w.N + 0.5) * n3.N" },
            { "op": "set_input", "input": "hole.y", "formula": -3 },
        ]);
        let reply = run_tool(&mut g, "patch", &json!({ "ops": ops }));
        assert!(matches!(reply.entry, Entry::Edit(_)), "{}", reply.text);
        let line = g.to_text().lines().find(|l| l.contains("Circle")).unwrap().to_string();
        assert!(line.contains("(x=n5.N / 2 - (n5.N + 0.5) * n3.N, y=-3, radius=1)"), "{line}");
        let reply = run_tool(&mut g, "set_input", &json!({ "input": "n6.x", "formula": "w.N" }));
        assert!(matches!(reply.entry, Entry::Refused(_)) && reply.text.contains("should be a node's output"), "{}", reply.text);
    }

    #[test]
    fn refused_calls_go_back_as_errors() {
        let mut g = Graph::from_text(PLATE).unwrap();
        let mut ai = Assistant::new("m");
        ai.start("taller", &mut g);
        let next = ai.receive(&mut g, &reply(vec![tool_use("t1", "set_slider", json!({ "node": "n3", "value": 50 }))]));
        let result = &last_message(&next)["content"][0];
        assert_eq!(result["is_error"], true);
        assert!(result["content"].as_str().unwrap().contains("outside n3's range 1..20"));
        assert!(matches!(ai.log.last(), Some(Entry::Refused(_))));
    }

    #[test]
    fn a_reply_cut_off_or_declined_runs_nothing_and_is_not_an_answer() {
        for (stop, expected) in [("max_tokens", "cut off"), ("refusal", "declined")] {
            let mut g = Graph::from_text(PLATE).unwrap();
            let before = g.to_text();
            let mut ai = Assistant::new("m");
            ai.start("a block", &mut g);
            let mut cut = reply(vec![tool_use("t1", "remove_node", json!({ "node": "n4" }))]);
            cut["stop_reason"] = json!(stop);
            assert_eq!(ai.receive(&mut g, &cut), Next::Done);
            assert!(matches!(ai.log.last(), Some(Entry::Error(e)) if e.contains(expected)), "{:?}", ai.log.last());
            assert_eq!(g.to_text(), before);
        }
    }

    #[test]
    fn problems_found_at_the_end_go_back_to_be_fixed() {
        let mut g = Graph::new();
        let mut ai = Assistant::new("m");
        ai.start("a block", &mut g);
        // The model forgets to wire the profile, then says it is done.
        ai.receive(&mut g, &reply(vec![tool_use("t1", "add_node", json!({ "type": "Extrude" }))]));
        let next = ai.receive(&mut g, &reply(vec![text("Done.")]));
        let msg = last_message(&next)["content"].as_str().unwrap();
        assert!(msg.starts_with("The check found problems."), "{msg}");
        assert!(msg.contains("n0 Extrude: input 'profile' is not connected"), "{msg}");
        // It fixes the graph and finishes cleanly.
        ai.receive(&mut g, &reply(vec![tool_use("t2", "add_node", json!({ "type": "Rectangle" })), tool_use("t3", "connect", json!({ "from": "n1.R", "to": "n0.profile" }))]));
        assert_eq!(ai.receive(&mut g, &reply(vec![text("Fixed.")])), Next::Done);
        assert!(matches!(ai.log.last(), Some(Entry::Check(r)) if r.contains("Problems:\n  none")));
    }

    #[test]
    fn a_model_that_never_fixes_its_graph_is_stopped() {
        let mut g = Graph::new();
        let mut ai = Assistant::new("m");
        ai.start("anything", &mut g);
        for _ in 0..MAX_FIX_ROUNDS {
            assert!(matches!(ai.receive(&mut g, &reply(vec![text("Done.")])), Next::Send(_)));
        }
        assert_eq!(ai.receive(&mut g, &reply(vec![text("Done.")])), Next::Done);
        assert!(matches!(ai.log.last(), Some(Entry::Error(e)) if e.contains("still has problems")));
    }

    /// Needs the network: `cargo test -p cad_app -- --ignored`. With
    /// ANTHROPIC_API_KEY set it builds a part for real; without, it checks
    /// that a refused key comes back as a readable error.
    #[test]
    #[ignore]
    fn live_session() {
        let mut g = Graph::new();
        let model = std::env::var(MODEL_VAR).unwrap_or_else(|_| DEFAULT_MODEL.into());
        let mut ai = Assistant::new(model);
        let key = std::env::var(KEY_VAR).unwrap_or_else(|_| "not-a-key".into());
        let mut next = ai.start("A 60 x 40 plate, 8 thick, with a row of three 6 mm diameter holes along its middle.", &mut g);
        while let Next::Send(body) = next {
            next = match send(&key, &body) {
                Ok(reply) => ai.receive(&mut g, &reply),
                Err(e) => panic!("{e}"),
            };
        }
        for entry in &ai.log {
            println!("{entry:?}");
        }
        if std::env::var(KEY_VAR).is_err() {
            assert!(matches!(ai.log.last(), Some(Entry::Error(e)) if e.starts_with("API error:")), "{:?}", ai.log.last());
            return;
        }
        let report = g.check();
        assert!(report.is_ok(), "{report}");
        let pi = std::f64::consts::PI;
        let volume: f64 = g.result_solids().iter().map(|(_, s)| s.volume()).sum();
        assert!((volume - 8.0 * (2400.0 - 3.0 * pi * 9.0)).abs() < 1e-6, "volume {volume}\n{}", g.to_text());
    }

    #[test]
    fn api_errors_end_the_turn_and_leave_a_clean_conversation() {
        let mut g = Graph::new();
        let mut ai = Assistant::new("m");
        ai.start("anything", &mut g);
        let error = json!({ "type": "error", "error": { "type": "authentication_error", "message": "invalid x-api-key" } });
        assert_eq!(ai.receive(&mut g, &error), Next::Done);
        assert_eq!(ai.log.last(), Some(&Entry::Error("API error: invalid x-api-key".into())));
        // The next prompt starts a fresh, valid conversation.
        let next = ai.start("again", &mut g);
        let Next::Send(body) = next else { panic!() };
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    }
}
