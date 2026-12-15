//! Geometry backends.
//!
//! Nodes never call a B-rep library directly. They ask the graph's `Kernel`
//! to build solids, and ask each `Solid` to measure or export itself. The
//! default backend is mini_brep; SMLib through FFI can be added later as one
//! more implementation without touching the nodes.

pub use mini_brep::BooleanOp;
use mini_brep::{Brep, Profile, Ring, Vec3, check_revolve_profile};
use std::f64::consts::TAU;
use std::fmt;
use std::sync::Arc;
use usd_brep::BrepArray;
use usd_brep::convert::{ExportOptions, from_mini_brep};

/// What `Kernel::boolean` says when nothing is left: not a failure, but there
/// is no solid to return.
pub const EMPTY_RESULT: &str = "the result is empty";

/// A closed solid owned by some kernel.
pub trait Solid: fmt::Debug + Send + Sync {
    fn volume(&self) -> f64;
    fn surface_area(&self) -> f64;
    /// (vertices, edges, faces)
    fn counts(&self) -> (usize, usize, usize);
    /// (separate pieces, enclosed hollows)
    fn piece_counts(&self) -> (usize, usize);
    /// Exact axis-aligned bounds (min, max); None for an empty solid.
    fn bounding_box(&self) -> Option<(Vec3, Vec3)>;
    /// The solid as a BrepArray prim, one Brep per separate piece: the
    /// kernel-neutral exchange form.
    fn to_brep_array(&self, name: &str) -> BrepArray;
    /// Triangles for display, wound counter-clockwise seen from outside.
    fn tessellate(&self) -> Vec<[Vec3; 3]>;
    /// Lets a kernel recognise its own solids (for booleans).
    fn as_any(&self) -> &dyn std::any::Any;
}

/// Builds solids. Every solid it returns has already passed its validity checks.
pub trait Kernel: Send + Sync {
    fn name(&self) -> &'static str;
    /// Extrude a flat profile (outer boundary plus holes) straight up by
    /// `height`. Each hole becomes a through-hole.
    fn extrude(&self, profile: &Profile, height: f64) -> Result<Arc<dyn Solid>, String>;
    /// Revolve a profile without holes by `angle` radians, at most a full
    /// turn. The profile is drawn in the XY plane with x the distance from the
    /// axis and y the height; the solid stands round the Z axis.
    fn revolve(&self, _profile: &Profile, _angle: f64) -> Result<Arc<dyn Solid>, String> {
        Err(format!("the {} kernel cannot revolve", self.name()))
    }
    fn sphere(&self, _center: Vec3, _radius: f64) -> Result<Arc<dyn Solid>, String> {
        Err(format!("the {} kernel cannot make spheres", self.name()))
    }
    /// The solid turned by `angle` radians round `axis` through the origin,
    /// counter-clockwise seen against the axis.
    fn rotate(&self, _solid: &dyn Solid, _axis: Vec3, _angle: f64) -> Result<Arc<dyn Solid>, String> {
        Err(format!("the {} kernel cannot rotate solids", self.name()))
    }
    fn translate(&self, _solid: &dyn Solid, _by: Vec3) -> Result<Arc<dyn Solid>, String> {
        Err(format!("the {} kernel cannot move solids", self.name()))
    }
    /// `a` op `b`, for solids this kernel made. `EMPTY_RESULT` if nothing is left.
    fn boolean(&self, _a: &dyn Solid, _b: &dyn Solid, _op: BooleanOp) -> Result<Arc<dyn Solid>, String> {
        Err(format!("the {} kernel cannot do booleans", self.name()))
    }
}

/// The built-in mini_brep backend.
pub struct MiniBrep;

/// A solid this kernel made.
fn own(s: &dyn Solid) -> Result<&Brep, String> {
    s.as_any().downcast_ref::<Brep>().ok_or_else(|| "a solid from another kernel".to_string())
}

fn checked(b: Brep) -> Result<Arc<dyn Solid>, String> {
    b.validate().map_err(|e| format!("invalid solid: {e:?}"))?;
    Ok(Arc::new(b))
}

impl Kernel for MiniBrep {
    fn name(&self) -> &'static str { "mini_brep" }
    fn extrude(&self, profile: &Profile, height: f64) -> Result<Arc<dyn Solid>, String> {
        // Check the region first: a hole outside the outline still makes
        // valid topology, just the wrong shape.
        profile.validate().map_err(|e| format!("invalid profile: {e}"))?;
        checked(Brep::extrude(profile, height))
    }

    fn revolve(&self, profile: &Profile, angle: f64) -> Result<Arc<dyn Solid>, String> {
        if !profile.holes.is_empty() {
            return Err("revolve takes a profile without holes".into());
        }
        // Closer to nothing or to a full turn than 0.001°, the two ends
        // would nearly touch.
        const SMALLEST: f64 = 1.7e-5;
        let full = (angle - TAU).abs() < 1e-9;
        if !full && !(SMALLEST..=TAU - SMALLEST).contains(&angle) {
            return Err(format!("the angle must be more than 0 and at most 360 degrees, got {}", angle.to_degrees()));
        }
        match &profile.outer {
            Ring::Polygon(pts) => {
                let rz: Vec<[f64; 2]> = pts.iter().map(|p| [p.x, p.y]).collect();
                check_revolve_profile(&rz).map_err(|e| format!("invalid revolve profile: {e}"))?;
                checked(if full { Brep::revolve(&rz) } else { Brep::revolve_part(&rz, angle) })
            }
            // A circle revolved round an axis it does not touch is a torus.
            Ring::Circle { center, radius } if center.x > *radius => {
                let c = Vec3::new(0.0, 0.0, center.y);
                checked(if full { Brep::make_torus(c, center.x, *radius) } else { Brep::make_torus_part(c, center.x, *radius, angle) })
            }
            Ring::Circle { .. } => Err("a revolved circle must lie clear of the axis (x > radius)".into()),
        }
    }

    fn sphere(&self, center: Vec3, radius: f64) -> Result<Arc<dyn Solid>, String> {
        if radius <= 0.0 {
            return Err(format!("radius must be positive, got {radius}"));
        }
        checked(Brep::make_sphere(center, radius))
    }

    fn rotate(&self, solid: &dyn Solid, axis: Vec3, angle: f64) -> Result<Arc<dyn Solid>, String> {
        checked(own(solid)?.rotated(Vec3::new(0.0, 0.0, 0.0), axis, angle))
    }

    fn translate(&self, solid: &dyn Solid, by: Vec3) -> Result<Arc<dyn Solid>, String> {
        checked(own(solid)?.translated(by))
    }

    fn boolean(&self, a: &dyn Solid, b: &dyn Solid, op: BooleanOp) -> Result<Arc<dyn Solid>, String> {
        let r = own(a)?.boolean(own(b)?, op).map_err(|e| e.to_string())?;
        if r.shells.is_empty() { Err(EMPTY_RESULT.into()) } else { Ok(Arc::new(r)) }
    }
}

impl Solid for Brep {
    fn volume(&self) -> f64 { Brep::volume(self) }
    fn surface_area(&self) -> f64 { Brep::surface_area(self) }
    fn counts(&self) -> (usize, usize, usize) { Brep::counts(self) }
    fn piece_counts(&self) -> (usize, usize) { Brep::piece_counts(self) }
    fn bounding_box(&self) -> Option<(Vec3, Vec3)> { Brep::bounding_box(self) }
    fn to_brep_array(&self, name: &str) -> BrepArray {
        from_mini_brep(self, name, &ExportOptions::default())
    }
    fn tessellate(&self) -> Vec<[Vec3; 3]> {
        Brep::tessellate(self)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
