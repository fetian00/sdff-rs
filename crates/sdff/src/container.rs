//! SDFF 容器与 TLV 属性树解析（纯 Rust 实现，零 Python 依赖）。
//!
//! 与 `工具/_shared/sdff/container.py` 保持二进制级一致：
//! - 5 个已知流：DocInfo / PageInfo / Shape / Image / Tag / Text
//! - 流负载 = u32 长度头 + payload（flag==1 为 zlib 流）
//! - 属性树 TLV：0x10 int32 / 0x01 double / 0x08 byte / 0x02 string /
//!   0x05 array / 0x03|0x04 container
//! - 写回时保留原文件头、目录项未知字节、流顺序、对齐填充与尾部未引用数据，
//!   未修改的压缩流直接复用原始压缩字节 → **未改动的文件可逐字节还原**。

use std::collections::HashMap;
use std::io::{Read, Write};

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::gbk::{gbk_decode, gbk_encode};

pub const MAGIC: &[u8; 4] = b"SDFF";
pub const HEADER_SIZE: usize = 0x40;
pub const DIR_ENTRY_SIZE: usize = 0x80;
pub const STREAM_NAMES: [&str; 6] = ["DocInfo", "PageInfo", "Shape", "Image", "Tag", "Text"];

#[derive(Debug, Clone, PartialEq)]
pub struct SdffError(pub String);

impl std::fmt::Display for SdffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for SdffError {}
pub type Result<T> = std::result::Result<T, SdffError>;

#[derive(Debug, Clone, PartialEq)]
pub struct ArrayVal {
    pub flag: u8,
    pub data: Vec<u8>,
}

impl ArrayVal {
    pub fn new(flag: u8, data: Vec<u8>) -> Self {
        Self { flag, data }
    }
    pub fn as_int32(&self) -> Vec<i32> {
        self.data
            .chunks_exact(4)
            .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }
    pub fn as_float32(&self) -> Vec<f32> {
        self.data
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i32),
    Double(f64),
    Byte(u8),
    Str(String),
    Array(ArrayVal),
    /// type 0x03 (Object) 或 0x04 (Array)；保留原始 tag 与字段顺序。
    Container { tag: u8, items: Vec<(String, Value)> },
}

impl Value {
    pub fn container(tag: u8, items: Vec<(String, Value)>) -> Value {
        Value::Container { tag, items }
    }
    pub fn dict(items: Vec<(String, Value)>) -> Value {
        Value::Container { tag: 0x04, items }
    }
    pub fn list(items: Vec<Value>) -> Value {
        let items = items
            .into_iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v))
            .collect();
        Value::Container { tag: 0x04, items }
    }
    pub fn items(&self) -> Option<&[(String, Value)]> {
        match self {
            Value::Container { items, .. } => Some(items),
            _ => None,
        }
    }
    pub fn items_mut(&mut self) -> Option<&mut Vec<(String, Value)>> {
        match self {
            Value::Container { items, .. } => Some(items),
            _ => None,
        }
    }
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.items()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.items_mut()?
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
    /// 已存在则替换，不存在则追加（对齐 Python dict 赋值语义）。
    pub fn set(&mut self, key: &str, value: Value) {
        if let Some(items) = self.items_mut() {
            if let Some(slot) = items.iter_mut().find(|(k, _)| k == key) {
                slot.1 = value;
            } else {
                items.push((key.to_string(), value));
            }
        }
    }
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let items = self.items_mut()?;
        let pos = items.iter().position(|(k, _)| k == key)?;
        Some(items.remove(pos).1)
    }
    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v as i64),
            Value::Byte(v) => Some(*v as i64),
            Value::Double(v) => Some(*v as i64),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(v) => Some(*v as f64),
            Value::Byte(v) => Some(*v as f64),
            Value::Double(v) => Some(*v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&ArrayVal> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn is_number(&self) -> bool {
        matches!(self, Value::Int(_) | Value::Byte(_) | Value::Double(_))
    }
}

#[derive(Debug, Clone)]
pub struct Document {
    pub path: Option<String>,
    /// 流（保持文件目录顺序）
    pub streams: Vec<(String, Value)>,
    pub created_filetime: u64,
    pub guid: [u8; 16],
    raw_header: Option<Vec<u8>>,
    raw_blob_heads: HashMap<String, (Vec<u8>, usize)>,
    /// 原始压缩 payload（用于未修改流逐字节复用）
    raw_payloads: HashMap<String, (u8, Vec<u8>, Vec<u8>)>,
    raw_filetime: Option<u64>,
    raw_trailing: Vec<u8>,
}

impl Document {
    pub fn get_stream(&self, name: &str) -> Option<&Value> {
        self.streams.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }
    pub fn get_stream_mut(&mut self, name: &str) -> Option<&mut Value> {
        self.streams
            .iter_mut()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v)
    }
    pub fn set_stream(&mut self, name: &str, value: Value) {
        if let Some(slot) = self.streams.iter_mut().find(|(n, _)| n == name) {
            slot.1 = value;
        } else {
            self.streams.push((name.to_string(), value));
        }
    }
    pub fn remove_stream(&mut self, name: &str) -> bool {
        if let Some(pos) = self.streams.iter().position(|(n, _)| n == name) {
            self.streams.remove(pos);
            true
        } else {
            false
        }
    }
    pub fn stream_names(&self) -> Vec<String> {
        self.streams.iter().map(|(n, _)| n.clone()).collect()
    }
    pub fn doc_info(&self) -> Option<&Value> {
        self.get_stream("DocInfo")
    }
    pub fn page_info(&self) -> Option<&Value> {
        self.get_stream("PageInfo")
    }
    pub fn tags(&self) -> Option<&Value> {
        self.get_stream("Tag")
    }
    /// 图元列表（引用）
    pub fn shapes_refs(&self) -> Vec<&Value> {
        self.get_stream("Shape")
            .and_then(|s| s.get("lstShape"))
            .and_then(|l| l.items())
            .map(|items| items.iter().map(|(_, v)| v).collect())
            .unwrap_or_default()
    }
    pub fn shapes_mut(&mut self) -> Vec<&mut Value> {
        self.get_stream_mut("Shape")
            .and_then(|s| s.get_mut("lstShape"))
            .and_then(|l| l.items_mut())
            .map(|items| items.iter_mut().map(|(_, v)| v).collect())
            .unwrap_or_default()
    }
    pub fn texts(&self) -> Vec<&Value> {
        self.get_stream("Text")
            .and_then(|s| s.get("texts"))
            .and_then(|l| l.items())
            .map(|items| items.iter().map(|(_, v)| v).collect())
            .unwrap_or_default()
    }
}

/// 解压一个 zlib 流，返回 (解压数据, 实际消费的输入字节数)。
pub fn inflate(data: &[u8]) -> Result<(Vec<u8>, usize)> {
    let mut dec = ZlibDecoder::new(data);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)
        .map_err(|e| SdffError(format!("inflate failed: {e}")))?;
    let consumed = dec.total_in() as usize;
    Ok((out, consumed))
}

pub fn deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(6));
    enc.write_all(data)
        .map_err(|e| SdffError(format!("deflate failed: {e}")))?;
    enc.finish()
        .map_err(|e| SdffError(format!("deflate failed: {e}")))
}

/// 解开容器与 zlib，返回 `{流名: 解压后的字节}`（保持目录顺序）。
pub fn read_raw_streams(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    if data.len() < HEADER_SIZE + 4 || &data[0..4] != MAGIC {
        return Err(SdffError(format!(
            "bad magic {:?}, expected {:?}",
            &data[..data.len().min(4)],
            MAGIC
        )));
    }
    let count = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = HEADER_SIZE + i * DIR_ENTRY_SIZE;
        if base + DIR_ENTRY_SIZE > data.len() {
            return Err(SdffError(format!("truncated directory entry {i}")));
        }
        let name = dir_entry_name(&data[base..base + 0x40]);
        let offset = u64::from_le_bytes(data[base + 0x50..base + 0x58].try_into().unwrap()) as usize;
        let flag = u64::from_le_bytes(data[base + 0x58..base + 0x60].try_into().unwrap());
        let usize_ = u64::from_le_bytes(data[base + 0x60..base + 0x68].try_into().unwrap()) as usize;
        if offset + 4 > data.len() {
            return Err(SdffError(format!("stream {name:?} offset {offset} out of range")));
        }
        let raw = if flag == 1 {
            inflate(&data[offset + 4..])?.0
        } else {
            let end = (offset + 4 + usize_).min(data.len());
            data[offset + 4..end].to_vec()
        };
        if raw.len() != usize_ {
            return Err(SdffError(format!(
                "stream {name:?}: got {} bytes, header says {usize_}",
                raw.len()
            )));
        }
        out.push((name, raw));
    }
    Ok(out)
}

fn dir_entry_name(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let s = String::from_utf16_lossy(&units);
    s.trim_end_matches('\0').to_string()
}

fn parse_records(buf: &[u8], mut pos: usize, end: usize) -> Result<Vec<(String, u8, Value)>> {
    let mut items: Vec<(String, u8, Value)> = Vec::new();
    while pos < end {
        let tag = buf[pos];
        if tag == 0 {
            pos += 1;
            continue;
        }
        pos += 1;
        let stop = buf[pos..end]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| SdffError(format!("unterminated field name at {pos}")))?
            + pos;
        let name = gbk_decode(&buf[pos..stop]);
        pos = stop + 1;
        let value = match tag {
            0x10 => {
                if pos + 4 > end {
                    return Err(SdffError(format!("truncated int32 {name:?}")));
                }
                let v = i32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                pos += 4;
                Value::Int(v)
            }
            0x01 => {
                if pos + 8 > end {
                    return Err(SdffError(format!("truncated double {name:?}")));
                }
                let v = f64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap());
                pos += 8;
                Value::Double(v)
            }
            0x08 => {
                if pos + 1 > end {
                    return Err(SdffError(format!("truncated byte {name:?}")));
                }
                let v = buf[pos];
                pos += 1;
                Value::Byte(v)
            }
            0x02 => {
                if pos + 4 > end {
                    return Err(SdffError(format!("truncated string len {name:?}")));
                }
                let size = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4;
                if pos + size > end {
                    return Err(SdffError(format!("truncated string {name:?}")));
                }
                let raw = &buf[pos..pos + size];
                let cut = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                pos += size;
                Value::Str(gbk_decode(&raw[..cut]))
            }
            0x05 => {
                if pos + 4 > end {
                    return Err(SdffError(format!("truncated blob len {name:?}")));
                }
                let size = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4;
                if pos + 1 + size > end {
                    return Err(SdffError(format!("truncated blob {name:?}")));
                }
                let flag = buf[pos];
                let data = buf[pos + 1..pos + 1 + size].to_vec();
                pos += 1 + size;
                Value::Array(ArrayVal { flag, data })
            }
            0x03 | 0x04 => {
                if pos + 4 > end {
                    return Err(SdffError(format!("truncated container len {name:?}")));
                }
                let size = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
                let body_end = pos + size;
                if body_end > end || size < 5 {
                    return Err(SdffError(format!("container {name:?} overruns stream")));
                }
                let sub = parse_records(buf, pos + 4, body_end - 1)?;
                let items: Vec<(String, Value)> =
                    sub.into_iter().map(|(n, _, v)| (n, v)).collect();
                pos = body_end;
                Value::Container { tag, items }
            }
            other => {
                return Err(SdffError(format!(
                    "unknown type 0x{other:02x} for field {name:?} at offset {pos}"
                )))
            }
        };
        items.push((name, tag, value));
    }
    Ok(collapse(items))
}

/// 同名键折叠（对齐 Python dict 语义：保留首次出现的位置，值取最后一个）
fn collapse(recs: Vec<(String, u8, Value)>) -> Vec<(String, u8, Value)> {
    let mut out: Vec<(String, u8, Value)> = Vec::with_capacity(recs.len());
    for (name, tag, value) in recs {
        if let Some(slot) = out.iter_mut().find(|(n, _, _)| *n == name) {
            slot.1 = tag;
            slot.2 = value;
        } else {
            out.push((name, tag, value));
        }
    }
    out
}

pub fn parse_stream(raw: &[u8]) -> Result<Value> {
    if raw.len() < 5 {
        return Err(SdffError(format!("stream too short: {}", raw.len())));
    }
    let total = u32::from_le_bytes(raw[0..4].try_into().unwrap()) as usize;
    let end = total.min(raw.len()).saturating_sub(1);
    if end < 4 {
        return Err(SdffError(format!("stream total length invalid: {total}")));
    }
    let recs = parse_records(raw, 4, end)?;
    let tag = recs.first().map(|r| r.1).unwrap_or(0x04);
    let items: Vec<(String, Value)> = recs.into_iter().map(|(n, _, v)| (n, v)).collect();
    Ok(Value::Container { tag, items })
}

/// 从字节解析一个 `.pic` / `.template`。
pub fn loads(data: &[u8], path: Option<&str>) -> Result<Document> {
    if data.len() < HEADER_SIZE || &data[0..4] != MAGIC {
        return Err(SdffError(format!("bad magic {:?}, expected {:?}", &data[..data.len().min(4)], MAGIC)));
    }
    let count = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
    if HEADER_SIZE + count * DIR_ENTRY_SIZE > data.len() {
        return Err(SdffError("truncated directory".into()));
    }
    let filetime = u64::from_le_bytes(data[0x10..0x18].try_into().unwrap());
    let mut guid = [0u8; 16];
    guid.copy_from_slice(&data[0x18..0x28]);
    let raw_header = data[..HEADER_SIZE + count * DIR_ENTRY_SIZE].to_vec();

    let mut raw_blob_heads: HashMap<String, (Vec<u8>, usize)> = HashMap::new();
    let mut entries: Vec<(String, usize, u64, usize)> = Vec::with_capacity(count);
    for i in 0..count {
        let base = HEADER_SIZE + i * DIR_ENTRY_SIZE;
        let nm = dir_entry_name(&data[base..base + 0x40]);
        let off = u64::from_le_bytes(data[base + 0x50..base + 0x58].try_into().unwrap()) as usize;
        let flag = u64::from_le_bytes(data[base + 0x58..base + 0x60].try_into().unwrap());
        let usize_ = u64::from_le_bytes(data[base + 0x60..base + 0x68].try_into().unwrap()) as usize;
        let nxt = if i + 1 < count {
            u64::from_le_bytes(
                data[HEADER_SIZE + (i + 1) * DIR_ENTRY_SIZE + 0x50
                    ..HEADER_SIZE + (i + 1) * DIR_ENTRY_SIZE + 0x58]
                    .try_into()
                    .unwrap(),
            ) as usize
        } else {
            data.len()
        };
        if !nm.is_empty() {
            let head = if off + 4 <= data.len() {
                data[off..off + 4].to_vec()
            } else {
                vec![0; 4]
            };
            let payload_len = nxt.saturating_sub(off + 4);
            raw_blob_heads.insert(nm.clone(), (head, payload_len));
        }
        entries.push((nm, off, flag, usize_));
    }

    let raw_streams = read_raw_streams(data)?;
    let mut streams = Vec::new();
    let mut raw_payloads: HashMap<String, (u8, Vec<u8>, Vec<u8>)> = HashMap::new();
    for (name, raw) in raw_streams.into_iter() {
        let value = parse_stream(&raw)?;
        streams.push((name.clone(), value));
        // 记录原始压缩字节（用于未改动流逐字节复用）
        if let Some((_, off_ref, flag_ref, _)) = entries.iter().find(|(n, _, _, _)| *n == name) {
            let off = *off_ref;
            let flag = *flag_ref;
            let stored_len = if off + 4 <= data.len() {
                u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize
            } else {
                0
            };
            let payload = if off + 4 <= data.len() {
                data[off + 4..(off + 4 + stored_len).min(data.len())].to_vec()
            } else {
                Vec::new()
            };
            raw_payloads.insert(name, (flag as u8, payload, raw));
        }
    }

    // 尾部未引用数据
    let mut covered_end = 0usize;
    for (_, off, flag, usize_) in &entries {
        let end = if *flag == 1 && off + 4 <= data.len() {
            let (_d, consumed) = inflate(&data[off + 4..])?;
            off + 4 + consumed
        } else {
            off + 4 + usize_
        };
        covered_end = covered_end.max(end);
    }
    let raw_trailing = if covered_end < data.len() {
        data[covered_end..].to_vec()
    } else {
        Vec::new()
    };

    Ok(Document {
        path: path.map(|s| s.to_string()),
        streams,
        created_filetime: filetime,
        guid,
        raw_header: Some(raw_header),
        raw_blob_heads,
        raw_payloads,
        raw_filetime: Some(filetime),
        raw_trailing,
    })
}

pub fn load<P: AsRef<std::path::Path>>(path: P) -> Result<Document> {
    let p = path.as_ref();
    let data = std::fs::read(p).map_err(|e| SdffError(format!("{}: {e}", p.display())))?;
    loads(&data, Some(&p.to_string_lossy()))
}

// =========================== 写入方向 ===========================

fn serialize_value(name: &str, value: &Value) -> Result<Vec<u8>> {
    let mut name_bytes = gbk_encode(name);
    name_bytes.push(0);
    let mut out = Vec::new();
    match value {
        Value::Byte(b) => {
            out.push(0x08);
            out.extend_from_slice(&name_bytes);
            out.push(*b);
        }
        Value::Int(v) => {
            out.push(0x10);
            out.extend_from_slice(&name_bytes);
            out.extend_from_slice(&v.to_le_bytes());
        }
        Value::Double(v) => {
            out.push(0x01);
            out.extend_from_slice(&name_bytes);
            out.extend_from_slice(&v.to_le_bytes());
        }
        Value::Str(s) => {
            let mut enc = gbk_encode(s);
            enc.push(0);
            out.push(0x02);
            out.extend_from_slice(&name_bytes);
            out.extend_from_slice(&(enc.len() as u32).to_le_bytes());
            out.extend_from_slice(&enc);
        }
        Value::Array(arr) => {
            out.push(0x05);
            out.extend_from_slice(&name_bytes);
            out.extend_from_slice(&(arr.data.len() as u32).to_le_bytes());
            out.push(arr.flag);
            out.extend_from_slice(&arr.data);
        }
        Value::Container { tag, items } => {
            let body = serialize_records(items)?;
            let size = 4 + body.len() + 1;
            out.push(*tag);
            out.extend_from_slice(&name_bytes);
            out.extend_from_slice(&(size as u32).to_le_bytes());
            out.extend_from_slice(&body);
            out.push(0);
        }
    }
    Ok(out)
}

fn serialize_records(items: &[(String, Value)]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for (name, value) in items {
        out.extend_from_slice(&serialize_value(name, value)?);
    }
    Ok(out)
}

fn build_stream(stream_data: &Value) -> Result<Vec<u8>> {
    let items = match stream_data {
        Value::Container { items, .. } => items,
        _ => return Err(SdffError("invalid stream type".into())),
    };
    let body = serialize_records(items)?;
    let total = 4 + body.len() + 1;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out.push(0);
    Ok(out)
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}
#[allow(dead_code)]
pub fn all_numeric_keys(items: &[(String, Value)]) -> bool {
    items.iter().all(|(k, _)| is_digits(k))
}

/// Document → 完整 .pic 字节流（保留 round-trip 一致性）
pub fn dumps(doc: &Document) -> Result<Vec<u8>> {
    dumps_with(doc, true)
}

pub fn dumps_with(doc: &Document, preserve_header: bool) -> Result<Vec<u8>> {
    let raw_header = if preserve_header { doc.raw_header.as_deref() } else { None };
    let blob_heads: &HashMap<String, (Vec<u8>, usize)> = if preserve_header {
        &doc.raw_blob_heads
    } else {
        // 空 map
        static EMPTY: std::sync::OnceLock<HashMap<String, (Vec<u8>, usize)>> = std::sync::OnceLock::new();
        EMPTY.get_or_init(HashMap::new)
    };
    build_doc_bytes(doc, raw_header, blob_heads)
}

fn build_doc_bytes(
    doc: &Document,
    raw_header: Option<&[u8]>,
    blob_heads: &HashMap<String, (Vec<u8>, usize)>,
) -> Result<Vec<u8>> {
    // 1. 流顺序：原目录项顺序优先，再补 STREAM_NAMES，最后补遗漏
    let mut order: Vec<String> = Vec::new();
    let mut raw_entries: HashMap<String, Vec<u8>> = HashMap::new();
    if let Some(h) = raw_header {
        if h.len() >= HEADER_SIZE {
            let raw_count = (h.len() - HEADER_SIZE) / DIR_ENTRY_SIZE;
            for i in 0..raw_count {
                let entry = &h[HEADER_SIZE + i * DIR_ENTRY_SIZE..HEADER_SIZE + (i + 1) * DIR_ENTRY_SIZE];
                let nm = dir_entry_name(&entry[0..0x40]);
                if !nm.is_empty() && !raw_entries.contains_key(&nm) {
                    order.push(nm.clone());
                    raw_entries.insert(nm, entry.to_vec());
                }
            }
        }
    }
    for nm in STREAM_NAMES {
        if !order.iter().any(|o| o == nm) {
            order.push(nm.to_string());
        }
    }
    for (nm, _) in &doc.streams {
        if !order.contains(nm) {
            order.push(nm.clone());
        }
    }

    let mut streams_out: Vec<(String, Vec<u8>)> = Vec::new();
    for name in &order {
        if let Some((_, v)) = doc.streams.iter().find(|(n, _)| n == name) {
            streams_out.push((name.clone(), build_stream(v)?));
        }
    }
    let count = streams_out.len();

    // 2. 计算每个流的 offset + zlib 压缩
    let header_size = HEADER_SIZE;
    let dir_size = count * DIR_ENTRY_SIZE;
    let mut data_start = header_size + dir_size;
    if !raw_entries.is_empty() {
        let mut min_start = usize::MAX;
        for e in raw_entries.values() {
            let o = u64::from_le_bytes(e[0x50..0x58].try_into().unwrap()) as usize;
            min_start = min_start.min(o);
        }
        if min_start != usize::MAX {
            data_start = data_start.max(min_start);
        }
    }
    let pad_len = data_start - header_size - dir_size;

    let mut dir_entries: Vec<u8> = Vec::with_capacity(dir_size);
    let mut stream_blobs: Vec<u8> = Vec::new();
    let mut offset = data_start;

    for (name, raw_bytes) in &streams_out {
        let usize_ = raw_bytes.len();
        // 原始压缩流未改动 → 直接复用原始 payload（逐字节 round-trip）
        let reused: Option<(u64, Vec<u8>)> = doc
            .raw_payloads
            .get(name)
            .and_then(|(orig_flag, orig_payload, orig_raw)| {
                if *orig_flag == 1 && orig_raw == raw_bytes {
                    Some((1u64, orig_payload.clone()))
                } else {
                    None
                }
            });
        let (flag, payload): (u64, Vec<u8>) = if let Some(r) = reused {
            r
        } else {
            let compressed = deflate(raw_bytes)?;
            if let Some(src) = raw_entries.get(name) {
                let flag = u64::from_le_bytes(src[0x58..0x60].try_into().unwrap());
                if flag == 1 {
                    (1, compressed)
                } else {
                    (0, raw_bytes.clone())
                }
            } else if compressed.len() < usize_ {
                (1, compressed)
            } else {
                (0, raw_bytes.clone())
            }
        };

        let head: Vec<u8> = match blob_heads.get(name) {
            Some((h, plen)) if *plen == payload.len() => h.clone(),
            _ => (payload.len() as u32).to_le_bytes().to_vec(),
        };
        stream_blobs.extend_from_slice(&head);
        stream_blobs.extend_from_slice(&payload);

        let mut entry = match raw_entries.get(name) {
            Some(e) => e.clone(),
            None => vec![0u8; DIR_ENTRY_SIZE],
        };
        for b in entry[0..0x40].iter_mut() {
            *b = 0;
        }
        let mut name_utf16: Vec<u8> = Vec::new();
        for u in name.encode_utf16() {
            name_utf16.extend_from_slice(&u.to_le_bytes());
        }
        let n = name_utf16.len().min(0x40);
        entry[0..n].copy_from_slice(&name_utf16[..n]);
        entry[0x50..0x58].copy_from_slice(&(offset as u64).to_le_bytes());
        entry[0x58..0x60].copy_from_slice(&flag.to_le_bytes());
        entry[0x60..0x68].copy_from_slice(&(usize_ as u64).to_le_bytes());
        dir_entries.extend_from_slice(&entry);
        offset += head.len() + payload.len();
    }

    // 3. 文件头
    let mut header = match raw_header {
        Some(h) if h.len() >= header_size => h[..header_size].to_vec(),
        _ => {
            let mut h = vec![0u8; header_size];
            h[0..4].copy_from_slice(MAGIC);
            h
        }
    };
    header[0x08..0x0C].copy_from_slice(&(count as u32).to_le_bytes());
    if let Some(ft) = doc.raw_filetime {
        header[0x10..0x18].copy_from_slice(&ft.to_le_bytes());
    } else {
        header[0x10..0x18].copy_from_slice(&doc.created_filetime.to_le_bytes());
    }
    if doc.guid.iter().any(|&b| b != 0) {
        header[0x18..0x28].copy_from_slice(&doc.guid);
    }

    let mut out = Vec::with_capacity(header_size + dir_size + pad_len + stream_blobs.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&dir_entries);
    out.extend(std::iter::repeat(0u8).take(pad_len));
    out.extend_from_slice(&stream_blobs);
    out.extend_from_slice(&doc.raw_trailing);
    Ok(out)
}

/// Document → 写到磁盘（永不覆盖已有文件的语义由调用方保证；本函数直接写 path）
pub fn write(doc: &Document, path: &str) -> Result<()> {
    let data = dumps(doc)?;
    std::fs::write(path, data).map_err(|e| SdffError(format!("{path}: {e}")))
}

pub fn write_with(doc: &Document, path: &str, preserve_header: bool) -> Result<()> {
    let data = dumps_with(doc, preserve_header)?;
    std::fs::write(path, data).map_err(|e| SdffError(format!("{path}: {e}")))
}