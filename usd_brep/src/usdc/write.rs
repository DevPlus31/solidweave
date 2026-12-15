//! Writing crate files, in version 0.8.0 (what OpenUSD writes by default).

use super::compress::{compress, pack};
use super::{ARRAY, COMPRESSED, INLINED, MAGIC, MIN_COMPRESSED, PAYLOAD, Result, Scalar, bad, layout, types};
use crate::usda::{Attr, Layer, Lit, Prim, absolute_path};
use std::collections::{BTreeMap, HashMap};

const VERSION: [u8; 8] = [0, 8, 0, 0, 0, 0, 0, 0];
const HEADER: usize = 88;

/// A list of different strings, numbered in order of first use.
#[derive(Default)]
struct Table {
    index: HashMap<String, u32>,
    items: Vec<String>,
}

impl Table {
    fn id(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.index.get(s) {
            return i;
        }
        let i = self.items.len() as u32;
        self.index.insert(s.to_string(), i);
        self.items.push(s.to_string());
        i
    }
}

/// A path's place in the tree: children by name, prims before properties.
#[derive(Default)]
struct Node {
    path: u32,
    children: BTreeMap<(bool, String), Node>,
}

/// The columns of the PATHS section.
#[derive(Default)]
struct PathTree {
    paths: Vec<u32>,
    elements: Vec<i32>,
    jumps: Vec<i32>,
}

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    tokens: Table,
    strings: Table,
    paths: Table,
    /// `(name, value word)`.
    fields: Vec<(u32, u64)>,
    field_sets: Vec<u32>,
    /// `(path, first field in the set, kind)`.
    specs: Vec<(u32, u32, u32)>,
}

/// The value type of a declared type, without `[]`.
fn value_type(name: &str) -> Option<u8> {
    Some(match name {
        "bool" => 1,
        "uchar" => 2,
        "int" => types::INT,
        "uint" => types::UINT,
        "int64" => 5,
        "uint64" => 6,
        "float" => 8,
        "double" => types::DOUBLE,
        "string" => 10,
        "token" => types::TOKEN,
        "asset" => 12,
        "double2" | "texCoord2d" => 19,
        "float2" | "texCoord2f" => 20,
        "int2" => 22,
        "double3" | "point3d" | "vector3d" | "normal3d" | "color3d" | "texCoord3d" => 23,
        "float3" | "point3f" | "vector3f" | "normal3f" | "color3f" | "texCoord3f" => 24,
        "int3" => 26,
        "double4" | "color4d" => 27,
        "float4" | "color4f" => 28,
        "int4" => 30,
        _ => return None,
    })
}

fn word(ty: u8, flags: u64, payload: u64) -> u64 {
    flags | (ty as u64) << 48 | payload
}

/// Write `layer` as a `.usdc` file. Fails on attribute types it has no
/// encoding for (matrices, quaternions, half floats, dictionaries) and on
/// values that do not fit their declared type.
pub fn write(layer: &Layer) -> Result<Vec<u8>> {
    let mut w = Writer { out: vec![0; HEADER], ..Writer::default() };
    // A property's token index is stored negated, so none may be 0.
    w.tokens.id(";-)");
    w.paths.id("/");

    let mut root = Vec::new();
    for (name, value) in [("defaultPrim", &layer.default_prim), ("upAxis", &layer.up_axis)] {
        if let Some(v) = value {
            root.push((name, w.token(v)));
        }
    }
    if let Some(m) = layer.meters_per_unit {
        root.push(("metersPerUnit", w.place(types::DOUBLE, 0, &m.to_le_bytes())));
    }
    // Written even when empty: OpenUSD refuses a file without any fields.
    root.push(w.names("primChildren", layer.prims.iter().map(|p| p.name.as_str())));
    w.spec("/", 7, root);
    for p in &layer.prims {
        w.prim(p)?;
    }
    Ok(w.finish())
}

impl Writer {
    /// Put `bytes` in the file, aligned as OpenUSD wants arrays.
    fn place(&mut self, ty: u8, flags: u64, bytes: &[u8]) -> u64 {
        self.out.resize(self.out.len().next_multiple_of(8), 0);
        let at = self.out.len() as u64;
        debug_assert!(at <= PAYLOAD);
        self.out.extend_from_slice(bytes);
        word(ty, flags, at)
    }

    fn token(&mut self, s: &str) -> u64 {
        word(types::TOKEN, INLINED, self.tokens.id(s) as u64)
    }

    fn names<'n>(&mut self, field: &'static str, names: impl ExactSizeIterator<Item = &'n str>) -> (&'static str, u64) {
        let mut bytes = (names.len() as u64).to_le_bytes().to_vec();
        for n in names {
            bytes.extend(self.tokens.id(n).to_le_bytes());
        }
        (field, self.place(types::TOKEN_VECTOR, 0, &bytes))
    }

    fn spec(&mut self, path: &str, kind: u32, fields: Vec<(&str, u64)>) {
        let set = self.field_sets.len() as u32;
        for (name, value) in fields {
            self.field_sets.push(self.fields.len() as u32);
            let name = self.tokens.id(name);
            self.fields.push((name, value));
        }
        self.field_sets.push(u32::MAX);
        self.specs.push((self.paths.id(path), set, kind));
    }

    fn prim(&mut self, p: &Prim) -> Result<()> {
        let specifier = ["def", "over", "class"].iter().position(|s| *s == p.specifier).unwrap_or(1);
        let mut fields = vec![("specifier", word(types::SPECIFIER, INLINED, specifier as u64))];
        if let Some(t) = &p.type_name {
            fields.push(("typeName", self.token(t)));
        }
        if !p.api_schemas.is_empty() {
            let ids: Vec<u32> = p.api_schemas.iter().map(|s| self.tokens.id(s)).collect();
            fields.push(("apiSchemas", self.list_op(types::TOKEN_LIST_OP, 1 << 5, &ids)));
        }
        if !p.children.is_empty() {
            fields.push(self.names("primChildren", p.children.iter().map(|c| c.name.as_str())));
        }
        if !p.attrs.is_empty() {
            fields.push(self.names("properties", p.attrs.iter().map(|a| a.name.as_str())));
        }
        self.spec(&p.path, 6, fields);
        for a in &p.attrs {
            let path = format!("{}.{}", p.path, a.name);
            if let Err(e) = self.property(&p.path, &path, a) {
                return bad(format!("{path}: {e}"));
            }
        }
        p.children.iter().try_for_each(|c| self.prim(c))
    }

    /// A list operation with one list; `header` says which one it is.
    fn list_op(&mut self, ty: u8, header: u8, ids: &[u32]) -> u64 {
        let mut bytes = vec![header];
        bytes.extend((ids.len() as u64).to_le_bytes());
        bytes.extend(ids.iter().flat_map(|i| i.to_le_bytes()));
        self.place(ty, 0, &bytes)
    }

    fn property(&mut self, prim: &str, path: &str, a: &Attr) -> Result<()> {
        let uniform = ("variability", word(types::VARIABILITY, INLINED, 1));
        if a.type_name == "rel" {
            let mut fields = vec![uniform];
            let targets = match &a.value {
                Some(Lit::List(items)) => items.as_slice(),
                Some(Lit::Ident(_)) | None => &[],
                Some(one) => std::slice::from_ref(one),
            };
            let mut ids = Vec::new();
            for t in targets {
                let Lit::Path(t) = t else { return bad(format!("{t:?} is not a path")) };
                ids.push(self.paths.id(&absolute_path(prim, t)));
            }
            if a.value.is_some() {
                let explicit = 1 | 1 << 1;
                fields.push(("targetPaths", self.list_op(types::PATH_LIST_OP, explicit, &ids)));
            }
            self.spec(path, 8, fields);
            return Ok(());
        }
        let mut fields = vec![("typeName", self.token(&a.type_name))];
        if a.uniform {
            fields.push(uniform);
        }
        if let Some(v) = &a.value {
            fields.push(("default", self.value(&a.type_name, v)?));
        }
        self.spec(path, 1, fields);
        Ok(())
    }

    fn value(&mut self, type_name: &str, v: &Lit) -> Result<u64> {
        if *v == Lit::Ident("None".into()) {
            return Ok(word(types::VALUE_BLOCK, INLINED, 0));
        }
        let base = type_name.strip_suffix("[]");
        let Some(ty) = value_type(base.unwrap_or(type_name)) else {
            return bad(format!("values of type {type_name} cannot be written to .usdc"));
        };
        let (scalar, n) = layout(ty).expect("every type in value_type has a layout");
        let mut bytes = Vec::new();
        if base.is_none() {
            self.element(scalar, n, v, &mut bytes)?;
            if n > 1 || bytes.len() > 4 {
                return Ok(self.place(ty, 0, &bytes));
            }
            bytes.resize(4, 0);
            return Ok(word(ty, INLINED, u32::from_le_bytes(bytes.try_into().unwrap()) as u64));
        }
        let Lit::List(items) = v else { return bad(format!("{v:?} is not an array")) };
        if items.is_empty() {
            return Ok(word(ty, ARRAY, 0));
        }
        for item in items {
            self.element(scalar, n, item, &mut bytes)?;
        }
        let mut data = (items.len() as u64).to_le_bytes().to_vec();
        if matches!(ty, types::INT | types::UINT) && items.len() >= MIN_COMPRESSED {
            let values: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
            let packed = pack(&values);
            data.extend((packed.len() as u64).to_le_bytes());
            data.extend(packed);
            return Ok(self.place(ty, ARRAY | COMPRESSED, &data));
        }
        data.extend(bytes);
        Ok(self.place(ty, ARRAY, &data))
    }

    fn element(&mut self, scalar: Scalar, n: usize, v: &Lit, out: &mut Vec<u8>) -> Result<()> {
        if n == 1 {
            return self.scalar(scalar, v, out);
        }
        match v {
            Lit::Tuple(parts) if parts.len() == n => parts.iter().try_for_each(|p| self.scalar(scalar, p, out)),
            _ => bad(format!("{v:?} does not have {n} components")),
        }
    }

    fn scalar(&mut self, scalar: Scalar, v: &Lit, out: &mut Vec<u8>) -> Result<()> {
        match (scalar, v) {
            (Scalar::Token, Lit::Str(s)) | (Scalar::Asset, Lit::Asset(s)) => {
                out.extend(self.tokens.id(s).to_le_bytes());
                return Ok(());
            }
            (Scalar::Str, Lit::Str(s)) => {
                out.extend(self.strings.id(s).to_le_bytes());
                return Ok(());
            }
            (Scalar::Bool, Lit::Ident(s)) if s == "true" || s == "false" => {
                out.push((s == "true") as u8);
                return Ok(());
            }
            _ => {}
        }
        let wrong = || bad(format!("{v:?} does not fit the declared type"));
        let Some(x) = v.as_f64() else { return wrong() };
        macro_rules! whole {
            ($t:ty) => {{
                if x.fract() != 0.0 || x < <$t>::MIN as f64 || x > <$t>::MAX as f64 {
                    return wrong();
                }
                out.extend((x as $t).to_le_bytes())
            }};
        }
        match scalar {
            Scalar::Bool if x == 0.0 || x == 1.0 => out.push(x as u8),
            Scalar::U8 => whole!(u8),
            Scalar::I32 => whole!(i32),
            Scalar::U32 => whole!(u32),
            Scalar::I64 => whole!(i64),
            Scalar::U64 => whole!(u64),
            Scalar::F32 => out.extend((x as f32).to_le_bytes()),
            Scalar::F64 => out.extend(x.to_le_bytes()),
            _ => return wrong(),
        }
        Ok(())
    }

    /// Write the sections and the table of contents.
    fn finish(mut self) -> Vec<u8> {
        // Every path, with the prims it passes through, as a tree.
        let mut root = Node::default();
        let mut i = 0;
        while i < self.paths.items.len() {
            let path = self.paths.items[i].clone();
            let (prim, property) = path.split_once('.').map_or((path.as_str(), None), |(p, q)| (p, Some(q)));
            let mut node = &mut root;
            let mut so_far = String::new();
            for name in prim.split('/').filter(|n| !n.is_empty()) {
                so_far = format!("{so_far}/{name}");
                let id = self.paths.id(&so_far);
                node = node.children.entry((false, name.to_string())).or_default();
                node.path = id;
            }
            if let Some(name) = property {
                node.children.entry((true, name.to_string())).or_default().path = i as u32;
            }
            i += 1;
        }
        let mut tree = PathTree::default();
        flatten(&root, 0, false, &mut self.tokens, &mut tree);
        let strings: Vec<u8> = self.strings.items.iter().flat_map(|s| self.tokens.id(s).to_le_bytes()).collect();

        let mut contents = Vec::new();
        let mut section = |out: &mut Vec<u8>, name: &str, parts: &[Vec<u8>]| {
            let data = parts.concat();
            let mut entry = [0u8; 32];
            entry[..name.len()].copy_from_slice(name.as_bytes());
            entry[16..24].copy_from_slice(&(out.len() as u64).to_le_bytes());
            entry[24..].copy_from_slice(&(data.len() as u64).to_le_bytes());
            contents.extend(entry);
            out.extend(data);
        };
        let size = |n: usize| (n as u64).to_le_bytes().to_vec();
        let block = |data: Vec<u8>| [size(data.len()), data].concat();

        let text: Vec<u8> = self.tokens.items.iter().flat_map(|t| t.bytes().chain([0])).collect();
        let out = &mut self.out;
        section(out, "TOKENS", &[size(self.tokens.items.len()), size(text.len()), block(compress(&text))]);
        section(out, "STRINGS", &[size(self.strings.items.len()), strings]);
        let names: Vec<u32> = self.fields.iter().map(|f| f.0).collect();
        let words: Vec<u8> = self.fields.iter().flat_map(|f| f.1.to_le_bytes()).collect();
        section(out, "FIELDS", &[size(names.len()), block(pack(&names)), block(compress(&words))]);
        section(out, "FIELDSETS", &[size(self.field_sets.len()), block(pack(&self.field_sets))]);
        let n = tree.paths.len();
        section(out, "PATHS", &[size(n), size(n), block(pack(&tree.paths)), block(pack(&tree.elements)), block(pack(&tree.jumps))]);
        let column = |f: fn(&(u32, u32, u32)) -> u32| block(pack(&self.specs.iter().map(f).collect::<Vec<u32>>()));
        section(out, "SPECS", &[size(self.specs.len()), column(|s| s.0), column(|s| s.1), column(|s| s.2)]);

        let at = out.len() as u64;
        out.extend(size(contents.len() / 32));
        out.extend(contents);
        out[..8].copy_from_slice(MAGIC);
        out[8..16].copy_from_slice(&VERSION);
        out[16..24].copy_from_slice(&at.to_le_bytes());
        self.out
    }
}

/// Append `node` and all below it. `element` is its name's token, negated for
/// a property; see `build_paths` in the reader for `jumps`.
fn flatten(node: &Node, element: i32, has_sibling: bool, tokens: &mut Table, tree: &mut PathTree) {
    let at = tree.paths.len();
    tree.paths.push(node.path);
    tree.elements.push(element);
    tree.jumps.push(0);
    for (i, ((property, name), child)) in node.children.iter().enumerate() {
        let id = tokens.id(name) as i32;
        flatten(child, if *property { -id } else { id }, i + 1 < node.children.len(), tokens, tree);
    }
    tree.jumps[at] = match (node.children.is_empty(), has_sibling) {
        (true, false) => -2,
        (false, false) => -1,
        (true, true) => 0,
        (false, true) => (tree.paths.len() - at) as i32,
    };
}
