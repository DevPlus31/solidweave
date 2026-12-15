//! Convert and compare `.usda` and `.usdc` files.
//!
//! `usdc_files write A.usda B.usdc [A.usda B.usdc …]` writes each A as B.
//! `usdc_files compare A B [A B …]` checks that both files of each pair hold
//! the same BrepArrays.
use usd_brep::{BrepArray, usda, usdc};

/// Everything read, with single-precision values rounded as the binary file
/// has them. (Text, because NaN equals nothing.)
fn contents(path: &str) -> Result<Vec<String>, String> {
    let breps = BrepArray::read_bytes(&std::fs::read(path).map_err(|e| e.to_string())?)?;
    Ok(breps
        .into_iter()
        .map(|mut b| {
            for p in &mut b.prim_extent {
                *p = p.map(|v| v as f32 as f64);
            }
            // Messages quote the value as it was spelled.
            let unreadable: Vec<String> = b.read_issues.drain(..).map(|m| m[..m.find(' ').unwrap_or(0)].to_string()).collect();
            format!("{b:?} {unreadable:?}")
        })
        .collect())
}

fn write(text: &str) -> Result<Vec<u8>, String> {
    let layer = usda::parse(text).map_err(|e| e.to_string())?;
    usdc::write(&layer).map_err(|e| e.to_string())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut good, mut wrong) = (0, 0);
    let mut report = |name: &str, result: Result<(), String>| match result {
        Ok(()) => good += 1,
        Err(e) => {
            wrong += 1;
            println!("{name}: {e}");
        }
    };
    match args.split_first().map(|(a, rest)| (a.as_str(), rest)) {
        Some(("write", files)) => {
            for [a, b] in files.as_chunks::<2>().0 {
                let text = std::fs::read_to_string(a).unwrap();
                report(a, write(&text).and_then(|bytes| std::fs::write(b, bytes).map_err(|e| e.to_string())));
            }
        }
        Some(("compare", files)) => {
            for [a, b] in files.as_chunks::<2>().0 {
                let same = contents(a).and_then(|x| contents(b).map(|y| x == y));
                report(b, same.and_then(|s| if s { Ok(()) } else { Err(format!("differs from {a}")) }));
            }
        }
        _ => panic!("usage: usdc_files write|compare A B [A B …]"),
    }
    println!("{good} ok, {wrong} not");
}
