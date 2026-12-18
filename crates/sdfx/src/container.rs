//! 精确容器读取器（`sdfx/container.py` 的 Rust 移植）：按目录项 4 字节存储长度
//! 精确切片、记录 flag 位语义（bit1 = protected），输出与原 exe 同构的结构。

use encoding_rs::GBK;
use flate2::read::ZlibDecoder;
use std::io::Read;

pub const MAGIC: &[u8; 4] = b"SDFF";
pub const HEADER_SIZE: usize = 0x40;
pub const DIR_ENTRY_SIZE: usize = 0x80;
pub const FLAG_COMPRESSED: u64 = 0x01;
pub const FLAG_PROTECTED: u64 = 0x02;

#[derive(Debug, Clone, PartialEq)]
pub struct SdffError(pub String);
impl std::fmt::Display for SdffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for SdffError {}
pub type Result<T> = std::result::Result<T, SdffError>;

fn gbk_decode(bytes: &[u8]) -> String {
    GBK.decode(bytes).0.into_owned()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Blob {
    pub flag: u8,
    pub data: Vec<u8>,
}

/// 三元组 (name, value, tag)，保留文件原始顺序；`tag` 为原 TLV 类型码
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub name: String,
    pub value: Value,
    pub tag: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Container {
    pub tag: u8,
    pub items: Vec<Item>,
}

impl Container {
    pub fn new(tag: u8, items: Vec<Item>) -> Self {
        Self { tag, items }
    }
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.items.iter().find(|i| i.name == name).map(|i| &i.value)
    }
    pub fn keys(&self) -> Vec<&str> {
        self.items.iter().map(|i| i.name.as_str()).collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i32),
    Double(f64),
    Byte(u8),
    Str(String),
    Blob(Blob),
    Container(Container),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v as i64),
            Value::Byte(v) => Some(*v as i64),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Stream {
    pub name: String,
    pub raw: Vec<u8>,
    pub flag: u64,
    pub offset: usize,
    pub usize_: usize,
    pub stored_len: usize,
    pub tree: Container,
}

impl Stream {
    pub fn compressed(&self) -> bool {
        self.flag & FLAG_COMPRESSED != 0
    }
    pub fn protected(&self) -> bool {
        self.flag & FLAG_PROTECTED != 0
    }
}

#[derive(Debug, Clone)]
pub struct Document {
    pub path: Option<String>,
    pub streams: Vec<Stream>, // 目录顺序
    pub order: Vec<String>,
    pub filetime: u64,
    pub guid: [u8; 16],
    pub count: usize,
    pub header: Vec<u8>,
}

impl Document {
    pub fn stream(&self, name: &str) -> Option<&Stream> {
        self.streams.iter().find(|s| s.name == name)
    }
}

fn unpack_u32(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(data[off..off + 4].try_into().unwrap())
}
fn unpack_u64(data: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(data[off..off + 8].try_into().unwrap())
}

fn inflate_exact(payload: &[u8]) -> Result<Vec<u8>> {
    let mut dec = ZlibDecoder::new(payload);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)
        .map_err(|e| SdffError(format!("inflate failed: {e}")))?;
    Ok(out)
}

fn read_directory(data: &[u8]) -> Result<Vec<(String, usize, u64, usize, Vec<u8>)>> {
    if data.len() < 4 || &data[..4] != MAGIC {
        return Err(SdffError(format!("bad magic {:?}", &data[..data.len().min(4)])));
    }
    if data.len() < 16 {
        return Err(SdffError("header truncated".into()));
    }
    let count = unpack_u32(data, 8) as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = HEADER_SIZE + i * DIR_ENTRY_SIZE;
        if base + DIR_ENTRY_SIZE > data.len() {
            return Err(SdffError(format!("truncated directory entry {i}")));
        }
        let entry = &data[base..base + DIR_ENTRY_SIZE];
        let units: Vec<u16> = entry[0..0x40]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let name = String::from_utf16_lossy(&units).trim_end_matches('\0').to_string();
        let offset = unpack_u64(entry, 0x50) as usize;
        let flag = unpack_u64(entry, 0x58);
        let usize_ = unpack_u64(entry, 0x60) as usize;
        out.push((name, offset, flag, usize_, entry.to_vec()));
    }
    Ok(out)
}

fn read_stream_payload(
    data: &[u8],
    name: &str,
    offset: usize,
    flag: u64,
    usize_: usize,
) -> Result<Stream> {
    if offset + 4 > data.len() {
        return Err(SdffError(format!("stream {name:?} offset {offset} out of range")));
    }
    let stored_len = unpack_u32(data, offset) as usize;
    let end = (offset + 4 + stored_len).min(data.len());
    let payload = &data[offset + 4..end];
    if payload.len() < stored_len {
        return Err(SdffError(format!(
            "stream {name:?} truncated: want {stored_len}, got {}",
            payload.len()
        )));
    }
    let raw = if flag & FLAG_COMPRESSED != 0 {
        inflate_exact(payload)?
    } else {
        payload.to_vec()
    };
    if raw.len() != usize_ {
        return Err(SdffError(format!(
            "stream {name:?}: got {} bytes, directory says {usize_}",
            raw.len()
        )));
    }
    Ok(Stream {
        name: name.to_string(),
        raw,
        flag,
        offset,
        usize_,
        stored_len,
        tree: Container::new(0x04, vec![]),
    })
}

fn parse_records(buf: &[u8], mut pos: usize, end: usize) -> Result<Container> {
    let mut items: Vec<Item> = Vec::new();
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
            .map(|p| p + pos)
            .ok_or_else(|| SdffError(format!("unterminated field name at {pos}")))?;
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
                let size = unpack_u32(buf, pos) as usize;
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
                let size = unpack_u32(buf, pos) as usize;
                pos += 4;
                if pos + 1 + size > end {
                    return Err(SdffError(format!("truncated blob {name:?}")));
                }
                let flag = buf[pos];
                let data = buf[pos + 1..pos + 1 + size].to_vec();
                pos += 1 + size;
                Value::Blob(Blob { flag, data })
            }
            0x03 | 0x04 => {
                if pos + 4 > end {
                    return Err(SdffError(format!("truncated container len {name:?}")));
                }
                let size = unpack_u32(buf, pos) as usize;
                let body_end = pos + size;
                if body_end > end || size < 5 {
                    return Err(SdffError(format!("container {name:?} overruns stream")));
                }
                let mut sub = parse_records(buf, pos + 4, body_end - 1)?;
                sub.tag = tag;
                pos = body_end;
                Value::Container(sub)
            }
            other => {
                return Err(SdffError(format!(
                    "unknown tag 0x{other:02x} for field {name:?} at {pos}"
                )))
            }
        };
        items.push(Item { name, value, tag });
    }
    Ok(Container::new(0x04, items))
}

fn parse_stream(raw: &[u8]) -> Result<Container> {
    if raw.len() < 5 {
        return Err(SdffError(format!("stream too short: {}", raw.len())));
    }
    let total = unpack_u32(raw, 0) as usize;
    let end = total.min(raw.len()).saturating_sub(1);
    if end < 4 {
        return Err(SdffError(format!("stream total length invalid: {total}")));
    }
    parse_records(raw, 4, end)
}

pub fn loads(data: &[u8], path: Option<&str>) -> Result<Document> {
    if data.len() < 16 || &data[..4] != MAGIC {
        return Err(SdffError(format!(
            "bad magic {:?}, expected {:?}",
            &data[..data.len().min(4)],
            MAGIC
        )));
    }
    let count = unpack_u32(data, 8) as usize;
    let filetime = unpack_u64(data, 0x10);
    let mut guid = [0u8; 16];
    guid.copy_from_slice(&data[0x18..0x28]);
    let header_end = (HEADER_SIZE + count * DIR_ENTRY_SIZE).min(data.len());
    let header = data[..header_end].to_vec();

    let mut streams = Vec::new();
    let mut order = Vec::new();
    for (name, offset, flag, usize_, _entry) in read_directory(data)? {
        let mut st = read_stream_payload(data, &name, offset, flag, usize_)?;
        st.tree = parse_stream(&st.raw)?;
        order.push(name);
        streams.push(st);
    }
    Ok(Document {
        path: path.map(|s| s.to_string()),
        streams,
        order,
        filetime,
        guid,
        count,
        header,
    })
}

pub fn load<P: AsRef<std::path::Path>>(path: P) -> Result<Document> {
    let p = path.as_ref();
    let data = std::fs::read(p).map_err(|e| SdffError(format!("{}: {e}", p.display())))?;
    loads(&data, Some(&p.to_string_lossy()))
}

/// 文件里的 16 字节 GUID → 标准 8-4-4-4-12 小写文本（前三个字段按小端反转）
pub fn guid_text(guid: &[u8; 16]) -> String {
    let b = [
        guid[3], guid[2], guid[1], guid[0], guid[5], guid[4], guid[7], guid[6], guid[8], guid[9],
        guid[10], guid[11], guid[12], guid[13], guid[14], guid[15],
    ];
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// FILETIME(100ns since 1601-01-01 UTC) → (Y, M, D, h, m, s)
pub fn filetime_parts(ft: u64) -> (i64, u32, u32, u32, u32, u32) {
    let total_secs = (ft / 10_000_000) as i64;
    let days = total_secs.div_euclid(86400);
    let secs_of_day = total_secs.rem_euclid(86400);
    let h = (secs_of_day / 3600) as u32;
    let mi = ((secs_of_day % 3600) / 60) as u32;
    let s = (secs_of_day % 60) as u32;
    // 1601-01-01 → 1970-01-01 间隔 134774 天；z = 1970 起的天数 + 719468（Hinnant 民用历算法）
    let z = days - 134774 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m, d, h, mi, s)
}

/// 复刻原程序格式：`<YYYY>-<M>-<D>T<H>:<M>:<S>.<fff>`（各字段不补零，毫秒 1~3 位）
pub fn created_text(ft: u64) -> String {
    let ms = (ft % 10_000_000) / 10_000;
    let (y, mo, d, h, mi, s) = filetime_parts(ft);
    format!("{y}-{mo}-{d}T{h}:{mi}:{s}.{ms}")
}

/// 带补零 ISO 风格（JSON `_meta.created` 用）
pub fn created_iso(ft: u64) -> String {
    let (y, mo, d, h, mi, s) = filetime_parts(ft);
    let micros = (ft % 10_000_000) / 10; // Python: timedelta(microseconds=ft // 10)
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{micros:06}")
}