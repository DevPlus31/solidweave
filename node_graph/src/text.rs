//! Reading a graph back from its text form (what `Graph::to_text` writes and
//! an LLM reads), so the same text can be saved, loaded, kept as an undo
//! snapshot, or written by an AI.
//!
//! One node per line, in any order:
//!
//! ```text
//! n0 = Slider(name="plate width", value=40, range=0..100)
//! n2 = Rectangle(x=n0.N, y=5)
//! n3 = Move(profile=n2.R, x=n0.N / 2 + 1)
//! n4 = Extrude(profile=n3.P, height=n1.N)   # ERROR: anything after # is ignored
//! ```
//!
//! An input is wired from `n<id>.<output>`, left at its default (the default
//! value, or `∅` for inputs without one), or omitted. A number input may also
//! be a constant or a formula; see `formula`. Leading
//! `key=value` items that are not inputs set the node's state, such as a
//! Slider's value and range. An Outline's path is a list of points, see
//! `path`. Any node may have a `name` in double quotes,
//! which only helps the reader: wires use ids. Node ids are kept as written.
//! Reusable parts are defined between `part Name` and `end`, see `part`.

use crate::graph::{Graph, NodeId};
use crate::part::Part;
use crate::nodes::builtin;
use std::sync::Arc;

/// One `n<id> = Name(args)` line.
struct Line<'a> {
    number: usize,
    id: NodeId,
    name: &'a str,
    args: Vec<(&'a str, &'a str)>,
}

fn parse_line(number: usize, line: &str) -> Result<Option<Line<'_>>, String> {
    let line = line.split('#').next().unwrap_or("").trim();
    if line.is_empty() {
        return Ok(None);
    }
    let err = |msg: &str| format!("line {number}: {msg}: {line}");
    let (lhs, rhs) = line.split_once('=').ok_or_else(|| err("expected 'n<id> = Node(...)'"))?;
    let id = parse_id(lhs.trim()).ok_or_else(|| err("expected a node id like n3"))?;
    let rhs = rhs.trim();
    let open = rhs.find('(').ok_or_else(|| err("expected '('"))?;
    let body = rhs[open + 1..].strip_suffix(')').ok_or_else(|| err("expected ')' at the end"))?;
    if body.matches('"').count() % 2 == 1 {
        return Err(err("a name is missing its closing quote"));
    }
    // A comma inside a quoted name or a function's brackets does not end the
    // item.
    let (mut quoted, mut depth) = (false, 0);
    let args = body
        .split(|c| {
            quoted ^= c == '"';
            if !quoted {
                depth += i32::from(matches!(c, '(' | '[')) - i32::from(matches!(c, ')' | ']'));
            }
            c == ',' && !quoted && depth == 0
        })
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(|a| a.split_once('=').map(|(k, v)| (k.trim(), v.trim())).ok_or_else(|| err(&format!("'{a}' is not key=value"))))
        .collect::<Result<_, _>>()?;
    Ok(Some(Line { number, id, name: rhs[..open].trim(), args }))
}

fn parse_id(s: &str) -> Option<NodeId> {
    s.strip_prefix('n')?.parse().ok().map(NodeId)
}

/// A line of the text form: in which part's definition it stands, if any.
/// The lines `part …` and `end` count as inside.
pub fn lines_with_part(text: &str) -> impl Iterator<Item = (Option<&str>, &str)> {
    let mut inside = None;
    text.lines().map(move |l| {
        let mut words = l.split_whitespace();
        let at = match words.next() {
            Some("part") => {
                inside = words.next();
                inside
            }
            Some("end") => inside.take(),
            _ => inside,
        };
        (at, l)
    })
}

/// A part's definition as written, not read yet.
struct Block<'a> {
    number: usize,
    name: &'a str,
    about: &'a str,
    lines: Vec<(usize, &'a str)>,
}

/// The definitions in a text, and the lines that are not in one.
type Sections<'a> = (Vec<Block<'a>>, Vec<(usize, &'a str)>);

fn sections(text: &str) -> Result<Sections<'_>, String> {
    let (mut blocks, mut rest) = (Vec::<Block>::new(), Vec::new());
    let mut open: Option<Block> = None;
    for (i, line) in text.lines().enumerate() {
        let number = i + 1;
        let words = line.split('#').next().unwrap_or("").trim();
        if let Some(head) = words.strip_prefix("part").filter(|h| h.starts_with(char::is_whitespace)) {
            if let Some(b) = &open {
                return Err(format!("line {number}: part {} has no 'end' before this; parts are not written inside one another", b.name));
            }
            let (name, about) = head.trim().split_once(char::is_whitespace).unwrap_or((head.trim(), ""));
            let about = about.trim();
            let quoted = about.strip_prefix('"').and_then(|a| a.strip_suffix('"')).filter(|a| !a.contains('"'));
            let about = quoted.or(about.is_empty().then_some("")).ok_or_else(|| format!("line {number}: expected part {name} \"what it is\""))?;
            if blocks.iter().any(|b| b.name == name) {
                return Err(format!("line {number}: part {name} is defined twice"));
            }
            if builtin(name).is_some() {
                return Err(format!("line {number}: {name} is a node type already; give the part another name"));
            }
            open = Some(Block { number, name, about, lines: Vec::new() });
        } else if words == "end" {
            blocks.push(open.take().ok_or_else(|| format!("line {number}: 'end' without a part"))?);
        } else {
            open.as_mut().map_or(&mut rest, |b| &mut b.lines).push((number, line));
        }
    }
    match open {
        Some(b) => Err(format!("line {}: part {} has no 'end'", b.number, b.name)),
        None => Ok((blocks, rest)),
    }
}

/// Reads the part called `name` after those it uses, and adds it to `done`.
fn define(name: &str, blocks: &[Block], open: &mut Vec<String>, done: &mut Vec<Arc<Part>>) -> Result<(), String> {
    let Some(block) = blocks.iter().find(|b| b.name == name).filter(|_| !done.iter().any(|p| p.name() == name)) else { return Ok(()) };
    let at = |e: String| format!("line {}: {e}", block.number);
    if open.iter().any(|n| n == name) {
        return Err(at(format!("part {name} is made of itself")));
    }
    open.push(name.to_string());
    for &(number, line) in &block.lines {
        if let Some(l) = parse_line(number, line)? {
            define(l.name, blocks, open, done)?;
        }
    }
    open.pop();
    let mut graph = build(&block.lines, done)?;
    graph.set_parts(Vec::new()); // its nodes hold the parts they need
    done.push(Arc::new(Part::new(block.name, block.about, graph).map_err(at)?));
    Ok(())
}

impl Graph {
    /// Builds a graph from its text form; see the module docs. Errors name
    /// the line at fault. Every wire goes through `connect`, so type
    /// mismatches and cycles are refused as they are in an editor.
    pub fn from_text(text: &str) -> Result<Graph, String> {
        let (blocks, rest) = sections(text)?;
        build(&rest, &read_parts(&blocks)?)
    }
}

fn read_parts(blocks: &[Block]) -> Result<Vec<Arc<Part>>, String> {
    let mut parts = Vec::new();
    for b in blocks {
        define(b.name, blocks, &mut Vec::new(), &mut parts)?;
    }
    Ok(parts)
}

/// Only the parts a text defines.
pub(crate) fn parts(text: &str) -> Result<Vec<Arc<Part>>, String> {
    read_parts(&sections(text)?.0)
}

/// A graph from its nodes' lines.
fn build(lines: &[(usize, &str)], parts: &[Arc<Part>]) -> Result<Graph, String> {
        let lines: Vec<Line> = lines.iter().filter_map(|&(i, l)| parse_line(i, l).transpose()).collect::<Result<_, _>>()?;
        let mut g = Graph::new();
        g.set_parts(parts.to_vec());
        let mut set = Vec::new();
        for l in &lines {
            let mut ty = g.create(l.name).ok_or_else(|| format!("line {}: unknown node '{}'", l.number, l.name))?;
            let inputs = ty.inputs();
            let mut label = "";
            for &(key, value) in &l.args {
                if key == "name" {
                    label = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
                    continue;
                }
                match inputs.iter().position(|p| p.name == key) {
                    // The nodes it reads may come further down.
                    Some(port) => set.push((l.number, l.id, port, key, value)),
                    None => ty = ty.with_state(key, value).map_err(|e| format!("line {}: {e}", l.number))?,
                }
            }
            g.place_node(l.id, ty).and_then(|()| g.set_label(l.id, label)).map_err(|e| format!("line {}: {e}", l.number))?;
        }
        for (number, to, port, key, value) in set {
            g.set_input(to, port, value).map_err(|e| format!("line {number}: {key}={value}: {e}"))?;
        }
        Ok(g)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nodes::*;
    use crate::slider;

    fn plate() -> Graph {
        let mut g = Graph::new();
        let rect = g.add_node(Box::new(Rectangle));
        let w = g.add_node(slider(40.0, 1.0, 100.0));
        let ext = g.add_node(Box::new(Extrude));
        let h = g.add_node(slider(6.5, 0.5, 20.0));
        g.connect(w, 0, rect, 0).unwrap();
        g.connect(rect, 0, ext, 0).unwrap();
        g.connect(h, 0, ext, 1).unwrap();
        let vol = g.add_node(Box::new(Volume));
        g.connect(ext, 0, vol, 0).unwrap();
        g
    }

    #[test]
    fn text_round_trips_exactly() {
        let mut g = plate();
        g.remove_node(NodeId(1)).unwrap(); // a gap in the ids must survive
        let text = g.to_text();
        let mut back = Graph::from_text(&text).unwrap();
        assert_eq!(back.to_text(), text);
        assert_eq!(back.node_ids(), g.node_ids());
        g.evaluate();
        back.evaluate();
        assert_eq!(back.output(NodeId(4), 0)[0].as_number().unwrap(), g.output(NodeId(4), 0)[0].as_number().unwrap());
    }

    #[test]
    fn hand_written_text_builds_a_working_graph() {
        // As an AI might write it: any order, comments, omitted defaults.
        let text = "
            n5 = Volume(solid=n4.S)
            n4 = Extrude(profile=n2.R, height=n3.N)  # the part
            n2 = Rectangle(x=n0.N, y=n1.N)
            n0 = Slider(value=3, range=0..10)
            n1 = Slider(value=2, range=0..10)
            n3 = Slider(value=4, range=0..10)
        ";
        let mut g = Graph::from_text(text).unwrap();
        g.evaluate();
        assert_eq!(g.output(NodeId(5), 0)[0].as_number().unwrap(), 24.0);
        assert_eq!(g.node_type(NodeId(0)).unwrap().number_setting(), Some((3.0, 0.0..=10.0)));
    }

    #[test]
    fn names_survive_the_round_trip() {
        let text = "n0 = Slider(name=\"width, outer (mm) = x\", value=3, range=0..10)\nn1 = Rectangle(name=\"plate\", x=n0.N, y=5)\n";
        let mut g = Graph::from_text(text).unwrap();
        assert_eq!(g.label(NodeId(0)), Some("width, outer (mm) = x"));
        assert_eq!(g.to_text(), text);
        // Naming recomputes nothing, and an empty name removes it.
        g.evaluate();
        g.set_label(NodeId(1), " base ").unwrap();
        assert_eq!(g.label(NodeId(1)), Some("base"));
        g.set_label(NodeId(1), "").unwrap();
        g.evaluate();
        assert_eq!(g.last_solve_count, 0);
        assert!(g.to_text().ends_with("n1 = Rectangle(x=n0.N, y=5)\n"));
        // Quotes may be left out when there is no comma.
        assert_eq!(Graph::from_text("n0 = Circle(name=hole)").unwrap().label(NodeId(0)), Some("hole"));
    }

    #[test]
    fn errors_name_the_line() {
        let cases = [
            ("n0 = Teleport()", "line 1: unknown node 'Teleport'"),
            ("n0 = Rectangle(x=n7.N)", "line 1: x=n7.N: no node n7"),
            ("n0 = Rectangle(x=n7.N + 1)", "line 1: x=n7.N + 1: no node n7"),
            ("n0 = Slider(value=1, range=0..2)\nn1 = Volume(solid=n0.N)", "line 2: solid=n0.N: type mismatch"),
            ("n0 = Rectangle(x=12 +)", "line 1: x=12 +: the formula stops"),
            ("n0 = Rectangle(x=min(1, 2)", "a ')' is missing"),
            ("n0 = Volume(solid=12)", "input 'solid' takes a Solid"),
            ("n0 = Rectangle()\nn1 = Circle(x=n0.R * 2)", "n0.R is a Profile, and formulas work on numbers"),
            ("n0 = Slider(colour=red)", "line 1: Slider has no setting 'colour'"),
            ("n0 = Rectangle()\nn0 = Circle()", "line 2: n0 is defined twice"),
            ("n0 = Circle(name=\"hole)", "line 1: a name is missing its closing quote"),
            ("n0 = Circle(name=a\"b\"c)", "line 1: a name cannot contain"),
            ("rectangle please", "line 1: expected 'n<id> = Node(...)'"),
        ];
        for (text, expected) in cases {
            let err = Graph::from_text(text).err().unwrap_or_default();
            assert!(err.contains(expected), "{text:?}: got {err:?}");
        }
    }

    #[test]
    fn cycles_are_refused_when_reading_too() {
        let text = "n0 = Move(profile=n1.P)\nn1 = Move(profile=n0.P)";
        assert!(Graph::from_text(text).err().unwrap().contains("cycle"));
    }

    #[test]
    fn constants_and_formulas_round_trip_and_follow_their_sources() {
        let text = "\
n0 = Slider(value=60, range=10..100)
n1 = Series(start=0, step=n0.N / 4, count=3)
n2 = Circle(x=n1.S - n0.N / 2, y=-12.5, radius=min(n0.N / 10, 4))
n3 = Extrude(profile=n2.C, height=1)
";
        let mut g = Graph::from_text(text).unwrap();
        // x reads two outputs and radius one; Extrude's height is its default.
        assert_eq!(g.wires().iter().filter(|w| w.to == NodeId(2)).count(), 3);
        assert!(g.formula(NodeId(2), 1).as_deref() == Some("-12.5") && !g.is_set(NodeId(3), 1));
        assert_eq!(g.to_text(), text);
        let circles = |g: &Graph| -> Vec<(f64, f64, f64)> {
            g.output(NodeId(2), 0)
                .iter()
                .map(|v| match v.as_profile().unwrap().outer {
                    mini_brep::Ring::Circle { center, radius } => (center.x, center.y, radius),
                    _ => panic!(),
                })
                .collect()
        };
        g.evaluate();
        assert_eq!(circles(&g), [(-30.0, -12.5, 4.0), (-15.0, -12.5, 4.0), (0.0, -12.5, 4.0)]);
        g.set_number(NodeId(0), 20.0).unwrap();
        g.evaluate();
        assert_eq!(circles(&g), [(-10.0, -12.5, 2.0), (-5.0, -12.5, 2.0), (0.0, -12.5, 2.0)]);
    }

    #[test]
    fn an_outline_follows_its_sliders() {
        let text = "\
n0 = Slider(name=\"width\", value=40, range=10..100)
n1 = Slider(name=\"corner radius\", value=5, range=0..30)
n2 = Outline(path=[(0, 0, n1.N), (n0.N, 0, n1.N), (n0.N, 20), arc(n0.N / 2, 30), (0, 20)])
n3 = Circle(x=n0.N / 2, y=15, radius=4)
n4 = Difference(outer=n2.P, holes=n3.C)
n5 = Extrude(profile=n4.P, height=2)
";
        let mut g = Graph::from_text(text).unwrap();
        let path = "(path=[(0, 0, n1.N), (n0.N, 0, n1.N), (n0.N, 20), arc(n0.N / 2, 30), (0, 20)])";
        assert!(g.to_text().contains(path) && Graph::from_text(&g.to_text()).unwrap().to_text() == g.to_text());
        assert_eq!(g.wires().iter().filter(|w| w.to == NodeId(2)).count(), 2, "one wire for each Slider it reads");
        // The bow over a chord of w rising 10 belongs to a circle of radius
        // (w²/4 + 100) / 20.
        let volume = |w: f64, r: f64| {
            let pi = std::f64::consts::PI;
            let big = (w * w / 4.0 + 100.0) / 20.0;
            let turn = 4.0 * (20.0 / w).atan();
            2.0 * (20.0 * w - 2.0 * r * r * (1.0 - pi / 4.0) + big * big * (turn - turn.sin()) / 2.0 - 16.0 * pi)
        };
        for (w, r) in [(40.0, 5.0), (60.0, 12.5), (30.0, 0.0)] {
            g.set_number(NodeId(0), w).unwrap();
            g.set_number(NodeId(1), r).unwrap();
            let report = g.check();
            assert!(report.is_ok(), "{report}");
            let found = g.solids_of(NodeId(5))[0].volume();
            assert!((found - volume(w, r)).abs() < 1e-6, "{w}, {r}: {found} vs {}", volume(w, r));
        }
        let seen = g.inspect(NodeId(2)).unwrap();
        assert!(seen.contains("profile: 4 corners and 1 arc, x 0 to 30, y 0 to 30"), "{seen}");
        // A setting that cannot be drawn is an error of the node.
        g.set_number(NodeId(1), 20.0).unwrap();
        g.evaluate();
        assert!(g.error(NodeId(2)).unwrap().contains("make the radius smaller"), "{:?}", g.error(NodeId(2)));
    }

    #[test]
    fn outline_inputs_default_to_a_rectangle_and_take_lists() {
        let mut g = Graph::from_text("n0 = Series(start=2, step=2, count=3)\nn1 = Outline(path=[(0, 0), (n0.S, 0), (0, 2)])\nn2 = Extrude(profile=n1.P)\nn3 = Outline()").unwrap();
        g.evaluate();
        let volumes: Vec<f64> = g.solids_of(NodeId(2)).iter().map(|s| s.volume()).collect();
        assert!(volumes.len() == 3 && volumes.iter().zip([2.0, 4.0, 6.0]).all(|(a, b)| (a - b).abs() < 1e-9), "{volumes:?}");
        let default = "[(0, 0), (10, 0), (10, 5), (0, 5)]";
        assert!(g.to_text().contains(&format!("n3 = Outline(path={default})")));
        g.set_input(NodeId(3), 0, "[(0,0),(1,0),(0,1)]").unwrap();
        assert!(g.is_set(NodeId(3), 0));
        g.set_input(NodeId(3), 0, "[(0,0),(10,0),(10,5),(0,5)]").unwrap();
        assert!(!g.is_set(NodeId(3), 0), "the default again, spaced differently");
        // Only numbers go in, and nothing else can be wired to a path.
        assert!(g.set_input(NodeId(3), 0, "[(n1.P, 0), (1, 0), (0, 1)]").unwrap_err().contains("formulas work on numbers"));
        assert!(g.set_input(NodeId(3), 0, "n1.P").unwrap_err().contains("type mismatch"));
        assert!(g.set_input(NodeId(3), 0, "12").unwrap_err().contains("a path is a list of points"));
        let mut g = Graph::from_text("n0 = Outline(path=[(0, 0), (4, 4), (4, 0), (0, 3)])").unwrap();
        g.evaluate();
        assert_eq!(g.error(NodeId(0)), Some("the outline crosses or touches itself"));
    }

    #[test]
    fn a_formula_that_gives_no_number_is_an_error_of_its_node() {
        let mut g = Graph::from_text("n0 = Slider(value=0, range=0..9)\nn1 = Circle(radius=5 / n0.N)\nn2 = Extrude(profile=n1.C)").unwrap();
        g.evaluate();
        assert_eq!(g.error(NodeId(1)), Some("radius = 5 / n0.N comes out as inf, not a usable number"));
        assert_eq!(g.error(NodeId(2)), Some("upstream Circle failed"));
        g.set_number(NodeId(0), 5.0).unwrap();
        g.evaluate();
        assert_eq!(g.error(NodeId(2)), None);
    }

    #[test]
    fn wires_formulas_and_defaults_replace_each_other() {
        let mut g = Graph::from_text("n0 = Slider(value=4, range=0..9)\nn1 = Slider(value=3, range=0..9)\nn2 = Rectangle(x=n0.N + n1.N, y=n0.N)").unwrap();
        let x = (NodeId(2), 0);
        g.connect(NodeId(1), 0, x.0, x.1).unwrap();
        assert!(g.to_text().contains("x=n1.N, y=n0.N") && g.wires().len() == 2);
        g.set_input(x.0, x.1, "n0.N * n1.N").unwrap();
        // Refused, so nothing changes.
        assert!(g.set_input(x.0, x.1, "n0.N * ").is_err());
        assert!(g.set_input(x.0, x.1, "n2.R").is_err() && g.set_input(x.0, x.1, "n9.N + 1").is_err());
        assert_eq!(g.formula(x.0, x.1).as_deref(), Some("n0.N * n1.N"));
        // A formula goes when a node it reads does.
        g.remove_node(NodeId(1)).unwrap();
        assert!(g.to_text().contains("Rectangle(x=10, y=n0.N)") && g.wires().len() == 1);
        g.set_input(x.0, x.1, "7").unwrap();
        g.disconnect(x.0, x.1);
        assert!(!g.is_set(x.0, x.1));
        // A cycle through a formula.
        let text = "n0 = Circle(x=n2.V / 2)\nn1 = Extrude(profile=n0.C)\nn2 = Volume(solid=n1.S)";
        assert!(Graph::from_text(text).err().unwrap().contains("cycle"));
    }
}
