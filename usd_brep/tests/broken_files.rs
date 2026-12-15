//! One file per consistency rule, each broken in one place.
//!
//! `BROKEN_FILES_DIR=dir cargo test -p usd_brep --test broken_files` also
//! writes the files, so that NVIDIA's validator can be run on them
//! (`tools/compare_with_nvidia/broken_files.py`).

use mini_brep::{Brep, Vec3};
use std::collections::BTreeSet;
use usd_brep::convert::{ExportOptions, from_mini_brep};
use usd_brep::validate::{Severity, validate};
use usd_brep::{BrepArray, CurveType, ShellPointType, SurfaceType, Token};

fn cylinder() -> BrepArray {
    from_mini_brep(&Brep::make_cylinder(Vec3::new(0.0, 0.0, 0.0), 2.0, 3.0), "Part", &ExportOptions::default())
}

fn cube() -> BrepArray {
    from_mini_brep(&Brep::make_box(Vec3::new(0.0, 0.0, 0.0), 1.0, 1.0, 1.0), "Part", &ExportOptions::default())
}

/// The cylinder with its circles given as ellipses of equal radii.
fn elliptic_cylinder() -> BrepArray {
    let mut b = cylinder();
    let circles = std::mem::take(&mut b.edge_circles);
    b.edge_ellipses.center = circles.center;
    b.edge_ellipses.axis = circles.axis;
    b.edge_ellipses.ref_direction = circles.ref_direction;
    b.edge_ellipses.x_radius = circles.radius.clone();
    b.edge_ellipses.y_radius = circles.radius;
    for t in &mut b.edge_curve_type {
        if *t == CurveType::Circle {
            *t = CurveType::Ellipse;
        }
    }
    b
}

/// A cube and, in the same region, a shell that is a single point.
fn cube_and_point() -> BrepArray {
    let mut b = cube();
    *b.region_shell_count.last_mut().unwrap() += 1;
    b.shell_faceuse_count.push(0);
    b.shell_wire_edge_count.push(0);
    b.shell_point_type.push(ShellPointType::BrepPoint);
    b.shell_points.push([0.5, 0.5, 0.5]);
    b
}

/// The cube's file with a subset and a material.
fn with_subset(indices: &str, material: &str) -> String {
    let text = cube().to_usda();
    let end = text.rfind('}').unwrap();
    let subset = |name: &str, indices: &str| {
        format!(
            "\n    def GeomSubset \"{name}\" (\n        prepend apiSchemas = [\"MaterialBindingAPI\"]\n    )\n    {{\n        \
             uniform token elementType = \"face\"\n        uniform int[] indices = {indices}\n        \
             rel material:binding = <{material}>\n    }}\n"
        )
    };
    format!("{}{}{}}}\n\ndef Material \"Red\"\n{{\n}}\n", &text[..end], subset("a", "[0, 1]"), subset("b", indices))
}

fn with(base: fn() -> BrepArray, change: impl FnOnce(&mut BrepArray)) -> String {
    let mut b = base();
    change(&mut b);
    b.to_usda()
}

fn sound_files() -> Vec<(&'static str, String)> {
    vec![
        ("cylinder", cylinder().to_usda()),
        ("cube", cube().to_usda()),
        ("elliptic_cylinder", elliptic_cylinder().to_usda()),
        ("cube_and_point", cube_and_point().to_usda()),
        ("cube_with_subsets", with_subset("[2, 3]", "/Red")),
        ("relative_material", with_subset("[2, 3]", "../../Red")),
        ("subsets_written_again", BrepArray::read_all(&with_subset("[2, 3]", "/Red")).unwrap()[0].to_usda()),
        // A plane whose origin is far away, the face itself being near.
        ("far_plane_origin", with(cube, |b| {
            let x = b.planes.ref_direction[0];
            b.planes.origin[0] = [0, 1, 2].map(|k| b.planes.origin[0][k] - 1000.0 * x[k]);
            for p in &mut b.face_range[..2] {
                p[0] += 1000.0;
            }
            // Keep the UV curves of that face with it.
            let n: u32 = b.loop_edgeuse_count[0];
            let cvs: u32 = b.uv_curves.vertex_count[..n as usize].iter().sum();
            for p in &mut b.uv_curves.control_vertices[..cvs as usize] {
                p[0] += 1000.0;
            }
        })),
    ]
}

fn broken_files() -> Vec<(&'static str, String)> {
    let first = |b: &BrepArray, t: CurveType| b.edge_curve_type.iter().position(|x| *x == t).unwrap();
    vec![
        ("BA_590", with(cube, |b| b.uv_curves.order[0] = 1)),
        ("BA_591", with(cube, |b| b.uv_curves.order[0] = 3)),
        ("BA_600", with(cube, |b| b.edge_range[1] += 0.01)),
        ("BA_601", with(cylinder, |b| {
            let e = first(b, CurveType::Circle);
            b.edge_range[2 * e + 1] -= 0.01;
        })),
        ("BA_602", with(elliptic_cylinder, |b| b.edge_ellipses.x_radius[0] += 0.01)),
        ("BA_610", with(cylinder, |b| b.edge_circles.radius[0] += 0.01)),
        ("BA_620", with(cylinder, |b| b.cylinders.origin[0] = [500.0, 0.0, 0.0])),
        ("BA_660", with(cube, |b| b.planes.origin[0][1] = f64::NAN)),
        ("BA_670", with(cube, |b| b.edgeuse_next_radial[0] = 0)),
        ("BA_680", with_subset("[2, 6]", "/Red")),
        ("BA_681", with_subset("[1, 2]", "/Red")),
        ("BA_682", with_subset("[2, 3]", "/Blue")),
        ("BA_710", with(cube_and_point, |b| b.shell_points[0][2] = 1.5)),
        ("BA_720", with(cube, |b| b.edge_curve_type[0] = CurveType::from_token("Helix"))),
        ("BA_721", with(cube, |b| {
            b.wire_edge_curve_type.push(CurveType::from_token("Helix"));
            b.wire_edge_range.extend([0.0, 1.0]);
            b.wire_edge_vertex_indices.push([0, 1]);
        })),
        ("BA_722", with(cube, |b| b.face_surface_type[0] = SurfaceType::from_token("Saddle"))),
        ("BA_750", with(cube, |b| b.uv_curves.control_vertices[0][0] += 5.0)),
    ]
}

/// The failure codes of the single BrepArray in `text`.
fn failures(text: &str) -> BTreeSet<&'static str> {
    let breps = BrepArray::read_all(text).unwrap();
    assert_eq!(breps.len(), 1);
    validate(&breps[0]).into_iter().filter(|i| i.severity == Severity::Failure).map(|i| i.code).collect()
}

#[test]
fn each_consistency_rule_finds_its_fault() {
    if let Some(dir) = std::env::var_os("BROKEN_FILES_DIR") {
        for (name, text) in sound_files().into_iter().chain(broken_files()) {
            std::fs::write(std::path::Path::new(&dir).join(format!("{name}.usda")), text).unwrap();
        }
    }
    for (name, text) in sound_files() {
        assert_eq!(failures(&text), BTreeSet::new(), "{name}");
    }
    for (code, text) in broken_files() {
        let found = failures(&text);
        assert!(found.contains(code), "{code}: found {found:?}");
    }
}

#[test]
fn materials_in_other_files_are_not_called_missing() {
    let text = with_subset("[2, 3]", "/Blue").replacen("#usda 1.0\n(", "#usda 1.0\n(\n    subLayers = [@materials.usda@]", 1);
    assert_eq!(failures(&text), BTreeSet::new());
}
