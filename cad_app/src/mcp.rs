//! An MCP server, so an AI client such as Claude Code can design parts.
//!
//! MCP (Model Context Protocol) is JSON-RPC 2.0, one message per line over
//! stdin/stdout. The server offers the same tools as the in-app assistant
//! (`ai::tools`, carried out by `ai::run_tool`), so the client edits the
//! graph through node_graph's commands and never touches geometry. On top of
//! those: `open` a `.swv` file, `restore` an earlier revision, `guide` (how
//! graphs work and the node catalog) and `export` to `.usda` or `.stl`.
//!
//! Clients cut a server's instructions short: Claude Code kept about 4,050
//! characters of them. So they hold only the rules, and name `guide` for the rest.
//! Replies are kept short too: an edit says how the results changed, `check`
//! gives results and problems, and only `open` and `get_graph` give the graph.
//!
//! With a file open, every edit is saved to it at once, and the editor
//! showing that file reloads it, so a person can watch and adjust the part
//! while the AI works. Edits the person saves in the editor are read back
//! before the next tool call. Run it as `solidweave-mcp`; see `.mcp.json`.
//!
//! So that neither overwrites the other, every edit has a base: the revision
//! (see `revision`) the client gives as `base_revision`, or else the last one
//! it was shown. If the graph has moved on since, the edit is refused with
//! what changed. The file is compared again just before it is replaced. A
//! retry that repeats its `idempotency_key` gets the first reply back instead
//! of being applied twice.
//!
//! Calls are handled one at a time in the order they arrive, so there are no
//! locks; and nothing is cached beyond the graph's own incremental
//! evaluation, since a full check of the examples takes milliseconds.

use crate::ai::{self, Entry, ToolReply};
use crate::document::{Positions, load_text, read_file, result_solids, save_text, stl, usda, usdc, write_file};
use crate::revision::Revisions;
use node_graph::Graph;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

/// The protocol version used when the client does not ask for one.
const PROTOCOL_VERSION: &str = "2025-06-18";
/// How many edits made with an idempotency key are remembered.
const REMEMBERED_EDITS: usize = 64;
/// The tools that read the graph, and take an optional `revision`.
const READS: [&str; 5] = ["get_graph", "check", "inspect", "check_fit", "render"];

struct OpenFile {
    path: PathBuf,
    /// What the file held when last read or written.
    contents: String,
}

/// An edit that was made with an idempotency key.
struct AppliedEdit {
    key: String,
    /// The file, tool and arguments, to catch a key used for something else.
    request: String,
    reply: String,
}

/// What a tool gives back: text, and perhaps a picture.
struct Reply {
    text: String,
    png: Option<Vec<u8>>,
}

impl From<String> for Reply {
    fn from(text: String) -> Self {
        Self { text, png: None }
    }
}

pub struct Server {
    graph: Graph,
    positions: Positions,
    file: Option<OpenFile>,
    revisions: Revisions,
    /// The revision the client was last shown: the base of an edit that
    /// does not name one.
    shown: String,
    applied: VecDeque<AppliedEdit>,
}

impl Default for Server {
    fn default() -> Self {
        let graph = Graph::new();
        let mut revisions = Revisions::default();
        let shown = revisions.record(&graph, &Positions::new());
        Self { graph, positions: Positions::new(), file: None, revisions, shown, applied: VecDeque::new() }
    }
}

impl Server {
    /// Answers one message; `None` for notifications, which get no reply.
    pub fn handle(&mut self, msg: &Value) -> Option<Value> {
        let id = msg.get("id")?.clone();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match msg.get("method").and_then(Value::as_str).unwrap_or("") {
            "initialize" => Ok(json!({
                "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL_VERSION),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "solidweave", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let (ok, text, png) = match self.call(name, &args) {
                    Ok(Reply { text, png }) => (true, text, png),
                    Err(text) => (false, text, None),
                };
                let mut content = vec![json!({ "type": "text", "text": text })];
                content.extend(png.map(|p| json!({ "type": "image", "data": ai::base64(&p), "mimeType": "image/png" })));
                Ok(json!({ "content": content, "isError": !ok }))
            }
            other => Err(json!({ "code": -32601, "message": format!("method not found: {other}") })),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
        })
    }

    /// Runs one tool. An error is text for the client too.
    fn call(&mut self, name: &str, args: &Value) -> Result<Reply, String> {
        let path = || string(args, "path")?.map(PathBuf::from).ok_or_else(|| format!("{name} needs a string 'path'"));
        match name {
            "open" => path().and_then(|p| self.open(p)).map(Reply::from),
            "guide" => Ok(guide().into()),
            "export" => path().and_then(|p| self.export(p)).map(Reply::from),
            _ if READS.contains(&name) => self.read(name, args),
            _ => self.edit(name, args).map(Reply::from),
        }
    }

    /// The graph and its check report, one node, a fit report or a picture, now
    /// or at an earlier revision.
    fn read(&mut self, name: &str, args: &Value) -> Result<Reply, String> {
        self.reload_if_changed()?;
        let head = self.record();
        let mut old = None;
        let mut label = format!("revision: {head}");
        if let Some(r) = string(args, "revision")?.filter(|r| *r != head) {
            let text = self.revisions.text(r).ok_or_else(|| format!("revision {r} is not remembered; the current one is {head}"))?;
            old = Some(Graph::from_text(text)?);
            label = format!("revision: {r} (an earlier one; the current one is {head})");
        }
        if old.is_none() && name == "get_graph" {
            return Ok(self.describe().into());
        }
        if old.is_none() && name == "check" {
            let news = self.news(&head);
            return Ok(format!("{label}\n{news}{}", self.graph.check()).into());
        }
        // The others do not say what the graph is, so they do not count as
        // having shown the client the current revision.
        match ai::run_tool(old.as_mut().unwrap_or(&mut self.graph), name, args) {
            ToolReply { entry: Entry::Refused(_), text, .. } => Err(text),
            ToolReply { text, png, .. } => Ok(Reply { text: format!("{label}\n{text}"), png }),
        }
    }

    /// The graph's revision, remembered.
    fn record(&mut self) -> String {
        self.revisions.record(&self.graph, &self.positions)
    }

    /// What someone else changed since the client was last shown the graph.
    /// Being told counts as being shown; if the changes are not known, the
    /// client has to read the graph before it can edit it.
    fn news(&mut self, head: &str) -> String {
        if self.shown == head {
            return String::new();
        }
        match self.revisions.diff(&self.shown, head) {
            Some(changes) => {
                self.shown = head.to_string();
                format!("The user changed the graph since you last saw it:\n{changes}\n")
            }
            None => "The graph is not the one you last saw; read it with get_graph.\n".into(),
        }
    }

    /// Makes one edit, unless the graph is no longer what the client based
    /// it on. A refused edit changes neither the graph nor the file.
    fn edit(&mut self, name: &str, args: &Value) -> Result<String, String> {
        let key = string(args, "idempotency_key")?;
        let path = self.file.as_ref().map(|f| f.path.to_string_lossy());
        let request = json!([path, name, args]).to_string();
        // Before the revision check: a retry's base is always out of date.
        if let Some(done) = self.applied.iter().find(|a| Some(a.key.as_str()) == key) {
            return if done.request == request {
                Ok(format!("(already applied; this is the first reply again)\n{}", done.reply))
            } else {
                Err(format!("idempotency_key '{}' was already used for a different edit; use a new one", done.key))
            };
        }
        self.reload_if_changed()?;
        let head = self.record();
        let base = string(args, "base_revision")?.unwrap_or(&self.shown).to_string();
        if base != head {
            return Err(self.conflict(&base, &head));
        }
        let positions = self.positions.clone();
        let before = self.graph.results_now();
        let text = if name == "restore" {
            self.restore(args, &head)?
        } else {
            let ToolReply { entry, text, .. } = ai::run_tool(&mut self.graph, name, args);
            if matches!(entry, Entry::Refused(_)) {
                return Err(text);
            }
            text
        };
        if name == "write_graph" {
            self.positions.clear(); // new nodes; the editor lays them out
        }
        let saved = match self.save() {
            Ok(Some(path)) => format!("saved to {}", path.display()),
            Ok(None) => "in memory only: call open to work on a file the editor can show".into(),
            Err(e) => {
                self.graph = Graph::from_text(self.revisions.text(&head).expect("recorded above"))?;
                self.positions = positions;
                return Err(format!("the edit was not made: {e}"));
            }
        };
        self.shown = self.record();
        let undo = if self.shown == head { String::new() } else { format!("To undo this, restore {head}.\n") };
        let reply = format!("{}\n{}{undo}revision: {} ({saved})", text.trim_end(), ai::changes(&mut self.graph, &before), self.shown);
        if let Some(key) = key {
            self.applied.push_back(AppliedEdit { key: key.into(), request, reply: reply.clone() });
            if self.applied.len() > REMEMBERED_EDITS {
                self.applied.pop_front();
            }
        }
        Ok(reply)
    }

    /// Puts back an earlier graph. Nodes that are still there stay where they
    /// are on the canvas; the others return to where they were.
    fn restore(&mut self, args: &Value, head: &str) -> Result<String, String> {
        let id = string(args, "revision")?.ok_or("restore needs a string 'revision'")?;
        if id == head {
            return Err(format!("the graph is at revision {id} already"));
        }
        let (Some(text), Some(layout)) = (self.revisions.text(id), self.revisions.layout(id)) else {
            return Err(format!("revision {id} is not remembered: only the last {} of this session are", Revisions::LIMIT));
        };
        let graph = Graph::from_text(text)?;
        let mut positions = layout.clone();
        for (&node, &at) in &self.positions {
            let name = |g: &Graph| g.node_type(node).map(|t| t.name().to_string());
            if name(&graph).is_some() && name(&graph) == name(&self.graph) {
                positions.insert(node, at);
            }
        }
        let changes = self.revisions.diff(head, id).unwrap_or_default();
        (self.graph, self.positions) = (graph, positions);
        Ok(format!("restored {id}:\n{changes}"))
    }

    /// Says what changed since `base`. The client has then been shown `head`.
    fn conflict(&mut self, base: &str, head: &str) -> String {
        self.shown = head.to_string();
        let what = match self.revisions.diff(base, head) {
            Some(changes) => format!("What changed since {base}:\n{changes}"),
            None => format!("Revision {base} is not remembered, so here is the whole graph:\n{}", self.revisions.text(head).unwrap_or("")),
        };
        format!(
            "CONFLICT_STALE_REVISION: the graph is not at the revision this edit is based on, so the edit was not \
made.\nrevision: {head}\n{what}\nKeep those changes: adapt the edit to them if needed, then send it again with base_revision {head}."
        )
    }

    /// Opens a graph file, or starts an empty one there if it does not exist.
    fn open(&mut self, path: PathBuf) -> Result<String, String> {
        let contents = match read_file(&path)? {
            Some(text) => text,
            None => {
                let text = save_text(&Graph::new(), &Positions::new());
                write_file(&path, &text).map_err(|e| format!("could not write {}: {e}", path.display()))?;
                text
            }
        };
        (self.graph, self.positions) = load_text(&contents).map_err(|e| format!("could not open {}: {e}", path.display()))?;
        self.file = Some(OpenFile { path, contents });
        Ok(self.describe())
    }

    fn export(&mut self, path: PathBuf) -> Result<String, String> {
        self.reload_if_changed()?;
        self.graph.evaluate();
        let solids: Vec<_> = result_solids(&self.graph).into_iter().map(|(_, s)| s).collect();
        if solids.is_empty() {
            return Err("nothing to export: the graph makes no solids".into());
        }
        let contents = match path.extension().and_then(|e| e.to_str()) {
            Some("usda") => usda(&solids).into_bytes(),
            Some("usdc") => usdc(&solids),
            Some("stl") => stl(&solids).into_bytes(),
            _ => return Err("export to a .usda, .usdc or .stl path".into()),
        };
        write_file(&path, contents).map_err(|e| format!("could not write {}: {e}", path.display()))?;
        let revision = self.record();
        Ok(format!("exported {} solids to {}\nrevision: {revision}", solids.len(), path.display()))
    }

    /// Writes the graph to the open file, if any, unless someone else has
    /// changed the file since it was last read. (Only a save landing between
    /// this check and the write right after it can still be lost.)
    fn save(&mut self) -> Result<Option<PathBuf>, String> {
        let Some(file) = &mut self.file else { return Ok(None) };
        if read_file(&file.path)?.is_some_and(|on_disk| on_disk != file.contents) {
            return Err(format!("{} changed on disk during the edit; send it again", file.path.display()));
        }
        let text = save_text(&self.graph, &self.positions);
        write_file(&file.path, &text).map_err(|e| format!("could not write {}: {e}", file.path.display()))?;
        file.contents = text;
        Ok(Some(file.path.clone()))
    }

    /// Picks up edits saved to the open file by someone else (the editor).
    /// Compares contents, not time stamps, which can miss quick changes.
    fn reload_if_changed(&mut self) -> Result<(), String> {
        let Some(file) = &mut self.file else { return Ok(()) };
        let Some(text) = read_file(&file.path)?.filter(|t| *t != file.contents) else { return Ok(()) };
        let (graph, positions) = load_text(&text).map_err(|e| format!("could not read the changes to {}: {e}", file.path.display()))?;
        file.contents = text;
        let was = self.revisions.record(&self.graph, &self.positions);
        self.positions = positions;
        // If only the layout moved, keep the graph and what it has evaluated.
        if self.revisions.record(&graph, &self.positions) != was {
            self.graph = graph;
        }
        Ok(())
    }

    fn describe(&mut self) -> String {
        let file = self.file.as_ref().map_or("no file open".to_string(), |f| format!("file: {}", f.path.display()));
        self.shown = self.record();
        format!("{file}\nrevision: {}\n{}", self.shown, ai::state(&mut self.graph))
    }
}

/// An optional string argument. Any other type is an error, so a mistyped
/// revision is not taken for a missing one.
fn string<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().map(Some).ok_or_else(|| format!("'{key}' must be a string, got {v}")),
    }
}

/// What the client reads when it connects. See the module docs for why it is
/// short; a test keeps it so.
const INSTRUCTIONS: &str = "\
Solidweave is a parametric CAD system. You design mechanical parts by editing a graph of nodes, never geometry directly.

1. Call `guide` before you build or edit anything. It gives the text form, the modelling rules and every node type with \
its ports, none of which are in these instructions.
2. Call `open` with a .swv path. Every edit is saved there, and the Solidweave editor (`cargo run -p cad_app`, \
File → Open) reloads that file on every change, so the user can watch.
3. Build with `write_graph` (a new part) or `patch` (several edits at once, all or none).
4. Read how each edit changed the results. A result that is GONE, or a NEW one you did not mean to make, is usually a \
wire or node lost by mistake. `restore` takes the graph back to an earlier revision.
5. `check` until it reports no problems, then look at the part with `render`, from more than one side and with a \
`section` if it has an inside: check cannot tell a wrong shape from a right one. Call `check_fit` if there are several \
parts or wide Slider ranges.
6. `export` writes OpenUSD BrepArray (.usda, or binary .usdc) or STL.

The user may edit the part while you work. Replies give the graph's `revision`; an edit is based on the last one you \
were shown, or on the `base_revision` you pass. If the user saved a change since, the edit is refused with \
CONFLICT_STALE_REVISION and what changed: keep their change and send your edit again, adapted.";

fn guide() -> String {
    format!("{INSTRUCTIONS}\n\n{}", ai::system_prompt())
}

/// The assistant's tools in MCP's spelling, plus the file tools.
fn tools() -> Vec<Value> {
    let path = |what: &str| json!({ "type": "object", "properties": { "path": { "type": "string", "description": what } }, "required": ["path"] });
    let revision = json!({ "type": "string", "description": "Read an earlier revision from this session instead of the current graph" });
    let base_revision = json!({ "type": "string", "description": "The revision this edit is based on; refused if the graph has changed since. Default: the last one you were shown" });
    let key = json!({ "type": "string", "description": "Any unique string. Retrying the same call with the same key cannot apply it twice" });
    let mut tools: Vec<Value> = ai::tools()
        .as_array()
        .expect("a list")
        .iter()
        .map(|t| {
            let mut schema = t["input_schema"].clone();
            let properties = &mut schema["properties"];
            if t["name"].as_str().is_some_and(|n| READS.contains(&n)) {
                properties["revision"] = revision.clone();
            } else {
                properties["base_revision"] = base_revision.clone();
                properties["idempotency_key"] = key.clone();
            }
            json!({ "name": t["name"], "description": t["description"], "inputSchema": schema })
        })
        .collect();
    tools.extend([
        json!({ "name": "restore", "description": "Put the graph back as it was at an earlier revision of this session, such as before an edit that went wrong. This is an edit too, so it can be undone the same way.", "inputSchema": {
            "type": "object",
            "properties": { "revision": { "type": "string", "description": "The revision to go back to" }, "base_revision": base_revision, "idempotency_key": key },
            "required": ["revision"],
        } }),
        json!({ "name": "open", "description": "Open a Solidweave graph file (.swv), or start an empty one at that path. Later edits are saved to it.", "inputSchema": path("Path of the .swv file") }),
        json!({ "name": "guide", "description": "How Solidweave graphs work, and every node type with its ports.", "inputSchema": { "type": "object", "properties": {} } }),
        json!({ "name": "export", "description": "Write the graph's result solids to a .usda or binary .usdc (OpenUSD BrepArray) or .stl file.", "inputSchema": path("Path ending in .usda, .usdc or .stl") }),
    ]);
    tools
}

/// Serves MCP until the input ends.
pub fn serve(input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut server = Server::default();
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => server.handle(&msg),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("parse error: {e}") } })),
        };
        if let Some(r) = reply {
            writeln!(output, "{r}")?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(server: &mut Server, name: &str, arguments: Value) -> (bool, String) {
        let reply = server.handle(&json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": name, "arguments": arguments } })).unwrap();
        let r = &reply["result"];
        (!r["isError"].as_bool().unwrap(), r["content"][0]["text"].as_str().unwrap().to_string())
    }

    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("solidweave-mcp-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("part.swv");
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn handshake_and_tool_list() {
        let mut s = Server::default();
        let init = s.handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } })).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "solidweave");
        // Clients cut long instructions; these must arrive whole and say where the rest is.
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(instructions.len() < 2500 && instructions.contains("Call `guide` before"), "{} bytes", instructions.len());
        assert!(call(&mut s, "guide", json!({})).1.contains("SolidDifference(A: Solid, B: Solid)"));
        assert_eq!(s.handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })), None);
        let list = s.handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["write_graph", "patch", "define_part", "remove_part", "find_slider", "add_node", "remove_node", "connect", "set_input", "disconnect", "set_slider", "set_name", "check", "get_graph", "inspect", "check_fit", "render", "restore", "open", "guide", "export"]);
        assert!(list["result"]["tools"].as_array().unwrap().iter().all(|t| t["inputSchema"]["type"] == "object"));
        let unknown = s.handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" })).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn edits_are_saved_to_the_open_file() {
        let path = temp_file("save");
        let mut s = Server::default();
        let (ok, text) = call(&mut s, "open", json!({ "path": path }));
        assert!(ok && text.contains("(empty)"), "{text}");
        assert!(path.exists(), "a new file is created at once, so the editor can open it");
        let (ok, text) = call(&mut s, "add_node", json!({ "type": "Sphere" }));
        assert!(ok && text.contains("(saved to"), "{text}");
        let (graph, _) = load_text(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(graph.node_ids().len(), 1);
        // Refused edits change nothing and say why.
        let (ok, text) = call(&mut s, "connect", json!({ "from": "n0.S", "to": "n9.solid" }));
        assert!(!ok && text.starts_with("there is no node n9"), "{text}");
        // The result exports.
        let usda_path = path.with_extension("usda");
        let (ok, text) = call(&mut s, "export", json!({ "path": usda_path }));
        assert!(ok, "{text}");
        let breps = usd_brep::BrepArray::read_all(&std::fs::read_to_string(&usda_path).unwrap()).unwrap();
        assert!(usd_brep::validate(&breps[0]).is_empty());
        let usdc_path = path.with_extension("usdc");
        let (ok, text) = call(&mut s, "export", json!({ "path": usdc_path }));
        assert!(ok, "{text}");
        let breps = usd_brep::BrepArray::read_bytes(&std::fs::read(&usdc_path).unwrap()).unwrap();
        assert!(usd_brep::validate(&breps[0]).is_empty());
    }

    #[test]
    fn parts_and_goals_are_edits_like_any_other() {
        let path = temp_file("parts");
        let mut s = Server::default();
        call(&mut s, "open", json!({ "path": path }));
        let body = "n0 = Slider(name=\"side\", value=5, range=1..50)\nn1 = Rectangle(x=n0.N, y=n0.N)\nn2 = Extrude(profile=n1.R, height=2)";
        let (ok, text) = call(&mut s, "define_part", json!({ "name": "Foot", "about": "a square foot", "text": body }));
        assert!(ok && text.contains("defined Foot(side: Number = 5) -> S: Solid") && text.contains("(saved to"), "{text}");
        let ops = json!([
            { "op": "add_node", "type": "Slider", "as": "s" }, { "op": "set_slider", "node": "s", "value": 10, "min": 2, "max": 40 },
            { "op": "add_node", "type": "Foot", "as": "f" }, { "op": "connect", "from": "s.N", "to": "f.side" },
            { "op": "add_node", "type": "Volume", "as": "v" }, { "op": "connect", "from": "f.S", "to": "v.solid" },
        ]);
        let (ok, text) = call(&mut s, "patch", json!({ "ops": ops }));
        assert!(ok && text.contains("NEW: n1 Foot: solid, volume 200,"), "{text}");
        let (ok, text) = call(&mut s, "find_slider", json!({ "slider": "n0", "measure": "n2.V", "target": 288 }));
        assert!(ok && text.contains("set n0 Slider to 12 (was 10)") && text.contains("volume 288, was 200"), "{text}");
        // A new definition reaches every use, and the file has it all.
        let before = s.shown.clone();
        let (ok, text) = call(&mut s, "define_part", json!({ "name": "Foot", "text": body.replace("height=2", "height=3") }));
        assert!(ok && text.contains("volume 432, was 288"), "{text}");
        assert!(std::fs::read_to_string(&path).unwrap().contains("part Foot\n  n0 = Slider("));
        let (ok, text) = call(&mut s, "restore", json!({ "revision": before }));
        assert!(ok && text.contains("volume 288, was 432") && text.contains("changed part, now:"), "{text}");
        let (ok, text) = call(&mut s, "remove_part", json!({ "name": "Foot" }));
        assert!(!ok && text.contains("remove the nodes that use it first"), "{text}");
    }

    #[test]
    fn reading_tools_leave_the_file_alone_and_render_sends_a_picture() {
        let path = temp_file("look");
        let mut s = Server::default();
        call(&mut s, "open", json!({ "path": path }));
        let text = "n0 = Slider(value=2, range=1..5)\nn1 = Sphere(radius=n0.N)\nn2 = Sphere(x=6, radius=3)";
        call(&mut s, "write_graph", json!({ "text": text }));
        let before = std::fs::read_to_string(&path).unwrap();
        let (ok, text) = call(&mut s, "check_fit", json!({ "sliders": ["n0"] }));
        assert!(ok && text.contains("n0 Slider = 5:\n    n1 Sphere and n2 Sphere OVERLAP"), "{text}");
        let request = |args: Value| json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "render", "arguments": args } });
        let reply = s.handle(&request(json!({ "view": "top", "hide": ["n2"] }))).unwrap();
        let content = reply["result"]["content"].as_array().unwrap();
        assert!(content[0]["text"].as_str().unwrap().contains("tan: n1 Sphere"), "{}", content[0]);
        assert_eq!((content[1]["type"].as_str(), content[1]["mimeType"].as_str()), (Some("image"), Some("image/png")));
        assert!(content[1]["data"].as_str().unwrap().starts_with("iVBORw0KGgo"), "the PNG signature in base64");
        let (ok, text) = call(&mut s, "render", json!({ "view": 3 }));
        assert!(!ok && text.contains("'view' must be a string"), "{text}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn edits_saved_by_the_editor_are_picked_up() {
        let path = temp_file("reload");
        let mut s = Server::default();
        call(&mut s, "open", json!({ "path": path }));
        call(&mut s, "write_graph", json!({ "text": "n0 = Slider(value=2, range=0..5)\nn1 = Sphere(radius=n0.N)" }));
        // The user drags the slider in the editor and saves.
        std::fs::write(&path, "n0 = Slider(value=3, range=0..5)\nn1 = Sphere(radius=n0.N)\n").unwrap();
        let (_, text) = call(&mut s, "get_graph", json!({}));
        assert!(text.contains("n0 = Slider(value=3, range=0..5)"), "{text}");
    }

    const BALL: &str = "n0 = Slider(value=2, range=0..5)\nn1 = Sphere(x=0, y=0, z=0, radius=n0.N)\n";

    /// A server with `BALL` open and shown to the client, and its revision.
    fn ball(name: &str) -> (Server, PathBuf, String) {
        let path = temp_file(name);
        std::fs::write(&path, BALL).unwrap();
        let mut s = Server::default();
        let (ok, text) = call(&mut s, "open", json!({ "path": path }));
        assert!(ok, "{text}");
        let revision = revision_in(&text);
        (s, path, revision)
    }

    fn revision_in(text: &str) -> String {
        text.split("revision: ").nth(1).unwrap().split_whitespace().next().unwrap().to_string()
    }

    #[test]
    fn an_edit_based_on_a_stale_graph_is_refused_with_what_changed() {
        let (mut s, path, base) = ball("conflict");
        let edited = BALL.replace("value=2", "value=3");
        std::fs::write(&path, &edited).unwrap();
        // Replacing the graph would lose the user's change, even when the
        // client does not say what it is based on.
        let (ok, text) = call(&mut s, "write_graph", json!({ "text": "n0 = Rectangle()" }));
        assert!(!ok && text.starts_with("CONFLICT_STALE_REVISION"), "{text}");
        assert!(text.contains("changed n0 = Slider(value=2, range=0..5)\n       to n0 = Slider(value=3, range=0..5)"), "{text}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
        // Naming the old revision is still refused; the new one works.
        let set = |base: &str| json!({ "node": "n0", "value": 4, "base_revision": base });
        assert!(!call(&mut s, "set_slider", set(&base)).0);
        let (ok, reply) = call(&mut s, "set_slider", set(&revision_in(&text)));
        assert!(ok, "{reply}");
        assert!(std::fs::read_to_string(&path).unwrap().contains("value=4"));
    }

    #[test]
    fn moving_nodes_on_the_canvas_is_no_conflict_and_is_kept() {
        let (mut s, path, base) = ball("layout");
        std::fs::write(&path, BALL.replace("range=0..5)", "range=0..5)  # @ 70,80")).unwrap();
        let (ok, text) = call(&mut s, "set_slider", json!({ "node": "n0", "value": 4, "base_revision": base }));
        assert!(ok, "{text}");
        assert!(std::fs::read_to_string(&path).unwrap().contains("n0 = Slider(value=4, range=0..5)  # @ 70,80"));
    }

    #[test]
    fn revisions_outlive_the_server() {
        let (_, path, base) = ball("restart");
        let mut s = Server::default();
        call(&mut s, "open", json!({ "path": path }));
        assert!(call(&mut s, "set_slider", json!({ "node": "n0", "value": 4, "base_revision": base })).0);
        // A base this server never saw: refused, with the graph as it is.
        let (ok, text) = call(&mut s, "set_slider", json!({ "node": "n0", "value": 1, "base_revision": "0123" }));
        assert!(!ok && text.contains("0123 is not remembered") && text.contains("value=4"), "{text}");
        let (ok, text) = call(&mut s, "set_slider", json!({ "node": "n0", "value": 1, "base_revision": 7 }));
        assert!(!ok && text == "'base_revision' must be a string, got 7", "{text}");
    }

    #[test]
    fn a_retry_with_the_same_key_is_applied_once() {
        let (mut s, _, base) = ball("retry");
        let add = json!({ "type": "Circle", "base_revision": base, "idempotency_key": "k1" });
        let (ok, first) = call(&mut s, "add_node", add.clone());
        assert!(ok, "{first}");
        let (ok, again) = call(&mut s, "add_node", add);
        assert!(ok && again.ends_with(&first), "{again}");
        assert_eq!(s.graph.node_ids().len(), 3);
        let (ok, text) = call(&mut s, "add_node", json!({ "type": "Sphere", "idempotency_key": "k1" }));
        assert!(!ok && text.contains("already used for a different edit"), "{text}");
        // A refused edit does not use up its key.
        assert!(!call(&mut s, "set_slider", json!({ "node": "n0", "value": 9, "idempotency_key": "k2" })).0);
        assert!(call(&mut s, "set_slider", json!({ "node": "n0", "value": 4, "idempotency_key": "k2" })).0);
    }

    #[test]
    fn earlier_revisions_can_be_read() {
        let (mut s, _, base) = ball("pinned");
        call(&mut s, "set_slider", json!({ "node": "n0", "value": 4 }));
        for tool in ["get_graph", "check"] {
            let (ok, text) = call(&mut s, tool, json!({ "revision": base }));
            assert!(ok && text.contains("volume 33.5103"), "{text}");
            assert_eq!(text.contains("value=2"), tool == "get_graph", "{text}");
        }
        let (ok, text) = call(&mut s, "inspect", json!({ "node": "n0", "revision": base }));
        assert!(ok && text.ends_with("N (Number): 1 item\n  [0] 2\n"), "{text}");
        assert!(call(&mut s, "check", json!({})).1.contains("volume 268.0826"));
        assert!(!call(&mut s, "check", json!({ "revision": "0123" })).0);
    }

    #[test]
    fn inspecting_a_node_does_not_hide_a_change_elsewhere() {
        let (mut s, path, _) = ball("inspect");
        std::fs::write(&path, BALL.replace("value=2", "value=3")).unwrap();
        let (ok, text) = call(&mut s, "inspect", json!({ "node": "n1" }));
        assert!(ok && text.contains("volume 113.0973"), "{text}");
        // The client still has not been told that n0 changed.
        let (ok, text) = call(&mut s, "write_graph", json!({ "text": "n0 = Sphere()" }));
        assert!(!ok && text.starts_with("CONFLICT_STALE_REVISION"), "{text}");
    }

    #[test]
    fn a_save_during_the_edit_is_not_overwritten() {
        let (mut s, path, _) = ball("race");
        let edited = BALL.replace("value=2", "value=3");
        std::fs::write(&path, &edited).unwrap();
        // As if the editor had saved just after the server last read the file.
        assert!(s.save().unwrap_err().contains("changed on disk during the edit"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
    }

    #[test]
    fn an_edit_that_cannot_be_saved_is_not_made() {
        let (mut s, path, base) = ball("unsaved");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        let (ok, text) = call(&mut s, "write_graph", json!({ "text": "n0 = Rectangle()" }));
        assert!(!ok && text.starts_with("the edit was not made: could not write"), "{text}");
        assert_eq!(s.record(), base);
    }

    #[test]
    fn a_patch_is_saved_as_one_edit() {
        let (mut s, path, _) = ball("patch");
        let add = json!({ "op": "add_node", "type": "Slider", "as": "x" });
        let (ok, text) = call(&mut s, "patch", json!({ "ops": [add, { "op": "connect", "from": "x.N", "to": "n1.size" }] }));
        assert!(!ok && text.starts_with("op 2 of 2: n1 has no input 'size'"), "{text}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), BALL);
        let (ok, text) = call(&mut s, "patch", json!({ "ops": [add, { "op": "connect", "from": "x.N", "to": "n1.x" }] }));
        assert!(ok && text.contains("Problems:\n  none"), "{text}");
        assert!(std::fs::read_to_string(&path).unwrap().contains("n1 = Sphere(x=n2.N,"));
    }

    #[test]
    fn an_edit_says_what_it_did_to_the_results_and_how_to_undo_it() {
        let (mut s, _, base) = ball("changes");
        let (_, text) = call(&mut s, "set_slider", json!({ "node": "n0", "value": 4 }));
        assert!(text.contains("Results changed:\n  n1 Sphere: volume 268.0826, was 33.5103 (+700.0%)"), "{text}");
        assert!(text.contains(&format!("To undo this, restore {base}.")), "{text}");
        // An edit that changes nothing has nothing to undo.
        let (_, text) = call(&mut s, "set_slider", json!({ "node": "n0", "value": 4 }));
        assert!(!text.contains("restore"), "{text}");
        let (_, text) = call(&mut s, "remove_node", json!({ "node": "n1" }));
        assert!(text.contains("GONE: n1 Sphere is no longer a result: it was removed"), "{text}");
    }

    #[test]
    fn restore_brings_back_an_earlier_graph_and_its_layout() {
        let (mut s, path, _) = ball("restore");
        let laid_out = "n0 = Slider(value=2, range=0..5)  # @ 10,20\nn1 = Sphere(x=0, y=0, z=0, radius=n0.N)  # @ 30,40\n";
        std::fs::write(&path, laid_out).unwrap();
        let (_, text) = call(&mut s, "get_graph", json!({}));
        let first = revision_in(&text);
        let (_, text) = call(&mut s, "write_graph", json!({ "text": "n0 = Slider(value=5, range=0..5)" }));
        let second = revision_in(&text);
        // The user moves the node that is in both.
        std::fs::write(&path, "n0 = Slider(value=5, range=0..5)  # @ 70,80\n").unwrap();
        let (ok, text) = call(&mut s, "restore", json!({ "revision": first }));
        assert!(ok && text.contains("NEW: n1 Sphere") && text.contains("added   n1 = Sphere"), "{text}");
        assert_eq!(revision_in(&text), first);
        let file = std::fs::read_to_string(&path).unwrap();
        assert!(file.ends_with(&laid_out.replace("10,20", "70,80")), "{file}");
        // It is an edit like any other: it can be undone, and a stale one is refused.
        assert!(call(&mut s, "restore", json!({ "revision": second })).0);
        std::fs::write(&path, BALL).unwrap();
        let (ok, text) = call(&mut s, "restore", json!({ "revision": first }));
        assert!(!ok && text.starts_with("CONFLICT_STALE_REVISION"), "{text}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), BALL);
        let (ok, text) = call(&mut s, "restore", json!({ "revision": "0123" }));
        assert!(!ok && text.starts_with("revision 0123 is not remembered"), "{text}");
    }

    #[test]
    fn check_leaves_the_graph_out_but_tells_the_users_changes() {
        let (mut s, path, _) = ball("news");
        let (_, text) = call(&mut s, "check", json!({}));
        assert!(text.contains("volume 33.5103") && !text.contains("range="), "{text}");
        std::fs::write(&path, BALL.replace("value=2", "value=3")).unwrap();
        let (_, text) = call(&mut s, "check", json!({}));
        assert!(text.contains("The user changed the graph") && text.contains("to n0 = Slider(value=3"), "{text}");
        assert!(!call(&mut s, "check", json!({})).1.contains("The user changed"));
        // Having been told, the client may edit.
        assert!(call(&mut s, "set_slider", json!({ "node": "n0", "value": 4 })).0);
        // What cannot be told must be read first.
        s.shown = "0123".into();
        assert!(call(&mut s, "check", json!({})).1.contains("read it with get_graph"));
        assert!(!call(&mut s, "set_slider", json!({ "node": "n0", "value": 1 })).0);
    }

    #[test]
    fn without_a_file_edits_stay_in_memory_and_say_so() {
        let mut s = Server::default();
        let (ok, text) = call(&mut s, "add_node", json!({ "type": "Rectangle" }));
        assert!(ok && text.ends_with("(in memory only: call open to work on a file the editor can show)"), "{text}");
        let (ok, text) = call(&mut s, "export", json!({ "path": "part.step" }));
        assert!(!ok && text == "nothing to export: the graph makes no solids", "{text}");
    }

    #[test]
    fn serve_reads_and_writes_one_message_per_line() {
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\nnot json\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n";
        let mut out = Vec::new();
        serve(&input[..], &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
        assert_eq!(lines[1]["error"]["code"], -32700);
    }
}
