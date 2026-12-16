//! Revisions: which state of a graph an edit was based on.
//!
//! The editor and the MCP server are separate processes that share only the
//! `.swv` file, so neither can own a revision counter the other trusts, and a
//! counter would start over with each server. A revision is therefore a hash
//! of the graph itself: both sides, and a restarted server, agree on it
//! without talking, and an edit that is undone gives the old revision back.
//!
//! It covers nodes, settings and wires. Canvas positions and comments are
//! left out: dragging a node about does not invalidate an AI's edit.

use crate::document::{Positions, graph_text};
use node_graph::Graph;
use node_graph::text::lines_with_part;
use std::collections::{BTreeMap, VecDeque};

/// Each node's line of the text form, by node id. `to_text` orders lines by
/// dependency, with ties broken by the order wires were made in, so equal
/// graphs can print differently; sorted by id they cannot.
fn lines(text: &str) -> BTreeMap<usize, &str> {
    let nodes = lines_with_part(text).filter(|l| l.0.is_none());
    nodes.filter_map(|(_, l)| Some((l.split_once('=')?.0.trim().strip_prefix('n')?.parse().ok()?, l))).collect()
}

/// The definition of each part, by name.
fn parts(text: &str) -> BTreeMap<&str, String> {
    let mut out: BTreeMap<&str, String> = BTreeMap::new();
    for (name, line) in lines_with_part(text).filter_map(|(p, l)| Some((p?, l))) {
        let block = out.entry(name).or_default();
        block.push_str(line);
        block.push('\n');
    }
    out
}

/// The graph's text with its parts in order of name, then its nodes in order
/// of id.
fn canonical(graph: &Graph) -> String {
    let text = graph_text(graph);
    let nodes: String = lines(&text).values().flat_map(|l| [*l, "\n"]).collect();
    parts(&text).into_values().collect::<String>() + &nodes
}

/// 64-bit FNV-1a. Written out because std's hasher may change between Rust
/// versions, and two builds must agree on a file's revision.
fn hash(text: &str) -> String {
    let h = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{h:016x}")
}

/// What differs between two graph texts, node by node.
fn diff(old: &str, new: &str) -> String {
    let mut out = String::new();
    let (before, after) = (parts(old), parts(new));
    for name in before.keys().filter(|n| !after.contains_key(*n)) {
        out.push_str(&format!("  removed part {name}\n"));
    }
    for (name, block) in &after {
        match before.get(name) {
            Some(b) if b == block => {}
            was => out.push_str(&format!("  {}\n{block}", if was.is_some() { "changed part, now:" } else { "added" })),
        }
    }
    let (old, new) = (lines(old), lines(new));
    for (id, line) in &old {
        match new.get(id) {
            None => out.push_str(&format!("  removed {line}\n")),
            Some(now) if now != line => out.push_str(&format!("  changed {line}\n       to {now}\n")),
            Some(_) => {}
        }
    }
    for (_, line) in new.iter().filter(|(id, _)| !old.contains_key(id)) {
        out.push_str(&format!("  added   {line}\n"));
    }
    out
}

struct Seen {
    id: String,
    text: String,
    /// Where its nodes last were on the canvas.
    layout: Positions,
}

/// The last few revisions seen, so a conflict can say what changed and an
/// older one can still be read or brought back.
#[derive(Default)]
pub struct Revisions {
    /// Oldest first.
    seen: VecDeque<Seen>,
}

impl Revisions {
    pub const LIMIT: usize = 64;

    /// The graph's revision, remembered with its text and layout.
    pub fn record(&mut self, graph: &Graph, layout: &Positions) -> String {
        let text = canonical(graph);
        let id = hash(&text);
        let mut layout = layout.clone();
        if let Some(i) = self.seen.iter().position(|s| s.id == id) {
            // A graph just written has no layout yet; keep the one it had.
            for (node, at) in self.seen.remove(i).expect("just found").layout {
                layout.entry(node).or_insert(at);
            }
        }
        self.seen.push_back(Seen { id: id.clone(), text, layout });
        if self.seen.len() > Self::LIMIT {
            self.seen.pop_front();
        }
        id
    }

    /// The graph text at a revision, if it is still remembered.
    pub fn text(&self, id: &str) -> Option<&str> {
        self.seen.iter().find(|s| s.id == id).map(|s| s.text.as_str())
    }

    /// Where the nodes of a revision were, if it is still remembered.
    pub fn layout(&self, id: &str) -> Option<&Positions> {
        self.seen.iter().find(|s| s.id == id).map(|s| &s.layout)
    }

    /// What changed between two revisions; `None` if either is forgotten.
    pub fn diff(&self, from: &str, to: &str) -> Option<String> {
        Some(diff(self.text(from)?, self.text(to)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use node_graph::NodeId;

    const TEXT: &str = "n0 = Slider(value=1, range=0..10)\nn1 = Sphere(radius=n0.N)\nn2 = Circle(radius=n0.N)\n";

    fn revision(text: &str) -> String {
        Revisions::default().record(&Graph::from_text(text).unwrap(), &Positions::new())
    }

    #[test]
    fn equal_graphs_share_a_revision_however_they_were_wired() {
        let mut g = Graph::from_text(TEXT).unwrap();
        g.disconnect(NodeId(1), 3);
        g.connect(NodeId(0), 0, NodeId(1), 3).unwrap();
        assert_ne!(graph_text(&g), graph_text(&Graph::from_text(TEXT).unwrap()), "the plain text does differ");
        assert_eq!(Revisions::default().record(&g, &Positions::new()), revision(TEXT));
        // Positions and comments do not count either; values do.
        assert_eq!(revision(&TEXT.replace("N)", "N)  # @ 10,20")), revision(TEXT));
        assert_ne!(revision(&TEXT.replace("value=1", "value=2")), revision(TEXT));
    }

    #[test]
    fn the_hash_is_fnv_1a() {
        // Published test vectors: the revision of a file must never drift.
        assert_eq!([hash(""), hash("a"), hash("foobar")], ["cbf29ce484222325", "af63dc4c8601ec8c", "85944171f73967e8"]);
    }

    #[test]
    fn diffs_name_each_node_that_changed() {
        let mut r = Revisions::default();
        let a = r.record(&Graph::from_text(TEXT).unwrap(), &Positions::new());
        let b = r.record(&Graph::from_text("n0 = Slider(value=4, range=0..10)\nn1 = Sphere(radius=n0.N)\nn3 = Rectangle()").unwrap(), &Positions::new());
        let expected = [
            "  changed n0 = Slider(value=1, range=0..10)",
            "       to n0 = Slider(value=4, range=0..10)",
            "  removed n2 = Circle(x=0, y=0, radius=n0.N)",
            "  added   n3 = Rectangle(x=10, y=5)",
        ];
        assert_eq!(r.diff(&a, &b).unwrap().lines().collect::<Vec<_>>(), expected);
        assert_eq!(r.diff("unknown", &b), None);
    }

    #[test]
    fn parts_count_and_their_nodes_are_not_the_graphs() {
        let part = "part Ball\n  n0 = Slider(name=\"size\", value=2, range=1..9)\n  n1 = Sphere(x=0, y=0, z=0, radius=n0.N)\nend\n";
        let with = format!("{part}{TEXT}");
        assert_ne!(revision(&with), revision(TEXT));
        assert_ne!(revision(&with), revision(&with.replace("value=2", "value=3")));
        assert_eq!(lines(&with).len(), 3);
        let d = diff(&with, &with.replace("value=2", "value=3"));
        assert!(d.starts_with("  changed part, now:\npart Ball\n") && d.contains("value=3") && !d.contains("n2"), "{d}");
        assert_eq!(diff(&with, TEXT), "  removed part Ball\n");
        // Nor do they get places on the canvas.
        let g = Graph::from_text(&with).unwrap();
        let at = Positions::from([(NodeId(0), [5.0, 6.0])]);
        let text = crate::document::save_text(&g, &at);
        assert_eq!(text.matches("# @").count(), 1, "{text}");
        assert_eq!(crate::document::load_text(&text).unwrap().1, at);
    }

    #[test]
    fn only_the_latest_revisions_are_kept() {
        let mut r = Revisions::default();
        let slider = |i: usize| Graph::from_text(&format!("n0 = Slider(value={i}, range=0..100)")).unwrap();
        let ids: Vec<String> = (0..=Revisions::LIMIT).map(|i| r.record(&slider(i), &Positions::new())).collect();
        assert!(r.text(&ids[0]).is_none() && r.text(&ids[1]).is_some());
    }
}
