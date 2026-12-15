//! Imports solids exported by NVIDIA's SMLib and compares their volume and
//! area with the exact values.
//!
//! Usage: cargo run --example import_files -- DIR
//! where DIR was written by tools/compare_with_nvidia/smlib_export.py.
//! A refusal says why; a wrong volume is a failure, with exit code 1.

use usd_brep::BrepArray;
use usd_brep::convert::to_mini_brep;

fn main() {
    let dir = std::env::args().nth(1).expect("usage: import_files DIR");
    let expected = std::fs::read_to_string(format!("{dir}/expected.txt")).expect("DIR/expected.txt");
    let (mut passed, mut refused, mut wrong) = (0, 0, 0);
    for line in expected.lines() {
        let [file, volume, area] = line.split(' ').collect::<Vec<_>>()[..] else { panic!("bad line: {line}") };
        let (volume, area): (f64, f64) = (volume.parse().unwrap(), area.parse().unwrap());
        let text = std::fs::read_to_string(format!("{dir}/{file}")).unwrap();
        let b = BrepArray::read_all(&text).unwrap().remove(0);
        match to_mini_brep(&b, 0) {
            Ok(s) => {
                let (dv, da) = ((s.volume() / volume - 1.0).abs(), (s.surface_area() / area - 1.0).abs());
                let ok = dv < 1e-9 && da < 1e-9;
                if ok { passed += 1 } else { wrong += 1 }
                println!("{}  {file:<24} volume {:.9} expected {volume:.9} (rel {dv:.1e}), area rel {da:.1e}", if ok { "PASS" } else { "FAIL" }, s.volume());
            }
            Err(e) => {
                refused += 1;
                println!("  --  {file:<24} not imported ({e})");
            }
        }
    }
    println!("{passed} match, {refused} not imported, {wrong} wrong");
    std::process::exit(if wrong > 0 { 1 } else { 0 });
}
