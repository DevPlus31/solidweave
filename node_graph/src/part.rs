//! Reusable parts: building blocks that are graphs themselves.
//!
//! ```text
//! part Boss "post with a screw hole"
//!   n0 = Slider(name="radius", value=4, range=2..10)
//!   n1 = Slider(name="height", value=8, range=1..50)
//!   n2 = Circle(radius=n0.N)
//!   n3 = Extrude(profile=n2.C, height=n1.N)
//! end
//! n0 = Boss(radius=5)
//! ```
//!
//! A part's named Sliders are its inputs: the value is the default, the range
//! what it accepts. What it makes and does not use itself, solids and
//! profiles, are its outputs. So any graph can serve as a part, and a part
//! is drawn and tested like any graph. Each use evaluates a copy that shares
//! all that the inputs do not change.

use crate::graph::{Graph, NodeId};
use crate::kernel::Kernel;
use crate::nodes::{NodeType, Port};
use crate::value::{Data, Kind, Value};
use std::sync::{Arc, OnceLock};

/// An input: the Slider inside that it sets.
#[derive(Debug, Clone, PartialEq)]
struct Input {
    port: String,
    slider: NodeId,
    value: f64,
    range: (f64, f64),
}

#[derive(Debug, Clone, PartialEq)]
struct Output {
    port: String,
    node: NodeId,
    out_port: usize,
    kind: Kind,
}

/// A part's definition.
pub struct Part {
    name: String,
    about: String,
    graph: Graph,
    inputs: Vec<Input>,
    outputs: Vec<Output>,
    /// The graph evaluated at its own values, by the kernel of that name.
    at_rest: OnceLock<(&'static str, Graph)>,
}

/// A node's name as a port name: `hole radius` becomes `hole_radius`.
fn port_name(label: &str) -> Result<String, String> {
    let words: Vec<&str> = label.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let name = words.join("_");
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) || name == "name" {
        return Err(format!("\"{label}\" cannot be the name of an input or output: start it with a letter, and do not call it 'name'"));
    }
    Ok(name)
}

fn no_twins<'a>(names: impl Iterator<Item = &'a String>, what: &str) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for n in names {
        if !seen.insert(n) {
            return Err(format!("two {what} are called '{n}'"));
        }
    }
    Ok(())
}

impl Part {
    pub fn new(name: &str, about: &str, graph: Graph) -> Result<Part, String> {
        if !name.starts_with(|c: char| c.is_ascii_uppercase()) || !name.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(format!("a part's name is letters and digits and starts with a capital, such as ScrewBoss, not '{name}'"));
        }
        let mut inputs = Vec::new();
        let (mut solids, mut profiles) = (Vec::new(), Vec::new());
        for id in graph.node_ids() {
            let ty = graph.node_type(id).expect("live node");
            if let (Some((value, range)), Some(label)) = (ty.number_setting(), graph.label(id)) {
                inputs.push(Input { port: port_name(label)?, slider: id, value, range: (*range.start(), *range.end()) });
            }
            for (out_port, p) in ty.outputs().into_iter().enumerate() {
                let used = |by: &dyn Fn(NodeId) -> bool| graph.wires().iter().any(|w| (w.from, w.out_port) == (id, out_port) && by(w.to));
                match p.kind {
                    Kind::Solid if !used(&|to| graph.makes_solids(to)) => solids.push((id, out_port, p)),
                    Kind::Profile if !used(&|_| true) => profiles.push((id, out_port, p)),
                    _ => {}
                }
            }
        }
        let made: Vec<_> = solids.into_iter().chain(profiles).map(|(id, out_port, p)| (id, out_port, p.kind)).collect();
        let outputs = match made.as_slice() {
            [] => return Err(format!("part {name} makes no solid or profile")),
            [(node, out_port, kind)] => {
                let port = if *kind == Kind::Solid { "S" } else { "P" };
                vec![Output { port: port.into(), node: *node, out_port: *out_port, kind: *kind }]
            }
            many => many
                .iter()
                .map(|&(node, out_port, kind)| {
                    let label = graph.label(node).ok_or_else(|| format!("part {name} makes several things, so name each of them: n{} has no name", node.0))?;
                    Ok(Output { port: port_name(label)?, node, out_port, kind })
                })
                .collect::<Result<_, String>>()?,
        };
        no_twins(inputs.iter().map(|i| &i.port), "inputs")?;
        no_twins(outputs.iter().map(|o| &o.port), "outputs")?;
        Ok(Part { name: name.into(), about: about.into(), graph, inputs, outputs, at_rest: OnceLock::new() })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The definition as it stands in a graph's text.
    pub fn to_text(&self) -> String {
        let about = if self.about.is_empty() { String::new() } else { format!(" \"{}\"", self.about) };
        let body: String = self.graph.to_text().lines().map(|l| format!("  {l}\n")).collect();
        format!("part {}{about}\n{body}end\n", self.name)
    }

    /// What it makes of one set of numbers: a list for each output.
    fn make(&self, kernel: &dyn Kernel, numbers: &[f64]) -> Result<Vec<Data>, String> {
        let evaluated = || {
            let mut g = self.graph.clone();
            g.evaluate_on(kernel, || true);
            (kernel.name(), g)
        };
        let (by, at_rest) = self.at_rest.get_or_init(evaluated);
        let mut g = if *by == kernel.name() { at_rest.clone() } else { evaluated().1 };
        for (input, &n) in self.inputs.iter().zip(numbers) {
            let (lo, hi) = input.range;
            if !(lo..=hi).contains(&n) {
                return Err(format!("{} is {n}, but {} takes {lo} to {hi}", input.port, self.name));
            }
            if n != input.value {
                g.force(input.slider, n);
            }
        }
        g.evaluate_on(kernel, || true);
        if let Some(p) = g.node_problems().first() {
            return Err(format!("inside {}, {p}", self.name));
        }
        Ok(self.outputs.iter().map(|o| g.output(o.node, o.out_port).to_vec()).collect())
    }
}

/// One use of a part.
#[derive(Clone)]
pub struct PartNode(pub Arc<Part>);

impl NodeType for PartNode {
    fn name(&self) -> &str {
        &self.0.name
    }
    fn description(&self) -> &str {
        if self.0.about.is_empty() { "A part defined in this graph." } else { &self.0.about }
    }
    fn inputs(&self) -> Vec<Port> {
        let port = |i: &Input| Port { name: i.port.clone().into(), kind: Kind::Number, default: Some(Value::Number(i.value)) };
        self.0.inputs.iter().map(port).collect()
    }
    fn outputs(&self) -> Vec<Port> {
        self.0.outputs.iter().map(|o| Port { name: o.port.clone().into(), kind: o.kind, default: None }).collect()
    }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> {
        unreachable!("solve_lists does it")
    }
    /// Longest-list matching, as for any node, but one use may make a list.
    fn solve_lists(&self, kernel: &dyn Kernel, inputs: &[Data]) -> Result<Vec<Data>, String> {
        let mut out = vec![Vec::new(); self.0.outputs.len()];
        if inputs.iter().any(Vec::is_empty) {
            return Ok(out);
        }
        for i in 0..inputs.iter().map(Vec::len).max().unwrap_or(1) {
            let numbers = inputs.iter().map(|d| d[i.min(d.len() - 1)].as_number()).collect::<Result<Vec<_>, _>>()?;
            for (o, made) in out.iter_mut().zip(self.0.make(kernel, &numbers)?) {
                o.extend(made);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const BOSS: &str = "\
part Boss \"post with a hole\"
  n0 = Slider(name=\"radius\", value=4, range=2..10)
  n1 = Slider(name=\"hole radius\", value=1, range=0.5..5)
  n2 = Circle(x=0, y=0, radius=n0.N)
  n3 = Circle(x=0, y=0, radius=n1.N)
  n4 = Difference(outer=n2.C, holes=n3.C)
  n5 = Extrude(profile=n4.P, height=6)
end
";

    fn volumes(g: &mut Graph, id: usize) -> Vec<f64> {
        g.evaluate();
        assert_eq!(g.error(NodeId(id)), None);
        g.solids_of(NodeId(id)).iter().map(|s| s.volume()).collect()
    }

    fn close(a: &[f64], b: &[f64]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-9 * b.abs())
    }

    #[test]
    fn a_part_is_used_with_its_defaults_numbers_and_lists() {
        let text = format!("{BOSS}n0 = Boss(radius=4, hole_radius=1)\nn1 = Series(start=2, step=1, count=3)\nn2 = Boss(radius=n1.S + 1, hole_radius=n1.S / 2)\n");
        let mut g = Graph::from_text(&text).unwrap();
        assert_eq!(g.to_text(), text);
        assert!(close(&volumes(&mut g, 0), &[PI * 15.0 * 6.0]));
        let ring = |r: f64, h: f64| PI * (r * r - h * h) * 6.0;
        assert!(close(&volumes(&mut g, 2), &[ring(3.0, 1.0), ring(4.0, 1.5), ring(5.0, 2.0)]));
        // Two uses at the same numbers share what does not depend on them.
        assert_eq!(g.node_type(NodeId(0)).unwrap().description(), "post with a hole");
    }

    #[test]
    fn parts_use_parts_in_any_order() {
        let pair = "part Pair\n  n0 = Slider(name=\"gap\", value=20, range=9..50)\n  n1 = Boss(radius=3)\n  n2 = MoveSolid(solid=n1.S, x=n0.N)\n\
  n3 = Sphere(name=\"ball\", z=20)\n  n4 = SolidUnion(name=\"posts\", A=n1.S, B=n2.S)\nend\n";
        let mut g = Graph::from_text(&format!("{pair}{BOSS}n7 = Pair(gap=30)")).unwrap();
        let ports: Vec<String> = g.node_type(NodeId(7)).unwrap().outputs().iter().map(|p| p.name.to_string()).collect();
        assert_eq!(ports, ["ball", "posts"]);
        g.evaluate();
        let posts = g.output(NodeId(7), 1)[0].as_solid().unwrap();
        assert!((posts.volume() - 2.0 * PI * 8.0 * 6.0).abs() < 1e-9);
        assert!((posts.bounding_box().unwrap().1.x - 33.0).abs() < 1e-9);
        // Text and back again.
        let text = g.to_text();
        assert_eq!(Graph::from_text(&text).unwrap().to_text(), text.split("   #").next().unwrap());
    }

    #[test]
    fn mistakes_say_what_would_work() {
        let cases = [
            ("n0 = Boss(radius=30)", "radius is 30, but Boss takes 2 to 10"),
            ("n0 = Boss(radius=3, hole_radius=4)", "inside Boss, n4 Difference: "),
        ];
        for (line, expected) in cases {
            let mut g = Graph::from_text(&format!("{BOSS}{line}")).unwrap();
            g.evaluate();
            assert!(g.error(NodeId(0)).unwrap().contains(expected), "{:?}", g.error(NodeId(0)));
        }
        let cases = [
            (format!("{BOSS}n0 = Boss(width=3)"), "line 9: Boss has no setting 'width'"),
            (format!("{BOSS}{BOSS}"), "line 9: part Boss is defined twice"),
            ("part Boss\nn0 = Sphere()".into(), "line 1: part Boss has no 'end'"),
            ("end".into(), "line 1: 'end' without a part"),
            ("part Sphere\n n0 = Sphere()\nend".into(), "line 1: Sphere is a node type already"),
            ("part boss\n n0 = Sphere()\nend".into(), "starts with a capital"),
            ("part Nothing\n n0 = Slider()\nend".into(), "part Nothing makes no solid or profile"),
            ("part Two\n n0 = Sphere()\n n1 = Sphere()\nend".into(), "name each of them"),
            ("part A\n n0 = B()\nend\npart B\n n0 = A()\nend".into(), "is made of itself"),
            ("part A\n n0 = Sphere()\n n1 = Boxx()\nend".into(), "line 3: unknown node 'Boxx'"),
        ];
        for (text, expected) in cases {
            let e = Graph::from_text(&text).err().unwrap_or_default();
            assert!(e.contains(expected), "{text:?}: {e}");
        }
    }

    #[test]
    fn what_the_inputs_do_not_change_is_made_once() {
        let mut g = Graph::from_text(&format!("{BOSS}n0 = Boss()\nn1 = Boss()")).unwrap();
        g.evaluate();
        assert!(Arc::ptr_eq(&g.solids_of(NodeId(0))[0], &g.solids_of(NodeId(1))[0]));
    }
}
