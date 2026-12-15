//! Tests against unmodified sample files from NVIDIA's usd-brep repository.

use usd_brep::convert::{ImportError, to_mini_brep};
use usd_brep::validate::{is_valid, validate};
use usd_brep::BrepArray;

fn load(name: &str) -> BrepArray {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap();
    let mut breps = BrepArray::read_all(&text).unwrap();
    assert_eq!(breps.len(), 1, "{name}");
    breps.remove(0)
}

fn codes(b: &BrepArray) -> Vec<&'static str> {
    validate(b).into_iter().map(|i| i.code).collect()
}

#[test]
fn nvidia_cube_is_valid_and_imports_as_unit_cube() {
    let b = load("Cube.usda");
    let issues = validate(&b);
    assert!(issues.is_empty(), "{issues:#?}");
    let solid = to_mini_brep(&b, 0).unwrap();
    assert_eq!(solid.counts(), (8, 12, 6));
    assert!((solid.volume() - 1.0).abs() < 1e-12);
    assert!((solid.surface_area() - 6.0).abs() < 1e-12);
}

#[test]
fn binary_files_written_by_openusd_read_like_the_text() {
    // smlib_drilled_block.usda as OpenUSD 26.11 writes it, in the oldest
    // version of the format it can write and in its default one.
    let text = load("smlib_drilled_block.usda");
    for file in ["smlib_drilled_block_0_4_0.usdc", "smlib_drilled_block_0_8_0.usdc"] {
        let bytes = std::fs::read(format!("{}/tests/fixtures/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let mut binary = BrepArray::read_bytes(&bytes).unwrap().remove(0);
        for (a, b) in binary.prim_extent.iter_mut().flatten().zip(text.prim_extent.iter().flatten()) {
            assert!((*a - b).abs() < 1e-6); // single precision
            *a = *b;
        }
        assert_eq!(binary, text, "{file}");
    }
}

#[test]
fn curved_solids_written_by_smlib_import_exactly() {
    use std::f64::consts::PI;
    // SMLib writes circles as NURBS curves, cylinders as cones of angle 0 and
    // a cone narrowing upwards with a negative angle.
    for (file, volume, area) in [
        ("smlib_drilled_block.usda", 320.0 - 16.0 * PI, 304.0 + 8.0 * PI),
        ("smlib_cone_to_tip.usda", 12.0 * PI, 24.0 * PI),
    ] {
        let solid = to_mini_brep(&load(file), 0).unwrap_or_else(|e| panic!("{file}: {e}"));
        assert!((solid.volume() - volume).abs() < 1e-9, "{file}: {}", solid.volume());
        assert!((solid.surface_area() - area).abs() < 1e-9, "{file}: {}", solid.surface_area());
    }
}

#[test]
fn a_domed_face_with_a_flat_rim_is_not_taken_for_a_plane() {
    let mut b = load("Cube.usda");
    let s = &mut b.surface_nurbs;
    assert_eq!((s.u_vertex_count[0], s.v_vertex_count[0]), (2, 2));
    // Raise face 0 to degree 2 in both directions: the same flat square.
    let c = s.control_vertices[..4].to_vec();
    let mut net = Vec::new();
    for i in 0..3 {
        for j in 0..3 {
            let (u, v) = (i as f64 / 2.0, j as f64 / 2.0);
            net.push([0, 1, 2].map(|k| (1.0 - u) * ((1.0 - v) * c[0][k] + v * c[1][k]) + u * ((1.0 - v) * c[2][k] + v * c[3][k])));
        }
    }
    s.control_vertices.splice(..4, net);
    s.weights.splice(..4, [1.0; 9]);
    for knots in [&mut s.u_knots, &mut s.v_knots] {
        let (lo, hi) = (knots[0], knots[3]);
        knots.splice(..4, [lo, lo, lo, hi, hi, hi]);
    }
    (s.u_order[0], s.v_order[0], s.u_vertex_count[0], s.v_vertex_count[0]) = (3, 3, 3, 3);
    assert!((to_mini_brep(&b, 0).unwrap().volume() - 1.0).abs() < 1e-12);
    // Push the middle out; the rim stays where it was.
    b.surface_nurbs.control_vertices[4] = b.surface_nurbs.control_vertices[4].map(|x| x + 0.3);
    assert!(matches!(to_mini_brep(&b, 0), Err(ImportError::Unsupported(_))));
}

#[test]
fn valid_models_outside_mini_brep_are_rejected_cleanly() {
    let b = load("nonManifoldCubes.usda");
    assert!(is_valid(&validate(&b)));
    assert!(matches!(to_mini_brep(&b, 0), Err(ImportError::Unsupported(_))));
    let b = load("cubeWithVoid.usda");
    assert!(is_valid(&validate(&b)));
    assert!(matches!(to_mini_brep(&b, 0), Err(ImportError::Unsupported(_))));
}

#[test]
fn defects_are_reported_with_nvidia_codes() {
    for (file, code) in [
        ("Test_BA_120_Wrong_face_array_size.usda", "BA_120"),
        ("Test_BA_580_Faceuse_pairing_violation.usda", "BA_580"),
        ("Test_BA_581_Broken_radial_edgeuse_chain.usda", "BA_581"),
        ("Test_BA_763_UV_trim_curves_do_not_close_loop.usda", "BA_763"),
    ] {
        let found = codes(&load(file));
        assert!(found.contains(&code), "{file}: expected {code}, got {found:?}");
    }
}

#[test]
fn nvidia_cube_round_trips_through_the_writer() {
    let b = load("Cube.usda");
    let again = BrepArray::read_all(&b.to_usda()).unwrap().remove(0);
    assert_eq!(again.edgeuse_next_radial, b.edgeuse_next_radial);
    assert_eq!(again.surface_nurbs, b.surface_nurbs);
    assert_eq!(again.vertex_points, b.vertex_points);
    assert!(validate(&again).is_empty());
}
