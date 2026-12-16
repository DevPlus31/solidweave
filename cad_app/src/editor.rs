//! The node canvas. egui-snarl draws the graph, and every edit made on it
//! goes through node_graph's command API (add_node, connect, disconnect,
//! set_number, remove_node). The `Graph` stays the single source of truth:
//! the canvas only mirrors it, so an edit the graph rejects (a type mismatch,
//! a cycle) never appears on screen.

use egui::emath::TSTransform;
use egui::{Color32, Pos2, Rect, Ui, Vec2};
use egui_snarl::ui::{PinInfo, SnarlPin, SnarlViewer};
use egui_snarl::{InPin, InPinId, OutPin, OutPinId, Snarl};
use crate::document::{Positions, PreviewChoices, previewed};
use node_graph::{Graph, Kind, NODE_NAMES, NodeId, library_parts};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Wire and pin colour per data kind, so mismatches are visible at a glance.
pub fn kind_color(kind: Kind) -> Color32 {
    match kind {
        Kind::Number => Color32::from_rgb(120, 170, 255),
        Kind::Point => Color32::from_rgb(210, 210, 120),
        Kind::Path => Color32::from_rgb(170, 220, 110),
        Kind::Pick => Color32::from_rgb(230, 130, 150),
        Kind::Route => Color32::from_rgb(130, 210, 210),
        Kind::Profile => Color32::from_rgb(110, 210, 140),
        Kind::Solid => Color32::from_rgb(240, 160, 80),
        Kind::Text => Color32::from_rgb(190, 150, 230),
    }
}

/// Column of each node: 0 for nodes fed by nothing, otherwise one more than
/// its deepest source.
pub fn depths(graph: &Graph) -> HashMap<NodeId, usize> {
    let ids = graph.node_ids();
    let mut depth: HashMap<NodeId, usize> = ids.iter().map(|&id| (id, 0)).collect();
    // The graph is acyclic, so depths settle within one pass per node.
    for _ in 0..ids.len() {
        for w in graph.wires() {
            let d = depth[&w.from] + 1;
            if depth[&w.to] < d {
                depth.insert(w.to, d);
            }
        }
    }
    depth
}

/// An input's formula as the canvas shows it. An outline's points can fill a
/// paragraph, which the menu's "Set path…" shows whole.
fn short_formula(graph: &Graph, id: NodeId, input: usize) -> Option<String> {
    const MOST: usize = 40;
    let formula = graph.formula(id, input)?;
    Some(if formula.chars().count() > MOST { formula.chars().take(MOST).chain(['…']).collect() } else { formula })
}

/// Roughly how much room a node takes on the canvas. Only egui knows the real
/// size, once it has drawn the node, so err on the large side.
fn node_size(graph: &Graph, id: NodeId) -> Vec2 {
    const CHAR: f32 = 7.5;
    let Some(ty) = graph.node_type(id) else { return Vec2::new(210.0, 120.0) };
    let rows = ty.inputs().len().max(ty.outputs().len()) as f32;
    let slider = if ty.number_setting().is_some() { 30.0 } else { 0.0 };
    let title = node_title(graph, id).chars().count() as f32 * CHAR + 50.0;
    // A formula is written out beside its input.
    let formula = |p: usize| short_formula(graph, id, p).map_or(0, |f| f.chars().count());
    let formulas = (0..ty.inputs().len()).map(formula).max().unwrap_or(0) as f32 * CHAR + 130.0;
    Vec2::new(title.max(formulas).max(210.0), 45.0 + 24.0 * rows + slider)
}

/// The order a reader would meet the nodes in, walking back from each result
/// through its inputs. Nodes of one part come out next to each other.
fn reading_order(graph: &Graph) -> HashMap<NodeId, usize> {
    let mut sources: HashMap<NodeId, Vec<(usize, NodeId)>> = HashMap::new();
    let mut feeds = HashSet::new();
    for w in graph.wires() {
        sources.entry(w.to).or_default().push((w.in_port, w.from));
        feeds.insert(w.from);
    }
    sources.values_mut().for_each(|s| s.sort());
    let mut order = HashMap::new();
    // A stack rather than recursion: an AI's chain of booleans can be long.
    let mut stack: Vec<NodeId> = graph.node_ids().into_iter().filter(|id| !feeds.contains(id)).rev().collect();
    while let Some(id) = stack.pop() {
        if !order.contains_key(&id) {
            order.insert(id, order.len());
            stack.extend(sources.get(&id).into_iter().flatten().rev().map(|&(_, from)| from));
        }
    }
    order
}

/// Places for the nodes `positions` leaves out, below the ones it has.
/// Wires run left to right, and a node goes just left of the first one it
/// feeds, so a Slider sits by the step it controls. A layer with more nodes
/// than fit the height wraps into several columns: a large graph is never
/// one long column, though a long chain of steps is still wide.
fn arrange(graph: &Graph, positions: &Positions) -> Positions {
    const GAP: Vec2 = Vec2::new(40.0, 20.0);
    let mut layer = depths(graph);
    // Deepest first, so that what a node feeds has settled before it does.
    let mut deepest_first = graph.node_ids();
    deepest_first.sort_by_key(|id| std::cmp::Reverse(layer[id]));
    for id in deepest_first {
        if let Some(first) = graph.wires().iter().filter(|w| w.from == id).map(|w| layer[&w.to]).min() {
            layer.insert(id, first - 1);
        }
    }
    let order = reading_order(graph);
    let mut layers: BTreeMap<usize, Vec<(NodeId, Vec2)>> = BTreeMap::new();
    for id in graph.node_ids().into_iter().filter(|id| !positions.contains_key(id)) {
        layers.entry(layer[&id]).or_default().push((id, node_size(graph, id) + GAP));
    }
    let area: f32 = layers.values().flatten().map(|(_, size)| size.x * size.y).sum();
    let height = area.sqrt().max(700.0);
    let top = positions.iter().map(|(&id, p)| p[1] + node_size(graph, id).y + GAP.y).fold(0.0, f32::max);

    let mut placed = Positions::new();
    let mut x = 0.0;
    for mut nodes in layers.into_values() {
        nodes.sort_by_key(|(id, _)| order[id]);
        let (mut y, mut width) = (0.0, 0.0_f32);
        for (id, size) in nodes {
            if y > 0.0 && y + size.y > height {
                x += width;
                (y, width) = (0.0, 0.0);
            }
            placed.insert(id, [x, top + y]);
            y += size.y;
            width = width.max(size.x);
        }
        x += width;
    }
    placed
}

/// A canvas mirroring `graph`. Nodes go where `positions` says; `arrange`
/// places the rest (say, nodes an AI added).
pub fn snarl_from_graph(graph: &Graph, positions: &Positions) -> Snarl<NodeId> {
    let arranged = arrange(graph, positions);
    let mut snarl = Snarl::new();
    let mut on_canvas = HashMap::new();
    for id in graph.node_ids() {
        let [x, y] = positions.get(&id).copied().unwrap_or_else(|| arranged[&id]);
        on_canvas.insert(id, snarl.insert_node(Pos2::new(x, y), id));
    }
    for w in graph.wires() {
        snarl.connect(
            OutPinId { node: on_canvas[&w.from], output: w.out_port },
            InPinId { node: on_canvas[&w.to], input: w.in_port },
        );
    }
    snarl
}

/// Where each graph node sits on the canvas.
pub fn canvas_positions(snarl: &Snarl<NodeId>) -> Positions {
    snarl.nodes_pos_ids().map(|(_, pos, &id)| (id, [pos.x, pos.y])).collect()
}

/// How far the canvas zooms out: enough to show a graph of a few hundred nodes.
pub const MIN_ZOOM: f32 = 0.1;

/// The canvas transform that shows every node inside `view`. Canvas positions
/// are top-left corners, so allow for a typical node's size.
fn fit_transform(positions: &Positions, view: Rect) -> Option<TSTransform> {
    const NODE: Vec2 = Vec2::new(210.0, 120.0);
    const MARGIN: f32 = 20.0;
    let corners = positions.values().map(|&[x, y]| Pos2::new(x, y)).flat_map(|p| [p, p + NODE]);
    let nodes = corners.fold(Rect::NOTHING, |r, p| r.union(Rect::from_min_max(p, p))).expand(MARGIN);
    if positions.is_empty() || !view.is_positive() {
        return None;
    }
    let scale = (view.size() / nodes.size()).min_elem().clamp(MIN_ZOOM, 1.0);
    Some(TSTransform::new(view.center().to_vec2() - nodes.center().to_vec2() * scale, scale))
}

/// What is being typed on the canvas.
pub struct Typing {
    node: NodeId,
    /// The input being set, or the node's name if `None`.
    input: Option<usize>,
    text: String,
}

/// Makes the canvas's wires match the graph's. Setting or clearing a formula
/// can change several at once.
fn mirror_wires(graph: &Graph, snarl: &mut Snarl<NodeId>) {
    let on_canvas: HashMap<NodeId, egui_snarl::NodeId> = snarl.nodes_pos_ids().map(|(canvas, _, &id)| (id, canvas)).collect();
    let wanted: HashSet<(OutPinId, InPinId)> = graph
        .wires()
        .iter()
        .map(|w| (OutPinId { node: on_canvas[&w.from], output: w.out_port }, InPinId { node: on_canvas[&w.to], input: w.in_port }))
        .collect();
    let there: HashSet<(OutPinId, InPinId)> = snarl.wires().collect();
    for &(from, to) in there.difference(&wanted) {
        snarl.disconnect(from, to);
    }
    for &(from, to) in wanted.difference(&there) {
        snarl.connect(from, to);
    }
}

/// A node's title: its name, if it has one, then its type.
fn node_title(graph: &Graph, id: NodeId) -> String {
    let ty = graph.node_type(id).map_or("?", |t| t.name());
    graph.label(id).map_or_else(|| ty.to_string(), |label| format!("{label} · {ty}"))
}

/// Adapts a `Graph` to egui-snarl. Canvas nodes carry their graph `NodeId`.
pub struct GraphViewer<'a> {
    pub graph: &'a mut Graph,
    /// Why the last edit was rejected, for the status bar.
    pub message: &'a mut Option<String>,
    pub preview: &'a mut PreviewChoices,
    pub typing: &'a mut Option<Typing>,
    /// Set to the canvas area to bring every node into view this frame.
    pub fit: Option<Rect>,
}

impl GraphViewer<'_> {
    /// Takes what was typed: a name, or an input's number or formula. Empty
    /// text gives the input its default back.
    fn typed(&mut self, snarl: &mut Snarl<NodeId>) {
        let Some(Typing { node, input, text }) = self.typing.take() else { return };
        let done = match input {
            None => self.graph.set_label(node, &text),
            Some(port) if text.trim().is_empty() => {
                self.graph.disconnect(node, port);
                Ok(())
            }
            Some(port) => self.graph.set_input(node, port, &text),
        };
        *self.message = done.err().map(|e| format!("Rejected: {e}"));
        mirror_wires(self.graph, snarl);
    }
}

impl SnarlViewer<NodeId> for GraphViewer<'_> {
    fn title(&mut self, node: &NodeId) -> String {
        let name = node_title(self.graph, *node);
        match self.preview.get(node) {
            Some(true) => format!("{name} (shown)"),
            Some(false) => format!("{name} (hidden)"),
            None => name,
        }
    }

    fn current_transform(&mut self, to_global: &mut TSTransform, snarl: &mut Snarl<NodeId>) {
        if let Some(t) = self.fit.take().and_then(|view| fit_transform(&canvas_positions(snarl), view)) {
            *to_global = t;
        }
    }

    fn inputs(&mut self, node: &NodeId) -> usize {
        self.graph.node_type(*node).map_or(0, |t| t.inputs().len())
    }

    fn outputs(&mut self, node: &NodeId) -> usize {
        self.graph.node_type(*node).map_or(0, |t| t.outputs().len())
    }

    fn show_input(&mut self, pin: &InPin, ui: &mut Ui, snarl: &mut Snarl<NodeId>) -> impl SnarlPin + 'static {
        let id = snarl[pin.id.node];
        let port = self.graph.node_type(id).and_then(|t| t.inputs().get(pin.id.input).cloned());
        let Some(port) = port else { return PinInfo::circle() };
        // An input shows its formula, or if unwired the default it falls back to.
        match (short_formula(self.graph, id, pin.id.input), &port.default, pin.remotes.is_empty()) {
            (Some(formula), ..) => ui.label(format!("{} = {formula}", port.name)),
            (None, Some(d), true) => ui.label(format!("{} = {d}", port.name)),
            _ => ui.label(port.name),
        };
        PinInfo::circle().with_fill(kind_color(port.kind))
    }

    fn show_output(&mut self, pin: &OutPin, ui: &mut Ui, snarl: &mut Snarl<NodeId>) -> impl SnarlPin + 'static {
        let id = snarl[pin.id.node];
        let port = self.graph.node_type(id).and_then(|t| t.outputs().get(pin.id.output).cloned());
        let Some(port) = port else { return PinInfo::circle() };
        // One value: show it. A list: show how many items it holds.
        let data = self.graph.output(id, pin.id.output);
        match data {
            [single] => ui.label(format!("{} {single}", port.name)),
            _ => ui.label(format!("{} ({} items)", port.name, data.len())),
        };
        PinInfo::circle().with_fill(kind_color(port.kind))
    }

    fn has_body(&mut self, node: &NodeId) -> bool {
        self.graph.node_type(*node).is_some_and(|t| t.number_setting().is_some()) || self.graph.error(*node).is_some()
            || self.typing.as_ref().is_some_and(|t| t.node == *node)
    }

    fn show_body(&mut self, node: egui_snarl::NodeId, _: &[InPin], _: &[OutPin], ui: &mut Ui, snarl: &mut Snarl<NodeId>) {
        let id = snarl[node];
        if let Some(typing) = self.typing.as_mut().filter(|t| t.node == id) {
            let hint = if typing.input.is_some() { "90 or n0.N / 2 - 5" } else { "name" };
            let width = if typing.text.starts_with('[') { 480.0 } else { 160.0 };
            let field = ui.add(egui::TextEdit::singleline(&mut typing.text).hint_text(hint).desired_width(width));
            // Enter or a click elsewhere keeps the text, Escape drops it.
            if field.lost_focus() {
                if !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    self.typed(snarl);
                }
                *self.typing = None;
            } else if !field.has_focus() {
                field.request_focus();
            }
        }
        if let Some((value, range)) = self.graph.node_type(id).and_then(|t| t.number_setting()) {
            let mut v = value;
            if ui.add(egui::Slider::new(&mut v, range)).changed() {
                let _ = self.graph.set_number(id, v);
            }
        }
        if let Some(e) = self.graph.error(id) {
            ui.set_max_width(220.0);
            ui.colored_label(Color32::from_rgb(255, 120, 110), e);
        }
    }

    fn has_on_hover_popup(&mut self, _: &NodeId) -> bool {
        true
    }

    fn show_on_hover_popup(&mut self, node: egui_snarl::NodeId, _: &[InPin], _: &[OutPin], ui: &mut Ui, snarl: &mut Snarl<NodeId>) {
        if let Some(t) = self.graph.node_type(snarl[node]) {
            ui.label(t.description());
        }
    }

    fn connect(&mut self, from: &OutPin, to: &InPin, snarl: &mut Snarl<NodeId>) {
        let (a, b) = (snarl[from.id.node], snarl[to.id.node]);
        match self.graph.connect(a, from.id.output, b, to.id.input) {
            // An input takes one wire; the graph replaced any old one.
            Ok(()) => {
                snarl.drop_inputs(to.id);
                snarl.connect(from.id, to.id);
                *self.message = None;
            }
            Err(e) => *self.message = Some(format!("Rejected: {e}")),
        }
    }

    // Taking away one wire of a formula takes the formula, and so the others.
    fn disconnect(&mut self, _: &OutPin, to: &InPin, snarl: &mut Snarl<NodeId>) {
        self.graph.disconnect(snarl[to.id.node], to.id.input);
        mirror_wires(self.graph, snarl);
    }

    fn drop_inputs(&mut self, pin: &InPin, snarl: &mut Snarl<NodeId>) {
        self.graph.disconnect(snarl[pin.id.node], pin.id.input);
        mirror_wires(self.graph, snarl);
    }

    fn drop_outputs(&mut self, pin: &OutPin, snarl: &mut Snarl<NodeId>) {
        for remote in &pin.remotes {
            self.graph.disconnect(snarl[remote.node], remote.input);
        }
        mirror_wires(self.graph, snarl);
    }

    fn has_graph_menu(&mut self, _: Pos2, _: &mut Snarl<NodeId>) -> bool {
        true
    }

    fn show_graph_menu(&mut self, pos: Pos2, ui: &mut Ui, snarl: &mut Snarl<NodeId>) {
        ui.label("Add node");
        let own: Vec<String> = self.graph.parts().iter().map(|p| p.name().to_string()).collect();
        let mut add = |ui: &mut Ui, name: &str| {
            if ui.button(name).clicked() {
                if let Some(ty) = self.graph.create(name) {
                    let id = self.graph.add_node(ty);
                    snarl.insert_node(pos, id);
                }
                ui.close();
            }
        };
        if !own.is_empty() {
            ui.menu_button("This graph's parts", |ui| own.iter().for_each(|name| add(ui, name)));
        }
        ui.menu_button("Standard parts", |ui| library_parts().iter().for_each(|p| add(ui, p.name())));
        NODE_NAMES.iter().for_each(|name| add(ui, name));
    }

    fn has_node_menu(&mut self, _: &NodeId) -> bool {
        true
    }

    fn show_node_menu(&mut self, node: egui_snarl::NodeId, _: &[InPin], _: &[OutPin], ui: &mut Ui, snarl: &mut Snarl<NodeId>) {
        let id = snarl[node];
        if self.graph.node_type(id).is_some_and(|t| t.outputs().iter().any(|p| p.kind == Kind::Solid)) {
            let shown = previewed(self.graph, self.preview).contains(&id);
            if ui.button(if shown { "Hide in 3D preview" } else { "Show in 3D preview" }).clicked() {
                self.preview.insert(id, !shown);
                ui.close();
            }
        }
        if ui.button("Rename").clicked() {
            *self.typing = Some(Typing { node: id, input: None, text: self.graph.label(id).unwrap_or_default().to_string() });
            ui.close();
        }
        let inputs = self.graph.node_type(id).map_or(Vec::new(), |t| t.inputs());
        for (i, port) in inputs.iter().enumerate().filter(|(_, p)| matches!(p.kind, Kind::Number | Kind::Path | Kind::Pick | Kind::Route | Kind::Text)) {
            if ui.button(format!("Set {}…", port.name)).clicked() {
                // A path is easier to change than to write from nothing.
                let default = port.default.as_ref().filter(|_| port.kind != Kind::Number).map(ToString::to_string);
                let text = self.graph.formula(id, i).or(default).unwrap_or_default();
                *self.typing = Some(Typing { node: id, input: Some(i), text });
                ui.close();
            }
        }
        if ui.button("Remove").clicked() {
            self.preview.remove(&id);
            let _ = self.graph.remove_node(id);
            snarl.remove_node(node);
            mirror_wires(self.graph, snarl);
            ui.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::example;

    #[test]
    fn titles_show_the_name_then_the_type() {
        let mut g = Graph::from_text("n0 = Slider(name=\"width\", value=1, range=0..2)\nn1 = Circle()").unwrap();
        assert_eq!(node_title(&g, NodeId(0)), "width · Slider");
        assert_eq!(node_title(&g, NodeId(1)), "Circle");
        g.set_label(NodeId(0), "").unwrap();
        assert_eq!(node_title(&g, NodeId(0)), "Slider");
    }

    fn starter_graph() -> Graph {
        example("Drilled")
    }

    /// The canvas node showing graph node `id`.
    fn canvas_node(snarl: &Snarl<NodeId>, id: NodeId) -> egui_snarl::NodeId {
        snarl.node_ids().find(|(_, n)| **n == id).unwrap().0
    }

    fn named(g: &Graph, name: &str) -> NodeId {
        g.node_ids().into_iter().find(|&id| g.node_type(id).unwrap().name() == name).unwrap()
    }

    #[test]
    fn layout_puts_sources_left_of_what_they_feed() {
        let g = starter_graph();
        let d = depths(&g);
        let (cut, solid) = (named(&g, "Difference"), named(&g, "Extrude"));
        assert!(d[&solid] > d[&cut]);
        assert_eq!(d[&named(&g, "Slider")], 0);
    }

    /// Nodes that overlap, going by their estimated sizes.
    fn overlaps(g: &Graph, at: &Positions) -> Vec<(NodeId, NodeId)> {
        let rect = |id: NodeId| Rect::from_min_size(Pos2::from(at[&id]), node_size(g, id));
        let ids = g.node_ids();
        let pairs = ids.iter().flat_map(|&a| ids.iter().map(move |&b| (a, b)));
        pairs.filter(|&(a, b)| a < b && rect(a).intersects(rect(b))).collect()
    }

    /// Like a part an AI built: 60 bosses joined on one by one, every
    /// number from its own slider.
    fn large_graph() -> Graph {
        let mut text = String::from("n0 = Rectangle()\nn1 = Extrude(profile=n0.R)\n");
        let mut last = 1;
        for i in 0..60 {
            let n = 2 + i * 5;
            text += &format!("n{n} = Slider(name=\"radius of boss number {i}\")\nn{} = Slider()\n", n + 1);
            text += &format!("n{} = Circle(radius=n{n}.N, x=n{}.N)\nn{} = Extrude(profile=n{}.C)\n", n + 2, n + 1, n + 3, n + 2);
            text += &format!("n{} = SolidUnion(A=n{last}.S, B=n{}.S)\n", n + 4, n + 3);
            last = n + 4;
        }
        Graph::from_text(&text).unwrap()
    }

    #[test]
    fn a_large_graph_is_laid_out_compactly() {
        // The same nodes all in one layer, and spread over many.
        let sliders = Graph::from_text(&(0..140).map(|i| format!("n{i} = Slider()\n")).collect::<String>()).unwrap();
        for g in [sliders, large_graph()] {
            let at = canvas_positions(&snarl_from_graph(&g, &Default::default()));
            assert_eq!(overlaps(&g, &at), []);
            let height = at.values().map(|p| p[1]).fold(0.0, f32::max);
            assert!(height < 4000.0, "{} nodes are {height} tall", at.len());
        }
    }

    #[test]
    fn wires_run_left_to_right_and_sliders_sit_by_what_they_feed() {
        let g = large_graph();
        let at = canvas_positions(&snarl_from_graph(&g, &Default::default()));
        for w in g.wires() {
            assert!(at[&w.from][0] < at[&w.to][0], "{w:?}");
        }
        for (_, text) in crate::document::EXAMPLES {
            let g = Graph::from_text(text).unwrap();
            let at = canvas_positions(&snarl_from_graph(&g, &Default::default()));
            assert_eq!(overlaps(&g, &at), []);
            assert!(g.wires().iter().all(|w| at[&w.from][0] < at[&w.to][0]));
        }
        // n1 feeds only the last node, so it does not go to the far left.
        let g = Graph::from_text("n0 = Circle()\nn2 = Extrude(profile=n0.C)\nn3 = MoveSolid(solid=n2.S, x=n1.N)\nn1 = Slider()").unwrap();
        let at = canvas_positions(&snarl_from_graph(&g, &Default::default()));
        assert_eq!(at[&NodeId(1)][0], at[&NodeId(2)][0]);
    }

    #[test]
    fn canvas_mirrors_every_node_and_wire() {
        let g = starter_graph();
        let snarl = snarl_from_graph(&g, &Default::default());
        assert_eq!(snarl.node_ids().count(), g.node_ids().len());
        assert_eq!(snarl.wires().count(), g.wires().len());
    }

    #[test]
    fn nodes_without_a_position_go_below_placed_ones() {
        let mut g = starter_graph();
        let positions: Positions = g.node_ids().into_iter().map(|id| (id, [0.0, 100.0 * id.0 as f32])).collect();
        let lowest = positions.values().map(|p| p[1]).fold(0.0, f32::max);
        let added = g.add_node(Box::new(node_graph::Sphere)); // as an AI would
        let snarl = snarl_from_graph(&g, &positions);
        let y = |id| snarl.get_node_info(canvas_node(&snarl, id)).unwrap().pos.y;
        assert_eq!(y(NodeId(3)), 300.0, "placed nodes stay put");
        assert!(y(added) > lowest, "{} is not below {lowest}", y(added));
    }

    #[test]
    fn fitting_brings_every_node_into_view() {
        let g = starter_graph();
        let positions = canvas_positions(&snarl_from_graph(&g, &Default::default()));
        let view = Rect::from_min_size(Pos2::new(10.0, 60.0), Vec2::new(700.0, 500.0));
        let t = fit_transform(&positions, view).unwrap();
        for &[x, y] in positions.values() {
            assert!(view.contains(t * Pos2::new(x, y)), "({x}, {y}) lands at {:?}", t * Pos2::new(x, y));
        }
        // A single node is centred at its normal size, not blown up.
        let one = Positions::from([(NodeId(0), [5000.0, 5000.0])]);
        let t = fit_transform(&one, view).unwrap();
        assert!(t.scaling == 1.0 && view.contains(t * Pos2::new(5000.0, 5000.0)));
        assert!(fit_transform(&Positions::new(), view).is_none());
    }

    #[test]
    fn rejected_edits_never_reach_the_canvas() {
        let mut g = starter_graph();
        g.evaluate();
        let mut snarl = snarl_from_graph(&g, &Default::default());
        let mut message = None;
        let (wires_before, canvas_before) = (g.wires().len(), snarl.wires().count());
        let (volume, plate) = (named(&g, "Volume"), named(&g, "Rectangle"));
        // Rectangle's profile output into Volume's solid input: a type mismatch.
        let from = snarl.out_pin(OutPinId { node: canvas_node(&snarl, plate), output: 0 });
        let to = snarl.in_pin(InPinId { node: canvas_node(&snarl, volume), input: 0 });
        GraphViewer { graph: &mut g, message: &mut message, preview: &mut PreviewChoices::new(), typing: &mut None, fit: None }.connect(&from, &to, &mut snarl);
        assert!(message.as_deref().unwrap().contains("type mismatch"), "{message:?}");
        assert_eq!((g.wires().len(), snarl.wires().count()), (wires_before, canvas_before));
    }

    #[test]
    fn accepted_edits_update_graph_and_canvas_together() {
        let mut g = starter_graph();
        let mut snarl = snarl_from_graph(&g, &Default::default());
        let mut message = None;
        // Wire a new slider into the hole count, replacing the old one.
        let count = g.add_node(node_graph::slider(5.0, 0.0, 10.0));
        let counted = snarl.insert_node(Pos2::ZERO, count);
        let series = canvas_node(&snarl, named(&g, "Series"));
        let from = snarl.out_pin(OutPinId { node: counted, output: 0 });
        let to = snarl.in_pin(InPinId { node: series, input: 2 });
        let before = g.wires().len();
        GraphViewer { graph: &mut g, message: &mut message, preview: &mut PreviewChoices::new(), typing: &mut None, fit: None }.connect(&from, &to, &mut snarl);
        assert_eq!(message, None);
        assert_eq!(g.wires().len(), before, "the old wire was replaced, not added to");
        assert_eq!(snarl.wires().count(), g.wires().len());
        assert_eq!(snarl.in_pin(InPinId { node: series, input: 2 }).remotes, vec![OutPinId { node: counted, output: 0 }]);
        g.evaluate();
        assert_eq!(g.output(named(&g, "Series"), 0).len(), 5);
    }

    #[test]
    fn formulas_typed_on_the_canvas_show_as_wires() {
        let mut g = Graph::from_text("n0 = Slider(value=4, range=0..9)\nn1 = Slider(value=3, range=0..9)\nn2 = Rectangle()").unwrap();
        let mut snarl = snarl_from_graph(&g, &Default::default());
        let rectangle = canvas_node(&snarl, NodeId(2));
        let mut message = None;
        let mut typed = |g: &mut Graph, snarl: &mut Snarl<NodeId>, text: &str| {
            let mut typing = Some(Typing { node: NodeId(2), input: Some(0), text: text.into() });
            GraphViewer { graph: g, message: &mut message, preview: &mut PreviewChoices::new(), typing: &mut typing, fit: None }.typed(snarl);
            message.take()
        };
        assert_eq!(typed(&mut g, &mut snarl, "n0.N + n1.N"), None);
        assert_eq!((g.wires().len(), snarl.wires().count()), (2, 2));
        // Refused: the old formula stays.
        assert!(typed(&mut g, &mut snarl, "n0.N +").unwrap().contains("Rejected"));
        assert_eq!((g.formula(NodeId(2), 0).as_deref(), snarl.wires().count()), (Some("n0.N + n1.N"), 2));
        // Cutting one of its wires removes the formula and the other wire.
        let to = snarl.in_pin(InPinId { node: rectangle, input: 0 });
        let from = snarl.out_pin(to.remotes[0]);
        let mut message = None;
        GraphViewer { graph: &mut g, message: &mut message, preview: &mut PreviewChoices::new(), typing: &mut None, fit: None }.disconnect(&from, &to, &mut snarl);
        assert_eq!((g.formula(NodeId(2), 0), g.wires().len(), snarl.wires().count()), (None, 0, 0));
    }
}
