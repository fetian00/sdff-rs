//! OLE2 CFB `.template` 文件的增强解析（`ole2_parser.py` 的 Rust 移植）。
//! 老版本组态软件的模板是 OLE2 复合文档，图元记录在 `Shape` 流里。

use std::path::Path;

use crate::container::{Result, SdffError, Value};

pub const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const MARKER: [u8; 4] = [0x40, 0x31, 0x00, 0x00];
const EDGE_SENTINEL: [u8; 4] = [0xFE, 0xFF, 0xFF, 0xFF];

fn u16_at(d: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(d[o..o + 2].try_into().unwrap())
}
fn u32_at(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}
fn u64_at(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
}
fn f32_at(d: &[u8], o: usize) -> f32 {
    f32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}
fn i32_at(d: &[u8], o: usize) -> i32 {
    i32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}

fn read_fat(data: &[u8], sector_size: usize) -> Vec<u32> {
    let mut fat = Vec::new();
    if data.len() < 0x4C + 109 * 4 {
        return fat;
    }
    for i in 0..109 {
        let s = u32_at(data, 0x4C + i * 4);
        if s == 0xFFFFFFFE || s == 0xFFFFFFFF {
            continue;
        }
        if s as usize >= data.len() / sector_size {
            continue;
        }
        let off = (s as usize + 1) * sector_size;
        if off + sector_size > data.len() {
            break;
        }
        for c in data[off..off + sector_size].chunks_exact(4) {
            fat.push(u32::from_le_bytes(c.try_into().unwrap()));
        }
    }
    fat
}

fn read_chain(data: &[u8], fat: &[u32], start: u32, size: usize, sector_size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cur = start;
    let mut guard = 0;
    let limit = if size == usize::MAX { usize::MAX } else { size };
    while cur != 0xFFFFFFFE && cur != 0xFFFFFFFF && (cur as usize) < fat.len() && guard < 100000 {
        let off = (cur as usize + 1) * sector_size;
        if off >= data.len() {
            break;
        }
        let chunk = &data[off..(off + sector_size).min(data.len())];
        if chunk.is_empty() {
            break;
        }
        out.extend_from_slice(chunk);
        if out.len() >= limit {
            break;
        }
        cur = fat[cur as usize];
        guard += 1;
    }
    out.truncate(size);
    out
}

#[derive(Debug, Clone)]
struct DirEntry {
    name: String,
    typ: u8,
    start: u32,
    size: u64,
}

fn parse_dir(data: &[u8], fat: &[u32], sector_size: usize) -> Vec<DirEntry> {
    if data.len() < 0x34 {
        return vec![];
    }
    let first_dir = u32_at(data, 0x30);
    let dir_raw = read_chain(data, fat, first_dir, usize::MAX, sector_size);
    let mut entries = Vec::new();
    let mut i = 0;
    while i + 128 <= dir_raw.len() {
        let e = &dir_raw[i..i + 128];
        let name_len = u16_at(e, 0x40) as usize;
        if name_len >= 2 {
            let units: Vec<u16> = e[0..name_len - 2]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let name = String::from_utf16_lossy(&units);
            let typ = e[0x42];
            let start = u32_at(e, 0x74);
            let size = u64_at(e, 0x78);
            entries.push(DirEntry { name, typ, start, size });
        }
        i += 128;
    }
    entries
}

struct Ole2<'a> {
    data: &'a [u8],
    entries: Vec<DirEntry>,
    fat: Vec<u32>,
    sector_size: usize,
    mini_cutoff: u32,
    mini_fat_start: u32,
}

impl<'a> Ole2<'a> {
    fn get_stream(&self, name: &str) -> Vec<u8> {
        let root = self.entries.iter().find(|e| e.typ == 5);
        let mut mini_stream: Vec<u8> = Vec::new();
        let mut mini_fat: Vec<u32> = Vec::new();
        if let Some(r) = root {
            if r.size > 0 {
                mini_stream = read_chain(
                    self.data,
                    &self.fat,
                    r.start,
                    r.size as usize,
                    self.sector_size,
                );
                if self.mini_fat_start != 0xFFFFFFFE
                    && self.mini_fat_start != 0xFFFFFFFF
                    && (self.mini_fat_start as usize) < self.fat.len()
                {
                    let mraw = read_chain(
                        self.data,
                        &self.fat,
                        self.mini_fat_start,
                        usize::MAX,
                        self.sector_size,
                    );
                    for c in mraw.chunks_exact(4) {
                        mini_fat.push(u32::from_le_bytes(c.try_into().unwrap()));
                    }
                }
            }
        }
        for e in &self.entries {
            if e.typ != 2 || e.name != name {
                continue;
            }
            if (e.size as usize) < self.mini_cutoff as usize {
                let mut out = Vec::new();
                let mut cur = e.start;
                let mut guard = 0;
                while !mini_fat.is_empty()
                    && cur != 0xFFFFFFFE
                    && cur != 0xFFFFFFFF
                    && (cur as usize) < mini_fat.len()
                    && guard < 100000
                {
                    let off = cur as usize * 64;
                    if off + 64 <= mini_stream.len() {
                        out.extend_from_slice(&mini_stream[off..off + 64]);
                    }
                    if out.len() >= e.size as usize {
                        break;
                    }
                    cur = mini_fat[cur as usize];
                    guard += 1;
                }
                out.truncate(e.size as usize);
                return out;
            }
            return read_chain(
                self.data,
                &self.fat,
                e.start,
                e.size as usize,
                self.sector_size,
            );
        }
        Vec::new()
    }
}

/// OLE2 模板解析结果（兼容 doc.shapes 的接口直觉，但独立于 SDFF Document）
#[derive(Debug, Clone, Default)]
pub struct OleDoc {
    pub path: String,
    pub shapes: Vec<Value>,
    /// 各图元子节点索引（Group.childCount 关系由顺序推断，原样保留 childCount 字段）
    pub bitmap: Vec<u8>,
    pub contents: String,
    pub shape_data: Vec<u8>,
}

impl OleDoc {
    pub fn shape_count(&self) -> usize {
        self.shapes.len()
    }
    pub fn hierarchy(&self) -> Vec<(String, i64)> {
        self.shapes
            .iter()
            .filter_map(|s| {
                let name = s.get("name")?.as_str()?.to_string();
                let cc = s.get("childCount")?.as_i64()?;
                Some((name, cc))
            })
            .collect()
    }
    pub fn info(&self) -> Vec<(String, String)> {
        let mut v = vec![
            ("format".into(), "OLE2".into()),
            ("shape_count".into(), self.shapes.len().to_string()),
            ("bitmap_bytes".into(), self.bitmap.len().to_string()),
            ("contents".into(), self.contents.clone()),
        ];
        if self.bitmap.len() >= 26 && &self.bitmap[0..2] == b"BM" {
            let w = i32_at(&self.bitmap, 18);
            let h = i32_at(&self.bitmap, 22).abs();
            v.push(("bitmap_size".into(), format!("{w}x{h}")));
        }
        v
    }
}

fn parse_shape_records(stream: &[u8]) -> Vec<(usize, usize, String)> {
    let mut records = Vec::new();
    let mut pos = 0usize;
    while pos < stream.len() {
        let Some(rel) = stream[pos..].windows(4).position(|w| w == MARKER) else {
            break;
        };
        let idx = pos + rel;
        if idx >= 16 && idx + 8 <= stream.len() {
            let nlen = u32_at(stream, idx + 4) as usize;
            if (1..=50).contains(&nlen) {
                let end = idx + 8 + nlen * 2;
                if end <= stream.len() {
                    let units: Vec<u16> = stream[idx + 8..end]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    if let Ok(name) = String::from_utf16(&units) {
                        if !name.is_empty() && name.chars().next().map_or(false, |c| c.is_alphabetic()) {
                            records.push((idx, nlen, name));
                        }
                    }
                }
            }
        }
        pos = idx + 4;
    }
    records
}

fn decode_contents(contents_data: &[u8]) -> String {
    let Some(idx) = contents_data.iter().position(|&b| b == 0x16) else {
        return String::new();
    };
    let after = &contents_data[idx..];
    let Some(he) = after.windows(8).position(|w| w == b"Template") else {
        return String::new();
    };
    let rest = &after[he + 8..];
    if rest.len() < 2 {
        return String::new();
    }
    let fn_len = u16_at(rest, 0) as usize;
    if fn_len > 0 && 2 + fn_len * 2 <= rest.len() {
        let units: Vec<u16> = rest[2..2 + fn_len * 2]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::new()
}

/// 加载 OLE2 CFB `.template` 文件，提取图元名、bbox、颜色、fillPercent、字体等
pub fn load_ole2_template<P: AsRef<Path>>(path: P) -> Result<OleDoc> {
    let p = path.as_ref();
    let data = std::fs::read(p).map_err(|e| SdffError(format!("{}: {e}", p.display())))?;
    if data.len() < 0x40 || data[0..8] != OLE2_MAGIC {
        return Err(SdffError(format!("not an OLE2 file: {}", p.display())));
    }
    let sector_size = 1usize << u16_at(&data, 0x1E);
    let mini_cutoff = u32_at(&data, 0x38);
    let mini_fat_start = u32_at(&data, 0x3C);
    let fat = read_fat(&data, sector_size);
    let entries = parse_dir(&data, &fat, sector_size);
    let ole = Ole2 {
        data: &data,
        entries,
        fat,
        sector_size,
        mini_cutoff,
        mini_fat_start,
    };

    let bitmap = ole.get_stream("Bitmap");
    let contents_data = ole.get_stream("Contents");
    let contents = decode_contents(&contents_data);
    let shape_data = ole.get_stream("Shape");

    let records = parse_shape_records(&shape_data);
    let mut shapes: Vec<Value> = Vec::new();
    for (i, (mpos, nlen, name)) in records.iter().enumerate() {
        let data_start = mpos + 8 + nlen * 2;
        let data_end = if i + 1 < records.len() {
            records[i + 1].0.saturating_sub(16)
        } else {
            shape_data.len()
        };
        let start = data_start.min(shape_data.len());
        let end = data_end.max(start).min(shape_data.len());
        let sdata = &shape_data[start..end];

        let mut fields: Vec<(String, Value)> = vec![
            ("name".into(), Value::Str(name.clone())),
            ("clsid".into(), Value::Str("ole".into())),
            ("id".into(), Value::Str(format!("ole_{i}"))),
        ];

        if sdata.len() >= 16 {
            let left = i32_at(sdata, 0);
            let top = i32_at(sdata, 4);
            let right = i32_at(sdata, 8);
            let b4 = u32_at(sdata, 12);
            let bottom = if b4 > 0x4000_0000 {
                f32_at(sdata, 12) as i64
            } else {
                i32_at(sdata, 12) as i64
            };
            fields.push(("left".into(), Value::Int(left)));
            fields.push(("top".into(), Value::Int(top)));
            fields.push(("right".into(), Value::Int(right)));
            fields.push(("bottom".into(), Value::Int(bottom as i32)));
        }

        let mut color_found = false;
        if sdata.len() >= 16 {
            for j in 0..sdata.len() - 15 {
                if sdata[j + 4..j + 8] == EDGE_SENTINEL {
                    fields.push(("fillColor".into(), Value::Int(u32_at(sdata, j) as i32)));
                    fields.push(("edgeColor".into(), Value::Int(i32_at(sdata, j + 4))));
                    fields.push(("backColor".into(), Value::Int(u32_at(sdata, j + 8) as i32)));
                    fields.push(("foreColor".into(), Value::Int(u32_at(sdata, j + 12) as i32)));
                    fields.push(("_color_offset".into(), Value::Int((start + j) as i32)));
                    color_found = true;
                    break;
                }
            }
        }

        let lower = name.to_lowercase();
        if lower.starts_with("group") {
            if sdata.len() >= 40 {
                fields.push(("childCount".into(), Value::Int(i32_at(sdata, 36))));
                fields.push(("centerX".into(), Value::Double(f32_at(sdata, 16) as f64)));
                fields.push(("centerY".into(), Value::Double(f32_at(sdata, 20) as f64)));
            }
        } else if lower.starts_with("rect") || lower.starts_with("roundrect") {
            if sdata.len() >= 64 {
                let fp = f32_at(sdata, 60) as f64;
                if fp > 0.0 && fp <= 1.0 {
                    fields.push(("fillPercent".into(), Value::Double(fp)));
                } else if fp > 1.0 {
                    fields.push(("fillPercent".into(), Value::Double(fp / 100.0)));
                }
                fields.push((
                    "transform".into(),
                    Value::list(
                        (0..4)
                            .map(|k| Value::Double(f32_at(sdata, 40 + k * 4) as f64))
                            .collect(),
                    ),
                ));
            }
            if !color_found && sdata.len() >= 72 {
                let limit = (sdata.len() - 4).min(200);
                for j in 60..limit {
                    let v = u32_at(sdata, j);
                    if v > 0x10000 && v < 0xFF_FFFF {
                        let r = v & 0xFF;
                        let g = (v >> 8) & 0xFF;
                        let b = (v >> 16) & 0xFF;
                        if !(r == 0 && g == 0 && b == 0) {
                            fields.push(("fillColor".into(), Value::Int(v as i32)));
                            fields.push(("_color_offset".into(), Value::Int((start + j) as i32)));
                            color_found = true;
                            break;
                        }
                    }
                }
            }
        } else if lower.starts_with("line") {
            if sdata.len() >= 56 {
                fields.push(("edgeWidth".into(), Value::Int(i32_at(sdata, 48))));
                if !color_found {
                    let ec = u32_at(sdata, 52);
                    if ec > 0x10000 {
                        fields.push(("edgeColor".into(), Value::Int(ec as i32)));
                        fields.push(("_color_offset".into(), Value::Int((start + 52) as i32)));
                    }
                }
            }
        } else if lower.starts_with("text") {
            if sdata.len() >= 32 {
                let c1 = u32_at(sdata, 24);
                if c1 > 0x10000 && c1 < 0xFF_FFFF {
                    fields.push(("fontColor".into(), Value::Int(c1 as i32)));
                } else {
                    let c2 = u32_at(sdata, 28);
                    if c2 > 0x10000 && c2 < 0xFF_FFFF {
                        fields.push(("fontColor".into(), Value::Int(c2 as i32)));
                    }
                }
            }
        } else if lower.starts_with("polygon") || lower.starts_with("polyline") {
            if sdata.len() >= 32 {
                let npts = i32_at(sdata, 28);
                if npts > 0 && npts < 100 {
                    let mut raw = Vec::with_capacity(npts as usize * 8);
                    let mut ok = true;
                    for k in 0..npts as usize {
                        let off = 32 + k * 8;
                        if off + 8 > sdata.len() {
                            ok = false;
                            break;
                        }
                        let px = f32_at(sdata, off) as i32;
                        let py = f32_at(sdata, off + 4) as i32;
                        raw.extend_from_slice(&px.to_le_bytes());
                        raw.extend_from_slice(&py.to_le_bytes());
                    }
                    if ok && !raw.is_empty() {
                        fields.push((
                            "arPoint".into(),
                            Value::Array(crate::container::ArrayVal::new(0, raw)),
                        ));
                    }
                }
            }
        }
        shapes.push(Value::dict(fields));
    }

    Ok(OleDoc {
        path: p.to_string_lossy().to_string(),
        shapes,
        bitmap,
        contents,
        shape_data,
    })
}