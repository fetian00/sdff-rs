//! 位号规范化（`位号规范/src/tag_norm.py` + `sdf_writer.py` 的 Rust 移植）。
//!
//! 与 `sdff::container` 不同，这里采用**保留重复键**的 TLV 记录模型
//! （`lstShape` 中大量重名 `RefTemplate` 记录不能被折叠），
//! 文件读写语义与 Python `sdf_writer.PicFile` 对齐：
//!   - 未改动的流复用原始压缩字节；
//!   - 目录顺序/头部/间隙/尾部原样保留；改动流按 flag bit0 压缩。
//!
//! 规则：
//!   - 显示槽 → 功能号 + 分隔符2 + 数字（不带站号）
//!   - 数据槽 → [站号 + 分隔符1] + 显示槽（站号留空时省略分隔符1）
//!   - Tag 流 → 保留已有非 VALUE 绑定 + 每面板登记 数据槽.PV，去重；ani 移除含 VALUE 的条目

use std::collections::HashMap;
use std::path::Path;

use crate::container::{deflate, inflate, Result, SdffError};
use crate::gbk::{gbk_decode, gbk_encode};

pub const PANEL_KW: [&str; 3] = ["datalink", "面板", "数值"];
pub const HEADS: [&str; 52] = [
    "TIAS", "PIAS", "PDIA", "TDUS", "LIAS", "FICA", "PICA", "LICA", "TICA", "PDI", "TIA", "PIA",
    "LIA", "FIA", "PUS", "FIQ", "FIC", "PIC", "TIC", "LIC", "HIC", "FIS", "ZIA", "PIS", "LIS",
    "HE", "UA", "TF", "VF", "UF", "VL", "TI", "PI", "LI", "FI", "AI", "ZI", "VI", "SI", "XI",
    "YI", "GI", "V", "L", "T", "P", "F", "Z", "S", "X", "Y", "G",
];
const BLACKLIST: [&str; 13] = [
    "PID", "NAME", "VALUE", "MANUAL", "MOTOR", "STARUN", "STASTOP", "STACLS", "STAOPN", "TRIP",
    "SWAM", "FAIL", "FLAG",
];

// ============================ TLV 记录模型 ============================

#[derive(Debug, Clone, PartialEq)]
pub enum RVal {
    Int(i32),
    Double(f64),
    Byte(u8),
    /// 0x02 原始字节（通常含末尾 NUL）
    Str(Vec<u8>),
    /// 0x05 blob: (flag, data)
    Blob(u8, Vec<u8>),
    Recs(Vec<Rec>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rec {
    pub tag: u8,
    pub name: String,
    pub val: RVal,
}

impl Rec {
    pub fn str_val(&self) -> Option<String> {
        if self.tag == 0x02 {
            if let RVal::Str(b) = &self.val {
                let cut = b.iter().position(|&x| x == 0).unwrap_or(b.len());
                return Some(gbk_decode(&b[..cut]));
            }
        }
        None
    }
    pub fn int_val(&self) -> Option<i64> {
        if matches!(self.tag, 0x10 | 0x08) {
            match &self.val {
                RVal::Int(v) => return Some(*v as i64),
                RVal::Byte(v) => return Some(*v as i64),
                _ => {}
            }
        }
        None
    }
    pub fn recs(&self) -> Option<&Vec<Rec>> {
        match &self.val {
            RVal::Recs(v) => Some(v),
            _ => None,
        }
    }
    pub fn recs_mut(&mut self) -> Option<&mut Vec<Rec>> {
        match &mut self.val {
            RVal::Recs(v) => Some(v),
            _ => None,
        }
    }
}

pub fn find<'a>(recs: &'a [Rec], name: &str) -> Option<&'a Rec> {
    recs.iter().find(|r| r.name == name)
}
pub fn find_mut<'a>(recs: &'a mut [Rec], name: &str) -> Option<&'a mut Rec> {
    recs.iter_mut().find(|r| r.name == name)
}
pub fn get_str(recs: &[Rec], name: &str) -> String {
    find(recs, name).and_then(|r| r.str_val()).unwrap_or_default()
}
pub fn get_int(recs: &[Rec], name: &str) -> i64 {
    find(recs, name).and_then(|r| r.int_val()).unwrap_or(0)
}
pub fn set_str(recs: &mut Vec<Rec>, name: &str, value: &str) {
    let mut payload = gbk_encode(value);
    payload.push(0);
    if let Some(r) = find_mut(recs, name) {
        r.val = RVal::Str(payload);
        r.tag = 0x02;
    } else {
        recs.push(Rec { tag: 0x02, name: name.to_string(), val: RVal::Str(payload) });
    }
}

pub fn parse_records(buf: &[u8], mut pos: usize, end: usize) -> Result<Vec<Rec>> {
    let mut items = Vec::new();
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
            .ok_or_else(|| SdffError("记录名缺少终止符".into()))?;
        let name = gbk_decode(&buf[pos..stop]);
        pos = stop + 1;
        let val = match tag {
            0x10 => {
                if pos + 4 > end {
                    return Err(SdffError("truncated int32".into()));
                }
                let v = i32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                pos += 4;
                RVal::Int(v)
            }
            0x01 => {
                if pos + 8 > end {
                    return Err(SdffError("truncated double".into()));
                }
                let v = f64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap());
                pos += 8;
                RVal::Double(v)
            }
            0x08 => {
                if pos + 1 > end {
                    return Err(SdffError("truncated byte".into()));
                }
                let v = buf[pos];
                pos += 1;
                RVal::Byte(v)
            }
            0x02 => {
                if pos + 4 > end {
                    return Err(SdffError("truncated string len".into()));
                }
                let n = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4;
                if pos + n > end {
                    return Err(SdffError("truncated string".into()));
                }
                let v = buf[pos..pos + n].to_vec();
                pos += n;
                RVal::Str(v)
            }
            0x05 => {
                if pos + 4 > end {
                    return Err(SdffError("truncated blob len".into()));
                }
                let n = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4;
                if pos + 1 + n > end {
                    return Err(SdffError("truncated blob".into()));
                }
                let flag = buf[pos];
                let data = buf[pos + 1..pos + 1 + n].to_vec();
                pos += 1 + n;
                RVal::Blob(flag, data)
            }
            0x03 | 0x04 => {
                if pos + 4 > end {
                    return Err(SdffError("truncated container len".into()));
                }
                let size = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
                if size < 5 || pos + size > end {
                    return Err(SdffError(format!("container size invalid at {pos} size={size} end={end}")));
                }
                let children = parse_records(buf, pos + 4, pos + size - 1)?;
                pos += size;
                RVal::Recs(children)
            }
            other => return Err(SdffError(format!("unknown tag 0x{other:02x} for {name:?}"))),
        };
        items.push(Rec { tag, name, val });
    }
    Ok(items)
}

fn parse_stream(raw: &[u8]) -> Result<Vec<Rec>> {
    if raw.len() < 4 {
        return Err(SdffError("stream too short".into()));
    }
    let total = u32::from_le_bytes(raw[0..4].try_into().unwrap()) as usize;
    parse_records(raw, 4, total.min(raw.len()))
}

fn enc(rec: &Rec, out: &mut Vec<u8>) -> Result<()> {
    let mut name = gbk_encode(&rec.name);
    name.push(0);
    match &rec.val {
        RVal::Int(v) => {
            out.push(0x10);
            out.extend_from_slice(&name);
            out.extend_from_slice(&v.to_le_bytes());
        }
        RVal::Double(v) => {
            out.push(0x01);
            out.extend_from_slice(&name);
            out.extend_from_slice(&v.to_le_bytes());
        }
        RVal::Byte(v) => {
            out.push(0x08);
            out.extend_from_slice(&name);
            out.push(*v);
        }
        RVal::Str(b) => {
            out.push(0x02);
            out.extend_from_slice(&name);
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
        RVal::Blob(flag, data) => {
            out.push(0x05);
            out.extend_from_slice(&name);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.push(*flag);
            out.extend_from_slice(data);
        }
        RVal::Recs(children) => {
            let mut body = Vec::new();
            for c in children {
                enc(c, &mut body)?;
            }
            let size = 4 + body.len() + 1;
            out.push(rec.tag);
            out.extend_from_slice(&name);
            out.extend_from_slice(&(size as u32).to_le_bytes());
            out.extend_from_slice(&body);
            out.push(0);
        }
    }
    Ok(())
}

pub fn serialize_stream(records: &[Rec]) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    for r in records {
        enc(r, &mut body)?;
    }
    let total = 4 + body.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

// ============================ PicFile ============================

struct Entry {
    name: String,
    offset: usize,
    flag: u64,
    plain: u64,
}

pub struct PicFile {
    raw: Vec<u8>,
    header: Vec<u8>,
    entries: Vec<Entry>,
    streams: HashMap<String, Vec<Rec>>,
    raw_streams: HashMap<String, Vec<u8>>,
    orig_blob: HashMap<String, Vec<u8>>,
    flags: HashMap<String, u64>,
    spans: HashMap<String, (usize, usize)>,
    head_pad: Vec<u8>,
    gap_after: HashMap<String, Vec<u8>>,
    trailing: Vec<u8>,
    order: Vec<String>,
}

fn entry_name(entry: &[u8]) -> String {
    let mut units = Vec::new();
    for k in (0..0x40).step_by(2) {
        let u = [entry[k], entry[k + 1]];
        if u == [0, 0] {
            break;
        }
        units.push(u16::from_le_bytes(u));
    }
    String::from_utf16_lossy(&units)
}

impl PicFile {
    pub fn open(path: &Path) -> Result<Self> {
        let data = std::fs::read(path).map_err(|e| SdffError(format!("{}: {e}", path.display())))?;
        Self::from_bytes(data)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        if data.len() < 0x40 || &data[..4] != b"SDFF" {
            return Err(SdffError("不是支持的 SDFF 格式 PIC 文件".into()));
        }
        let header = data[..0x40].to_vec();
        let count = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let b = 0x40 + i * 0x80;
            if b + 0x80 > data.len() {
                return Err(SdffError("目录项越界".into()));
            }
            let entry = &data[b..b + 0x80];
            let name = entry_name(entry);
            let offset = u64::from_le_bytes(entry[0x50..0x58].try_into().unwrap()) as usize;
            let flag = u64::from_le_bytes(entry[0x58..0x60].try_into().unwrap());
            let plain = u64::from_le_bytes(entry[0x60..0x68].try_into().unwrap());
            entries.push(Entry { name, offset, flag, plain });
        }
        let mut streams = HashMap::new();
        let mut raw_streams = HashMap::new();
        let mut orig_blob = HashMap::new();
        let mut flags = HashMap::new();
        let mut spans = HashMap::new();
        for e in &entries {
            let off = e.offset;
            if off + 4 > data.len() {
                return Err(SdffError("流偏移越界".into()));
            }
            let stored = u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
            if off + 4 + stored > data.len() {
                return Err(SdffError("流长度越界".into()));
            }
            let blob = data[off..off + 4 + stored].to_vec();
            spans.insert(e.name.clone(), (off, off + 4 + stored));
            orig_blob.insert(e.name.clone(), blob);
            flags.insert(e.name.clone(), e.flag);
            let body = &data[off + 4..off + 4 + stored];
            let payload = if e.flag & 1 != 0 {
                let (dec, _) = inflate(body)?;
                dec
            } else {
                body.to_vec()
            };
            let recs = parse_stream(&payload)?;
            raw_streams.insert(e.name.clone(), payload);
            streams.insert(e.name.clone(), recs);
        }
        let mut order_idx: Vec<usize> = (0..entries.len()).collect();
        order_idx.sort_by_key(|&i| entries[i].offset);
        let dir_end = 0x40 + count * 0x80;
        let first_off = order_idx.first().map(|&i| entries[i].offset).unwrap_or(data.len());
        let head_pad = data[dir_end.min(data.len())..first_off.min(data.len())].to_vec();
        let mut gap_after = HashMap::new();
        for (k, &idx) in order_idx.iter().enumerate() {
            let name = &entries[idx].name;
            let (_s, t) = spans[name];
            if let Some(&nxt_idx) = order_idx.get(k + 1) {
                let nxt = entries[nxt_idx].offset;
                if nxt > t {
                    gap_after.insert(name.clone(), data[t..nxt].to_vec());
                }
            }
        }
        let trailing = if let Some(&last) = order_idx.last() {
            let (_s, t) = spans[&entries[last].name];
            data[t..].to_vec()
        } else {
            Vec::new()
        };
        let order = order_idx.iter().map(|&i| entries[i].name.clone()).collect();
        Ok(Self {
            raw: data,
            header,
            entries,
            streams,
            raw_streams,
            orig_blob,
            flags,
            spans,
            head_pad,
            gap_after,
            trailing,
            order,
        })
    }

    fn blob(&mut self, name: &str, compress: bool) -> Result<Vec<u8>> {
        let mut raw = serialize_stream(&self.streams[name])?;
        if let Some(orig) = self.raw_streams.get(name) {
            if raw.len() < orig.len() {
                raw.resize(orig.len(), 0);
            }
            let n = raw.len() as u32;
            raw[0..4].copy_from_slice(&n.to_le_bytes());
        }
        if raw == self.raw_streams[name] {
            return Ok(self.orig_blob[name].clone());
        }
        let body = if compress { deflate(&raw)? } else { raw };
        let flag = self.flags[name];
        self.flags.insert(name.to_string(), if compress { flag | 1 } else { flag & !1 });
        let mut out = Vec::with_capacity(4 + body.len());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }

    pub fn build(&mut self, compress: bool) -> Result<Vec<u8>> {
        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        for n in self.order.clone() {
            let b = self.blob(&n, compress)?;
            blobs.insert(n, b);
        }
        let mut offs: HashMap<String, usize> = HashMap::new();
        let mut pos = 0x40 + self.entries.len() * 0x80 + self.head_pad.len();
        let dir_end = 0x40 + self.entries.len() * 0x80;
        for n in &self.order {
            if pos < dir_end {
                return Err(SdffError("stream overlap: layout invalid".into()));
            }
            offs.insert(n.clone(), pos);
            pos += blobs[n].len() + self.gap_after.get(n).map(|g| g.len()).unwrap_or(0);
        }
        let mut out = self.header.clone();
        for e in &self.entries {
            let mut entry = vec![0u8; 0x80];
            let nm: Vec<u16> = e.name.encode_utf16().collect();
            let mut bytes = Vec::with_capacity(nm.len() * 2);
            for u in &nm {
                bytes.extend_from_slice(&u.to_le_bytes());
            }
            let n = bytes.len().min(0x40);
            entry[..n].copy_from_slice(&bytes[..n]);
            entry[0x50..0x58].copy_from_slice(&(offs[&e.name] as u64).to_le_bytes());
            entry[0x58..0x60].copy_from_slice(&self.flags[&e.name].to_le_bytes());
            let mut plain_len = serialize_stream(&self.streams[&e.name])?.len();
            if let Some(orig) = self.raw_streams.get(&e.name) {
                if plain_len < orig.len() {
                    plain_len = orig.len();
                }
            }
            let plain_len = plain_len as u64;
            entry[0x60..0x68].copy_from_slice(&plain_len.to_le_bytes());
            out.extend_from_slice(&entry);
        }
        out.extend_from_slice(&self.head_pad);
        for n in &self.order {
            out.extend_from_slice(&blobs[n]);
            if let Some(g) = self.gap_after.get(n) {
                out.extend_from_slice(g);
            }
        }
        out.extend_from_slice(&self.trailing);
        let _ = &self.raw;
        let _ = &self.spans;
        Ok(out)
    }

    pub fn raw_stream(&self, name: &str) -> Option<&Vec<u8>> {
        self.raw_streams.get(name)
    }

    pub fn stream(&self, name: &str) -> Option<&Vec<Rec>> {
        self.streams.get(name)
    }
    pub fn stream_mut(&mut self, name: &str) -> Option<&mut Vec<Rec>> {
        self.streams.get_mut(name)
    }
    pub fn order(&self) -> &[String] {
        &self.order
    }
}

// ============================ 位号规则 ============================

fn is_digit(c: u8) -> bool {
    c.is_ascii_digit()
}

pub fn heads_sorted() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = HEADS.to_vec();
    v.sort_by(|a, b| b.len().cmp(&a.len()));
    v
}

/// `_split_tag`：TIC_10705 / TIC-10705 / TIC10705 → (TIC, 10705)；识别不了 → None
pub fn split_tag(v: &str) -> Option<(String, String)> {
    let s = v.trim();
    if s.is_empty() {
        return None;
    }
    let b = s.as_bytes();
    // 0) 缺功能字母：P/T/L/F 直接跟 3 位以上数字 → 补 I
    if matches!(b[0], b'P' | b'T' | b'L' | b'F') {
        let mut n = 0;
        let mut i = 1;
        while i < b.len() && is_digit(b[i]) {
            n += 1;
            i += 1;
        }
        if n >= 3 {
            return Some((format!("{}I", b[0] as char), s[1..].to_string()));
        }
    }
    // 1) 已知功能代号表（最长优先），可选一个分隔符，随后必须是数字
    for h in heads_sorted() {
        if let Some(rest) = s.strip_prefix(h) {
            let rb0 = rest.as_bytes();
            let skip = !rb0.is_empty() && matches!(rb0[0], b'-' | b'_' | b' ');
            let rb = if skip { &rb0[1..] } else { rb0 };
            if !rb.is_empty() && is_digit(rb[0]) {
                let start = s.len() - rb.len();
                return Some((h.to_string(), s[start..].to_string()));
            }
        }
    }
    // 2) OCR 修正：PL/TL/FL/AL/GL 的 L 实为 I
    if b.len() >= 3 && matches!(b[0], b'P' | b'T' | b'F' | b'A' | b'G') && b[1] == b'L' {
        let mut i = 2;
        if i < b.len() && matches!(b[i], b'-' | b'_' | b' ') {
            i += 1;
        }
        if i < b.len() && is_digit(b[i]) {
            return Some((format!("{}I", b[0] as char), s[i..].to_string()));
        }
    }
    // 3) 泛化：2~4 个大写字母 + 可选分隔符 + ≥3 位数字（黑名单兜底）
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_uppercase() {
        i += 1;
    }
    if (2..=4).contains(&i) {
        let letters = i;
        let mut j = i;
        if j < b.len() && matches!(b[j], b'-' | b'_' | b' ') {
            j += 1;
        }
        let mut nd = 0;
        let mut k = j;
        while k < b.len() && is_digit(b[k]) {
            nd += 1;
            k += 1;
        }
        if nd >= 3 {
            let head = &s[..letters];
            if !BLACKLIST.contains(&head) {
                return Some((head.to_string(), s[j..].to_string()));
            }
        }
    }
    None
}

pub fn format_tags(
    head: &str,
    number: &str,
    prefix: &str,
    prefix_sep: &str,
    number_sep: &str,
) -> (String, String) {
    let display = format!("{head}{number_sep}{number}");
    let data = if prefix.is_empty() {
        display.clone()
    } else {
        format!("{prefix}{prefix_sep}{display}")
    };
    (display, data)
}

pub fn canonical_tag(v: &str) -> String {
    v.trim()
        .chars()
        .filter(|c| !matches!(c, '-' | '_') && !c.is_whitespace())
        .collect()
}

fn re_data_ph(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && is_digit(b[i]) && i < 4 {
        i += 1;
    }
    if i < 2 {
        return false;
    }
    let mut letters = 0;
    while i < b.len() && b[i].is_ascii_uppercase() {
        i += 1;
        letters += 1;
    }
    if letters == 0 {
        return false;
    }
    i < b.len() && is_digit(b[i])
}

fn re_numeric(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| is_digit(c) || c == b'.')
}

fn re_trailing_digit_x(rest: &str) -> bool {
    let b = rest.as_bytes();
    b.len() >= 2 && is_digit(b[b.len() - 2]) && b[b.len() - 1] == b'X'
}

fn is_panel(recs: &[Rec]) -> bool {
    let tpl = get_str(recs, "strRefTemplatePath").replace('\\', "/").to_lowercase();
    PANEL_KW.iter().any(|k| tpl.contains(k))
}

struct PanelInfo {
    disp_key: String,
    disp_idx: usize,
    data_keys: Vec<String>,
}

fn panel_info(recs: &[Rec]) -> Option<PanelInfo> {
    let n = get_int(recs, "nTagReplaceCount").max(0) as usize;
    let mut olds = Vec::with_capacity(n);
    for i in 0..n {
        olds.push(get_str(recs, &format!("OldTag{i}")));
    }
    let keys: Vec<&str> = olds.iter().map(|s| s.as_str()).collect();
    let mut disp_key: Option<String> = None;
    let mut data_keys = Vec::new();
    for o in &olds {
        if matches!(o.as_str(), "NAME" | "PIC10101" | "FIQ" | "MANUAL") {
            disp_key = Some(o.clone());
        } else if o == "PID" && keys.contains(&"VALUE") {
            disp_key = Some(o.clone());
        } else if o == "VALUE" || re_data_ph(o) {
            data_keys.push(o.clone());
        }
    }
    let disp_key = disp_key?;
    let disp_idx = olds.iter().position(|o| *o == disp_key)?;
    Some(PanelInfo { disp_key, disp_idx, data_keys })
}

/// `_walk`：遍历 lstShape 记录（遇到 `shapes` 子容器继续下钻）
fn walk_shapes<'a>(items: &'a [Rec], out: &mut Vec<&'a Rec>) {
    for it in items {
        out.push(it);
        if let Some(sub) = it.recs().and_then(|c| find(c, "shapes")) {
            if let Some(children) = sub.recs() {
                walk_shapes(children, out);
            }
        }
    }
}

// ============================ 扫描 ============================

#[derive(Debug, Clone)]
pub struct PanelScan {
    pub tag: String,
    pub state: String, // ok / unfilled / numeric
    pub tpl: String,
    pub has_data: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ScanResult {
    pub panels: Vec<PanelScan>,
    pub unknown: usize,
}

pub fn scan_pic(path: &Path) -> Result<ScanResult> {
    let pf = PicFile::open(path)?;
    let mut res = ScanResult::default();
    let Some(shape) = pf.stream("Shape") else { return Ok(res) };
    let Some(lst) = find(shape, "lstShape") else { return Ok(res) };
    let Some(items) = lst.recs() else { return Ok(res) };
    let mut all = Vec::new();
    walk_shapes(items, &mut all);
    for it in all {
        let Some(recs) = it.recs() else { continue };
        let name = get_str(recs, "name");
        if !name.starts_with("RefTemplate") || !is_panel(recs) {
            continue;
        }
        let Some(info) = panel_info(recs) else {
            res.unknown += 1;
            continue;
        };
        let tpl = get_str(recs, "strRefTemplatePath").replace('\\', "/");
        let disp = get_str(recs, &format!("NewTag{}", info.disp_idx));
        let state = if disp.is_empty() || disp == info.disp_key {
            "unfilled"
        } else if re_numeric(&disp) {
            "numeric"
        } else {
            "ok"
        };
        res.panels.push(PanelScan {
            tag: if disp.is_empty() { info.disp_key.clone() } else { disp },
            state: state.to_string(),
            tpl,
            has_data: !info.data_keys.is_empty(),
        });
    }
    Ok(res)
}

// ============================ 规范化 ============================

#[derive(Debug, Clone, Default)]
pub struct NormStats {
    pub disp: usize,
    pub data: usize,
    pub tag_add: usize,
    pub ani_rm: usize,
    pub skipped: Vec<String>,
    pub size: usize,
    /// (原显示槽, 新显示槽, 新数据槽)
    pub changes: Vec<(String, String, String)>,
}

#[derive(Debug, Clone)]
pub struct NormOptions {
    pub prefix: String,
    pub prefix_sep: String,
    pub number_sep: String,
}

impl Default for NormOptions {
    fn default() -> Self {
        Self { prefix: String::new(), prefix_sep: "-".into(), number_sep: "-".into() }
    }
}

fn rewrite_tag_stream(pf: &mut PicFile, data_names: &[String], stat: &mut NormStats) {
    if data_names.is_empty() {
        return;
    }
    let Some(tag_stream) = pf.stream_mut("Tag") else { return };
    if let Some(t) = find_mut(tag_stream, "tag") {
        let cur: Vec<String> = t
            .recs()
            .map(|v| v.iter().filter(|r| r.tag == 0x02).filter_map(|r| r.str_val()).collect())
            .unwrap_or_default();
        let keep: Vec<String> = cur.into_iter().filter(|x| !x.starts_with("VALUE")).collect();
        let mut merged: Vec<String> = Vec::new();
        for k in &keep {
            if !merged.contains(k) {
                merged.push(k.clone());
            }
        }
        for v in data_names {
            let item = format!("{v}.PV");
            if !merged.contains(&item) {
                merged.push(item);
            }
        }
        stat.tag_add = merged.len().saturating_sub(keep.len());
        let new_recs: Vec<Rec> = merged
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                let mut b = gbk_encode(&s);
                b.push(0);
                Rec { tag: 0x02, name: i.to_string(), val: RVal::Str(b) }
            })
            .collect();
        t.val = RVal::Recs(new_recs);
    }
    if let Some(a) = find_mut(tag_stream, "ani") {
        let cur: Vec<String> = a
            .recs()
            .map(|v| v.iter().filter(|r| r.tag == 0x02).filter_map(|r| r.str_val()).collect())
            .unwrap_or_default();
        let ka: Vec<String> = cur.iter().filter(|s| !s.contains("VALUE")).cloned().collect();
        stat.ani_rm = cur.len().saturating_sub(ka.len());
        let new_recs: Vec<Rec> = ka
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                let mut b = gbk_encode(&s);
                b.push(0);
                Rec { tag: 0x02, name: i.to_string(), val: RVal::Str(b) }
            })
            .collect();
        a.val = RVal::Recs(new_recs);
    }
}

pub fn normalize_doc(pf: &mut PicFile, opts: &NormOptions) -> Result<NormStats> {
    for sep in [&opts.prefix_sep, &opts.number_sep] {
        if !matches!(sep.as_str(), "-" | "_" | "") {
            return Err(SdffError("分隔符只能是 '-'、'_' 或空字符串".into()));
        }
    }
    let mut stat = NormStats::default();
    let mut data_names: Vec<String> = Vec::new();
    let mut changes: Vec<(String, String, String)> = Vec::new();
    if let Some(shape) = pf.stream_mut("Shape") {
        let mut all_idx: Vec<Vec<usize>> = Vec::new();
        if let Some(lst) = find(shape, "lstShape") {
            if let Some(items) = lst.recs() {
                // 记录路径（顶层索引 + 子索引链）
                collect_paths(items, &mut Vec::new(), &mut all_idx);
            }
        }
        for path in all_idx {
            let Some(target) = get_mut_path(shape, &path) else { continue };
            let Some(recs) = target.recs_mut() else { continue };
            normalize_panel(recs, opts, &mut stat, &mut data_names, &mut changes);
        }
    }
    rewrite_tag_stream(pf, &data_names, &mut stat);
    stat.changes = changes;
    Ok(stat)
}

fn collect_paths(items: &[Rec], prefix: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    for (i, it) in items.iter().enumerate() {
        prefix.push(i);
        out.push(prefix.clone());
        if let Some(sub) = it.recs().and_then(|c| find(c, "shapes")) {
            if let Some(children) = sub.recs() {
                collect_paths(children, prefix, out);
            }
        }
        prefix.pop();
    }
}

/// 顶层 lstShape 项下标为 path[0]，其后每个子项位于上一级 Recs 的 `shapes` 递归中；
/// 由于路径按「shapes 容器的 children」展开，这里逐级 find("shapes") 再取子项。
fn get_mut_path<'a>(shape: &'a mut Vec<Rec>, path: &[usize]) -> Option<&'a mut Rec> {
    let lst = find_mut(shape, "lstShape")?;
    let siblings = lst.recs_mut()?;
    let mut cur = siblings.get_mut(*path.first()?)?;
    for &idx in &path[1..] {
        let recs = cur.recs_mut()?;
        let shapes_child = find_mut(recs, "shapes")?;
        cur = shapes_child.recs_mut()?.get_mut(idx)?;
    }
    Some(cur)
}

fn normalize_panel(
    recs: &mut Vec<Rec>,
    opts: &NormOptions,
    stat: &mut NormStats,
    data_names: &mut Vec<String>,
    changes: &mut Vec<(String, String, String)>,
) {
    let name = get_str(recs, "name");
    if !name.starts_with("RefTemplate") || !is_panel(recs) {
        return;
    }
    let Some(info) = panel_info(recs) else { return };
    let disp = get_str(recs, &format!("NewTag{}", info.disp_idx));
    if disp.is_empty() || disp == info.disp_key || re_numeric(&disp) {
        if !disp.is_empty() && disp != info.disp_key {
            stat.skipped.push(disp);
        }
        return;
    }
    let Some((head, mut rest)) = split_tag(&disp) else {
        stat.skipped.push(disp);
        return;
    };
    if re_trailing_digit_x(&rest) {
        rest.truncate(rest.len() - 1);
    }
    let (new_disp, new_data) = format_tags(&head, &rest, &opts.prefix, &opts.prefix_sep, &opts.number_sep);
    if disp != new_disp {
        let key = format!("NewTag{}", info.disp_idx);
        set_str(recs, &key, &new_disp);
        stat.disp += 1;
    }
    let n = get_int(recs, "nTagReplaceCount").max(0) as usize;
    let mut has_data = false;
    for dk in &info.data_keys {
        let mut idx = None;
        for i in 0..n {
            if get_str(recs, &format!("OldTag{i}")) == *dk {
                idx = Some(i);
                break;
            }
        }
        if let Some(i) = idx {
            let key = format!("NewTag{i}");
            if get_str(recs, &key) != new_data {
                set_str(recs, &key, &new_data);
                stat.data += 1;
            }
            has_data = true;
        }
    }
    if has_data {
        data_names.push(new_data.clone());
    }
    changes.push((disp, new_disp, if has_data { new_data } else { String::new() }));
}

/// 规范化单个 .pic 并写副本
pub fn normalize_pic(src: &Path, dst: &Path, opts: &NormOptions) -> Result<NormStats> {
    let mut pf = PicFile::open(src)?;
    let mut stat = normalize_doc(&mut pf, opts)?;
    let data = pf.build(true)?;
    stat.size = data.len();
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| SdffError(format!("{}: {e}", parent.display())))?;
        }
    }
    std::fs::write(dst, data).map_err(|e| SdffError(format!("{}: {e}", dst.display())))?;
    Ok(stat)
}
