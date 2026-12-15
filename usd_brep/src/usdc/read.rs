//! Reading crate files.

use super::compress::{Packed, decompress, unpack};
use super::{ARRAY, COMPRESSED, INLINED, MAGIC, MIN_COMPRESSED, PAYLOAD, Result, Scalar, bad, layout, types};
use crate::usda::{Attr, Layer, Lit, Prim};
use std::collections::HashMap;

/// Minor versions of 0.x that can be read. OpenUSD itself no longer reads
/// anything before 0.4.0.
const OLDEST: u8 = 4;
const NEWEST: u8 = 12;

const NO_INDEX: u32 = u32::MAX;

/// How deeply prims may be nested.
const MAX_DEPTH: usize = 500;

// Kinds of spec.
const ATTRIBUTE: u32 = 1;
const PRIM: u32 = 6;
const PSEUDO_ROOT: u32 = 7;
const RELATIONSHIP: u32 = 8;
const VARIANT: u32 = 10;

/// Reads forward through the file's bytes.
#[derive(Clone, Copy)]
struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        match self.at.checked_add(n).and_then(|end| self.data.get(self.at..end)) {
            Some(s) => {
                self.at += n;
                Ok(s)
            }
            None => bad("the file ends early"),
        }
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
    fn size(&mut self) -> Result<usize> {
        match usize::try_from(self.u64()?) {
            Ok(n) => Ok(n),
            Err(_) => bad("a size is out of range"),
        }
    }
    /// A block of bytes after its length.
    fn block(&mut self) -> Result<&'a [u8]> {
        let n = self.size()?;
        self.bytes(n)
    }
    fn packed<T: Packed>(&mut self, count: usize) -> Result<Vec<T>> {
        unpack(self.block()?, count)
    }
    /// `count` indices of 4 bytes, uncompressed.
    fn indices(&mut self, count: usize) -> Result<Vec<u32>> {
        let Some(n) = count.checked_mul(4) else { return bad("a size is out of range") };
        Ok(self.bytes(n)?.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect())
    }
}

/// One entry of PATHS.
#[derive(Debug, Clone, Default)]
struct Path {
    /// The prim, leaving out variant selections.
    prim: String,
    property: Option<String>,
    /// Something below a property, such as a relationship's target.
    other: bool,
}

struct File<'a> {
    data: &'a [u8],
    minor: u8,
    tokens: Vec<String>,
    strings: Vec<u32>,
    paths: Vec<Path>,
}

type Fields<'f> = HashMap<&'f str, u64>;

/// Parse a `.usdc` file.
pub fn parse(data: &[u8]) -> Result<Layer> {
    let mut head = Cursor { data, at: 0 };
    if head.bytes(8)? != MAGIC {
        return bad("not a .usdc file");
    }
    let version = head.bytes(8)?;
    let (major, minor) = (version[0], version[1]);
    if major != 0 || !(OLDEST..=NEWEST).contains(&minor) {
        return bad(format!("version {major}.{minor}.{} of the .usdc format is not supported", version[2]));
    }
    head.at = head.size()?;
    let mut sections = HashMap::new();
    for _ in 0..head.u64()? {
        let name = String::from_utf8_lossy(head.bytes(16)?).trim_end_matches('\0').to_string();
        let start = head.size()?;
        let size = head.size()?;
        match start.checked_add(size).and_then(|end| data.get(start..end)) {
            Some(d) => sections.insert(name, Cursor { data: d, at: 0 }),
            None => return bad(format!("section {name} is outside the file")),
        };
    }
    let section = |name: &str| sections.get(name).copied().map_or_else(|| bad(format!("there is no {name} section")), Ok);

    let mut s = section("TOKENS")?;
    let count = s.size()?;
    let _uncompressed = s.u64()?;
    let text = decompress(s.block()?)?;
    let mut tokens: Vec<String> = text.split(|&b| b == 0).map(|t| String::from_utf8_lossy(t).into_owned()).collect();
    if tokens.len() < count {
        return bad("the TOKENS section ends early");
    }
    tokens.truncate(count);

    let mut s = section("STRINGS")?;
    let count = s.size()?;
    let strings = s.indices(count)?;

    let mut s = section("PATHS")?;
    let total = s.size()?;
    let count = s.size()?;
    let (targets, elements, jumps) = (s.packed::<u32>(count)?, s.packed::<i32>(count)?, s.packed::<i32>(count)?);
    if total > count {
        return bad("the PATHS section ends early");
    }
    let paths = build_paths(total, &targets, &elements, &jumps, &tokens)?;
    let file = File { data, minor, tokens, strings, paths };

    let mut s = section("FIELDS")?;
    let count = s.size()?;
    let names = s.packed::<u32>(count)?;
    let words = decompress(s.block()?)?;
    let fields: Vec<(u32, u64)> = names.into_iter().zip(words.as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b))).collect();
    if fields.len() < count {
        return bad("the FIELDS section ends early");
    }

    let mut s = section("FIELDSETS")?;
    let count = s.size()?;
    let field_sets = s.packed::<u32>(count)?;

    let mut s = section("SPECS")?;
    let count = s.size()?;
    let (spec_paths, spec_sets, spec_types) = (s.packed::<u32>(count)?, s.packed::<u32>(count)?, s.packed::<u32>(count)?);

    let mut tree = Tree::default();
    for ((path, set), kind) in spec_paths.into_iter().zip(spec_sets).zip(spec_types) {
        let Some(path) = file.paths.get(path as usize) else { return bad("a spec has no path") };
        if path.other || !matches!(kind, ATTRIBUTE | PRIM | PSEUDO_ROOT | RELATIONSHIP | VARIANT) {
            continue;
        }
        let Some(set) = field_sets.get(set as usize..) else { return bad("a spec has no field set") };
        let mut values = Fields::new();
        for &f in set.iter().take_while(|&&f| f != NO_INDEX) {
            let Some(&(name, word)) = fields.get(f as usize) else { return bad("a field set has no such field") };
            values.insert(file.token(name)?, word);
        }
        tree.add(&file, path, kind, &values)?;
    }
    Ok(tree.into_layer())
}

/// Paths are stored as a tree, depth first. `jumps` says what follows an
/// entry: -2 nothing, -1 its child, 0 its sibling, n > 0 its child, and its
/// sibling n entries on.
fn build_paths(total: usize, targets: &[u32], elements: &[i32], jumps: &[i32], tokens: &[String]) -> Result<Vec<Path>> {
    let mut paths = vec![Path::default(); total];
    let mut visited = vec![false; targets.len()];
    // Entries still to do, with their parent's path and depth.
    let mut todo = if targets.is_empty() { Vec::new() } else { vec![(0usize, None::<(Path, usize)>)] };
    while let Some((i, parent)) = todo.pop() {
        if visited.get(i) != Some(&false) {
            return bad("the tree of paths is broken");
        }
        visited[i] = true;
        let depth = parent.as_ref().map_or(0, |p| p.1);
        if depth > MAX_DEPTH {
            return bad(format!("prims are nested more than {MAX_DEPTH} deep"));
        }
        let path = match &parent {
            None => Path { prim: "/".into(), ..Path::default() },
            Some((p, _)) => {
                let Some(name) = tokens.get(elements[i].unsigned_abs() as usize) else { return bad("a path has no name") };
                let mut path = p.clone();
                if p.property.is_some() || p.other {
                    path.other = true;
                } else if elements[i] < 0 {
                    path.property = Some(name.clone());
                } else if !name.starts_with('{') {
                    if !path.prim.ends_with('/') {
                        path.prim.push('/');
                    }
                    path.prim.push_str(name);
                }
                path
            }
        };
        let Some(slot) = paths.get_mut(targets[i] as usize) else { return bad("a path has no place") };
        *slot = path.clone();
        let jump = jumps[i];
        if jump >= 0 {
            todo.push((i + if jump == 0 { 1 } else { jump as usize }, parent));
        }
        if jump > 0 || jump == -1 {
            todo.push((i + 1, Some((path, depth + 1))));
        }
    }
    Ok(paths)
}

impl File<'_> {
    fn token(&self, i: u32) -> Result<&str> {
        match self.tokens.get(i as usize) {
            Some(t) => Ok(t),
            None => bad("there is no such token"),
        }
    }

    fn string(&self, i: u32) -> Result<&str> {
        match self.strings.get(i as usize) {
            Some(&t) => self.token(t),
            None => bad("there is no such string"),
        }
    }

    fn at(&self, word: u64) -> Cursor<'_> {
        Cursor { data: self.data, at: usize::try_from(word & PAYLOAD).unwrap_or(usize::MAX) }
    }

    fn scalar(&self, kind: Scalar, b: &[u8]) -> Result<Lit> {
        macro_rules! number {
            ($t:ty) => {
                <$t>::from_le_bytes(b.try_into().unwrap())
            };
        }
        Ok(Lit::Num(match kind {
            Scalar::Bool => return Ok(Lit::Ident((b[0] != 0).to_string())),
            Scalar::Str => return Ok(Lit::Str(self.string(number!(u32))?.into())),
            Scalar::Token => return Ok(Lit::Str(self.token(number!(u32))?.into())),
            Scalar::Asset => return Ok(Lit::Asset(self.token(number!(u32))?.into())),
            Scalar::U8 => b[0] as f64,
            Scalar::I32 => number!(i32) as f64,
            Scalar::U32 => number!(u32) as f64,
            Scalar::I64 => number!(i64) as f64,
            Scalar::U64 => number!(u64) as f64,
            Scalar::F16 => half(number!(u16)),
            Scalar::F32 => number!(f32) as f64,
            Scalar::F64 => number!(f64),
        }))
    }

    /// The value of a word; [`Lit::Dict`] for kinds that are not kept.
    fn value(&self, word: u64) -> Result<Lit> {
        let ty = (word >> 48) as u8;
        if ty == types::VALUE_BLOCK {
            return Ok(Lit::Ident("None".into()));
        }
        let Some((scalar, n)) = layout(ty) else { return Ok(Lit::Dict) };
        if word & ARRAY != 0 {
            return self.array(word, scalar, n);
        }
        if word & INLINED != 0 {
            let payload = (word as u32).to_le_bytes();
            if n > 1 {
                // Small whole numbers, one byte each.
                return Ok(Lit::Tuple(payload[..n].iter().map(|&b| Lit::Num(b as i8 as f64)).collect()));
            }
            return match scalar {
                Scalar::F64 => self.scalar(Scalar::F32, &payload),
                Scalar::I64 => self.scalar(Scalar::I32, &payload),
                Scalar::U64 => self.scalar(Scalar::U32, &payload),
                s => self.scalar(s, &payload[..s.size()]),
            };
        }
        self.element(&mut self.at(word), scalar, n)
    }

    fn element(&self, c: &mut Cursor, scalar: Scalar, n: usize) -> Result<Lit> {
        if n == 1 {
            return self.scalar(scalar, c.bytes(scalar.size())?);
        }
        let parts = (0..n).map(|_| self.scalar(scalar, c.bytes(scalar.size())?));
        Ok(Lit::Tuple(parts.collect::<Result<_>>()?))
    }

    fn array(&self, word: u64, scalar: Scalar, n: usize) -> Result<Lit> {
        if word & PAYLOAD == 0 {
            return Ok(Lit::List(Vec::new()));
        }
        let mut c = self.at(word);
        if self.minor < 5 {
            c.u32()?; // number of dimensions, always 1
        }
        let count = if self.minor < 7 { c.u32()? as usize } else { c.size()? };
        if word & COMPRESSED == 0 || count < MIN_COMPRESSED {
            if count.checked_mul(n * scalar.size()).is_none_or(|bytes| bytes > c.data.len()) {
                return bad("an array is larger than the file");
            }
            return Ok(Lit::List((0..count).map(|_| self.element(&mut c, scalar, n)).collect::<Result<_>>()?));
        }
        fn numbers<T>(v: Vec<T>, f: impl Fn(T) -> f64) -> Result<Lit> {
            Ok(Lit::List(v.into_iter().map(|x| Lit::Num(f(x))).collect()))
        }
        match scalar {
            Scalar::I32 => numbers(c.packed::<i32>(count)?, |x| x as f64),
            Scalar::U32 => numbers(c.packed::<u32>(count)?, |x| x as f64),
            Scalar::I64 => numbers(c.packed::<i64>(count)?, |x| x as f64),
            Scalar::U64 => numbers(c.packed::<u64>(count)?, |x| x as f64),
            // Real numbers that are all whole, or that take few different values.
            Scalar::F16 | Scalar::F32 | Scalar::F64 => match c.u8()? {
                b'i' => numbers(c.packed::<i32>(count)?, |x| x as f64),
                b't' => {
                    let size = c.u32()? as usize;
                    if size > c.data.len() {
                        return bad("a table of values is larger than the file");
                    }
                    let table = (0..size).map(|_| self.scalar(scalar, c.bytes(scalar.size())?)).collect::<Result<Vec<_>>>()?;
                    let pick = |i: u32| table.get(i as usize).cloned().map_or_else(|| bad("a table has no such value"), Ok);
                    Ok(Lit::List(c.packed::<u32>(count)?.into_iter().map(pick).collect::<Result<_>>()?))
                }
                _ => bad("an array is compressed in an unknown way"),
            },
            _ => bad("an array of this type cannot be compressed"),
        }
    }

    fn token_vector(&self, word: u64) -> Result<Vec<String>> {
        let mut c = self.at(word);
        let count = c.size()?;
        c.indices(count)?.into_iter().map(|i| Ok(self.token(i)?.to_string())).collect()
    }

    /// Everything a list operation puts in the list.
    fn list_op(&self, word: u64) -> Result<Vec<u32>> {
        let mut c = self.at(word);
        let header = c.u8()?;
        let mut out = Vec::new();
        // Explicit, added, prepended, appended; what follows is deleted or
        // only reordered.
        for bit in [1 << 1, 1 << 2, 1 << 5, 1 << 6] {
            if header & bit != 0 {
                let count = c.size()?;
                out.extend(c.indices(count)?);
            }
        }
        Ok(out)
    }
}

fn half(bits: u16) -> f64 {
    let sign = if bits >> 15 == 1 { -1.0 } else { 1.0 };
    let (exponent, fraction) = (((bits >> 10) & 31) as i32, (bits & 1023) as f64);
    sign * match exponent {
        0 => fraction * 2f64.powi(-24),
        31 if fraction == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        e => (1024.0 + fraction) * 2f64.powi(e - 25),
    }
}

/// Prims by path, before they are nested.
#[derive(Default)]
struct Tree {
    layer: Layer,
    prims: HashMap<String, Prim>,
    /// Paths in the order they were met.
    order: Vec<String>,
    /// The names of each prim's children, in order.
    children: HashMap<String, Vec<String>>,
}

impl Tree {
    fn prim(&mut self, path: &str) -> &mut Prim {
        self.prims.entry(path.to_string()).or_insert_with(|| {
            self.order.push(path.to_string());
            let name = path.rsplit('/').next().unwrap_or_default().to_string();
            Prim { specifier: "over".into(), name, path: path.to_string(), ..Prim::default() }
        })
    }

    fn add(&mut self, file: &File, path: &Path, kind: u32, fields: &Fields) -> Result<()> {
        let text = |name: &str| -> Result<Option<String>> {
            Ok(match fields.get(name).map(|&w| file.value(w)).transpose()? {
                Some(Lit::Str(s)) if !s.is_empty() => Some(s),
                _ => None,
            })
        };
        if ["references", "payload", "subLayers"].iter().any(|f| fields.contains_key(f)) {
            self.layer.uses_other_files = true;
        }
        if let (Some(&word), None) = (fields.get("primChildren"), &path.property) {
            let names = file.token_vector(word)?;
            self.children.entry(path.prim.clone()).or_default().extend(names);
        }
        match (kind, &path.property) {
            (PSEUDO_ROOT, _) => {
                self.layer.default_prim = text("defaultPrim")?;
                self.layer.up_axis = text("upAxis")?;
                self.layer.meters_per_unit = match fields.get("metersPerUnit") {
                    Some(&w) => file.value(w)?.as_f64(),
                    None => None,
                };
            }
            (PRIM | VARIANT, None) => {
                let type_name = text("typeName")?;
                let api_schemas = match fields.get("apiSchemas") {
                    Some(&w) if (w >> 48) as u8 == types::TOKEN_LIST_OP => {
                        file.list_op(w)?.into_iter().map(|t| Ok(file.token(t)?.to_string())).collect::<Result<Vec<_>>>()?
                    }
                    _ => Vec::new(),
                };
                let prim = self.prim(&path.prim);
                if kind == PRIM
                    && let Some(&w) = fields.get("specifier")
                {
                    prim.specifier = ["def", "over", "class"].get((w & PAYLOAD) as usize).unwrap_or(&"over").to_string();
                }
                prim.type_name = type_name.or(prim.type_name.take());
                for s in api_schemas {
                    if !prim.api_schemas.contains(&s) {
                        prim.api_schemas.push(s);
                    }
                }
            }
            (ATTRIBUTE, Some(name)) => {
                let attr = Attr {
                    name: name.clone(),
                    type_name: text("typeName")?.unwrap_or_default(),
                    uniform: fields.get("variability").is_some_and(|&w| w & PAYLOAD == 1),
                    value: fields.get("default").map(|&w| file.value(w)).transpose()?,
                };
                self.attribute(&path.prim, attr);
            }
            (RELATIONSHIP, Some(name)) => {
                let target = |i: u32| match file.paths.get(i as usize) {
                    Some(p) => Ok(Lit::Path(match &p.property {
                        Some(property) => format!("{}.{property}", p.prim),
                        None => p.prim.clone(),
                    })),
                    None => bad("a relationship's target has no path"),
                };
                let value = match fields.get("targetPaths") {
                    Some(&w) if (w >> 48) as u8 == types::PATH_LIST_OP => {
                        let mut targets = file.list_op(w)?.into_iter().map(target).collect::<Result<Vec<_>>>()?;
                        // As in text: a single target is not a list.
                        Some(if targets.len() == 1 { targets.remove(0) } else { Lit::List(targets) })
                    }
                    _ => None,
                };
                self.attribute(&path.prim, Attr { name: name.clone(), type_name: "rel".into(), uniform: false, value });
            }
            _ => {}
        }
        Ok(())
    }

    fn attribute(&mut self, prim: &str, attr: Attr) {
        let prim = self.prim(prim);
        prim.attrs.retain(|a| a.name != attr.name);
        prim.attrs.push(attr);
    }

    /// Nest the prims, each parent's in the order it names them.
    fn into_layer(mut self) -> Layer {
        let parent = |path: &str| match path.rsplit_once('/') {
            Some(("", _)) | None => "/".to_string(),
            Some((p, _)) => p.to_string(),
        };
        let depth = |path: &str| path.matches('/').count();
        let mut order = std::mem::take(&mut self.order);
        order.retain(|p| p != "/");
        let rank: HashMap<(&str, &str), usize> = self
            .children
            .iter()
            .flat_map(|(parent, names)| names.iter().enumerate().map(move |(i, n)| ((parent.as_str(), n.as_str()), i)))
            .collect();
        // Deepest first, so that every prim is complete when it is moved into
        // its parent; siblings in order.
        order.sort_by_cached_key(|p| {
            let (up, name) = (parent(p), p.rsplit('/').next().unwrap_or_default());
            let place = rank.get(&(up.as_str(), name)).copied().unwrap_or(usize::MAX);
            (std::cmp::Reverse(depth(p)), place)
        });
        for path in order {
            let prim = self.prims.remove(&path).expect("every path has its prim");
            match self.prims.get_mut(&parent(&path)) {
                Some(p) => p.children.push(prim),
                None => self.layer.prims.push(prim),
            }
        }
        self.layer
    }
}
