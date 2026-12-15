//! USD's binary format (`.usdc`, "crate" files): a reader and a writer.
//!
//! Both work on the same [`Layer`](crate::usda::Layer) as the text format, so
//! everything above them is shared, and what the text reader skips (time
//! samples, dictionaries, connections) is skipped here too.
//!
//! A crate file starts with the bytes `PXR-USDC`, a version and the offset of
//! a table of contents. Six sections follow from there: every string used
//! (TOKENS, STRINGS), name/value pairs (FIELDS), lists of those (FIELDSETS),
//! the tree of prim and property paths (PATHS), and the prims and properties
//! themselves, each a path with a list of fields (SPECS). A value is one
//! 64-bit word: its type, and either the value itself or where it is.
//!
//! The format has no written specification that we know of, so this is checked
//! by exchanging files with OpenUSD in both directions
//! (`tools/compare_with_nvidia/usdc_exchange.py`).

mod compress;
mod read;
mod write;

pub use read::parse;
pub use write::write;

use std::fmt;

/// The first bytes of every `.usdc` file.
pub const MAGIC: &[u8; 8] = b"PXR-USDC";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsdcError(pub String);

impl fmt::Display for UsdcError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for UsdcError {}

type Result<T> = std::result::Result<T, UsdcError>;

fn bad<T>(message: impl Into<String>) -> Result<T> {
    Err(UsdcError(message.into()))
}

/// Arrays shorter than this are never compressed.
const MIN_COMPRESSED: usize = 16;

// Flags in the top bits of a value word; the type is in bits 48–55.
const ARRAY: u64 = 1 << 63;
const INLINED: u64 = 1 << 62;
const COMPRESSED: u64 = 1 << 61;
const PAYLOAD: u64 = (1 << 48) - 1;

/// Value types by number, those named in the code.
mod types {
    pub const INT: u8 = 3;
    pub const UINT: u8 = 4;
    pub const DOUBLE: u8 = 9;
    pub const TOKEN: u8 = 11;
    pub const TOKEN_LIST_OP: u8 = 32;
    pub const PATH_LIST_OP: u8 = 34;
    pub const TOKEN_VECTOR: u8 = 41;
    pub const SPECIFIER: u8 = 42;
    pub const VARIABILITY: u8 = 44;
    pub const VALUE_BLOCK: u8 = 51;
}

/// What a value is made of: numbers, or indices of strings.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Scalar {
    Bool,
    U8,
    I32,
    U32,
    I64,
    U64,
    F16,
    F32,
    F64,
    /// An index into STRINGS, whose entries are indices of tokens.
    Str,
    Token,
    Asset,
}

impl Scalar {
    fn size(self) -> usize {
        match self {
            Scalar::Bool | Scalar::U8 => 1,
            Scalar::F16 => 2,
            Scalar::I64 | Scalar::U64 | Scalar::F64 => 8,
            _ => 4,
        }
    }
}

/// The scalar and the number of components of value types 1–30. Matrices and
/// quaternions are left out.
fn layout(ty: u8) -> Option<(Scalar, usize)> {
    use Scalar::*;
    let vector = |first: u8, n| Some(([F64, F32, F16, I32][(ty - first) as usize], n));
    match ty {
        1 => Some((Bool, 1)),
        2 => Some((U8, 1)),
        3 => Some((I32, 1)),
        4 => Some((U32, 1)),
        5 => Some((I64, 1)),
        6 => Some((U64, 1)),
        7 => Some((F16, 1)),
        8 => Some((F32, 1)),
        9 => Some((F64, 1)),
        10 => Some((Str, 1)),
        11 => Some((Token, 1)),
        12 => Some((Asset, 1)),
        19..=22 => vector(19, 2),
        23..=26 => vector(23, 3),
        27..=30 => vector(27, 4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usda;

    const TEXT: &str = r#"#usda 1.0
(
    defaultPrim = "World"
    metersPerUnit = 0.01
    upAxis = "Z"
)
def Xform "World"
{
    def Thing "Z" (
        prepend apiSchemas = ["OneAPI", "TwoAPI:x"]
    )
    {
        uniform token[] names = ["same", "opposite", "same"]
        token name = "same"
        uniform uint[] counts = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 4000000000, 70000, 1, 1]
        int[] few = [-1, 5]
        int2[] pairs = [(0, 1), (-1, 7)]
        double[] lengths = [0.1, 1e300, -0.5]
        double one = 0.1
        double2[] uv = [(0.25, 0.1)]
        point3d[] points = [(1, 2, 3), (0.1, 0.2, 0.3)]
        float3[] extent = [(-1, 0.5, 2)]
        string note = "a \"b\""
        double[] none = []
        double[] undefined
        double[] blocked = None
        rel target = </World/B>
        rel targets = [</World/B>, </Elsewhere/C>]
    }
    over "B"
    {
    }
    class Thing "Aa"
    {
        bool on = true
    }
}
"#;

    fn same_layer(a: &usda::Layer, b: &usda::Layer) {
        assert_eq!(a.default_prim, b.default_prim);
        assert_eq!((a.meters_per_unit, &a.up_axis), (b.meters_per_unit, &b.up_axis));
        let (a, b) = (a.all_prims(), b.all_prims());
        assert_eq!(a.iter().map(|p| &p.path).collect::<Vec<_>>(), b.iter().map(|p| &p.path).collect::<Vec<_>>());
        for (a, b) in a.iter().zip(&b) {
            assert_eq!((&a.specifier, &a.type_name, &a.api_schemas), (&b.specifier, &b.type_name, &b.api_schemas));
            assert_eq!(a.attrs.len(), b.attrs.len(), "{}", a.path);
            for x in &a.attrs {
                assert_eq!(Some(x), b.attr(&x.name));
            }
        }
    }

    #[test]
    fn a_layer_survives_writing_and_reading() {
        let layer = usda::parse(TEXT).unwrap();
        assert_eq!(layer.all_prims().len(), 4);
        let bytes = write(&layer).unwrap();
        same_layer(&layer, &parse(&bytes).unwrap());
    }

    #[test]
    fn an_empty_layer_has_no_prims() {
        let bytes = write(&usda::Layer::default()).unwrap();
        assert!(parse(&bytes).unwrap().prims.is_empty());
    }

    #[test]
    fn values_that_cannot_be_written_are_named() {
        for line in ["matrix4d m = ((1,0),(0,1))", "uint[] m = [-1]", "double3[] m = [(1, 2)]"] {
            let layer = usda::parse(&format!("#usda 1.0\ndef \"A\"\n{{\n    {line}\n}}\n")).unwrap();
            assert!(write(&layer).unwrap_err().0.contains("/A.m"), "{line}");
        }
    }

    /// Damaged files give an error or a layer, never a panic or endless work.
    #[test]
    fn damaged_files_do_not_panic() {
        let bytes = write(&usda::parse(TEXT).unwrap()).unwrap();
        for n in 0..bytes.len() {
            let _ = parse(&bytes[..n]);
        }
        for i in 0..bytes.len() {
            for flip in [0x01, 0x80, 0xff] {
                let mut b = bytes.clone();
                b[i] ^= flip;
                let _ = parse(&b);
            }
        }
    }
}
