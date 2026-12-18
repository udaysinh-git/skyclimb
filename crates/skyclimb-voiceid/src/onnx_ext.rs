//! Moves the large weights of an ONNX model into an external `.weights` file. A copy of
//! skyclimb-voice's `onnx_ext.rs` (that crate is a binary, so it cannot be depended on).
//!
//! sherpa-onnx hands ONNX Runtime each model as a byte buffer, and ONNX Runtime then copies every
//! weight into its own private memory. Weights stored as external data are instead mapped from
//! the file, so they no longer count as private memory and the OS can share or drop the pages.
//! For the Kroko encoder (61 MB of int8 weights) private memory while listening falls from about
//! 130 MB to about 66 MB (with weight pre-packing off, which would copy them again).
//!
//! Only the protobuf fields involved are touched: `ModelProto.graph` (7),
//! `GraphProto.initializer` (5) and, inside each tensor, `raw_data` (9) or packed `float_data` (4)
//! becomes `external_data` (13) entries plus `data_location` (14) = EXTERNAL. Everything else is
//! copied byte for byte.

use std::path::Path;

const MODEL_GRAPH: u64 = 7;
const GRAPH_INITIALIZER: u64 = 5;
const TENSOR_RAW_DATA: u64 = 9;
/// Packed `float_data` has the same little-endian layout as `raw_data` for FLOAT tensors.
const TENSOR_FLOAT_DATA: u64 = 4;
const TENSOR_EXTERNAL_DATA: u64 = 13;
const TENSOR_DATA_LOCATION: u64 = 14;
/// Tensors smaller than this stay inline.
const MIN_BYTES: usize = 1024;
/// Offsets in the weights file are aligned to this.
const ALIGN: usize = 64;

fn varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *buf.get(*pos).ok_or("truncated varint")?;
        *pos += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err("varint too long".into())
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_bytes(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    put_varint(out, field << 3 | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

struct Field<'a> {
    number: u64,
    wire: u8,
    /// The whole field, tag included.
    raw: &'a [u8],
    /// Payload of a length-delimited field.
    payload: &'a [u8],
}

/// Splits a message into its top-level fields.
fn fields(buf: &[u8]) -> Result<Vec<Field<'_>>, String> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let start = pos;
        let tag = varint(buf, &mut pos)?;
        let wire = (tag & 7) as u8;
        let mut payload: &[u8] = &[];
        match wire {
            0 => {
                varint(buf, &mut pos)?;
            }
            1 => pos += 8,
            2 => {
                let len = varint(buf, &mut pos)? as usize;
                let end = pos.checked_add(len).filter(|&e| e <= buf.len()).ok_or("field runs past the end")?;
                payload = &buf[pos..end];
                pos = end;
            }
            5 => pos += 4,
            w => return Err(format!("unsupported wire type {w}")),
        }
        if pos > buf.len() {
            return Err("field runs past the end".into());
        }
        out.push(Field {
            number: tag >> 3,
            wire,
            raw: &buf[start..pos],
            payload,
        });
    }
    Ok(out)
}

fn rewrite_tensor(t: &[u8], location: &str, weights: &mut Vec<u8>) -> Result<Vec<u8>, String> {
    let fs = fields(t)?;
    let raw = fs
        .iter()
        .find(|f| (f.number == TENSOR_RAW_DATA || f.number == TENSOR_FLOAT_DATA) && f.wire == 2);
    let already = fs.iter().any(|f| f.number == TENSOR_DATA_LOCATION);
    let Some(raw) = raw.filter(|r| r.payload.len() >= MIN_BYTES && !already) else {
        return Ok(t.to_vec());
    };
    while !weights.len().is_multiple_of(ALIGN) {
        weights.push(0);
    }
    let offset = weights.len();
    weights.extend_from_slice(raw.payload);
    let mut out = Vec::with_capacity(t.len().min(4096));
    for f in fs.iter().filter(|f| f.number != raw.number) {
        out.extend_from_slice(f.raw);
    }
    for (k, v) in [
        ("location", location.to_string()),
        ("offset", offset.to_string()),
        ("length", raw.payload.len().to_string()),
    ] {
        let mut entry = Vec::new();
        put_bytes(&mut entry, 1, k.as_bytes());
        put_bytes(&mut entry, 2, v.as_bytes());
        put_bytes(&mut out, TENSOR_EXTERNAL_DATA, &entry);
    }
    put_varint(&mut out, TENSOR_DATA_LOCATION << 3);
    put_varint(&mut out, 1);
    Ok(out)
}

/// Returns the rewritten model and the weights file contents. `location` is the weights file
/// name as written into the model (relative to the model's folder).
pub fn externalize(model: &[u8], location: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut weights = Vec::new();
    let mut out = Vec::with_capacity(model.len() / 8);
    for f in fields(model)? {
        if f.number == MODEL_GRAPH && f.wire == 2 {
            let mut graph = Vec::with_capacity(f.payload.len() / 8);
            for g in fields(f.payload)? {
                if g.number == GRAPH_INITIALIZER && g.wire == 2 {
                    put_bytes(&mut graph, GRAPH_INITIALIZER, &rewrite_tensor(g.payload, location, &mut weights)?);
                } else {
                    graph.extend_from_slice(g.raw);
                }
            }
            put_bytes(&mut out, MODEL_GRAPH, &graph);
        } else {
            out.extend_from_slice(f.raw);
        }
    }
    Ok((out, weights))
}

/// Rewrites `path` in place, writing its weights next to it as `<stem>.weights`. Returns the
/// number of weight bytes moved out.
pub fn externalize_file(path: &Path) -> Result<usize, String> {
    let model = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).ok_or("bad model file name")?;
    let location = format!("{stem}.weights");
    let (small, weights) = externalize(&model, &location).map_err(|e| format!("{}: {e}", path.display()))?;
    drop(model);
    let wpath = path.with_file_name(&location);
    let tmp_w = wpath.with_extension("weights.part");
    let tmp_m = path.with_extension("onnx.part");
    std::fs::write(&tmp_w, &weights).map_err(|e| format!("{}: {e}", tmp_w.display()))?;
    std::fs::write(&tmp_m, &small).map_err(|e| format!("{}: {e}", tmp_m.display()))?;
    std::fs::rename(&tmp_w, &wpath).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp_m, path).map_err(|e| e.to_string())?;
    Ok(weights.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tensor(name: &str, raw: &[u8]) -> Vec<u8> {
        let mut t = Vec::new();
        put_varint(&mut t, 1 << 3); // dims
        put_varint(&mut t, raw.len() as u64);
        put_varint(&mut t, 2 << 3); // data_type INT8
        put_varint(&mut t, 3);
        put_bytes(&mut t, 8, name.as_bytes());
        put_bytes(&mut t, TENSOR_RAW_DATA, raw);
        t
    }

    #[test]
    fn moves_big_tensors_and_keeps_the_rest() {
        let big: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
        let small = vec![7u8; 10];
        let mut graph = Vec::new();
        put_bytes(&mut graph, 1, b"node-bytes");
        put_bytes(&mut graph, GRAPH_INITIALIZER, &tensor("w", &big));
        put_bytes(&mut graph, GRAPH_INITIALIZER, &tensor("b", &small));
        let mut model = Vec::new();
        put_varint(&mut model, 1 << 3); // ir_version
        put_varint(&mut model, 8);
        put_bytes(&mut model, MODEL_GRAPH, &graph);
        put_bytes(&mut model, 14, b"metadata");

        let (out, weights) = externalize(&model, "m.weights").unwrap();
        assert_eq!(weights, big);
        let top = fields(&out).unwrap();
        assert_eq!(top.len(), 3);
        assert_eq!(top[2].raw, &model[model.len() - 10..]);
        let g = fields(top[1].payload).unwrap();
        assert_eq!(g[0].payload, b"node-bytes");
        let w = fields(g[1].payload).unwrap();
        assert!(w.iter().all(|f| f.number != TENSOR_RAW_DATA));
        let ext: Vec<(String, String)> = w
            .iter()
            .filter(|f| f.number == TENSOR_EXTERNAL_DATA)
            .map(|f| {
                let kv = fields(f.payload).unwrap();
                (
                    String::from_utf8(kv[0].payload.to_vec()).unwrap(),
                    String::from_utf8(kv[1].payload.to_vec()).unwrap(),
                )
            })
            .collect();
        assert_eq!(
            ext,
            vec![
                ("location".into(), "m.weights".into()),
                ("offset".into(), "0".into()),
                ("length".into(), "3000".into())
            ]
        );
        // The small tensor is untouched.
        assert_eq!(g[2].payload, tensor("b", &small).as_slice());
    }
}
