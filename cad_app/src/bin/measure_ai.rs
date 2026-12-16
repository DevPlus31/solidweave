//! Measures the AI assistant on the fixed prompts in `cad_app::prompts`.
//!
//! ```text
//! measure_ai                          list the prompts; sends nothing
//! measure_ai plate washer             run these two
//! measure_ai --repeat 3 all           run every prompt three times
//! measure_ai --claude-code plate      run it through Claude Code
//! ```
//!
//! Running needs ANTHROPIC_API_KEY and is billed to its account, except with
//! `--claude-code`: that measures Claude Code with the Solidweave tools, and
//! comes off the subscription Claude Code is signed in with. The model
//! is the editor's: SOLIDWEAVE_MODEL, or the default. Each run is added to
//! a file in `out/` as it ends, with every message and the graph it made.

use cad_app::ai::{self, DEFAULT_MODEL, KEY_VAR, MODEL_VAR};
use cad_app::claude_code;
use cad_app::measure::{post_patiently, run, summary};
use cad_app::prompts::{CASES, Case};
use std::fs::{self, File};
use std::io::Write;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some(claude_code::SERVE) {
        let served = cad_app::mcp::serve(std::io::stdin().lock(), std::io::stdout().lock());
        return if served.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    match measure() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// The cases and number of repeats asked for, and whether to run them through
/// Claude Code. No cases means: list them.
fn arguments(mut args: impl Iterator<Item = String>) -> Result<(Vec<&'static Case>, usize, bool), String> {
    let (mut cases, mut repeat, mut subscription) = (Vec::new(), 1, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "all" => cases.extend(CASES),
            "--claude-code" => subscription = true,
            "--repeat" => {
                let n = args.next().and_then(|n| n.parse().ok()).filter(|&n| n > 0);
                repeat = n.ok_or("--repeat needs a number, such as --repeat 3")?;
            }
            name => {
                let case = CASES.iter().find(|c| c.name == name);
                cases.push(case.ok_or_else(|| format!("there is no prompt '{name}'; run without arguments to list them"))?);
            }
        }
    }
    Ok((cases, repeat, subscription))
}

fn measure() -> Result<(), String> {
    let (cases, repeat, subscription) = arguments(std::env::args().skip(1))?;
    if cases.is_empty() {
        for c in CASES {
            println!("{:<20} {}{}", c.name, if c.start.is_some() { "(changes a part) " } else { "" }, c.prompt);
        }
        println!("\n{} prompts. Name some to run them, or 'all'. Runs are billed to the account of {KEY_VAR}; with --claude-code they come off Claude Code's subscription.", CASES.len());
        return Ok(());
    }
    let key = std::env::var(KEY_VAR).or_else(|_| if subscription { Ok(String::new()) } else { Err(format!("set {KEY_VAR} to run prompts, or use --claude-code; nothing was sent")) })?;
    let program = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    let model = std::env::var(MODEL_VAR).unwrap_or_else(|_| DEFAULT_MODEL.into());

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let path = format!("out/measure-{stamp}.jsonl");
    let could_not = |e: std::io::Error| format!("could not write {path}: {e}");
    fs::create_dir_all("out").map_err(could_not)?;
    let mut file = File::create(&path).map_err(could_not)?;

    let mut runs = Vec::new();
    let mut silent = 0;
    'all: for _ in 0..repeat {
        for case in &cases {
            let r = if subscription {
                // Away from the repository, which holds the answers.
                let folder = std::env::temp_dir().join(format!("solidweave-measure-{stamp}-{}", runs.len()));
                fs::create_dir_all(&folder).map_err(|e| format!("could not make {}: {e}", folder.display()))?;
                let r = claude_code::run(case, &model, &program, &folder);
                let _ = fs::remove_dir_all(&folder);
                r
            } else {
                let mut post = |body: &_| post_patiently(&mut |b| ai::send(&key, b), &mut std::thread::sleep, body);
                run(case, &model, &mut post)
            };
            let mut line = r.to_json();
            line["model"] = model.as_str().into();
            line["claude_code"] = subscription.into();
            writeln!(file, "{line}").map_err(could_not)?;
            let mark = match (r.counts(), r.right()) {
                (false, _) => "  -  ",
                (true, true) => "right",
                (true, false) => "WRONG",
            };
            println!(
                "{mark} {:<20} {:>2} requests, {} fix rounds, {:>3.0} s  {}",
                r.case,
                r.requests,
                r.fix_rounds,
                r.time.as_secs_f64(),
                r.fault().unwrap_or_default()
            );
            silent = if r.counts() { 0 } else { silent + 1 };
            runs.push(r);
            if silent == 2 {
                println!("two runs in a row got no answer, so the rest were not started");
                break 'all;
            }
        }
    }
    let note = if subscription { "Claude Code with the Solidweave tools, off its subscription: the price below is only a measure of size.\n" } else { "" };
    println!("\n{note}{}\n\nEvery message: {path}", summary(&runs, &model));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_choose_cases() {
        let parse = |s: &str| arguments(s.split_whitespace().map(String::from));
        assert!(parse("").unwrap().0.is_empty());
        let (cases, repeat, subscription) = parse("--repeat 3 washer plate").unwrap();
        assert!(!subscription && parse("--claude-code plate").unwrap().2);
        assert_eq!((cases.iter().map(|c| c.name).collect::<Vec<_>>(), repeat), (vec!["washer", "plate"], 3));
        assert_eq!(parse("all").unwrap().0.len(), CASES.len());
        for (bad, expected) in [("sprocket", "no prompt 'sprocket'"), ("--repeat all", "--repeat needs"), ("--repeat 0 all", "--repeat needs")] {
            assert!(parse(bad).err().unwrap().contains(expected), "{bad}");
        }
    }
}
