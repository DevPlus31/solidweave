//! Pictures of a part for an AI to look at.
//!
//! Numbers say whether a part has the right size; only a picture shows that a
//! handle is on the wrong side. The MCP server has no window and the machine
//! may have no graphics card, so this draws in software: every triangle into
//! a depth buffer, at twice the size and then averaged. The projection is
//! parallel, so sizes and alignment can be judged anywhere in the picture.
//! Each node has its own colour, and dark lines mark edges and outlines.
//!
//! A section cuts the viewer's side of a plane away. A line of sight that then
//! leaves a solid more often than it enters it began inside, so there the
//! plane cuts the solid: that is drawn as a flat, hatched face, as in a
//! technical drawing.

use mini_brep::Vec3;
use node_graph::{Graph, NodeId};
use std::fmt::Write as _;

const WIDTH: usize = 1000;
const HEIGHT: usize = 700;
/// Samples per pixel, each way.
const FINE: usize = 2;
const BACKGROUND: [f64; 3] = [236.0, 239.0, 243.0];

/// The views there are, with the direction towards the viewer.
const VIEWS: [(&str, [f64; 3]); 9] = [
    ("iso", [1.0, -1.0, 0.8]),
    ("iso_back", [-1.0, 1.0, 0.8]),
    ("iso_below", [1.0, -1.0, -0.8]),
    ("front", [0.0, -1.0, 0.0]),
    ("back", [0.0, 1.0, 0.0]),
    ("left", [-1.0, 0.0, 0.0]),
    ("right", [1.0, 0.0, 0.0]),
    ("top", [0.0, 0.0, 1.0]),
    ("bottom", [0.0, 0.0, -1.0]),
];

/// The names of the views, for a tool's description.
pub fn view_names() -> Vec<&'static str> {
    VIEWS.iter().map(|v| v.0).collect()
}

/// Told apart by name in the reply, so each has a common one.
const COLOURS: [(&str, [f64; 3]); 12] = [
    ("tan", [222.0, 190.0, 148.0]),
    ("blue", [84.0, 144.0, 224.0]),
    ("orange", [240.0, 140.0, 50.0]),
    ("green", [96.0, 180.0, 100.0]),
    ("red", [220.0, 80.0, 76.0]),
    ("purple", [160.0, 112.0, 205.0]),
    ("yellow", [236.0, 205.0, 70.0]),
    ("teal", [70.0, 178.0, 178.0]),
    ("pink", [238.0, 150.0, 190.0]),
    ("grey", [150.0, 155.0, 162.0]),
    ("brown", [150.0, 104.0, 72.0]),
    ("olive", [150.0, 155.0, 70.0]),
];

/// A drawn node's colour. After the first round they come darker, then paler.
fn colour(part: usize) -> (String, [f64; 3]) {
    let (name, rgb) = COLOURS[part % COLOURS.len()];
    match part / COLOURS.len() % 3 {
        0 => (name.to_string(), rgb),
        1 => (format!("dark {name}"), rgb.map(|c| c * 0.6)),
        _ => (format!("pale {name}"), rgb.map(|c| 255.0 - (255.0 - c) * 0.5)),
    }
}

/// What to draw. The default is every result solid, in the `iso` view.
#[derive(Debug, Default, Clone)]
pub struct Options {
    /// One of `view_names`.
    pub view: Option<String>,
    /// Draw only these nodes; they may be steps, such as a boolean's cutter.
    pub nodes: Vec<NodeId>,
    /// Leave these out.
    pub hide: Vec<NodeId>,
    /// Fill the picture with these instead of everything drawn.
    pub focus: Vec<NodeId>,
    /// A cut such as `y=0`.
    pub section: Option<String>,
}

/// A PNG file, and what one needs to know to read the picture.
pub struct Picture {
    pub png: Vec<u8>,
    pub legend: String,
}

/// The plane coordinate `axis` = `at`.
#[derive(Clone, Copy)]
struct Section {
    axis: usize,
    at: f64,
}

fn component(v: Vec3, axis: usize) -> f64 {
    [v.x, v.y, v.z][axis]
}

fn parse_section(text: &str) -> Result<Section, String> {
    let wrong = || format!("a section looks like y=0 or x=12.5, not '{text}'");
    let (axis, at) = text.split_once('=').ok_or_else(wrong)?;
    let axis = ["x", "y", "z"].iter().position(|a| *a == axis.trim().to_lowercase()).ok_or_else(wrong)?;
    let at = at.trim().parse().ok().filter(|n: &f64| n.is_finite()).ok_or_else(wrong)?;
    Ok(Section { axis, at })
}

/// Unit (right, up, towards the viewer) vectors of a view.
fn basis(towards: [f64; 3]) -> [Vec3; 3] {
    let e = Vec3::new(towards[0], towards[1], towards[2]).normalize();
    // Z is up; seen from above or below, Y is (below: downwards, so that X
    // still points right).
    let up = if e.z.abs() > 0.99 { Vec3::new(0.0, e.z, 0.0) } else { Vec3::new(0.0, 0.0, 1.0) };
    let right = up.cross(e).normalize();
    [right, e.cross(right), e]
}

/// What the nearest surface is at one sample.
#[derive(Clone, Copy)]
struct Sample {
    /// Towards the viewer.
    depth: f64,
    /// Which drawn node; `NOTHING` for the background.
    part: usize,
    normal: Vec3,
    /// The cut face of a section.
    cut: bool,
}
const NOTHING: usize = usize::MAX;

/// Draws the graph's solids. Evaluates the graph if need be.
pub fn render(graph: &mut Graph, options: &Options) -> Result<Picture, String> {
    let view = options.view.as_deref().unwrap_or("iso");
    let &(view, towards) =
        VIEWS.iter().find(|v| v.0 == view).ok_or_else(|| format!("there is no view '{view}'; the views are: {}", view_names().join(", ")))?;
    let axes = basis(towards);
    let section = options.section.as_deref().map(parse_section).transpose()?;
    if let Some(s) = section.filter(|s| component(axes[2], s.axis).abs() < 1e-9) {
        let name = ["x", "y", "z"][s.axis];
        return Err(format!("the {view} view looks along the plane {name}={}, so the cut would not show; use an iso view or one that faces {name}", s.at));
    }

    graph.evaluate();
    let drawn = drawn_nodes(graph, options)?;
    // Everything in the view's own coordinates: right, up, towards the viewer.
    let to_view = |p: Vec3| Vec3::new(p.dot(axes[0]), p.dot(axes[1]), p.dot(axes[2]));
    let triangles: Vec<Vec<[Vec3; 3]>> = drawn.iter().map(|&id| graph.solids_of(id).iter().flat_map(|s| s.tessellate()).collect()).collect();

    let mut framed: Vec<usize> = (0..drawn.len()).collect();
    if !options.focus.is_empty() {
        if let Some(id) = options.focus.iter().find(|id| !drawn.contains(id)) {
            return Err(format!("n{} is not drawn, so the picture cannot focus on it", id.0));
        }
        framed.retain(|&i| options.focus.contains(&drawn[i]));
    }
    let (mut lo, mut hi) = (Vec3::new(f64::INFINITY, f64::INFINITY, f64::INFINITY), Vec3::new(f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY));
    for p in framed.iter().flat_map(|&i| &triangles[i]).flatten().map(|&p| to_view(p)) {
        lo = Vec3::new(lo.x.min(p.x), lo.y.min(p.y), lo.z.min(p.z));
        hi = Vec3::new(hi.x.max(p.x), hi.y.max(p.y), hi.z.max(p.z));
    }
    let (w, h) = (WIDTH * FINE, HEIGHT * FINE);
    // Model units per sample, with a margin.
    let unit = (((hi.x - lo.x) / w as f64).max((hi.y - lo.y) / h as f64) * 1.1).max(1e-9);
    let middle = (lo + hi) * 0.5;
    let to_sample = |p: Vec3| Vec3::new((p.x - middle.x) / unit + w as f64 / 2.0, h as f64 / 2.0 - (p.y - middle.y) / unit, p.z);

    // Where the line of sight through a sample meets the section.
    let plane_depth = |i: usize, s: Section| {
        let (x, y) = ((i % w) as f64 + AT.0, (i / w) as f64 + AT.1);
        let (right, up) = ((x - w as f64 / 2.0) * unit + middle.x, (h as f64 / 2.0 - y) * unit + middle.y);
        (s.at - component(axes[0], s.axis) * right - component(axes[1], s.axis) * up) / component(axes[2], s.axis)
    };
    let mut samples = vec![Sample { depth: f64::NEG_INFINITY, part: NOTHING, normal: axes[2], cut: false }; w * h];
    // For the part being drawn: how often each line of sight leaves it, less
    // how often it enters.
    let mut leaves = vec![0_i32; if section.is_some() { w * h } else { 0 }];
    for (part, list) in triangles.iter().enumerate() {
        leaves.fill(0);
        for t in list {
            let normal = (t[1] - t[0]).cross(t[2] - t[0]).normalize();
            let facing = normal.dot(axes[2]);
            // Without a section nobody sees the inside of a closed solid.
            if facing.is_nan() || (facing <= 0.0 && section.is_none()) {
                continue;
            }
            // How far each corner is on the side that stays.
            let kept = section.map(|s| t.map(|p| (s.at - component(p, s.axis)) * component(axes[2], s.axis).signum()));
            draw_triangle(t.map(|p| to_sample(to_view(p))), (w, h), kept, |i, depth| {
                if section.is_some() {
                    leaves[i] += if facing > 0.0 { -1 } else { 1 };
                }
                if facing > 0.0 && depth > samples[i].depth {
                    samples[i] = Sample { depth, part, normal, cut: false };
                }
            });
        }
        let Some(s) = section else { continue };
        for i in (0..w * h).filter(|&i| leaves[i] > 0) {
            let depth = plane_depth(i, s);
            if depth > samples[i].depth {
                samples[i] = Sample { depth, part, normal: axes[2], cut: true };
            }
        }
    }

    let colours: Vec<[f64; 3]> = (0..drawn.len()).map(|i| colour(i).1).collect();
    let image = shade(&samples, w, h, axes, unit, &colours);
    let png = encode(&average(&image, w, h, axes))?;
    let mut legend = format!(
        "View {view}: right is {}, up is {}. The picture is {} wide and {} high in model units. The cross at the bottom left \
shows x red, y green, z blue.\n",
        direction(axes[0]),
        direction(axes[1]),
        rounded(unit * w as f64),
        rounded(unit * h as f64)
    );
    if let Some(text) = &options.section {
        let _ = writeln!(legend, "Cut at {}; the side towards the viewer is gone, and cut faces are hatched.", text.trim());
    }
    if drawn.len() > 3 * COLOURS.len() {
        let _ = writeln!(legend, "There are more nodes than colours, so colours repeat; give 'nodes' to draw fewer.");
    }
    for (i, id) in drawn.iter().enumerate() {
        let name = graph.label(*id).map_or_else(|| graph.node_type(*id).map_or("", |t| t.name()).to_string(), |l| format!("\"{l}\""));
        let seen = samples.iter().any(|s| s.part == i);
        let _ = writeln!(legend, "  {}: n{} {name}{}", colour(i).0, id.0, if seen { "" } else { " (not visible here)" });
    }
    Ok(Picture { png, legend })
}

/// The nodes whose solids go into the picture, in id order.
fn drawn_nodes(graph: &Graph, options: &Options) -> Result<Vec<NodeId>, String> {
    for id in options.nodes.iter().chain(&options.hide).chain(&options.focus) {
        if graph.node_type(*id).is_none() {
            return Err(format!("there is no node n{}", id.0));
        }
    }
    if let Some(id) = options.nodes.iter().find(|id| graph.solids_of(**id).is_empty()) {
        let why = graph.error(*id).map_or(String::new(), |e| format!(": {e}"));
        return Err(format!("n{} makes no solid{why}", id.0));
    }
    let mut drawn: Vec<NodeId> =
        if options.nodes.is_empty() { graph.result_solids().into_iter().map(|(id, _)| id).collect() } else { options.nodes.clone() };
    drawn.retain(|id| !options.hide.contains(id));
    drawn.sort();
    drawn.dedup();
    if drawn.is_empty() {
        return Err("there is nothing to draw: the graph makes no solid, or all are hidden".into());
    }
    Ok(drawn)
}

/// Where in its square a sample is taken: off the middle, so that it hardly
/// ever falls on the line between two triangles and counts for both.
const AT: (f64, f64) = (0.5137, 0.4871);

/// Calls `found(sample, depth)` for every sample one triangle covers. The
/// triangle is in samples, with depth as z; `kept` is positive at the corners
/// a section leaves.
fn draw_triangle(t: [Vec3; 3], (w, h): (usize, usize), kept: Option<[f64; 3]>, mut found: impl FnMut(usize, f64)) {
    let area = (t[1].x - t[0].x) * (t[2].y - t[0].y) - (t[1].y - t[0].y) * (t[2].x - t[0].x);
    if area.abs() < 1e-12 || kept.is_some_and(|k| k.iter().all(|&k| k < 0.0)) {
        return;
    }
    let range = |f: fn(&Vec3) -> f64, size: usize| {
        let (lo, hi) = (f(&t[0]).min(f(&t[1])).min(f(&t[2])), f(&t[0]).max(f(&t[1])).max(f(&t[2])));
        // The cast takes anything left of or above the picture to 0.
        (lo - 1.0) as usize..(hi + 1.0).clamp(0.0, size as f64) as usize
    };
    for y in range(|p| p.y, h) {
        for x in range(|p| p.x, w) {
            let (px, py) = (x as f64 + AT.0, y as f64 + AT.1);
            let side = |a: Vec3, b: Vec3| ((b.x - a.x) * (py - a.y) - (b.y - a.y) * (px - a.x)) / area;
            let weights = [side(t[1], t[2]), side(t[2], t[0]), side(t[0], t[1])];
            if weights.iter().any(|&k| k < 0.0) {
                continue;
            }
            let mix = |v: [f64; 3]| v[0] * weights[0] + v[1] * weights[1] + v[2] * weights[2];
            if kept.is_none_or(|k| mix(k) >= 0.0) {
                found(y * w + x, mix(t.map(|p| p.z)));
            }
        }
    }
}

/// Every sample's colour: lit by direction, darkened along edges.
fn shade(samples: &[Sample], w: usize, h: usize, axes: [Vec3; 3], unit: f64, colours: &[[f64; 3]]) -> Vec<[f64; 3]> {
    // From over the viewer's left shoulder.
    let light = (axes[2] + axes[1] * 0.7 - axes[0] * 0.45).normalize();
    let step = unit * w.max(h) as f64 * 0.01;
    let edge = |a: &Sample, b: &Sample| {
        if a.part != b.part || a.cut != b.cut {
            return true;
        }
        if a.part == NOTHING || a.cut {
            return false;
        }
        // A corner, or one stretch of the part in front of another. Steep
        // faces are left to the first test: their depth changes fast anyway.
        let steep = a.normal.dot(axes[2]).min(b.normal.dot(axes[2])) < 0.2;
        a.normal.dot(b.normal) < 0.8 || (!steep && (a.depth - b.depth).abs() > step)
    };
    (0..w * h)
        .map(|i| {
            let (s, x, y) = (&samples[i], i % w, i / w);
            let colour = if s.part == NOTHING {
                BACKGROUND
            } else {
                let base = colours[s.part];
                let bright = if s.cut {
                    if (x + y) / (5 * FINE) % 2 == 0 { 1.0 } else { 0.8 }
                } else {
                    0.4 + 0.3 * (1.0 + s.normal.dot(light))
                };
                base.map(|c| c * bright)
            };
            let on_edge = (x + 1 < w && edge(s, &samples[i + 1])) || (y + 1 < h && edge(s, &samples[i + w]));
            if on_edge { colour.map(|c| c * 0.3) } else { colour }
        })
        .collect()
}

/// The picture itself, one RGB byte triple per pixel, with the axis cross.
fn average(image: &[[f64; 3]], w: usize, h: usize, axes: [Vec3; 3]) -> Vec<u8> {
    let mut out = vec![[0.0; 3]; WIDTH * HEIGHT];
    for (i, colour) in image.iter().enumerate() {
        let (x, y) = (i % w / FINE, i / w / FINE);
        debug_assert!(i / w < h);
        for k in 0..3 {
            out[y * WIDTH + x][k] += colour[k] / (FINE * FINE) as f64;
        }
    }
    const LENGTH: f64 = 45.0;
    let units = [Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0)];
    for (axis, colour) in units.into_iter().zip([[214.0, 40.0, 40.0], [30.0, 150.0, 50.0], [40.0, 80.0, 220.0]]) {
        for i in 0..=(2.0 * LENGTH) as usize {
            let along = i as f64 / 2.0;
            let (x, y) = (60.0 + axis.dot(axes[0]) * along, HEIGHT as f64 - 60.0 - axis.dot(axes[1]) * along);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                out[(y as usize + dy) * WIDTH + x as usize + dx] = colour;
            }
        }
    }
    out.iter().flatten().map(|c| c.round().clamp(0.0, 255.0) as u8).collect()
}

fn encode(rgb: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, WIDTH as u32, HEIGHT as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let written = encoder.write_header().and_then(|mut w| w.write_image_data(rgb).and_then(|()| w.finish()));
    written.map_err(|e| format!("could not write the picture: {e}"))?;
    Ok(out)
}

/// `+x`, or for a slanted direction the axes it leans to, largest first.
fn direction(v: Vec3) -> String {
    let mut parts: Vec<(f64, char)> = [(v.x, 'x'), (v.y, 'y'), (v.z, 'z')].into_iter().filter(|p| p.0.abs() > 0.01).collect();
    parts.sort_by(|a, b| b.0.abs().total_cmp(&a.0.abs()));
    let names: Vec<String> = parts.iter().map(|(s, c)| format!("{}{c}", if *s > 0.0 { '+' } else { '-' })).collect();
    names.join(" and ")
}

/// Three significant digits are plenty for the size of a picture.
fn rounded(x: f64) -> f64 {
    let scale = 10f64.powf(2.0 - x.abs().max(1e-9).log10().floor());
    (x * scale).round() / scale
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(p: &Picture) -> Vec<[u8; 3]> {
        let mut reader = png::Decoder::new(std::io::Cursor::new(&p.png)).read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buffer).unwrap();
        assert_eq!((info.width as usize, info.height as usize), (WIDTH, HEIGHT));
        buffer.chunks(3).map(|c| [c[0], c[1], c[2]]).collect()
    }

    /// The part whose colour is nearest in hue at a pixel; None for background.
    fn part_at(pixels: &[[u8; 3]], x: usize, y: usize) -> Option<&'static str> {
        let p = pixels[y * WIDTH + x].map(f64::from);
        if (0..3).all(|k| (p[k] - BACKGROUND[k]).abs() < 2.0) {
            return None;
        }
        let unit = |c: [f64; 3]| Vec3::new(c[0], c[1], c[2]).normalize();
        COLOURS.iter().max_by(|a, b| unit(a.1).dot(unit(p)).total_cmp(&unit(b.1).dot(unit(p)))).map(|c| c.0)
    }

    fn options(view: &str) -> Options {
        Options { view: Some(view.into()), ..Default::default() }
    }

    /// A 40 x 10 x 10 bar (tan) with a ball (blue) beyond its +x end, up high.
    const BAR_AND_BALL: &str = "\
n0 = Rectangle(x=40, y=10)
n1 = Extrude(name=\"bar\", profile=n0.R, height=10)
n2 = Sphere(name=\"ball\", x=55, y=5, z=25, radius=5)
";

    #[test]
    fn each_view_shows_things_where_they_are() {
        let mut g = Graph::from_text(BAR_AND_BALL).unwrap();
        // x runs from 0 to 60, so 60 units take 1000 / 1.1 pixels.
        let scale = WIDTH as f64 / 1.1 / 60.0;
        // (view, the bar's middle and the ball's, right and up from the middle
        // of what is drawn: x 30, y 5, z 15)
        for (view, bar, ball) in [
            ("front", (-10.0, -10.0), (25.0, 10.0)),
            ("back", (10.0, -10.0), (-25.0, 10.0)),
            ("top", (-10.0, 0.0), (25.0, 0.0)),
            ("bottom", (-10.0, 0.0), (25.0, 0.0)),
        ] {
            let picture = render(&mut g, &options(view)).unwrap();
            let p = pixels(&picture);
            let at = |(x, y): (f64, f64)| ((500.0 + x * scale) as usize, (350.0 - y * scale) as usize);
            assert_eq!(part_at(&p, at(bar).0, at(bar).1), Some("tan"), "{view}");
            assert_eq!(part_at(&p, at(ball).0, at(ball).1), Some("blue"), "{view}");
            assert_eq!(part_at(&p, 500, 30), None, "{view}");
            assert!(picture.legend.contains("tan: n1 \"bar\"\n") && picture.legend.contains("blue: n2 \"ball\"\n"), "{}", picture.legend);
        }
        assert!(render(&mut g, &options("front")).unwrap().legend.contains("right is +x, up is +z. The picture is 66 wide"));
        assert!(render(&mut g, &options("bottom")).unwrap().legend.contains("right is +x, up is -y"));
        assert!(render(&mut g, &options("left")).unwrap().legend.contains("right is -y, up is +z"));
    }

    #[test]
    fn nearer_parts_hide_farther_ones() {
        // A small plate (tan) in front of a large one (blue), seen from -y.
        let text = "\
n0 = Rectangle(x=10, y=1)
n1 = Extrude(profile=n0.R, height=10)
n2 = MoveSolid(solid=n1.S, x=10, y=0, z=10)
n3 = Rectangle(x=30, y=1)
n4 = Extrude(profile=n3.R, height=30)
n5 = MoveSolid(solid=n4.S, y=20)
";
        let mut g = Graph::from_text(text).unwrap();
        let front = pixels(&render(&mut g, &options("front")).unwrap());
        assert_eq!((part_at(&front, 500, 350), part_at(&front, 500, 100)), (Some("tan"), Some("blue")));
        let back = render(&mut g, &options("back")).unwrap();
        assert_eq!(part_at(&pixels(&back), 500, 350), Some("blue"));
        assert!(back.legend.contains("tan: n2 MoveSolid (not visible here)"), "{}", back.legend);
        // Hidden, or left out of `nodes`.
        for o in [Options { hide: vec![NodeId(5)], ..options("back") }, Options { nodes: vec![NodeId(2)], ..options("back") }] {
            assert_eq!(part_at(&pixels(&render(&mut g, &o).unwrap()), 500, 350), Some("tan"));
        }
    }

    #[test]
    fn a_section_shows_the_inside() {
        // A closed box with 2 thick walls, and a ball (blue) inside it.
        let text = "\
n0 = Rectangle(x=20, y=20)
n1 = Extrude(profile=n0.R, height=20)
n2 = Rectangle(x=16, y=16)
n3 = Extrude(profile=n2.R, height=16)
n4 = MoveSolid(solid=n3.S, x=2, y=2, z=2)
n5 = SolidDifference(A=n1.S, B=n4.S)
n6 = Sphere(x=10, y=10, z=10, radius=4)
";
        let mut g = Graph::from_text(text).unwrap();
        let whole = pixels(&render(&mut g, &options("front")).unwrap());
        assert_eq!(part_at(&whole, 500, 350), Some("tan"));
        let cut = Options { section: Some("y = 10".into()), ..options("front") };
        let p = pixels(&render(&mut g, &cut).unwrap());
        assert_eq!(part_at(&p, 500, 350), Some("blue"));
        // The wall, at x = 1, is 9 units left of the middle: hatched, so of
        // two shades. Beside the ball, at x = 4, one sees the far wall.
        let scale = HEIGHT as f64 / 1.1 / 20.0;
        let column = |x: f64| (500.0 + (x - 10.0) * scale) as usize;
        let shades = |x: f64| (250..450).map(|y| p[y * WIDTH + column(x)]).collect::<std::collections::HashSet<_>>().len();
        assert!(shades(1.0) >= 2 && shades(4.0) == 1, "{} and {}", shades(1.0), shades(4.0));
        assert_eq!(part_at(&p, column(1.0), 350), Some("tan"));
        // The same plane from the side would show nothing of the cut.
        let e = render(&mut g, &Options { section: Some("y=10".into()), ..options("top") }).err().unwrap();
        assert!(e.contains("looks along the plane y=10"), "{e}");
    }

    #[test]
    fn a_section_through_parts_that_fit_exactly_shows_each_whole() {
        // A shaft (blue) that fills the hole of a hub (tan); their walls
        // coincide. Cut along the axis, from the front and aslant.
        let text = "\
n0 = Circle(radius=10)
n1 = Circle(radius=4)
n2 = Difference(outer=n0.C, holes=n1.C)
n3 = Extrude(profile=n2.P, height=14)
n4 = Extrude(profile=n1.C, height=14)
";
        let mut g = Graph::from_text(text).unwrap();
        for view in ["front", "iso"] {
            let cut = Options { section: Some("y=0".into()), ..options(view) };
            let p = pixels(&render(&mut g, &cut).unwrap());
            // Pixels of the shaft's face: all of it, with no hub among them.
            let row = |y: usize| (0..WIDTH).map(|x| part_at(&p, x, y)).collect::<Vec<_>>();
            let middle = row(360);
            let (first, last) = (middle.iter().position(|c| *c == Some("blue")).unwrap(), middle.iter().rposition(|c| *c == Some("blue")).unwrap());
            assert!(last - first > 100, "{view}: {first}..{last}");
            assert!(middle[first..=last].iter().all(|c| *c == Some("blue")), "{view}");
        }
    }

    #[test]
    fn every_part_has_a_colour_name_of_its_own() {
        let names: std::collections::HashSet<String> = (0..36).map(|i| colour(i).0).collect();
        assert_eq!(names.len(), 36);
        assert!(names.contains("dark blue") && names.contains("pale blue"));
    }

    #[test]
    fn focus_fills_the_picture() {
        let mut g = Graph::from_text(BAR_AND_BALL).unwrap();
        let o = Options { focus: vec![NodeId(2)], ..options("front") };
        let picture = render(&mut g, &o).unwrap();
        assert_eq!(part_at(&pixels(&picture), 500, 350), Some("blue"));
        assert!(picture.legend.contains("and 11 high"), "{}", picture.legend);
    }

    #[test]
    fn what_cannot_be_drawn_is_explained() {
        let mut g = Graph::from_text(BAR_AND_BALL).unwrap();
        let mut error = |o: Options| render(&mut g, &o).err().unwrap();
        assert!(error(options("sideways")).contains("the views are: iso, iso_back"));
        assert!(error(Options { section: Some("w=1".into()), ..Default::default() }).contains("a section looks like y=0"));
        assert!(error(Options { nodes: vec![NodeId(9)], ..Default::default() }).contains("there is no node n9"));
        assert!(error(Options { nodes: vec![NodeId(0)], ..Default::default() }).contains("n0 makes no solid"));
        assert!(error(Options { focus: vec![NodeId(0)], ..Default::default() }).contains("n0 is not drawn"));
        assert!(error(Options { hide: vec![NodeId(1), NodeId(2)], ..Default::default() }).contains("nothing to draw"));
    }
}
