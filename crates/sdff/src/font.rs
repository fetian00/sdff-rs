//! 批量改字体（`字体修改/src/font_batch.py` 的 Rust 移植）
//!
//! 只重写原文件 `Shape` 流的 zlib 负载（保留其余流、目录项、未引用尾部），
//! 写出副本后做回读校验。支持改字体名（face, GBK ≤31 字节）、字号（size）、字重（bold）。

use std::path::{Path, PathBuf};

use crate::container::{deflate, inflate, loads, read_raw_streams, Document, Result, SdffError, Value};

#[derive(Debug, Clone, Default)]
pub struct FontOptions {
    pub face: Option<String>,
    pub size: Option<i32>,
    pub bold: Option<bool>,
}

impl FontOptions {
    pub fn validate(&self) -> Result<()> {
        if self.face.is_none() && self.size.is_none() && self.bold.is_none() {
            return Err(SdffError("请至少勾选一项需要修改的属性".into()));
        }
        if let Some(face) = &self.face {
            if face.trim().is_empty() || face.contains('\0') {
                return Err(SdffError("字体名称不能为空或包含空字符".into()));
            }
            if !can_encode_gbk(face) {
                return Err(SdffError("字体名称必须能以 GBK 编码保存".into()));
            }
            if crate::gbk::gbk_encode(face).len() > 31 {
                return Err(SdffError("字体名称过长，最多 31 个 GBK 字节".into()));
            }
        }
        if let Some(size) = self.size {
            if !(1..=512).contains(&size) {
                return Err(SdffError("字号必须是 1 到 512 的整数（像素）".into()));
            }
        }
        Ok(())
    }
}

fn can_encode_gbk(s: &str) -> bool {
    // encoding_rs 编码失败时会回退为 HTML 数字实体；能原样往返即认为可编码
    let bytes = crate::gbk::gbk_encode(s);
    crate::gbk::gbk_decode(&bytes) == s
}

#[derive(Debug, Clone, Default)]
pub struct FontStats {
    pub total: usize,
    pub changed: usize,
    pub unsupported: usize,
}

fn patch_logfont(arr: &mut crate::container::ArrayVal, opts: &FontOptions) -> bool {
    if arr.data.len() != 60 {
        return false;
    }
    let raw = &mut arr.data;
    let mut changed = false;
    if let Some(face) = &opts.face {
        let mut enc = crate::gbk::gbk_encode(face);
        enc.resize(32, 0);
        raw[28..60].copy_from_slice(&enc[..32]);
        changed = true;
    }
    if let Some(size) = opts.size {
        let height = i32::from_le_bytes(raw[0..4].try_into().unwrap());
        let new_h = if height > 0 { size } else { -size };
        raw[0..4].copy_from_slice(&new_h.to_le_bytes());
        changed = true;
    }
    if let Some(bold) = opts.bold {
        let w: i32 = if bold { 700 } else { 400 };
        raw[16..20].copy_from_slice(&w.to_le_bytes());
        changed = true;
    }
    changed
}

fn walk_apply(node: &mut Value, opts: &FontOptions, stats: &mut FontStats) {
    let mut keys: Vec<String> = Vec::new();
    if let Some(items) = node.items() {
        for (k, _) in items {
            if k == "logFont" {
                keys.push(k.clone());
            } else {
                keys.push(k.clone());
            }
        }
    }
    for k in keys {
        let Some(child) = node.get_mut(&k) else { continue };
        if k == "logFont" {
            stats.total += 1;
            match child {
                Value::Array(arr) if arr.data.len() == 60 => {
                    // 先判是否发生变化
                    let before = arr.data.clone();
                    if patch_logfont(arr, opts) && arr.data != before {
                        stats.changed += 1;
                    }
                }
                _ => stats.unsupported += 1,
            }
        } else if child.items().is_some() {
            walk_apply(child, opts, stats);
        }
    }
}

/// 就地修改文档里所有 logFont（60 字节 LOGFONT 数组）
pub fn apply_fonts(doc: &mut Document, opts: &FontOptions) -> Result<FontStats> {
    opts.validate()?;
    let mut stats = FontStats::default();
    if let Some(shape) = doc.get_stream_mut("Shape") {
        walk_apply(shape, opts, &mut stats);
    }
    Ok(stats)
}

fn find_font_spans(raw: &[u8], start: usize, end: usize, out: &mut Vec<(usize, usize)>) -> Result<()> {
    let mut pos = start;
    while pos < end {
        let tag = raw[pos];
        pos += 1;
        if tag == 0 {
            continue;
        }
        let stop = raw[pos..end]
            .iter()
            .position(|&b| b == 0)
            .map(|p| p + pos)
            .ok_or_else(|| SdffError("图元字段名称没有结束符".into()))?;
        let name = &raw[pos..stop];
        pos = stop + 1;
        if matches!(tag, 1 | 8 | 16) {
            pos += match tag {
                1 => 8,
                8 => 1,
                _ => 4,
            };
        } else if matches!(tag, 2 | 3 | 4 | 5) {
            if pos + 4 > end {
                return Err(SdffError("图元字段长度不完整".into()));
            }
            let size = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
            if tag == 3 || tag == 4 {
                let next = pos + size;
                if size < 5 || next > end {
                    return Err(SdffError("图元容器长度不正确".into()));
                }
                find_font_spans(raw, pos + 4, next - 1, out)?;
                pos = next;
            } else {
                let data_start = pos + 4 + usize::from(tag == 5);
                let next = data_start + size;
                if next > end {
                    return Err(SdffError("图元数据超出容器边界".into()));
                }
                if tag == 5 && name == b"logFont" {
                    out.push((data_start, next));
                }
                pos = next;
            }
        } else {
            return Err(SdffError(format!("不支持的图元字段类型：{tag}")));
        }
        if pos > end {
            return Err(SdffError("图元字段超出容器边界".into()));
        }
    }
    Ok(())
}

fn collect_fonts<'a>(node: &'a Value, out: &mut Vec<&'a [u8]>) {
    match node {
        Value::Container { items, .. } => {
            for (k, v) in items {
                if k == "logFont" {
                    if let Value::Array(arr) = v {
                        out.push(&arr.data);
                    }
                } else {
                    collect_fonts(v, out);
                }
            }
        }
        _ => {}
    }
}

fn entry_name(entry: &[u8]) -> String {
    let units: Vec<u16> = entry[0..64]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units).trim_end_matches('\0').to_string()
}

/// 只替换原文件 Shape 流的 zlib 负载（其余字节原样保留），沿用 Python lossless 写法
pub fn replace_shape_stream(original: &[u8], old_raw: &[u8], doc: &Document) -> Result<Vec<u8>> {
    let mut raw = old_raw.to_vec();
    let mut fonts: Vec<&[u8]> = Vec::new();
    if let Some(shape) = doc.get_stream("Shape") {
        collect_fonts(shape, &mut fonts);
    }
    let mut spans = Vec::new();
    find_font_spans(old_raw, 4, old_raw.len() - 1, &mut spans)?;
    for (i, (start, end)) in spans.iter().enumerate() {
        let Some(font) = fonts.get(i) else {
            return Err(SdffError("字体字段长度校验失败".into()));
        };
        if font.len() != end - start {
            return Err(SdffError("字体字段长度校验失败".into()));
        }
        raw[*start..*end].copy_from_slice(font);
    }
    if fonts.len() != spans.len() {
        return Err(SdffError("字体字段数量校验失败".into()));
    }

    let count = u32::from_le_bytes(original[8..12].try_into().unwrap()) as usize;
    struct Ent {
        base: usize,
        name: String,
        offset: usize,
        flag: u64,
        usize_: usize,
    }
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let base = 64 + i * 128;
        let name = entry_name(&original[base..base + 64]);
        let offset = u64::from_le_bytes(original[base + 0x50..base + 0x58].try_into().unwrap()) as usize;
        let flag = u64::from_le_bytes(original[base + 0x58..base + 0x60].try_into().unwrap());
        let usize_ = u64::from_le_bytes(original[base + 0x60..base + 0x68].try_into().unwrap()) as usize;
        entries.push(Ent { base, name, offset, flag, usize_ });
    }
    let shape_entry = entries
        .iter()
        .find(|e| e.name == "Shape")
        .ok_or_else(|| SdffError("找不到 Shape 流".into()))?;
    let offset = shape_entry.offset;
    let flag = shape_entry.flag;
    let usize_ = shape_entry.usize_;
    let next_offset = entries
        .iter()
        .filter(|e| e.offset > offset)
        .map(|e| e.offset)
        .min()
        .unwrap_or(original.len());
    let old_payload = &original[offset + 4..next_offset];

    let (tail, payload, old_length): (&[u8], Vec<u8>, usize) = if flag == 1 {
        let (_decoded, consumed) = inflate(old_payload)?;
        let tail = &old_payload[consumed.min(old_payload.len())..];
        let payload = deflate(&raw)?;
        (tail, payload, consumed)
    } else {
        (old_payload.get(usize_..).unwrap_or(&[]), raw, usize_)
    };
    let stored_length = u32::from_le_bytes(original[offset..offset + 4].try_into().unwrap()) as usize;
    if flag == 1 && stored_length == usize_ && old_length == usize_ && payload.len() != old_length {
        return Err(SdffError("压缩流长度约定不明确，已阻止输出".into()));
    }
    let head: Vec<u8> = if stored_length == usize_ || payload.len() == old_length {
        original[offset..offset + 4].to_vec()
    } else {
        (payload.len() as u32).to_le_bytes().to_vec()
    };
    let mut block = head;
    block.extend_from_slice(&payload);
    block.extend_from_slice(tail);
    let delta = block.len() as i64 - (next_offset - offset) as i64;

    let mut out = original[..offset].to_vec();
    for e in &entries {
        if e.offset > offset {
            let new_off = (e.offset as i64 + delta) as u64;
            out[e.base + 0x50..e.base + 0x58].copy_from_slice(&new_off.to_le_bytes());
        }
    }
    out.extend_from_slice(&block);
    out.extend_from_slice(&original[next_offset..]);
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct FileOutcome {
    pub status: String, // "done" | "skipped"
    pub stats: FontStats,
    pub detail: String,
    pub output: Option<PathBuf>,
}

pub fn process_file(source: &Path, output_dir: &Path, opts: &FontOptions) -> Result<FileOutcome> {
    opts.validate()?;
    let source = source.canonicalize().unwrap_or_else(|_| source.to_path_buf());
    let output_dir = output_dir.to_path_buf();
    if output_dir.canonicalize().unwrap_or_else(|_| output_dir.clone()) == source.parent().unwrap_or(Path::new("")) {
        return Err(SdffError("输出目录不能与源文件目录相同".into()));
    }
    let original = std::fs::read(&source).map_err(|e| SdffError(format!("{}: {e}", source.display())))?;
    if original.len() < 4 {
        return Err(SdffError("不是支持的 SDFF 格式 PIC 文件".into()));
    }
    if &original[..4] == &[0xD0, 0xCF, 0x11, 0xE0] {
        return Err(SdffError("OLE2 格式只读，暂不支持修改".into()));
    }
    if &original[..4] != b"SDFF" {
        return Err(SdffError("不是支持的 SDFF 格式 PIC 文件".into()));
    }
    let mut doc = loads(&original, Some(&source.to_string_lossy()))?;
    let stats = apply_fonts(&mut doc, opts)?;
    let warning = if stats.unsupported > 0 {
        format!("；跳过 {} 处不支持的字体结构", stats.unsupported)
    } else {
        String::new()
    };
    if stats.changed == 0 {
        let reason = if stats.total == 0 {
            "没有字体数据"
        } else {
            "无可修改项或已是目标字体"
        };
        return Ok(FileOutcome {
            status: "skipped".into(),
            stats,
            detail: format!("{reason}{warning}"),
            output: None,
        });
    }
    let before = read_raw_streams(&original)?;
    let shape_raw = before
        .iter()
        .find(|(n, _)| n == "Shape")
        .map(|(_, d)| d.clone())
        .ok_or_else(|| SdffError("找不到 Shape 流".into()))?;
    let data = replace_shape_stream(&original, &shape_raw, &doc)?;
    let verified = loads(&data, None)?;
    if verified.streams != doc.streams {
        return Err(SdffError("输出回读校验失败，未写入文件".into()));
    }
    let after = read_raw_streams(&data)?;
    let before_names: Vec<&String> = before.iter().map(|(n, _)| n).collect();
    let after_names: Vec<&String> = after.iter().map(|(n, _)| n).collect();
    if before_names.len() != after_names.len()
        || before_names.iter().any(|n| !after_names.contains(n))
    {
        return Err(SdffError("非图元数据发生变化，已阻止输出".into()));
    }
    for (name, bytes) in &before {
        if name != "Shape" {
            let other = after.iter().find(|(n, _)| n == name).map(|(_, d)| d);
            if other != Some(bytes) {
                return Err(SdffError("非图元数据发生变化，已阻止输出".into()));
            }
        }
    }
    std::fs::create_dir_all(&output_dir).map_err(|e| SdffError(format!("{}: {e}", output_dir.display())))?;
    let mut index = 1;
    let target = loop {
        let file_name = if index == 1 {
            source
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        } else {
            let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or("out");
            let ext = source.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
            format!("{stem} ({index}){ext}")
        };
        let target = output_dir.join(file_name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(&data).map_err(|e| SdffError(format!("{}: {e}", target.display())))?;
                break target;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => index += 1,
            Err(e) => return Err(SdffError(format!("{}: {e}", target.display()))),
        }
    };
    Ok(FileOutcome {
        status: "done".into(),
        stats,
        detail: format!("已生成副本{warning}"),
        output: Some(target),
    })
}