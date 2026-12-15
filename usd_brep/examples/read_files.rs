//! Parse every .usda and .usdc file given on the command line and summarize what was read.
use usd_brep::BrepArray;

fn main() {
    let (mut ok, mut failed, mut breps) = (0, 0, 0);
    for path in std::env::args().skip(1) {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => { println!("SKIP {path}: {e}"); continue; }
        };
        match BrepArray::read_bytes(&bytes) {
            Ok(found) => {
                ok += 1;
                breps += found.len();
                for b in found.iter().filter(|b| !b.read_issues.is_empty()) {
                    println!("ISSUES {path} {}: {:?}", b.path, b.read_issues);
                }
            }
            Err(e) => { failed += 1; println!("FAIL {path}: {e}"); }
        }
    }
    println!("parsed {ok} files, {failed} failed, {breps} BrepArray prims");
}
