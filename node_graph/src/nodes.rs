//! Node types ("components" in Grasshopper terms).
//!
//! A node only describes how to compute ONE set of inputs. The graph engine
//! handles lists: it calls `solve` once per item using longest-list matching.
//! The `description` strings double as documentation for an AI agent.
//! Geometry comes only from the `Kernel` the graph passes in.

use crate::kernel::{BooleanOp, Kernel};
use crate::path::{Path, PathPoint};
use crate::pattern::{CircularPattern, CutAll, Fuse, LinearPattern, Mirror, Turn};
use crate::part::PartNode;
use crate::shape::{Chamfer, Engrave, Fillet, Loft, ProfileList, Shell, Sweep, Text, Thread};
use crate::standard::{BearingSize, MetricSize, library_parts};
use crate::value::{Data, Kind, Value};
use mini_brep::{Profile, ProfileError, Ring, Vec3};
use std::borrow::Cow;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct Port {
    /// Borrowed for built-in nodes; a part's ports are named by its text.
    pub name: Cow<'static, str>,
    pub kind: Kind,
    /// Used when nothing is wired to this input.
    pub default: Option<Value>,
}

pub(crate) const fn port(name: &'static str, kind: Kind) -> Port {
    Port { name: Cow::Borrowed(name), kind, default: None }
}
pub(crate) fn num(name: &'static str, default: f64) -> Port {
    Port { name: name.into(), kind: Kind::Number, default: Some(Value::Number(default)) }
}

pub trait NodeType: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn inputs(&self) -> Vec<Port>;
    fn outputs(&self) -> Vec<Port>;

    /// Item-level solve: one value per input → one value per output.
    fn solve(&self, kernel: &dyn Kernel, inputs: &[Value]) -> Result<Vec<Value>, String>;

    /// For parameter nodes (sliders): this node with another value, or None if
    /// it has no value. Settings change by making a new node, because copies
    /// of a graph, perhaps being evaluated on another thread, share the old one.
    fn with_number(&self, _value: f64) -> Option<Box<dyn NodeType>> {
        None
    }
    /// Internal state shown in the text form, e.g. "value=3, min=0, max=10".
    fn state(&self) -> Option<String> {
        None
    }
    /// For parameter nodes: current value and allowed range, so a UI can
    /// show a slider.
    fn number_setting(&self) -> Option<(f64, std::ops::RangeInclusive<f64>)> {
        None
    }
    /// This node with one `key=value` item of `state()` set, as when a graph is
    /// read back from text.
    fn with_state(&self, key: &str, _value: &str) -> Result<Box<dyn NodeType>, String> {
        Err(format!("{} has no setting '{key}'", self.name()))
    }

    /// List-level solve. Override for nodes that consume or produce whole
    /// lists (e.g. Series). Default: longest-list matching over `solve`.
    fn solve_lists(&self, kernel: &dyn Kernel, inputs: &[Data]) -> Result<Vec<Data>, String> {
        let n_out = self.outputs().len();
        let mut out: Vec<Data> = vec![Vec::new(); n_out];
        if inputs.iter().any(|d| d.is_empty()) {
            return Ok(out); // empty input → empty output, like Grasshopper
        }
        let len = inputs.iter().map(Vec::len).max().unwrap_or(1);
        for i in 0..len {
            // Longest list: shorter lists repeat their last item.
            let args: Vec<Value> =
                inputs.iter().map(|d| d[i.min(d.len() - 1)].clone()).collect();
            for (o, v) in out.iter_mut().zip(self.solve(kernel, &args)?) {
                o.push(v);
            }
        }
        Ok(out)
    }
}

// ───────────────────────── Parameters ─────────────────────────

/// A number slider. Its value lives in the node (set via Graph::set_number).
#[derive(Clone)]
pub struct NumberSlider {
    pub value: f64,
    pub min: f64,
    pub max: f64,
}
impl NodeType for NumberSlider {
    fn name(&self) -> &str { "Slider" }
    fn description(&self) -> &str { "A user-adjustable number within [min, max]." }
    fn inputs(&self) -> Vec<Port> { vec![] }
    fn outputs(&self) -> Vec<Port> { vec![port("N", Kind::Number)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> {
        Ok(vec![Value::Number(self.value.clamp(self.min, self.max))])
    }
    fn with_number(&self, value: f64) -> Option<Box<dyn NodeType>> {
        Some(Box::new(Self { value, ..self.clone() }))
    }
    fn state(&self) -> Option<String> {
        Some(format!("value={}, range={}..{}", self.value, self.min, self.max))
    }
    fn number_setting(&self) -> Option<(f64, std::ops::RangeInclusive<f64>)> {
        Some((self.value, self.min..=self.max))
    }
    fn with_state(&self, key: &str, value: &str) -> Result<Box<dyn NodeType>, String> {
        let mut new = self.clone();
        let num = |s: &str| s.trim().parse::<f64>().map_err(|_| format!("'{s}' is not a number"));
        match key {
            "value" => new.value = num(value)?,
            "range" => {
                let (lo, hi) = value.split_once("..").ok_or_else(|| format!("range '{value}' should look like 0..10"))?;
                (new.min, new.max) = (num(lo)?, num(hi)?);
                if new.min > new.max {
                    return Err(format!("range {value} is reversed"));
                }
            }
            _ => return Err(format!("Slider has no setting '{key}'")),
        }
        Ok(Box::new(new))
    }
}

// ─────────────────────────── Sets ─────────────────────────────

/// start, start+step, … (count items). Produces a list from single values.
pub struct Series;
impl NodeType for Series {
    fn name(&self) -> &str { "Series" }
    fn description(&self) -> &str { "Arithmetic sequence of `count` numbers from `start` by `step`." }
    fn inputs(&self) -> Vec<Port> { vec![num("start", 0.0), num("step", 1.0), num("count", 10.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Number)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, _: &dyn Kernel, inputs: &[Data]) -> Result<Vec<Data>, String> {
        let first = |i: usize| inputs[i].first().ok_or("empty input").and_then(|v| v.as_number().map_err(|_| "not a number"));
        let (start, step, count) = (first(0)?, first(1)?, first(2)?);
        let count = count.max(0.0).round() as usize;
        Ok(vec![(0..count).map(|i| Value::Number(start + step * i as f64)).collect()])
    }
}

/// Sum of all numbers in a list (list → single item).
pub struct MassAddition;
impl NodeType for MassAddition {
    fn name(&self) -> &str { "MassAdd" }
    fn description(&self) -> &str { "Sum of every number in the input list." }
    fn inputs(&self) -> Vec<Port> { vec![port("N", Kind::Number)] }
    fn outputs(&self) -> Vec<Port> { vec![port("Sum", Kind::Number)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, _: &dyn Kernel, inputs: &[Data]) -> Result<Vec<Data>, String> {
        let s: Result<f64, _> = inputs[0].iter().map(Value::as_number).sum();
        Ok(vec![vec![Value::Number(s?)]])
    }
}

// ───────────────────────── Geometry ───────────────────────────

fn profile(outer: Ring) -> Value {
    Value::Profile(Arc::new(Profile::new(outer)))
}

pub struct Rectangle;
impl NodeType for Rectangle {
    fn name(&self) -> &str { "Rectangle" }
    fn description(&self) -> &str { "Rectangle profile of width x by height y, at the origin on the XY plane." }
    fn inputs(&self) -> Vec<Port> { vec![num("x", 10.0), num("y", 5.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("R", Kind::Profile)] }
    fn solve(&self, _: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let (x, y) = (i[0].as_number()?, i[1].as_number()?);
        if x <= 0.0 || y <= 0.0 {
            return Err(format!("rectangle size must be positive, got {x} x {y}"));
        }
        let p = |a, b| Vec3::new(a, b, 0.0);
        Ok(vec![profile(Ring::Polygon(vec![p(0.0, 0.0), p(x, 0.0), p(x, y), p(0.0, y)]))])
    }
}

pub struct Polygon;
impl NodeType for Polygon {
    fn name(&self) -> &str { "Polygon" }
    fn description(&self) -> &str { "Regular polygon with `sides` corners and circumradius `radius`, centred at the origin." }
    fn inputs(&self) -> Vec<Port> { vec![num("radius", 5.0), num("sides", 6.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("P", Kind::Profile)] }
    fn solve(&self, _: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let r = i[0].as_number()?;
        let n = i[1].as_number()?.round() as usize;
        if n < 3 || r <= 0.0 {
            return Err(format!("polygon needs sides >= 3 and radius > 0, got {n}, {r}"));
        }
        let pts = (0..n)
            .map(|k| {
                let a = std::f64::consts::TAU * k as f64 / n as f64;
                Vec3::new(r * a.cos(), r * a.sin(), 0.0)
            })
            .collect();
        Ok(vec![profile(Ring::Polygon(pts))])
    }
}

pub struct Circle;
impl NodeType for Circle {
    fn name(&self) -> &str { "Circle" }
    fn description(&self) -> &str { "Circle profile of `radius` centred at (x, y) on the XY plane." }
    fn inputs(&self) -> Vec<Port> { vec![num("x", 0.0), num("y", 0.0), num("radius", 1.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("C", Kind::Profile)] }
    fn solve(&self, _: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let (x, y, radius) = (i[0].as_number()?, i[1].as_number()?, i[2].as_number()?);
        if radius <= 0.0 {
            return Err(format!("radius must be positive, got {radius}"));
        }
        Ok(vec![profile(Ring::Circle { center: Vec3::new(x, y, 0.0), radius })])
    }
}

/// A profile drawn point by point; see `path`.
pub struct Outline;
impl NodeType for Outline {
    fn name(&self) -> &str { "Outline" }
    fn description(&self) -> &str {
        "Profile of any shape, drawn point by point. `path` is a list: (x, y) is a corner, (x, y, r) a corner rounded with radius r, and arc(x, y) between two corners bends the side between them into a circular arc through that point. smooth(x, y) is a point a smooth curve goes through, from the corner before to the corner after; with only smooth points the whole outline is one smooth curve. The last point joins the first. Every number may be a formula: [(0, 0), (n0.N, 0, 5), (n0.N, n1.N), arc(n0.N / 2, n1.N + 8), (0, n1.N)]."
    }
    fn inputs(&self) -> Vec<Port> {
        let corner = |x, y| PathPoint::Corner { x, y, round: None };
        let path = Path(vec![corner(0.0, 0.0), corner(10.0, 0.0), corner(10.0, 5.0), corner(0.0, 5.0)]);
        vec![Port { name: "path".into(), kind: Kind::Path, default: Some(Value::Path(Arc::new(path))) }]
    }
    fn outputs(&self) -> Vec<Port> { vec![port("P", Kind::Profile)] }
    fn solve(&self, _: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let p = Profile::new(i[0].as_path()?.ring()?);
        p.validate().map_err(|e| match e {
            ProfileError::SelfIntersecting { .. } => "the outline crosses or touches itself".to_string(),
            ProfileError::Degenerate { .. } => "the outline encloses no area".to_string(),
            e => e.to_string(),
        })?;
        Ok(vec![Value::Profile(Arc::new(p))])
    }
}

pub struct Move;
impl NodeType for Move {
    fn name(&self) -> &str { "Move" }
    fn description(&self) -> &str { "Moves a profile by (x, y). Feed a list into x or y to make a row of copies." }
    fn inputs(&self) -> Vec<Port> { vec![port("profile", Kind::Profile), num("x", 0.0), num("y", 0.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("P", Kind::Profile)] }
    fn solve(&self, _: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let d = Vec3::new(i[1].as_number()?, i[2].as_number()?, 0.0);
        Ok(vec![Value::Profile(Arc::new(i[0].as_profile()?.translated(d)))])
    }
}

/// Region difference: each outer profile minus every hole profile.
pub struct Difference;
impl NodeType for Difference {
    fn name(&self) -> &str { "Difference" }
    fn description(&self) -> &str {
        "Cuts every profile in `holes` out of each `outer` profile, as through-holes. Holes must lie strictly inside the outline and apart from each other."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("outer", Kind::Profile), port("holes", Kind::Profile)] }
    fn outputs(&self) -> Vec<Port> { vec![port("P", Kind::Profile)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, _: &dyn Kernel, inputs: &[Data]) -> Result<Vec<Data>, String> {
        // The whole holes list applies to every outline, so this is not
        // item-by-item matching. An empty holes list cuts nothing.
        let holes = inputs[1]
            .iter()
            .map(|v| {
                let p = v.as_profile()?;
                if !p.holes.is_empty() {
                    return Err("a hole cannot have holes of its own".to_string());
                }
                Ok(p.outer.clone())
            })
            .collect::<Result<Vec<Ring>, String>>()?;
        let out = inputs[0]
            .iter()
            .map(|v| {
                let mut p = v.as_profile()?.clone();
                p.holes.extend(holes.iter().cloned());
                p.validate().map_err(|e| e.to_string())?;
                Ok(Value::Profile(Arc::new(p)))
            })
            .collect::<Result<Data, String>>()?;
        Ok(vec![out])
    }
}

pub struct Extrude;
impl NodeType for Extrude {
    fn name(&self) -> &str { "Extrude" }
    fn description(&self) -> &str { "Extrude a profile straight up by `height` into a B-rep solid. Its holes become through-holes." }
    fn inputs(&self) -> Vec<Port> { vec![port("profile", Kind::Profile), num("height", 1.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let profile = i[0].as_profile()?;
        let h = i[1].as_number()?;
        if h <= 0.0 {
            return Err(format!("height must be positive, got {h}"));
        }
        Ok(vec![Value::Solid(kernel.extrude(profile, h)?)])
    }
}

pub struct Revolve;
impl NodeType for Revolve {
    fn name(&self) -> &str { "Revolve" }
    fn description(&self) -> &str {
        "Spins a profile round the Z axis by `angle` degrees, a full turn unless wired: x is the distance from the axis, y the height. Draw half the cross-section, at x >= 0, with one straight side along the axis (x = 0), or clear of the axis for a part with a hole. Straight sides give discs, cylinders and cones; arcs and rounded corners of an Outline give domes, round rims, barrels and necks; a circle clear of the axis gives a torus, or a bent rod for part of a turn. An arc that ends on the axis must arrive square to it, as a ball does. For a dome of radius r and height h take b = (r * r + h * h) / (2 * h), the ball's radius: [(0, 0), (r, 0), arc(r / 2, h - b + sqrt(b * b - r * r / 4)), (0, h)]; three digits are exact enough, and the error for a wrong arc names the right point. A part turn starts on the XZ plane and goes towards +Y."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("profile", Kind::Profile), num("angle", 360.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        Ok(vec![Value::Solid(kernel.revolve(i[0].as_profile()?, i[1].as_number()?.to_radians())?)])
    }
}

pub struct Sphere;
impl NodeType for Sphere {
    fn name(&self) -> &str { "Sphere" }
    fn description(&self) -> &str { "Sphere of `radius` centred at (x, y, z), poles on the Z axis." }
    fn inputs(&self) -> Vec<Port> { vec![num("x", 0.0), num("y", 0.0), num("z", 0.0), num("radius", 1.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let center = Vec3::new(i[0].as_number()?, i[1].as_number()?, i[2].as_number()?);
        Ok(vec![Value::Solid(kernel.sphere(center, i[3].as_number()?)?)])
    }
}

pub struct Rotate;
impl NodeType for Rotate {
    fn name(&self) -> &str { "Rotate" }
    fn description(&self) -> &str {
        "Turns a solid round the origin: by `x` degrees about the X axis, then `y` about Y, then `z` about Z, counter-clockwise seen from the axis's positive end. For slanted holes and crossing pipes; x=90 lays a vertical solid along -Y, y=90 along +X. Turn first, then place it with MoveSolid."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid), num("x", 0.0), num("y", 0.0), num("z", 0.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let axes = [Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0)];
        let mut solid = i[0].clone();
        for (axis, angle) in axes.into_iter().zip(&i[1..]) {
            let angle = angle.as_number()?;
            if angle != 0.0 {
                solid = Value::Solid(kernel.rotate(solid.as_solid()?, axis, angle.to_radians())?);
            }
        }
        Ok(vec![solid])
    }
}

pub struct MoveSolid;
impl NodeType for MoveSolid {
    fn name(&self) -> &str { "MoveSolid" }
    fn description(&self) -> &str { "Moves a solid by (x, y, z). Feed a list into x, y or z to make a row of copies." }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid), num("x", 0.0), num("y", 0.0), num("z", 0.0)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let by = Vec3::new(i[1].as_number()?, i[2].as_number()?, i[3].as_number()?);
        Ok(vec![Value::Solid(kernel.translate(i[0].as_solid()?, by)?)])
    }
}

/// Solid union, difference or intersection, item by item (longest list).
pub struct SolidBoolean(pub BooleanOp);
impl NodeType for SolidBoolean {
    fn name(&self) -> &str {
        match self.0 {
            BooleanOp::Union => "SolidUnion",
            BooleanOp::Difference => "SolidDifference",
            BooleanOp::Intersection => "SolidIntersection",
        }
    }
    fn description(&self) -> &str {
        match self.0 {
            BooleanOp::Union => "A and B joined into one solid. They must overlap or share a face, not merely touch.",
            BooleanOp::Difference => "A with B cut away, such as a drilled hole. Let B stick out a little where it should cut right through.",
            BooleanOp::Intersection => "The part A and B have in common.",
        }
    }
    fn inputs(&self) -> Vec<Port> { vec![port("A", Kind::Solid), port("B", Kind::Solid)] }
    fn outputs(&self) -> Vec<Port> { vec![port("S", Kind::Solid)] }
    fn solve(&self, kernel: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        Ok(vec![Value::Solid(kernel.boolean(i[0].as_solid()?, i[1].as_solid()?, self.0)?)])
    }
}

pub struct Volume;
impl NodeType for Volume {
    fn name(&self) -> &str { "Volume" }
    fn description(&self) -> &str { "Volume and surface area of a solid." }
    fn inputs(&self) -> Vec<Port> { vec![port("solid", Kind::Solid)] }
    fn outputs(&self) -> Vec<Port> { vec![port("V", Kind::Number), port("A", Kind::Number)] }
    fn solve(&self, _: &dyn Kernel, i: &[Value]) -> Result<Vec<Value>, String> {
        let b = i[0].as_solid()?;
        Ok(vec![Value::Number(b.volume()), Value::Number(b.surface_area())])
    }
}

// ─────────────────────────── Export ───────────────────────────

/// Every solid in the input list → one `.usda` layer, one BrepArray prim per
/// solid (`Solid_0`, `Solid_1`, …). The node only produces text; the caller
/// decides where to write it, so evaluation stays free of side effects.
pub struct UsdExport;
impl NodeType for UsdExport {
    fn name(&self) -> &str { "UsdExport" }
    fn description(&self) -> &str {
        "All input solids as one OpenUSD .usda layer of BrepArray prims, checked with NVIDIA's validator rules."
    }
    fn inputs(&self) -> Vec<Port> { vec![port("solids", Kind::Solid)] }
    fn outputs(&self) -> Vec<Port> { vec![port("usda", Kind::Text)] }
    fn solve(&self, _: &dyn Kernel, _: &[Value]) -> Result<Vec<Value>, String> { unreachable!() }
    fn solve_lists(&self, _: &dyn Kernel, inputs: &[Data]) -> Result<Vec<Data>, String> {
        if inputs[0].is_empty() {
            return Ok(vec![Vec::new()]);
        }
        let breps = inputs[0]
            .iter()
            .enumerate()
            .map(|(i, v)| Ok(v.as_solid()?.to_brep_array(&format!("Solid_{i}"))))
            .collect::<Result<Vec<_>, String>>()?;
        let text = usd_brep::layer_to_usda(&breps);
        // Validate what was written, read back from the text, not the in-memory value.
        let back = usd_brep::BrepArray::read_all(&text).map_err(|e| format!("exported text does not parse: {e:?}"))?;
        let issues: Vec<String> = back
            .iter()
            .flat_map(|b| usd_brep::validate(b).into_iter().map(move |i| format!("{}: {i}", b.name)))
            .collect();
        if !issues.is_empty() {
            return Err(format!("export failed validation: {}", issues.join("; ")));
        }
        Ok(vec![vec![Value::Text(Arc::new(text))]])
    }
}

/// Every node type's name, in menu order.
pub const NODE_NAMES: [&str; 36] = [
    "Slider", "Series", "MassAdd", "Rectangle", "Polygon", "Circle", "Outline", "Move", "Turn", "Difference", "Extrude", "Revolve",
    "Sphere", "Rotate", "MoveSolid", "Mirror", "LinearPattern", "CircularPattern", "SolidUnion", "SolidDifference", "SolidIntersection",
    "Fuse", "CutAll", "Fillet", "Chamfer", "Shell", "Engrave", "Sweep", "Loft", "ProfileList", "Thread", "Text", "Volume", "MetricSize", "BearingSize", "UsdExport",
];

/// Registry: a new node of the type called `name` (as `NodeType::name`
/// spells it), or a use of the library's part of that name. This is how a UI
/// menu or an AI creates nodes; `Graph::create` knows the graph's own parts too.
pub fn create(name: &str) -> Option<Box<dyn NodeType>> {
    builtin(name).or_else(|| library_parts().iter().find(|p| p.name() == name).map(|p| Box::new(PartNode(Arc::clone(p))) as _))
}

pub(crate) fn builtin(name: &str) -> Option<Box<dyn NodeType>> {
    Some(match name {
        "Slider" => Box::new(NumberSlider { value: 1.0, min: 0.0, max: 10.0 }),
        "Series" => Box::new(Series),
        "MassAdd" => Box::new(MassAddition),
        "Rectangle" => Box::new(Rectangle),
        "Polygon" => Box::new(Polygon),
        "Circle" => Box::new(Circle),
        "Outline" => Box::new(Outline),
        "Move" => Box::new(Move),
        "Difference" => Box::new(Difference),
        "Extrude" => Box::new(Extrude),
        "Revolve" => Box::new(Revolve),
        "Sphere" => Box::new(Sphere),
        "Rotate" => Box::new(Rotate),
        "MoveSolid" => Box::new(MoveSolid),
        "SolidUnion" => Box::new(SolidBoolean(BooleanOp::Union)),
        "SolidDifference" => Box::new(SolidBoolean(BooleanOp::Difference)),
        "SolidIntersection" => Box::new(SolidBoolean(BooleanOp::Intersection)),
        "Turn" => Box::new(Turn),
        "Mirror" => Box::new(Mirror),
        "LinearPattern" => Box::new(LinearPattern),
        "CircularPattern" => Box::new(CircularPattern),
        "Fuse" => Box::new(Fuse),
        "CutAll" => Box::new(CutAll),
        "Volume" => Box::new(Volume),
        "Fillet" => Box::new(Fillet),
        "Chamfer" => Box::new(Chamfer),
        "Shell" => Box::new(Shell),
        "Engrave" => Box::new(Engrave),
        "Sweep" => Box::new(Sweep),
        "Loft" => Box::new(Loft),
        "ProfileList" => Box::new(ProfileList),
        "Thread" => Box::new(Thread),
        "Text" => Box::new(Text),
        "MetricSize" => Box::new(MetricSize),
        "BearingSize" => Box::new(BearingSize),
        "UsdExport" => Box::new(UsdExport),
        _ => return None,
    })
}

/// One node of every type, without the library's parts. This list is what an AI would be shown.
pub fn library() -> Vec<Box<dyn NodeType>> {
    NODE_NAMES.iter().filter_map(|n| create(n)).collect()
}
