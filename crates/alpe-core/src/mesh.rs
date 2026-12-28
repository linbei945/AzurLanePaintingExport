//! Mesh decoding, a port of UnityPy's `MeshHandler` (only what the exporter
//! needs: vertex positions, UV0 and triangles).

use crate::bundle::BundleEnv;
use crate::texture::half_to_f32;
use crate::typetree::Value;
use anyhow::{anyhow, bail, Result};

#[derive(Clone, Debug, Default)]
pub struct MeshData {
    pub vertices: Vec<[f64; 3]>,
    pub uvs: Vec<[f64; 2]>,
    /// Flattened triangles, in the same order as UnityPy's
    /// `for group in handler.get_triangles(): tris.extend(group)`.
    pub triangles: Vec<[usize; 3]>,
}

#[derive(Clone, Copy, Debug, Default)]
struct ChannelInfo {
    dimension: i64,
    format: i64,
    offset: i64,
    stream: i64,
}

#[derive(Clone, Copy, Debug, Default)]
struct StreamInfo {
    channel_mask: u32,
    offset: usize,
    stride: usize,
}

fn val_i64(v: Option<&Value>, default: i64) -> i64 {
    v.and_then(|x| x.as_i64()).unwrap_or(default)
}

fn vec3(v: &Value) -> Option<[f64; 3]> {
    Some([
        v.get("x")?.as_f64()?,
        v.get("y")?.as_f64()?,
        v.get("z").and_then(|z| z.as_f64()).unwrap_or(0.0),
    ])
}

fn vec2(v: &Value) -> Option<[f64; 2]> {
    Some([v.get("x")?.as_f64()?, v.get("y")?.as_f64()?])
}

fn read_vec3_array(v: &Value) -> Vec<[f64; 3]> {
    v.as_array()
        .map(|a| a.iter().filter_map(vec3).collect())
        .unwrap_or_default()
}

fn read_vec2_array(v: &Value) -> Vec<[f64; 2]> {
    v.as_array()
        .map(|a| a.iter().filter_map(vec2).collect())
        .unwrap_or_default()
}

fn parse_channels(vdata: &Value) -> Vec<ChannelInfo> {
    let mut out = Vec::new();
    if let Some(arr) = vdata.get("m_Channels").and_then(|v| v.as_array()) {
        for c in arr {
            out.push(ChannelInfo {
                dimension: val_i64(c.get("dimension"), 0),
                format: val_i64(c.get("format"), 0),
                offset: val_i64(c.get("offset"), 0),
                stream: val_i64(c.get("stream"), 0),
            });
        }
    }
    out
}

fn parse_stream(v: &Value) -> StreamInfo {
    StreamInfo {
        channel_mask: val_i64(v.get("channelMask"), 0) as u32,
        offset: val_i64(v.get("offset"), 0).max(0) as usize,
        stride: val_i64(v.get("stride"), 0).max(0) as usize,
    }
}

fn parse_streams(vdata: &Value) -> Vec<StreamInfo> {
    let mut out = Vec::new();
    if let Some(arr) = vdata.get("m_Streams").and_then(|v| v.as_array()) {
        for s in arr {
            out.push(parse_stream(s));
        }
    }
    out
}

/// Component byte size of a vertex channel format (UnityPy
/// `VERTEX_*_STRUCT_TYPE_MAP`).
fn component_size(format: i64, major: u16) -> usize {
    if major < 2017 {
        match format {
            0 => 4,       // float
            1 => 2,       // half
            2 | 3 => 1,   // color / byte
            4 => 4,       // uint32
            _ => 4,
        }
    } else if major < 2019 {
        match format {
            0 => 4,        // float
            1 => 2,        // half
            2 | 3 => 1,    // color / unorm8
            4 => 1,        // snorm8
            5 | 6 => 2,    // unorm16 / snorm16
            7 | 8 => 1,    // uint8 / sint8
            9 | 10 => 2,   // uint16 / sint16
            11 | 12 => 4,  // uint32 / sint32
            _ => 4,
        }
    } else {
        match format {
            0 => 4,        // float
            1 => 2,        // half
            2 | 3 => 1,    // unorm8 / snorm8
            4 | 5 => 2,    // unorm16 / snorm16
            6 | 7 => 1,    // uint8 / sint8
            8 | 9 => 2,    // uint16 / sint16
            10 | 11 => 4,  // uint32 / sint32
            _ => 4,
        }
    }
}

fn decode_component(bytes: &[u8], format: i64, major: u16) -> f64 {
    if bytes.len() < 1 {
        return 0.0;
    }
    // Classify the storage kind by (major, format).
    #[derive(Clone, Copy)]
    enum Kind {
        F32,
        F16,
        U8,
        I8,
        U16,
        I16,
        U32,
        I32,
    }
    let kind = if major < 2017 {
        match format {
            0 => Kind::F32,
            1 => Kind::F16,
            2 | 3 => Kind::U8,
            4 => Kind::U32,
            _ => Kind::F32,
        }
    } else if major < 2019 {
        match format {
            0 => Kind::F32,
            1 => Kind::F16,
            2 | 3 => Kind::U8,
            4 => Kind::I8,
            5 => Kind::U16,
            6 => Kind::I16,
            7 => Kind::U8,
            8 => Kind::I8,
            9 => Kind::U16,
            10 => Kind::I16,
            11 => Kind::U32,
            12 => Kind::I32,
            _ => Kind::F32,
        }
    } else {
        match format {
            0 => Kind::F32,
            1 => Kind::F16,
            2 => Kind::U8,
            3 => Kind::I8,
            4 => Kind::U16,
            5 => Kind::I16,
            6 => Kind::U8,
            7 => Kind::I8,
            8 => Kind::U16,
            9 => Kind::I16,
            10 => Kind::U32,
            11 => Kind::I32,
            _ => Kind::F32,
        }
    };
    match kind {
        Kind::F32 => {
            if bytes.len() >= 4 {
                f32::from_le_bytes(bytes[0..4].try_into().unwrap()) as f64
            } else {
                0.0
            }
        }
        Kind::F16 => {
            if bytes.len() >= 2 {
                half_to_f32(u16::from_le_bytes([bytes[0], bytes[1]])) as f64
            } else {
                0.0
            }
        }
        Kind::U8 => bytes[0] as f64,
        Kind::I8 => bytes[0] as i8 as f64,
        Kind::U16 => {
            if bytes.len() >= 2 {
                u16::from_le_bytes([bytes[0], bytes[1]]) as f64
            } else {
                0.0
            }
        }
        Kind::I16 => {
            if bytes.len() >= 2 {
                i16::from_le_bytes([bytes[0], bytes[1]]) as f64
            } else {
                0.0
            }
        }
        Kind::U32 => {
            if bytes.len() >= 4 {
                u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as f64
            } else {
                0.0
            }
        }
        Kind::I32 => {
            if bytes.len() >= 4 {
                i32::from_le_bytes(bytes[0..4].try_into().unwrap()) as f64
            } else {
                0.0
            }
        }
    }
}

/// Read the stream bytes referenced by `m_StreamData` (inline or in a bundle
/// resource stream).
fn read_stream_data(env: &BundleEnv, sf_idx: usize, stream: &Value) -> Option<Vec<u8>> {
    let path = stream.get("path").and_then(|v| v.as_str()).unwrap_or("");
    if path.is_empty() {
        return None;
    }
    let offset = val_i64(stream.get("offset"), 0).max(0) as usize;
    let size = val_i64(stream.get("size"), 0).max(0) as usize;
    let base = path.rsplit('/').next().unwrap_or(path);
    let bundle = &env.bundles[env.sfs.get(sf_idx)?.bundle_idx];
    let bytes = bundle
        .streams
        .get(base)
        .or_else(|| {
            bundle
                .streams
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(base))
                .map(|(_, v)| v)
        })?;
    let end = offset.saturating_add(size).min(bytes.len());
    if offset > bytes.len() {
        return None;
    }
    Some(bytes[offset..end].to_vec())
}

struct Packed {
    data: Vec<u8>,
    num_items: usize,
    bit_size: u32,
    start: f64,
    range: f64,
}

fn read_packed(v: &Value) -> Option<Packed> {
    if v.is_null() {
        return None;
    }
    let data = v.get("m_Data").and_then(|d| d.to_byte_vec()).unwrap_or_default();
    let num_items = val_i64(v.get("m_NumItems"), 0).max(0) as usize;
    let bit_size = val_i64(v.get("m_BitSize"), 0).max(0) as u32;
    Some(Packed {
        data,
        num_items,
        bit_size,
        start: v.get("m_Start").and_then(|x| x.as_f64()).unwrap_or(0.0),
        range: v.get("m_Range").and_then(|x| x.as_f64()).unwrap_or(0.0),
    })
}

fn unpack_ints(packed: &Packed, start: usize, count: usize) -> Vec<u64> {
    if count == 0 {
        return Vec::new();
    }
    let bit_size = packed.bit_size as usize;
    let mut bit_pos = bit_size * start;
    let mut index_pos = bit_pos / 8;
    bit_pos %= 8;
    let mask: u64 = if bit_size == 0 {
        0
    } else if bit_size >= 64 {
        u64::MAX
    } else {
        (1u64 << bit_size) - 1
    };
    let mut out = vec![0u64; count];
    for item in out.iter_mut() {
        let mut bits = 0usize;
        let mut value = 0u64;
        while bits < bit_size {
            let byte = *packed.data.get(index_pos).unwrap_or(&0) as u64;
            value |= (byte >> bit_pos) << bits;
            let num = (bit_size - bits).min(8 - bit_pos);
            bit_pos += num;
            bits += num;
            if bit_pos == 8 {
                index_pos += 1;
                bit_pos = 0;
            }
        }
        *item = value & mask;
    }
    out
}

fn unpack_floats(packed: &Packed, start: usize, count: usize) -> Vec<f64> {
    if count == 0 {
        return Vec::new();
    }
    if packed.bit_size == 0 {
        return vec![packed.start; count];
    }
    let q = unpack_ints(packed, start, count);
    let max = ((1u64 << packed.bit_size.min(63)) - 1) as f64;
    let scale = packed.range / max;
    q.into_iter().map(|x| x as f64 * scale + packed.start).collect()
}

/// Read only what we need from a decoded Mesh type tree value.
///
/// `version` is the serialized file's Unity `(major, minor)` version.
pub fn decode_mesh_value(
    env: &BundleEnv,
    sf_idx: usize,
    mesh: &Value,
    version: (u16, u16),
) -> Result<MeshData> {
    let major = version.0;
    let mut vertices: Vec<[f64; 3]> = Vec::new();
    let mut uvs: Vec<[f64; 2]> = Vec::new();
    let mut index_buffer: Option<Vec<u8>> = None;
    let mut use16 = true;

    // m_Use16BitIndices / m_IndexFormat
    let raw_use16 = mesh.get("m_Use16BitIndices");
    if let Some(v) = raw_use16 {
        if !v.is_null() {
            use16 = v.as_i64().unwrap_or(1) != 0;
        } else if version_gte(version, (2017, 4))
            || (version == (2017, 3) && val_i64(mesh.get("m_MeshCompression"), 0) == 0)
        {
            use16 = val_i64(mesh.get("m_IndexFormat"), 0) == 0;
        }
    } else if version_gte(version, (2017, 4))
        || (version == (2017, 3) && val_i64(mesh.get("m_MeshCompression"), 0) == 0)
    {
        use16 = val_i64(mesh.get("m_IndexFormat"), 0) == 0;
    }

    // copy_from_mesh: legacy inline fields
    if let Some(ib) = mesh.get("m_IndexBuffer").and_then(|v| v.to_byte_vec()) {
        if !ib.is_empty() {
            index_buffer = Some(ib);
        }
    }
    if let Some(v) = mesh.get("m_Vertices") {
        let arr = read_vec3_array(v);
        if !arr.is_empty() {
            vertices = arr;
        }
    }
    if let Some(v) = mesh.get("m_UV") {
        let arr = read_vec2_array(v);
        if !arr.is_empty() {
            uvs = arr;
        }
    } else if let Some(v) = mesh.get("m_UV0") {
        let arr = read_vec2_array(v);
        if !arr.is_empty() {
            uvs = arr;
        }
    }

    let mut vertex_count: usize = 0;
    let mut data_size: Vec<u8> = Vec::new();
    let mut channels: Vec<ChannelInfo> = Vec::new();
    let mut streams: Vec<StreamInfo> = Vec::new();

    if let Some(vd) = mesh.get("m_VertexData") {
        if !vd.is_null() {
            vertex_count = val_i64(vd.get("m_VertexCount"), 0).max(0) as usize;
            channels = parse_channels(vd);
            data_size = vd.get("m_DataSize").and_then(|b| b.to_byte_vec()).unwrap_or_default();
        }
    }

    // Streamed vertex data replaces the inline bytes.
    if let Some(sd) = mesh.get("m_StreamData") {
        if !sd.is_null() {
            let path = sd.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if !path.is_empty() {
                if let Some(bytes) = read_stream_data(env, sf_idx, sd) {
                    data_size = bytes;
                }
            }
        }
    }

    // Streams
    if let Some(vd) = mesh.get("m_VertexData") {
        if !vd.is_null() {
            if major < 4 {
                let mut s = Vec::new();
                for key in ["m_Streams_0_", "m_Streams_1_", "m_Streams_2_", "m_Streams_3_"] {
                    if let Some(v) = vd.get(key) {
                        if !v.is_null() {
                            s.push(parse_stream(v));
                        }
                    }
                }
                streams = s;
            } else if major == 4 {
                streams = parse_streams(vd);
            } else {
                // get_streams(channels, vertex_count)
                let max_stream = channels.iter().map(|c| c.stream).max().unwrap_or(0);
                let stream_count = (1 + max_stream).max(1) as usize;
                let mut offset: usize = 0;
                let mut out = Vec::with_capacity(stream_count);
                for s in 0..stream_count {
                    let mut mask: u32 = 0;
                    let mut stride: usize = 0;
                    for (chn, c) in channels.iter().enumerate() {
                        if c.stream == s as i64 && c.dimension > 0 {
                            if chn < 32 {
                                mask |= 1u32 << chn;
                            }
                            stride += (c.dimension & 0xF) as usize * component_size(c.format, major);
                        }
                    }
                    out.push(StreamInfo {
                        channel_mask: mask,
                        offset,
                        stride,
                    });
                    offset += vertex_count * stride;
                    offset = (offset + 15) & !15usize;
                }
                streams = out;
            }
        }
    }

    // Index buffer bytes -> indices
    let mut indices: Option<Vec<u32>> = None;
    if let Some(ib) = &index_buffer {
        let mut idx = Vec::new();
        if use16 {
            for chunk in ib.chunks_exact(2) {
                idx.push(u16::from_le_bytes([chunk[0], chunk[1]]) as u32);
            }
        } else {
            for chunk in ib.chunks_exact(4) {
                idx.push(u32::from_le_bytes(chunk.try_into().unwrap()));
            }
        }
        indices = Some(idx);
    }

    // read_vertex_data (version >= 3.5)
    if version_gte(version, (3, 5)) && vertex_count != 0 && !data_size.is_empty() && !channels.is_empty()
    {
        // For Unity < 2018 the channels are: 0 vertex, 1 normal, 2 color,
        // 3 uv0, 4 uv1, 5 uv2/tangent, 6 uv3, 7 tangent.
        // For Unity >= 2018: 0 vertex, 1 normal, 2 tangent, 3 color, 4 uv0, ...
        let vert_chn: usize = 0;
        let uv_chn: usize = if major >= 2018 { 4 } else { 3 };
        for (chn, ch) in channels.iter().enumerate() {
            if ch.dimension == 0 {
                continue;
            }
            let stream_idx = ch.stream.max(0) as usize;
            let Some(stream) = streams.get(stream_idx) else {
                continue;
            };
            if chn < 32 && (stream.channel_mask & (1u32 << chn)) == 0 {
                continue;
            }
            let mut format = ch.format;
            let mut dim_raw = ch.dimension;
            if major < 2018 && chn == 2 && format == 2 {
                // color channel: force 4 components
                dim_raw = 4;
                format = 2;
            }
            let dim = (dim_raw & 0xF) as usize;
            if dim == 0 {
                continue;
            }
            let comp_size = component_size(format, major);
            if comp_size == 0 || stream.stride == 0 {
                continue;
            }
            let is_vert = chn == vert_chn;
            let is_uv = chn == uv_chn;
            if !is_vert && !is_uv {
                continue;
            }
            let mut parsed: Vec<[f64; 4]> = Vec::with_capacity(vertex_count);
            for vi in 0..vertex_count {
                let base = stream.offset
                    + vi * stream.stride
                    + ch.offset.max(0) as usize;
                let mut vals = [0.0f64; 4];
                for c in 0..dim.min(4) {
                    let off = base + c * comp_size;
                    if off + comp_size <= data_size.len() {
                        vals[c] = decode_component(&data_size[off..off + comp_size], format, major);
                    }
                }
                parsed.push(vals);
            }
            if is_vert {
                vertices = parsed.iter().map(|v| [v[0], v[1], v[2]]).collect();
            } else if is_uv {
                uvs = parsed.iter().map(|v| [v[0], v[1]]).collect();
            }
        }
    }

    // decompress_compressed_mesh (version >= 2.6)
    if version_gte(version, (2, 6)) {
        if let Some(cm) = mesh.get("m_CompressedMesh") {
            if !cm.is_null() {
                if let Some(pv) = cm.get("m_Vertices").and_then(read_packed) {
                    vertex_count = pv.num_items / 3;
                    if pv.num_items > 0 {
                        let flat = unpack_floats(&pv, 0, pv.num_items);
                        vertices = flat
                            .chunks_exact(3)
                            .map(|c| [c[0], c[1], c[2]])
                            .collect();
                    }
                }
                if let Some(pv) = cm.get("m_UV").and_then(read_packed) {
                    if pv.num_items > 0 {
                        let uv_info = val_i64(cm.get("m_UVInfo"), 0);
                        if uv_info != 0 {
                            let mut uv_src_offset = 0usize;
                            for uv_channel in 0..8usize {
                                let bits = (uv_info >> (uv_channel * 4)) & 0xF;
                                if (bits & 4) != 0 {
                                    let uv_dim = 1 + (bits & 3) as usize;
                                    let floats = unpack_floats(
                                        &pv,
                                        uv_src_offset,
                                        vertex_count * uv_dim,
                                    );
                                    if uv_channel == 0 {
                                        uvs = floats
                                            .chunks_exact(uv_dim)
                                            .map(|c| {
                                                [c[0], if uv_dim > 1 { c[1] } else { 0.0 }]
                                            })
                                            .collect();
                                    }
                                    uv_src_offset += uv_dim * vertex_count;
                                }
                            }
                        } else {
                            let f = unpack_floats(&pv, 0, vertex_count * 2);
                            uvs = f.chunks_exact(2).map(|c| [c[0], c[1]]).collect();
                        }
                    }
                }
                if let Some(pv) = cm.get("m_Triangles").and_then(read_packed) {
                    if pv.num_items > 0 {
                        let ints = unpack_ints(&pv, 0, pv.num_items);
                        indices = Some(ints.into_iter().map(|v| v as u32).collect());
                    }
                }
            }
        }
    }

    // get_triangles
    let mut triangles: Vec<[usize; 3]> = Vec::new();
    let submeshes = mesh
        .get("m_SubMeshes")
        .and_then(|v| v.as_array())
        .map(|a| a.to_vec())
        .unwrap_or_default();
    if let Some(ib) = &indices {
        for sm in &submeshes {
            let first_byte = val_i64(sm.get("firstByte"), 0).max(0) as usize;
            let index_count = val_i64(sm.get("indexCount"), 0).max(0) as usize;
            let mut first_index = first_byte / 2;
            if !use16 {
                first_index /= 2;
            }
            let topology = if let Some(t) = sm.get("topology") {
                t.as_i64().unwrap_or(0)
            } else if val_i64(sm.get("isTriStrip"), 0) != 0 {
                1
            } else {
                0
            };
            match topology {
                0 => {
                    let mut i = first_index;
                    while i + 3 <= first_index + index_count && i + 3 <= ib.len() {
                        triangles.push([ib[i] as usize, ib[i + 1] as usize, ib[i + 2] as usize]);
                        i += 3;
                    }
                }
                1 => {
                    let end = (first_index + index_count).min(ib.len());
                    let mut i = first_index;
                    while i + 3 <= end {
                        let (a, b, c) = (ib[i], ib[i + 1], ib[i + 2]);
                        if a != b && a != c && b != c {
                            if (i - first_index) & 1 != 0 {
                                triangles.push([b as usize, a as usize, c as usize]);
                            } else {
                                triangles.push([a as usize, b as usize, c as usize]);
                            }
                        }
                        i += 1;
                    }
                }
                2 => {
                    let mut i = first_index;
                    while i + 4 <= first_index + index_count && i + 4 <= ib.len() {
                        let (a, b, c, d) = (ib[i], ib[i + 1], ib[i + 2], ib[i + 3]);
                        triangles.push([a as usize, b as usize, c as usize]);
                        triangles.push([a as usize, c as usize, d as usize]);
                        i += 4;
                    }
                }
                other => {
                    bail!("Failed getting triangles. Unsupported submesh topology {other}");
                }
            }
        }
    }
    let _ = anyhow!("");

    Ok(MeshData {
        vertices,
        uvs,
        triangles,
    })
}

#[inline]
fn version_gte(v: (u16, u16), other: (u16, u16)) -> bool {
    v >= other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpack_ints_and_floats() {
        // 4 values of 3 bits: 1,2,3,4 packed LSB-first: 0b100_011_010_001 = 0x08D1 -> bytes D1 08
        let packed = Packed {
            data: vec![0xD1, 0x08],
            num_items: 4,
            bit_size: 3,
            start: 0.0,
            range: 1.0,
        };
        assert_eq!(unpack_ints(&packed, 0, 4), vec![1, 2, 3, 4]);
        let floats = unpack_floats(&packed, 0, 4);
        assert!((floats[0] - 1.0 / 7.0).abs() < 1e-12);
    }
}
