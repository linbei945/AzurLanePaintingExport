//! Generic Unity type-tree reader (port of UnityPy's `TypeTreeHelper.read_value`
//! in dictionary mode) producing a dynamic [`Value`] tree.
//!
//! We only need this to inspect the handful of classes used by the exporter
//! (GameObject, Transform / RectTransform, MonoBehaviour, Sprite, Texture2D,
//! Mesh, AssetBundle), so unknown fields are still parsed (to keep the stream
//! position correct) but ignored afterwards.

use anyhow::{bail, Result};
use rabex::typetree::TypeTreeNode;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    Array(Vec<Value>),
    Map(BTreeMap<String, Value>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(m) => m.get(key),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            Value::UInt(v) => Some(*v as i64),
            Value::Float(v) => Some(*v as i64),
            Value::Bool(v) => Some(*v as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(v) => Some(*v as f64),
            Value::UInt(v) => Some(*v as f64),
            Value::Float(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Bytes(b) => Some(b),
            Value::Array(a) => {
                // TypelessData read as an array of bytes in some type trees.
                // Callers use `as_bytes_owned` when they need to rebuild it.
                let _ = a;
                None
            }
            _ => None,
        }
    }

    /// Bytes stored either as `Bytes` or as an array of `UInt8`.
    pub fn to_byte_vec(&self) -> Option<Vec<u8>> {
        match self {
            Value::Bytes(b) => Some(b.clone()),
            Value::Array(a) => {
                let mut out = Vec::with_capacity(a.len());
                for v in a {
                    out.push(v.as_i64()? as u8);
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// `{"m_FileID": .., "m_PathID": ..}`
    pub fn pptr(&self) -> Option<(i32, i64)> {
        let map = match self {
            Value::Map(m) => m,
            _ => return None,
        };
        let fid = map.get("m_FileID")?.as_i64()? as i32;
        let pid = map.get("m_PathID")?.as_i64()?;
        Some((fid, pid))
    }

    /// Vector2 / Vector3 `{x, y, ...}` -> (x, y).
    pub fn vec2(&self) -> Option<(f64, f64)> {
        let x = self.get("x")?.as_f64()?;
        let y = self.get("y")?.as_f64()?;
        Some((x, y))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endian {
    Little,
    Big,
}

/// A little cursor over one object's bytes.
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    endian: Endian,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8], endian: Endian) -> Self {
        Self { data, pos: 0, endian }
    }

    #[inline]
    pub fn pos(&self) -> usize {
        self.pos
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.pos + n > self.data.len() {
            bail!("type tree read past end of object ({} + {} > {})", self.pos, n, self.data.len());
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn read_i16(&mut self) -> Result<i16> {
        let b: [u8; 2] = self.take(2)?.try_into().unwrap();
        Ok(match self.endian {
            Endian::Little => i16::from_le_bytes(b),
            Endian::Big => i16::from_be_bytes(b),
        })
    }

    fn read_u16(&mut self) -> Result<u16> {
        Ok(self.read_i16()? as u16)
    }

    fn read_i32(&mut self) -> Result<i32> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(match self.endian {
            Endian::Little => i32::from_le_bytes(b),
            Endian::Big => i32::from_be_bytes(b),
        })
    }

    fn read_u32(&mut self) -> Result<u32> {
        Ok(self.read_i32()? as u32)
    }

    fn read_i64(&mut self) -> Result<i64> {
        let b: [u8; 8] = self.take(8)?.try_into().unwrap();
        Ok(match self.endian {
            Endian::Little => i64::from_le_bytes(b),
            Endian::Big => i64::from_be_bytes(b),
        })
    }

    fn read_u64(&mut self) -> Result<u64> {
        Ok(self.read_i64()? as u64)
    }

    fn read_f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    fn read_f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    fn align4(&mut self) {
        let rem = self.pos % 4;
        if rem != 0 {
            self.pos += 4 - rem;
        }
        if self.pos > self.data.len() {
            self.pos = self.data.len();
        }
    }

    fn read_bytes(&mut self, n: usize) -> Result<Vec<u8>> {
        Ok(self.take(n)?.to_vec())
    }

    /// Unity aligned string: int32 length, bytes, then 4-byte alignment.
    fn read_aligned_string(&mut self) -> Result<String> {
        let len = self.read_i32()?;
        let remaining = self.data.len().saturating_sub(self.pos);
        if len > 0 && (len as usize) <= remaining {
            let bytes = self.take(len as usize)?;
            let s = String::from_utf8_lossy(bytes).into_owned();
            self.align4();
            Ok(s)
        } else {
            Ok(String::new())
        }
    }

    fn read_byte_array(&mut self) -> Result<Vec<u8>> {
        let len = self.read_i32()?;
        if len < 0 {
            // UnityPy's read_byte_array would raise here; guard against corrupt input.
            bail!("negative byte array length");
        }
        let remaining = self.data.len().saturating_sub(self.pos);
        if (len as usize) > remaining {
            // Tolerate truncated tail: read what is available.
            let b = self.read_bytes(remaining)?;
            return Ok(b);
        }
        self.read_bytes(len as usize)
    }
}

#[inline]
fn is_aligned(node: &TypeTreeNode) -> bool {
    node.m_MetaFlag.unwrap_or(0) & 0x4000 != 0
}

/// Read the object described by `root` from `data` (object bytes only).
pub fn read_typetree(root: &TypeTreeNode, data: &[u8], endian: Endian) -> Result<Value> {
    let mut reader = Reader::new(data, endian);
    let mut has_registry = false;
    let v = read_value(root, &mut reader, &mut has_registry)?;
    Ok(v)
}

/// Read only the top-level fields we need, but still walk everything so the
/// stream stays consistent. (The generic version is cheap enough; this exists
/// for clarity when debugging.)
fn read_value(node: &TypeTreeNode, r: &mut Reader, has_registry: &mut bool) -> Result<Value> {
    let align = is_aligned(node);
    let ty = node.m_Type.as_str();
    let value = match ty {
        "bool" => Value::Bool(r.read_u8()? != 0),
        "SInt8" => Value::Int(r.read_u8()? as i8 as i64),
        "UInt8" | "char" => Value::Int(r.read_u8()? as i64),
        "SInt16" | "short" => Value::Int(r.read_i16()? as i64),
        "UInt16" | "unsigned short" => Value::Int(r.read_u16()? as i64),
        "int" | "SInt32" => Value::Int(r.read_i32()? as i64),
        "unsigned int" | "UInt32" | "Type*" => Value::UInt(r.read_u32()? as u64),
        "long long" | "SInt64" => Value::Int(r.read_i64()?),
        "unsigned long long" | "UInt64" | "FileSize" => Value::UInt(r.read_u64()?),
        "float" => Value::Float(r.read_f32()? as f64),
        "double" => Value::Float(r.read_f64()?),
        "string" => Value::Str(r.read_aligned_string()?),
        "TypelessData" => Value::Bytes(r.read_byte_array()?),
        "pair" => {
            let mut map = BTreeMap::new();
            if let Some(first) = node.children.first() {
                map.insert("first".to_string(), read_value(first, r, has_registry)?);
            }
            if let Some(second) = node.children.get(1) {
                map.insert("second".to_string(), read_value(second, r, has_registry)?);
            }
            Value::Map(map)
        }
        "ReferencedObject" => {
            // Rarely used by the classes we read; parse children sequentially so
            // the stream stays in sync, ignoring registry lookups.
            let mut map = BTreeMap::new();
            for child in &node.children {
                let v = read_value(child, r, has_registry)?;
                map.insert(child.m_Name.clone(), v);
            }
            Value::Map(map)
        }
        _ => {
            if let Some(first_child) = node.children.first() {
                if first_child.m_Type == "Array" {
                    read_array(node, first_child, r, has_registry)?
                } else if ty.starts_with("PPtr<") {
                    let mut map = BTreeMap::new();
                    for child in &node.children {
                        map.insert(child.m_Name.clone(), read_value(child, r, has_registry)?);
                    }
                    Value::Map(map)
                } else {
                    read_class(node, r, has_registry)?
                }
            } else {
                // Unknown primitive-with-no-children: cannot consume bytes.
                Value::Null
            }
        }
    };
    if align {
        r.align4();
    }
    Ok(value)
}

fn read_array(
    container: &TypeTreeNode,
    array_node: &TypeTreeNode,
    r: &mut Reader,
    has_registry: &mut bool,
) -> Result<Value> {
    let mut align = is_aligned(array_node);
    let size = r.read_i32()?;
    if size < 0 {
        bail!("negative array length in type tree");
    }
    let size = size as usize;
    let subtype = match array_node.children.get(1) {
        Some(s) => s,
        None => {
            // Array node without an element type: nothing to read.
            if align {
                r.align4();
            }
            return Ok(Value::Array(Vec::new()));
        }
    };
    if is_aligned(subtype) {
        align = true;
    }
    let _ = container;
    let value = read_array_elements(subtype, size, r, has_registry)?;
    if align {
        r.align4();
    }
    Ok(value)
}

fn read_array_elements(
    subtype: &TypeTreeNode,
    size: usize,
    r: &mut Reader,
    has_registry: &mut bool,
) -> Result<Value> {
    let ty = subtype.m_Type.as_str();
    // Fast paths for primitive arrays.
    match ty {
        "UInt8" | "char" | "SInt8" => {
            if ty == "SInt8" {
                let mut out = Vec::with_capacity(size);
                for _ in 0..size {
                    out.push(Value::Int(r.read_u8()? as i8 as i64));
                }
                return Ok(Value::Array(out));
            }
            let b = r.take(size)?;
            return Ok(Value::Bytes(b.to_vec()));
        }
        _ => {}
    }
    let mut out = Vec::with_capacity(size.min(1_000_000));
    for _ in 0..size {
        out.push(read_value(subtype, r, has_registry)?);
    }
    Ok(Value::Array(out))
}

fn read_class(
    node: &TypeTreeNode,
    r: &mut Reader,
    has_registry: &mut bool,
) -> Result<Value> {
    let mut map = BTreeMap::new();
    for child in &node.children {
        if child.m_Type == "ManagedReferencesRegistry" {
            if *has_registry {
                continue;
            }
            *has_registry = true;
        }
        let v = read_value(child, r, has_registry)?;
        map.insert(child.m_Name.clone(), v);
    }
    Ok(Value::Map(map))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(ty: &str, name: &str, meta: i32, children: Vec<TypeTreeNode>) -> TypeTreeNode {
        TypeTreeNode {
            m_Type: ty.into(),
            m_Name: name.into(),
            m_Version: 0,
            m_TypeFlags: 0,
            m_ByteSize: -1,
            m_MetaFlag: Some(meta),
            m_RefTypeHash: None,
            m_VariableCount: None,
            children,
        }
    }

    #[test]
    fn reads_scalars_string_and_pptr() {
        // struct { int a; float b; string s; PPtr<Object> p; }
        let root = node(
            "Test",
            "Base",
            0,
            vec![
                node("int", "a", 0, vec![]),
                node("float", "b", 0, vec![]),
                node("string", "s", 0x4000, vec![]),
                node(
                    "PPtr<Object>",
                    "p",
                    0,
                    vec![
                        node("int", "m_FileID", 0, vec![]),
                        node("SInt64", "m_PathID", 0, vec![]),
                    ],
                ),
            ],
        );
        let mut data = Vec::new();
        data.extend_from_slice(&7i32.to_le_bytes());
        data.extend_from_slice(&1.5f32.to_le_bytes());
        data.extend_from_slice(&3i32.to_le_bytes());
        data.extend_from_slice(b"abc");
        data.push(0);
        data.extend_from_slice(&2i32.to_le_bytes());
        data.extend_from_slice(&12345i64.to_le_bytes());
        let v = read_typetree(&root, &data, Endian::Little).unwrap();
        assert_eq!(v.get("a").unwrap().as_i64(), Some(7));
        assert_eq!(v.get("b").unwrap().as_f64(), Some(1.5));
        assert_eq!(v.get("s").unwrap().as_str(), Some("abc"));
        assert_eq!(v.get("p").unwrap().pptr(), Some((2, 12345)));
    }

    #[test]
    fn reads_array_of_ints_and_strings() {
        let arr_i = node(
            "vector",
            "ints",
            0,
            vec![node(
                "Array",
                "Array",
                0x4000,
                vec![
                    node("int", "size", 0, vec![]),
                    node("int", "data", 0, vec![]),
                ],
            )],
        );
        let arr_s = node(
            "vector",
            "names",
            0,
            vec![node(
                "Array",
                "Array",
                0x4000,
                vec![
                    node("int", "size", 0, vec![]),
                    node("string", "data", 0x4000, vec![]),
                ],
            )],
        );
        let root = node("Test", "Base", 0, vec![arr_i, arr_s]);
        let mut data = Vec::new();
        data.extend_from_slice(&2i32.to_le_bytes());
        data.extend_from_slice(&10i32.to_le_bytes());
        data.extend_from_slice(&20i32.to_le_bytes());
        data.extend_from_slice(&2i32.to_le_bytes());
        data.extend_from_slice(&1i32.to_le_bytes());
        data.extend_from_slice(b"x\0\0\0");
        data.extend_from_slice(&2i32.to_le_bytes());
        data.extend_from_slice(b"hi\0\0");
        let v = read_typetree(&root, &data, Endian::Little).unwrap();
        let ints: Vec<i64> = v
            .get("ints")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_i64().unwrap())
            .collect();
        assert_eq!(ints, vec![10, 20]);
        let names: Vec<&str> = v
            .get("names")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["x", "hi"]);
    }
}
