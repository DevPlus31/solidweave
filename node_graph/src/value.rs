//! Data that flows along wires.
//!
//! Like Grasshopper, every port carries a *list* of values (`Data`), never a
//! single value. A slider outputs a list of one; a Series outputs many.

use crate::kernel::Solid;
use crate::path::Path;
use crate::pick::{Picks, Route};
use mini_brep::{Profile, Ring, Vec3};
use std::fmt;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Number,
    Point,
    /// The points an outline is drawn through.
    Path,
    /// Which edges or faces of a solid are meant.
    Pick,
    /// Points in space to sweep a profile along.
    Route,
    Profile,
    Solid,
    Text,
}

#[derive(Debug, Clone)]
pub enum Value {
    Number(f64),
    Point(Vec3),
    Path(Arc<Path<f64>>),
    Pick(Arc<Picks<f64>>),
    Route(Arc<Route<f64>>),
    /// A flat region in a plane z = const: outer boundary plus holes.
    Profile(Arc<Profile>),
    /// Arc so large geometry is shared between caches, not copied. Opaque, so
    /// any kernel's solids can flow through the graph.
    Solid(Arc<dyn Solid>),
    /// e.g. an exported .usda layer.
    Text(Arc<String>),
}

pub type Data = Vec<Value>;

impl Value {
    pub fn kind(&self) -> Kind {
        match self {
            Value::Number(_) => Kind::Number,
            Value::Point(_) => Kind::Point,
            Value::Path(_) => Kind::Path,
            Value::Pick(_) => Kind::Pick,
            Value::Route(_) => Kind::Route,
            Value::Profile(_) => Kind::Profile,
            Value::Solid(_) => Kind::Solid,
            Value::Text(_) => Kind::Text,
        }
    }
    pub fn as_number(&self) -> Result<f64, String> {
        match self {
            Value::Number(n) => Ok(*n),
            v => Err(format!("expected Number, got {:?}", v.kind())),
        }
    }
    pub fn as_profile(&self) -> Result<&Profile, String> {
        match self {
            Value::Profile(p) => Ok(p),
            v => Err(format!("expected Profile, got {:?}", v.kind())),
        }
    }
    pub fn as_path(&self) -> Result<&Path<f64>, String> {
        match self {
            Value::Path(p) => Ok(p),
            v => Err(format!("expected Path, got {:?}", v.kind())),
        }
    }
    pub fn as_picks(&self) -> Result<&Picks<f64>, String> {
        match self {
            Value::Pick(p) => Ok(p),
            v => Err(format!("expected Pick, got {:?}", v.kind())),
        }
    }
    pub fn as_route(&self) -> Result<&Route<f64>, String> {
        match self {
            Value::Route(r) => Ok(r),
            v => Err(format!("expected Route, got {:?}", v.kind())),
        }
    }
    pub fn as_solid(&self) -> Result<&dyn Solid, String> {
        match self {
            Value::Solid(b) => Ok(b.as_ref()),
            v => Err(format!("expected Solid, got {:?}", v.kind())),
        }
    }
    pub fn as_text(&self) -> Result<&str, String> {
        match self {
            Value::Text(t) => Ok(t),
            v => Err(format!("expected Text, got {:?}", v.kind())),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Value::Number(n) => write!(f, "{n}"),
            Value::Point(p) => write!(f, "({}, {}, {})", p.x, p.y, p.z),
            Value::Path(p) => write!(f, "{p}"),
            Value::Pick(p) => write!(f, "{p}"),
            Value::Route(r) => write!(f, "{r}"),
            Value::Profile(p) => {
                match &p.outer {
                    Ring::Polygon(pts) => write!(f, "Profile[{} pts", pts.len())?,
                    Ring::Circle { radius, .. } => write!(f, "Profile[circle r {radius}")?,
                    Ring::Path(c) => write!(f, "Profile[{} sides", c.len())?,
                }
                write!(f, ", {} holes]", p.holes.len())
            }
            Value::Solid(b) => {
                let (v, e, fc) = b.counts();
                write!(f, "Solid[V{v} E{e} F{fc}]")
            }
            // Short texts as they are written; not a whole file.
            Value::Text(t) if t.lines().count() < 2 && t.len() < 300 => write!(f, "\"{t}\""),
            Value::Text(t) => write!(f, "Text[{} lines]", t.lines().count()),
        }
    }
}
