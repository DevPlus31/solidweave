//! Runs a measured prompt through Claude Code instead of the API, so that it
//! comes off the subscription Claude Code is signed in with and needs no key.
//!
//! What is measured is then Claude Code with the Solidweave MCP tools, not
//! the editor's own assistant: other instructions and another loop, so the two
//! sets of scores do not belong in one table. Claude Code starts in an empty
//! folder, with no tools but Solidweave's and none of the user's settings, so
//! that it cannot look up the answers in this repository.

use crate::ai::Entry;
use crate::document::{graph_text, load_text};
use crate::measure::{Ending, Grade, Run, Usage};
use crate::prompts::Case;
use node_graph::Graph;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// The argument that makes `measure_ai` the MCP server of a run, so that the
/// tools measured are always those of the same build.
pub const SERVE: &str = "--serve-mcp";
/// A run that is still going after this long has hung somewhere.
const TIME_LIMIT: Duration = Duration::from_secs(30 * 60);

/// Whether Claude Code must not see a variable of ours: keys and other
/// accounts, which it would prefer to the subscription, and the settings of
/// a Claude Code session this may itself be running in.
fn hidden(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    let keep = ["CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_GIT_BASH_PATH"];
    name.starts_with("ANTHROPIC_") || name == "CLAUDECODE" || name.starts_with("CLAUDE_CODE_") && !keep.contains(&name.as_str())
}

fn command(model: &str, server: &Path, folder: &Path) -> Command {
    let servers = json!({ "mcpServers": { "solidweave": { "command": server, "args": [SERVE] } } });
    let mut c = Command::new("claude");
    c.current_dir(folder)
        .args(["--print", "--output-format", "stream-json", "--verbose", "--no-session-persistence"])
        .args(["--model", model])
        .args(["--tools", "", "--disable-slash-commands", "--setting-sources", ""])
        .args(["--strict-mcp-config", "--mcp-config", &servers.to_string()])
        .args(["--allowedTools", "mcp__solidweave", "--permission-mode", "dontAsk"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, _) in std::env::vars_os().filter(|(name, _): &(OsString, _)| name.to_str().is_some_and(hidden)) {
        c.env_remove(name);
    }
    c
}

/// What Claude Code said, one JSON line at a time.
#[derive(Default)]
struct Transcript {
    model: String,
    requests: BTreeSet<String>,
    refused: usize,
    usage: Usage,
    ending: Option<Ending>,
    log: Vec<Entry>,
    messages: Vec<Value>,
}

impl Transcript {
    /// An error means the run has to be stopped.
    fn read(&mut self, event: Value) -> Result<(), String> {
        let blocks = || event["message"]["content"].as_array().into_iter().flatten();
        match event["type"].as_str() {
            Some("system") if event["subtype"] == "init" => {
                if event["apiKeySource"].as_str().is_some_and(|s| s != "none") {
                    return Err(format!("stopped: Claude Code would use an API key ({}), not the subscription", event["apiKeySource"]));
                }
                let servers = event["mcp_servers"].as_array().into_iter().flatten();
                if let Some(s) = servers.into_iter().find(|s| s["status"] == "failed") {
                    return Err(format!("the Solidweave server did not start: {s}"));
                }
            }
            Some("assistant") => {
                let served = event["message"]["model"].as_str().unwrap_or("");
                // Its own notices, such as of a limit, have no real model.
                if !served.starts_with('<') && !served.starts_with(&self.model) {
                    return Err(format!("asked for {} but {served} replied", self.model));
                }
                self.requests.extend(event["message"]["id"].as_str().map(String::from));
                for b in blocks() {
                    match b["type"].as_str() {
                        Some("text") => self.log.push(Entry::Reply(b["text"].as_str().unwrap_or("").into())),
                        Some("tool_use") => self.log.push(Entry::Edit(format!("{} {}", b["name"].as_str().unwrap_or(""), b["input"]))),
                        _ => {}
                    }
                }
            }
            Some("user") => {
                for b in blocks().filter(|b| b["is_error"] == true) {
                    self.refused += 1;
                    self.log.push(Entry::Refused(b["content"].to_string()));
                }
            }
            Some("result") => {
                self.usage = Usage::of(&event);
                let said = event["result"].as_str().unwrap_or("no reason given");
                self.ending = Some(match (event["subtype"].as_str(), event["stop_reason"].as_str()) {
                    (_, Some("refusal")) => Ending::Declined,
                    (Some("error_max_turns"), _) => Ending::GaveUp,
                    (Some("success"), _) if event["is_error"] != true => Ending::Finished,
                    _ => Ending::NoAnswer(said.into()),
                });
            }
            _ => {}
        }
        self.messages.push(event);
        Ok(())
    }
}

/// Reads what it says until it is done, stopped or out of time.
fn listen(child: &mut Child, model: &str) -> Transcript {
    let began = Instant::now();
    let mut heard = Transcript { model: model.into(), ..Default::default() };
    let (stdout, mut stderr) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let (send, lines) = mpsc::channel();
    std::thread::spawn(move || BufReader::new(stdout).lines().map_while(Result::ok).try_for_each(|l| send.send(l)));
    let complaints = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let stopped = loop {
        match lines.recv_timeout(TIME_LIMIT.saturating_sub(began.elapsed())) {
            Ok(line) => match serde_json::from_str(&line).map_or(Ok(()), |event| heard.read(event)) {
                Ok(()) => {}
                Err(e) => break Some(e),
            },
            Err(RecvTimeoutError::Timeout) => break Some("the run took too long".into()),
            Err(RecvTimeoutError::Disconnected) => break None,
        }
    };
    if let Some(e) = stopped {
        let _ = child.kill();
        let _ = child.wait();
        heard.ending = Some(Ending::NoAnswer(e));
    } else {
        let _ = child.wait();
        let complaints = complaints.join().unwrap_or_default();
        heard.ending.get_or_insert_with(|| Ending::NoAnswer(format!("Claude Code stopped early: {}", complaints.trim())));
    }
    heard
}

/// Gives the case's prompt to Claude Code and scores the file it leaves.
/// `server` is the `measure_ai` program, `folder` an empty folder for the run.
pub fn run(case: &'static Case, model: &str, server: &Path, folder: &Path) -> Run {
    let began = Instant::now();
    let file = folder.join("part.swv");
    let heard = start(case, model, server, folder, &file).map_or_else(
        |e| Transcript { ending: Some(Ending::NoAnswer(e)), ..Default::default() },
        |mut child| listen(&mut child, model),
    );
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    score(case, heard, &text, began.elapsed())
}

fn start(case: &Case, model: &str, server: &Path, folder: &Path, file: &Path) -> Result<Child, String> {
    let could_not = |e: std::io::Error| format!("could not start Claude Code: {e}");
    std::fs::write(file, graph_text(&case.start_graph())).map_err(could_not)?;
    let mut child = command(model, server, folder).spawn().map_err(could_not)?;
    let task = format!(
        "{}\n\nMake this part with the solidweave tools in the file {}, which {}. Nobody is there to answer questions.",
        case.prompt,
        file.display(),
        if case.start.is_some() { "holds the part to change" } else { "is empty so far" }
    );
    // Closed at the end, so that it knows this is all.
    child.stdin.take().expect("piped").write_all(task.as_bytes()).map_err(could_not)?;
    Ok(child)
}

fn score(case: &'static Case, heard: Transcript, text: &str, time: Duration) -> Run {
    let mut graph = load_text(text).map_or_else(|_| Graph::new(), |(g, _)| g);
    let last = Grade::of(&mut graph, &mut case.reference_graph());
    let ending = heard.ending.expect("listen sets it");
    Run {
        case: case.name,
        // It checks its own work before it says it is done; nobody sends it back.
        first: (ending == Ending::Finished).then(|| last.clone()),
        ending,
        last,
        requests: heard.requests.len(),
        fix_rounds: 0,
        refused: heard.refused,
        usage: heard.usage,
        time,
        graph: graph_text(&graph),
        log: heard.log,
        messages: heard.messages,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::CASES;

    fn hears(events: &[Value]) -> (Transcript, Option<String>) {
        let mut t = Transcript { model: "m".into(), ..Default::default() };
        let stopped = events.iter().find_map(|e| t.read(e.clone()).err());
        (t, stopped)
    }
    fn init(source: &str) -> Value {
        json!({ "type": "system", "subtype": "init", "apiKeySource": source, "mcp_servers": [{ "name": "solidweave", "status": "connected" }] })
    }
    fn says(id: &str, block: Value) -> Value {
        json!({ "type": "assistant", "message": { "id": id, "model": "m-1", "content": [block] } })
    }

    #[test]
    fn a_run_is_read_and_scored_by_the_file_it_leaves() {
        let case = &CASES[0];
        let events = [
            init("none"),
            says("a", json!({ "type": "text", "text": "Now the plate." })),
            says("a", json!({ "type": "tool_use", "name": "mcp__solidweave__check", "input": {} })),
            json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "is_error": true, "content": "no file is open" }] } }),
            says("b", json!({ "type": "text", "text": "Done." })),
            json!({ "type": "result", "subtype": "success", "is_error": false, "result": "Done.", "usage": { "input_tokens": 7, "output_tokens": 9 } }),
        ];
        let (heard, stopped) = hears(&events);
        assert_eq!(stopped, None);
        let right = score(case, heard, &graph_text(&case.reference_graph()), Duration::ZERO);
        assert!(right.right() && right.right_first(), "{:?}", right.fault());
        assert_eq!((right.requests, right.refused, right.usage.output, right.log.len()), (2, 1, 9, 4));
        let nothing = score(case, hears(&events).0, "", Duration::ZERO);
        assert!(nothing.counts() && !nothing.right());
    }

    #[test]
    fn keys_limits_and_other_models_never_count_as_wrong_parts() {
        assert!(hears(&[init("ANTHROPIC_API_KEY")]).1.unwrap().contains("would use an API key"));
        let mut other = says("a", json!({}));
        other["message"]["model"] = "n-1".into();
        assert!(hears(&[init("none"), other]).1.unwrap().contains("asked for m but n-1"));
        let limit = json!({ "type": "result", "subtype": "success", "is_error": true, "result": "limit reached" });
        assert_eq!(hears(&[init("none"), limit]).0.ending, Some(Ending::NoAnswer("limit reached".into())));
        for name in ["ANTHROPIC_API_KEY", "anthropic_auth_token", "CLAUDECODE", "CLAUDE_CODE_USE_BEDROCK"] {
            assert!(hidden(name), "{name}");
        }
        assert!(["PATH", "CLAUDE_CONFIG_DIR", "CLAUDE_CODE_OAUTH_TOKEN"].iter().all(|n| !hidden(n)));
    }
}
