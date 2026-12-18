//! dcs-pic-restore skill 工具的 Rust 移植（第一批）：
//!   - slotspec：模板槽位配方 + 槽区读写（inplace/rebuild）
//!   - swap_template：换模板型号（只改 strRefTemplatePath，list / check / apply）
//!   - bind_valves：调节阀位号绑定（spec / apply）
//!
//! 全部基于 `crate::tag_norm` 的重复键保留 TLV/PicFile（对齐 skill 的 `pic_serializer.py`），
//! 只写目标副本，绝不覆盖源文件。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::container::{Result, SdffError};
use crate::gbk::{gbk_decode, gbk_encode};
use crate::tag_norm::{find, find_mut, get_int, get_str, set_str, PicFile, RVal, Rec};

// ============================ 槽位配方（slotspec.py） ============================

pub const RECIPES: [(&str, &str, &[(&str, &str)]); 10] = [
    ("AI", "datalink_AI点显示", &[("X", "X"), ("VALUE", "{tag}"), ("NAME", "{disp}")]),
    (
        "PID",
        "datalink_PID控制",
        &[
            ("A", "A"),
            ("M", "M"),
            ("PIC10101", "{disp}"),
            ("1110PIC10101", "{tag}"),
            ("X", "X"),
            ("C", "C"),
            ("S", "S"),
        ],
    ),
    (
        "MANUAL",
        "datalink_手操器",
        &[("A", "A"), ("MANUAL", "{disp}"), ("M", "M"), ("VALUE", "{tag}"), ("S", "S")],
    ),
    ("ACC", "datalink_流量累积", &[("FIQ", "{disp}"), ("VALUE", "{tag}")]),
    ("DIO", "DIO_21V_FC", &[("DIO21V", "{tag}")]),
    ("MOTOR", "MOTOR.template", &[("A", "A"), ("MOTOR", "{tag}"), ("M", "M"), ("L", "L")]),
    ("VALVE", "CVLV_", &[("VALUE", "{tag}")]),
    ("BAR", "V_BAR_LIC", &[("1118_LICA_10702", "{tag}")]),
    ("V_BAR", "V_BAR", &[("1118_LI_10401", "{tag}")]),
    ("STATE", "手自动状态", &[("207_HIC_4003_116", "{tag}")]),
];

pub fn kind_of(path: &str) -> &'static str {
    for (kind, mat, _) in RECIPES.iter() {
        if path.contains(mat) {
            return kind;
        }
    }
    ""
}

pub fn recipe_of(kind: &str) -> &'static [(&'static str, &'static str)] {
    for (k, _, slots) in RECIPES.iter() {
        if *k == kind {
            return slots;
        }
    }
    &[]
}

pub fn display_slot(kind: &str) -> &'static str {
    for (old, new) in recipe_of(kind) {
        if *new == "{disp}" {
            return old;
        }
    }
    ""
}

pub fn tag_slot(kind: &str) -> &'static str {
    for (old, new) in recipe_of(kind) {
        if *new == "{tag}" {
            return old;
        }
    }
    ""
}

/// 属性值字符串化（复制 slotspec.val 的行为：字符串取 GBK 文本，数值取十进制文本）
fn val_str(recs: &[Rec], key: &str) -> String {
    match find(recs, key) {
        None => String::new(),
        Some(r) => match &r.val {
            RVal::Str(_) => r.str_val().unwrap_or_default(),
            RVal::Int(i) => i.to_string(),
            RVal::Double(f) => {
                if f.fract() == 0.0 {
                    format!("{}", *f as i64)
                } else {
                    format!("{f}")
                }
            }
            RVal::Byte(b) => b.to_string(),
            _ => String::new(),
        },
    }
}

pub fn count_of(recs: &[Rec]) -> usize {
    match find(recs, "nTagReplaceCount") {
        Some(r) => match r.val {
            RVal::Int(i) => i.max(0) as usize,
            RVal::Byte(b) => b as usize,
            _ => 0,
        },
        None => 0,
    }
}

pub fn slot(recs: &[Rec], key: &str) -> String {
    for i in 0..count_of(recs) {
        if val_str(recs, &format!("OldTag{i}")) == key {
            return val_str(recs, &format!("NewTag{i}"));
        }
    }
    String::new()
}

pub fn slot_pairs(recs: &[Rec]) -> Vec<(String, String)> {
    (0..count_of(recs))
        .map(|i| (val_str(recs, &format!("OldTag{i}")), val_str(recs, &format!("NewTag{i}"))))
        .collect()
}

pub fn bound(recs: &[Rec]) -> bool {
    let ts = tag_slot(kind_of(&val_str(recs, "strRefTemplatePath")));
    if !ts.is_empty() {
        let new = slot(recs, ts);
        return !new.is_empty() && new != ts;
    }
    if count_of(recs) == 0 {
        return false;
    }
    slot_pairs(recs).into_iter().any(|(old, new)| !new.is_empty() && new != old)
}

pub fn is_taglike(t: &str) -> bool {
    let t = t.trim();
    if t.is_empty() || t.len() > 24 {
        return false;
    }
    let b = t.as_bytes();
    let mut ok = true;
    let mut prev_sep = true;
    for &c in b {
        if c.is_ascii_alphanumeric() {
            prev_sep = false;
        } else if (c == b'-' || c == b'_') && !prev_sep {
            prev_sep = true;
        } else {
            ok = false;
            break;
        }
    }
    if !ok || prev_sep {
        return false;
    }
    t.bytes().any(|c| c.is_ascii_alphabetic()) && t.bytes().any(|c| c.is_ascii_digit())
}

fn gb(s: &str) -> Vec<u8> {
    let mut b = gbk_encode(s);
    b.push(0);
    b
}

/// 重写槽区：槽名与顺序一致时只改值（inplace）；否则整体重建（rebuild）。
/// 返回 "inplace" / "rebuild"
pub fn set_slots(node_recs: &mut Vec<Rec>, pairs: &[(&str, &str)]) -> Result<&'static str> {
    let attrs: &mut Vec<Rec> = &mut *node_recs;
    let n = count_of(attrs);
    let mut olds: Vec<Option<String>> = Vec::new();
    for i in 0..n {
        let o = find(attrs, &format!("OldTag{i}")).map(|r| r.str_val().unwrap_or_default());
        olds.push(o);
    }
    let want: Vec<&str> = pairs.iter().map(|(o, _)| *o).collect();
    let same = olds.len() == want.len()
        && olds
            .iter()
            .zip(want.iter())
            .all(|(a, b)| a.as_deref() == Some(*b));
    if same {
        for (i, (_, new)) in pairs.iter().enumerate() {
            let name = format!("NewTag{i}");
            if let Some(r) = find_mut(attrs, &name) {
                r.tag = 0x02;
                r.val = RVal::Str(gb(new));
            }
        }
        return Ok("inplace");
    }
    let is_slot_key = |name: &str| name.starts_with("OldTag") || name.starts_with("NewTag");
    // 原 OldTag0 的位置
    let base = attrs.iter().position(|r| r.name == "OldTag0");
    let keep: Vec<Rec> = attrs
        .iter()
        .filter(|r| !is_slot_key(&r.name))
        .cloned()
        .collect();
    let pos = match base {
        None => keep
            .iter()
            .position(|r| r.name == "dbScaleW")
            .map(|i| i + 1)
            .unwrap_or(keep.len()),
        Some(b) => {
            let prev = attrs[..b].iter().rev().find(|r| !is_slot_key(&r.name));
            match prev {
                None => 0,
                Some(p) => keep.iter().position(|r| r.name == p.name).map(|i| i + 1).unwrap_or(0),
            }
        }
    };
    let mut newattrs: Vec<Rec> = Vec::new();
    for (i, (old, new)) in pairs.iter().enumerate() {
        newattrs.push(Rec { tag: 0x02, name: format!("OldTag{i}"), val: RVal::Str(gb(old)) });
        newattrs.push(Rec { tag: 0x02, name: format!("NewTag{i}"), val: RVal::Str(gb(new)) });
    }
    let mut merged: Vec<Rec> = Vec::with_capacity(keep.len() + newattrs.len());
    merged.extend_from_slice(&keep[..pos.min(keep.len())]);
    merged.extend(newattrs);
    merged.extend_from_slice(&keep[pos.min(keep.len())..]);
    for r in merged.iter_mut() {
        if r.name == "nTagReplaceCount" {
            r.val = RVal::Int(pairs.len() as i32);
            r.tag = 0x10;
        }
    }
    *node_recs = merged;
    Ok("rebuild")
}

/// 面板信息快照
#[derive(Debug, Clone)]
pub struct PanelInfo {
    pub name: String,
    pub tpl: String,
    pub base: String,
    pub kind: String,
    pub x: i64,
    pub y: i64,
    pub tag: String,
    pub n: usize,
}

fn base_of(path: &str) -> String {
    let p = path.replace('/', "\\");
    let file = p.rsplit('\\').next().unwrap_or(&p);
    match file.rfind('.') {
        Some(i) => file[..i].to_string(),
        None => file.to_string(),
    }
}

pub(crate) fn is_panel_container(recs: &[Rec]) -> bool {
    recs.iter().any(|r| r.name == "strRefTemplatePath" && !matches!(r.val, RVal::Recs(_)))
}

fn panel_from(recs: &[Rec]) -> PanelInfo {
    let tpl = val_str(recs, "strRefTemplatePath");
    let kind = kind_of(&tpl).to_string();
    let tag = if kind.is_empty() { String::new() } else { slot(recs, tag_slot(&kind)) };
    let xf = val_str(recs, "posX").parse::<f64>().unwrap_or(0.0);
    let yf = val_str(recs, "posY").parse::<f64>().unwrap_or(0.0);
    PanelInfo {
        name: val_str(recs, "name"),
        base: base_of(&tpl),
        tpl,
        kind,
        x: xf as i64,
        y: yf as i64,
        tag,
        n: count_of(recs),
    }
}

fn walk_panels<'a>(recs: &'a [Rec], out: &mut Vec<&'a [Rec]>) {
    for r in recs {
        if matches!(r.tag, 0x03 | 0x04) {
            if let Some(children) = r.recs() {
                if is_panel_container(children) {
                    out.push(children);
                }
                walk_panels(children, out);
            }
        }
    }
}

fn walk_panels_mut<'a>(recs: &'a mut [Rec], f: &mut impl FnMut(&mut Vec<Rec>)) {
    for r in recs.iter_mut() {
        if matches!(r.tag, 0x03 | 0x04) {
            if let Some(children) = r.recs_mut() {
                if is_panel_container(children) {
                    f(children);
                }
                walk_panels_mut(children, f);
            }
        }
    }
}

fn shape_items(pf: &PicFile) -> Result<&Vec<Rec>> {
    let shape = pf.stream("Shape").ok_or_else(|| SdffError("没有 Shape 流".into()))?;
    let top = shape.get(0).and_then(|r| r.recs()).ok_or_else(|| SdffError("Shape 流结构异常".into()))?;
    Ok(top)
}

pub(crate) fn shape_items_mut(pf: &mut PicFile) -> Result<&mut Vec<Rec>> {
    let shape = pf.stream_mut("Shape").ok_or_else(|| SdffError("没有 Shape 流".into()))?;
    let first = shape.get_mut(0).ok_or_else(|| SdffError("Shape 流结构异常".into()))?;
    first.recs_mut().ok_or_else(|| SdffError("Shape 流结构异常".into()))
}

/// 列出所有 RefTemplate 面板
pub fn list_panels(pf: &PicFile) -> Result<Vec<PanelInfo>> {
    let mut containers = Vec::new();
    walk_panels(shape_items(pf)?, &mut containers);
    Ok(containers.iter().map(|c| panel_from(c)).collect())
}

// ============================ swap_template ============================

fn find_tpl<'a>(lib: &Path, name: &str) -> Option<PathBuf> {
    let target = name.to_lowercase();
    let mut files: Vec<PathBuf> = Vec::new();
    collect_templates(lib, &mut files);
    files.sort();
    for f in files {
        if let Some(stem) = f.file_stem().and_then(|s| s.to_str()) {
            if stem.to_lowercase() == target {
                return Some(f);
            }
        }
    }
    None
}

fn collect_templates(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                collect_templates(&p, out);
            } else if p
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("template"))
                .unwrap_or(false)
            {
                out.push(p);
            }
        }
    }
}

fn rel_tpl(lib: &Path, name: &str) -> Option<String> {
    let fp = find_tpl(lib, name)?;
    let rel = fp.strip_prefix(lib).ok()?;
    Some(rel.to_string_lossy().replace('/', "\\"))
}

pub fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

#[derive(Debug, Clone)]
pub struct TplMetrics {
    pub n: usize,
    pub w: i64,
    pub h: i64,
    pub dome: String,
    pub file: String,
}

fn metrics_rec(
    recs: &[Rec],
    cnt: &mut usize,
    x0: &mut f64,
    y0: &mut f64,
    x1: &mut f64,
    y1: &mut f64,
    dome: &mut String,
) {
    for r in recs {
        if !matches!(r.tag, 0x03 | 0x04) {
            continue;
        }
        let Some(children) = r.recs() else { continue };
        *cnt += 1;
        let nm = val_str(children, "name");
        if nm.starts_with("Chord") {
            let bc = val_str(children, "backColor");
            *dome = match bc.as_str() {
                "49152" => "绿(实心)".to_string(),
                "12632256" => "灰(空心)".to_string(),
                _ => bc,
            };
        }
        if nm.starts_with("DataLink") || nm.starts_with("Text") {
            metrics_rec(children, cnt, x0, y0, x1, y1, dome);
            continue;
        }
        for a in ["startX", "posX"] {
            if find(children, a).is_some() {
                let xa = val_str(children, a).parse::<f64>().unwrap_or(f64::NAN);
                if xa.is_nan() {
                    continue;
                }
                let xb = val_str(children, "endX").parse::<f64>().unwrap_or(xa);
                let y_key = if a == "startX" { "startY" } else { "posY" };
                let ya = val_str(children, y_key).parse::<f64>().unwrap_or(0.0);
                let yb = val_str(children, "endY").parse::<f64>().unwrap_or(ya);
                *x0 = x0.min(xa).min(xb);
                *x1 = x1.max(xa).max(xb);
                *y0 = y0.min(ya).min(yb);
                *y1 = y1.max(ya).max(yb);
            }
        }
        metrics_rec(children, cnt, x0, y0, x1, y1, dome);
    }
}

pub fn tpl_metrics(lib: &Path, name: &str) -> Option<TplMetrics> {
    let fp = find_tpl(lib, name)?;
    let pf = PicFile::open(&fp).ok()?;
    let top = pf.stream("Shape")?.get(0)?.recs()?;
    let (mut cnt, mut x0, mut y0, mut x1, mut y1) =
        (0usize, 1e9f64, 1e9f64, -1e9f64, -1e9f64);
    let mut dome = String::new();
    metrics_rec(top, &mut cnt, &mut x0, &mut y0, &mut x1, &mut y1, &mut dome);
    let w = if cnt == 0 { 0.0 } else { x1 - x0 };
    let h = if cnt == 0 { 0.0 } else { y1 - y0 };
    Some(TplMetrics {
        n: cnt,
        w: w.round() as i64,
        h: h.round() as i64,
        dome,
        file: fp.to_string_lossy().to_string(),
    })
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    // fnmatch 风格：* ? [seq]
    fn rec(p: &[char], t: &[char]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            '*' => {
                for i in 0..=t.len() {
                    if rec(&p[1..], &t[i..]) {
                        return true;
                    }
                }
                false
            }
            '?' => !t.is_empty() && rec(&p[1..], &t[1..]),
            '[' => {
                if let Some(end) = p.iter().position(|&c| c == ']') {
                    if t.is_empty() {
                        return false;
                    }
                    let set = &p[1..end];
                    let mut matched = false;
                    let mut i = 0;
                    while i < set.len() {
                        if i + 2 < set.len() && set[i + 1] == '-' {
                            if t[0] >= set[i] && t[0] <= set[i + 2] {
                                matched = true;
                            }
                            i += 3;
                        } else {
                            if t[0] == set[i] {
                                matched = true;
                            }
                            i += 1;
                        }
                    }
                    matched && rec(&p[end + 1..], &t[1..])
                } else {
                    !t.is_empty() && p[0] == t[0] && rec(&p[1..], &t[1..])
                }
            }
            c => !t.is_empty() && t[0] == c && rec(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    rec(&p, &t)
}

#[derive(Debug, Clone)]
pub struct SwapOptions {
    pub maps: Vec<(String, String)>,
    pub names: Vec<String>,
    pub wheres: Vec<String>,
    pub lib: Option<PathBuf>,
    pub force: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
pub struct SwapHit {
    pub name: String,
    pub from: String,
    pub to: String,
    pub tag: String,
    pub x: i64,
    pub y: i64,
    pub n: usize,
}

pub struct SwapOutcome {
    pub hits: Vec<SwapHit>,
    pub skipped: Vec<String>,
    pub out_len: usize,
    pub data: Vec<u8>,
    pub warnings: Vec<String>,
}

pub fn swap_apply(pf: &mut PicFile, opts: &SwapOptions) -> Result<SwapOutcome> {
    let mut mapping: HashMap<String, String> = HashMap::new();
    for (f, t) in &opts.maps {
        let fb = base_of(f);
        mapping.insert(fb, t.clone());
    }
    if let Some(lib) = &opts.lib {
        for t in mapping.values() {
            if find_tpl(lib, t).is_none() {
                return Err(SdffError(format!("目标模板不存在：{t}（在 {} 下没找到）", lib.display())));
            }
        }
    }
    let panels = list_panels(pf)?;
    let want = |p: &PanelInfo| -> bool {
        if !opts.names.is_empty() && !opts.names.iter().any(|n| n == &p.name) {
            return false;
        }
        for c in &opts.wheres {
            if c == "all" || c.is_empty() {
                continue;
            }
            if let Some(pat) = c.strip_prefix("tag:") {
                if !wildcard_match(pat, &p.tag) {
                    return false;
                }
            } else if let Some(rest) = c.strip_prefix("pos:") {
                let mut it = rest.split(',');
                let (Some(xs), Some(ys)) = (it.next(), it.next()) else {
                    return false;
                };
                match (xs.trim().parse::<i64>(), ys.trim().parse::<i64>()) {
                    (Ok(x), Ok(y)) if p.x == x && p.y == y => {}
                    _ => return false,
                }
            }
        }
        true
    };
    let mut hits: Vec<PanelInfo> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for p in &panels {
        if !mapping.contains_key(&p.base) {
            continue;
        }
        if !want(p) {
            skipped.push(p.name.clone());
            continue;
        }
        hits.push(p.clone());
    }
    if hits.is_empty() {
        return Err(SdffError("没有匹配到任何面板。先用 list 看看模板名对不对。".into()));
    }
    // 槽数守卫
    let mut warnings = Vec::new();
    for p in &hits {
        let to = &mapping[&p.base];
        let newkind = kind_of(&format!("{to}.template"));
        let need = recipe_of(newkind).len();
        if need > 0 && p.n > 0 && need != p.n {
            warnings.push(format!("{} 槽数 {} → 目标类型要 {}", p.name, p.n, need));
        }
    }
    if !warnings.is_empty() && !opts.force {
        return Err(SdffError(format!(
            "槽数不一致（换完位号可能错位），先确认或加 --force 强改：{}",
            warnings.join("；")
        )));
    }
    // 应用修改（按名字匹配面板节点）
    let hit_map: HashMap<String, (PanelInfo, String)> = hits
        .iter()
        .map(|p| {
            let to_base = mapping[&p.base].clone();
            let len = p.tpl.len();
            let file = p.tpl.replace('/', "\\");
            let fname = file.rsplit('\\').next().unwrap_or(&file).to_string();
            let head = &p.tpl[..p.tpl.len().saturating_sub(fname.len())];
            let _ = len;
            let new_path = match (&opts.lib, rel_tpl(opts.lib.as_deref().unwrap_or(Path::new("")), &to_base)) {
                (Some(_), Some(rel)) => rel,
                _ => format!("{head}{to_base}.template"),
            };
            (p.name.clone(), (p.clone(), new_path))
        })
        .collect();
    let mut log: Vec<SwapHit> = Vec::new();
    {
        let items = shape_items_mut(pf)?;
        let mut err: Option<String> = None;
        let mut apply_one = |recs: &mut Vec<Rec>| {
            let name = val_str(recs, "name");
            let Some((pinfo, new_path)) = hit_map.get(&name) else { return };
            if let Some(r) = find_mut(recs, "strRefTemplatePath") {
                r.tag = 0x02;
                r.val = RVal::Str(gb(new_path));
                log.push(SwapHit {
                    name: name.clone(),
                    from: pinfo.tpl.clone(),
                    to: new_path.clone(),
                    tag: pinfo.tag.clone(),
                    x: pinfo.x,
                    y: pinfo.y,
                    n: pinfo.n,
                });
            } else {
                err = Some(format!("{name} 找不到 strRefTemplatePath"));
            }
        };
        walk_panels_mut(items, &mut apply_one);
        if let Some(e) = err {
            return Err(SdffError(e));
        }
    }
    log.sort_by(|a, b| a.name.cmp(&b.name));
    let data = pf.build(true)?;
    Ok(SwapOutcome {
        hits: log,
        skipped,
        out_len: data.len(),
        data,
        warnings,
    })
}

// ============================ bind_valves ============================

fn collect_valves(pf: &PicFile) -> Result<Vec<PanelInfo>> {
    Ok(list_panels(pf)?
        .into_iter()
        .filter(|p| p.tpl.contains("CVLV"))
        .collect())
}

// ---------- 极简 JSON ----------

#[derive(Debug, Clone)]
pub enum JVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JVal>),
    Obj(Vec<(String, JVal)>),
}

impl JVal {
    pub fn get(&self, key: &str) -> Option<&JVal> {
        match self {
            JVal::Obj(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            JVal::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_arr(&self) -> Option<&Vec<JVal>> {
        match self {
            JVal::Arr(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_num(&self) -> Option<f64> {
        match self {
            JVal::Num(n) => Some(*n),
            _ => None,
        }
    }
}

struct JParser<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> JParser<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }
    fn parse(&mut self) -> Result<JVal> {
        self.ws();
        if self.i >= self.s.len() {
            return Err(SdffError("JSON 意外结束".into()));
        }
        match self.s[self.i] {
            b'{' => {
                self.i += 1;
                let mut items = Vec::new();
                loop {
                    self.ws();
                    if self.i < self.s.len() && self.s[self.i] == b'}' {
                        self.i += 1;
                        break;
                    }
                    let k = match self.parse()? {
                        JVal::Str(s) => s,
                        _ => return Err(SdffError("JSON 对象键必须是字符串".into())),
                    };
                    self.ws();
                    if self.i >= self.s.len() || self.s[self.i] != b':' {
                        return Err(SdffError("JSON 缺少 :".into()));
                    }
                    self.i += 1;
                    let v = self.parse()?;
                    items.push((k, v));
                    self.ws();
                    if self.i < self.s.len() && self.s[self.i] == b',' {
                        self.i += 1;
                        continue;
                    }
                    if self.i < self.s.len() && self.s[self.i] == b'}' {
                        self.i += 1;
                        break;
                    }
                    return Err(SdffError("JSON 对象语法错误".into()));
                }
                Ok(JVal::Obj(items))
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                loop {
                    self.ws();
                    if self.i < self.s.len() && self.s[self.i] == b']' {
                        self.i += 1;
                        break;
                    }
                    items.push(self.parse()?);
                    self.ws();
                    if self.i < self.s.len() && self.s[self.i] == b',' {
                        self.i += 1;
                        continue;
                    }
                    if self.i < self.s.len() && self.s[self.i] == b']' {
                        self.i += 1;
                        break;
                    }
                    return Err(SdffError("JSON 数组语法错误".into()));
                }
                Ok(JVal::Arr(items))
            }
            b'"' => {
                self.i += 1;
                let mut out = String::new();
                while self.i < self.s.len() {
                    let c = self.s[self.i];
                    self.i += 1;
                    if c == b'"' {
                        return Ok(JVal::Str(out));
                    }
                    if c != b'\\' {
                        // UTF-8 原字节
                        let start = self.i - 1;
                        let len = utf8_len(self.s[start]);
                        let end = (start + len).min(self.s.len());
                        out.push_str(&String::from_utf8_lossy(&self.s[start..end]));
                        self.i = end;
                        continue;
                    }
                    if self.i >= self.s.len() {
                        break;
                    }
                    let e = self.s[self.i];
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(&self.s[self.i..self.i + 4]).unwrap_or("");
                            self.i += 4;
                            let code = u32::from_str_radix(hex, 16).unwrap_or(0xFFFD);
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                        other => out.push(other as char),
                    }
                }
                Err(SdffError("JSON 字符串未闭合".into()))
            }
            b't' => {
                self.i += 4;
                Ok(JVal::Bool(true))
            }
            b'f' => {
                self.i += 5;
                Ok(JVal::Bool(false))
            }
            b'n' => {
                self.i += 4;
                Ok(JVal::Null)
            }
            _ => {
                let start = self.i;
                while self.i < self.s.len()
                    && !matches!(self.s[self.i], b',' | b'}' | b']' | b' ' | b'\n' | b'\r' | b'\t')
                {
                    self.i += 1;
                }
                let txt = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("");
                txt.parse::<f64>()
                    .map(JVal::Num)
                    .map_err(|_| SdffError(format!("JSON 数字非法：{txt}")))
            }
        }
    }
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

pub fn parse_json(text: &str) -> Result<JVal> {
    let mut p = JParser { s: text.as_bytes(), i: 0 };
    p.parse()
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn jstr(s: &str) -> String {
    format!("\"{}\"", json_escape(s))
}

fn indent_json(v: &JVal, level: usize) -> String {
    let pad = " ".repeat(level);
    let pad2 = " ".repeat(level + 1);
    match v {
        JVal::Null => "null".into(),
        JVal::Bool(b) => b.to_string(),
        JVal::Num(n) => fmt_num(*n),
        JVal::Str(s) => jstr(s),
        JVal::Arr(items) => {
            if items.is_empty() {
                "[]".into()
            } else {
                let body: Vec<String> = items.iter().map(|x| format!("{pad2}{}", indent_json(x, level + 1))).collect();
                format!("[\n{}\n{pad}]", body.join(",\n"))
            }
        }
        JVal::Obj(items) => {
            let body: Vec<String> = items
                .iter()
                .map(|(k, x)| format!("{pad2}{}: {}", jstr(k), indent_json(x, level + 1)))
                .collect();
            format!("{{\n{}\n{pad}}}", body.join(",\n"))
        }
    }
}

pub fn dump_json(v: &JVal) -> String {
    indent_json(v, 0)
}

/// 出调节阀清单 JSON（等价 bind_valves.py spec）
pub fn valves_spec_json(pic: &Path, prefix: &str) -> Result<(String, usize, usize)> {
    let pf = PicFile::open(pic)?;
    let valves = collect_valves(&pf)?;
    let abs = std::fs::canonicalize(pic).unwrap_or_else(|_| pic.to_path_buf());
    let abs_s = abs.to_string_lossy().to_string();
    let mut rows: Vec<(String, JVal)> = Vec::new();
    for v in &valves {
        let cur = if v.tag.is_empty() { "VALUE".to_string() } else { v.tag.clone() };
        let kind = base_of(&v.tpl);
        let tag = if cur == "VALUE" { String::new() } else { cur.clone() };
        rows.push((
            "row".into(),
            JVal::Obj(vec![
                ("name".into(), JVal::Str(v.name.clone())),
                ("kind".into(), JVal::Str(kind)),
                ("current".into(), JVal::Str(cur)),
                ("slots".into(), JVal::Num(v.n as f64)),
                ("tag".into(), JVal::Str(tag)),
                ("level".into(), JVal::Str(String::new())),
                ("why".into(), JVal::Str(String::new())),
                ("skip".into(), JVal::Str(String::new())),
            ]),
        ));
    }
    let doc = JVal::Obj(vec![
        ("src".into(), JVal::Str(abs_s)),
        ("dst".into(), JVal::Str(String::new())),
        ("prefix".into(), JVal::Str(prefix.to_string())),
        ("valves".into(), JVal::Arr(rows.into_iter().map(|(_, v)| v).collect())),
    ]);
    let _ = &rows_dummy();
    let text = dump_json(&doc);
    let unbound = valves.iter().filter(|v| v.tag.is_empty()).count();
    Ok((text, valves.len(), unbound))
}

fn rows_dummy() {}

pub struct ValveApplyOutcome {
    pub done: usize,
    pub skipped: usize,
    pub log_json: String,
    pub data: Vec<u8>,
}

/// 按 spec 给 CVLV 阀门写位号（等价 bind_valves.py apply）
pub fn valves_apply(spec_path: &Path, dst_override: Option<&str>, dry_run: bool) -> Result<(String, ValveApplyOutcome)> {
    let text = std::fs::read_to_string(spec_path).map_err(|e| SdffError(format!("{}: {e}", spec_path.display())))?;
    let spec = parse_json(&text)?;
    let src_raw = spec.get("src").and_then(|v| v.as_str()).ok_or_else(|| SdffError("spec 缺少 src".into()))?;
    let src_path = {
        let p = PathBuf::from(src_raw);
        if p.is_absolute() || p.exists() {
            p
        } else if let Some(parent) = spec_path.parent() {
            let alt = parent.join(&p);
            if alt.exists() { alt } else { p }
        } else {
            p
        }
    };
    let src = src_path.to_string_lossy().to_string();
    let dst = match dst_override {
        Some(d) if !d.is_empty() => d.to_string(),
        _ => spec.get("dst").and_then(|v| v.as_str()).unwrap_or("").to_string(),
    };
    if !dry_run && dst.is_empty() {
        return Err(SdffError("spec 里没有 dst，也没给 --dst".into()));
    }
    let mut pf = PicFile::open(Path::new(&src))?;
    let panels = collect_valves(&pf)?;
    let names: HashMap<String, PanelInfo> = panels.into_iter().map(|p| (p.name.clone(), p)).collect();
    let valves = spec
        .get("valves")
        .and_then(|v| v.as_arr())
        .ok_or_else(|| SdffError("spec 缺少 valves".into()))?;
    let mut unknown = Vec::new();
    for r in valves {
        let name = r.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if !names.contains_key(name) {
            unknown.push(name.to_string());
        }
    }
    if !unknown.is_empty() {
        return Err(SdffError(format!(
            "spec 里有 {} 个名字在图上找不到：{:?}",
            unknown.len(),
            &unknown[..unknown.len().min(5)]
        )));
    }
    let mut plan: Vec<(String, String, String, String, String, usize)> = Vec::new(); // name, tag, level, why, skip, slots_before
    let mut done = 0usize;
    let mut skipped = 0usize;
    for r in valves {
        let name = r.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let tag = r.get("tag").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let skip = r.get("skip").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let level = r.get("level").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let why = r.get("why").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let pinfo = &names[&name];
        if tag.is_empty() {
            if skip.is_empty() {
                return Err(SdffError(format!("{name} 既没 tag 也没 skip —— 每条都要有结论，别留空")));
            }
            skipped += 1;
            plan.push((name, String::new(), String::new(), skip, "skip".into(), pinfo.n));
        } else {
            done += 1;
            plan.push((name, tag, level, why, "bound".into(), pinfo.n));
        }
    }
    // 修改 Shape 流
    {
        let items = shape_items_mut(&mut pf)?;
        let mut apply_one = |recs: &mut Vec<Rec>| {
            let name = val_str(recs, "name");
            let Some(row) = plan.iter().find(|p| p.0 == name && p.4 == "bound") else {
                return;
            };
            let _ = set_slots(recs, &[("VALUE", row.1.as_str())]);
        };
        walk_panels_mut(items, &mut apply_one);
    }
    let data = pf.build(true)?;
    // 日志
    let mut log_items: Vec<JVal> = Vec::new();
    for (name, tag, level, why, state, slots_before) in &plan {
        if state == "skip" {
            log_items.push(JVal::Obj(vec![
                ("name".into(), JVal::Str(name.clone())),
                ("tag".into(), JVal::Str(String::new())),
                ("level".into(), JVal::Str(String::new())),
                ("why".into(), JVal::Str(why.clone())),
                ("state".into(), JVal::Str("skip".into())),
            ]));
        } else {
            log_items.push(JVal::Obj(vec![
                ("name".into(), JVal::Str(name.clone())),
                ("tag".into(), JVal::Str(tag.clone())),
                ("level".into(), JVal::Str(level.clone())),
                ("why".into(), JVal::Str(why.clone())),
                ("state".into(), JVal::Str("bound".into())),
                ("was".into(), JVal::Str(names[name].tag.clone())),
                ("slots_before".into(), JVal::Num(*slots_before as f64)),
            ]));
        }
    }
    let log_json = dump_json(&JVal::Arr(log_items));
    Ok((
        dst,
        ValveApplyOutcome { done, skipped, log_json, data },
    ))
}
// ============================ bind_panels / fix_ai_names / bind_dio ============================
pub(crate) fn num_val(r: &Rec) -> f64 {
    match &r.val {
        RVal::Int(v) => *v as f64,
        RVal::Double(v) => *v,
        RVal::Str(b) => gbk_decode(b.trim_ascii_nul()).trim().parse::<f64>().unwrap_or(0.0),
        RVal::Byte(v) => *v as f64,
        _ => 0.0,
    }
}

trait TrimNul { fn trim_ascii_nul(&self) -> &[u8]; }
impl TrimNul for [u8] {
    fn trim_ascii_nul(&self) -> &[u8] {
        let mut end = self.len();
        while end > 0 && self[end - 1] == 0 { end -= 1; }
        &self[..end]
    }
}

pub fn tag_of(prefix: &str, disp: &str) -> String {
    format!("{}{}", prefix, disp.replace('-', "_"))
}

pub fn fill(tpl: &str, disp: &str, tag: &str) -> String {
    tpl.replace("{disp}", disp).replace("{tag}", tag)
}

pub fn current_display(recs: &[Rec], kind: &str) -> String {
    let ds = display_slot(kind);
    if !ds.is_empty() {
        let d = slot(recs, ds);
        if !d.is_empty() { return d; }
    }
    let pairs = slot_pairs(recs);
    for (old, new) in pairs.iter().rev() {
        if !new.is_empty() && new != old { return new.clone(); }
    }
    String::new()
}

fn walk_panels_mut_vec<'a>(recs: &'a mut Vec<Rec>, out: &mut Vec<&'a mut Vec<Rec>>) {
    if is_panel_container(recs) {
        out.push(recs);
        return;
    }
    for r in recs.iter_mut() {
        if let RVal::Recs(ch) = &mut r.val {
            walk_panels_mut_vec(ch, out);
        }
    }
}

fn collect_panel_refs<'a>(recs: &'a Vec<Rec>, out: &mut Vec<&'a Vec<Rec>>) {
    if is_panel_container(recs) {
        out.push(recs);
        return;
    }
    for r in recs.iter() {
        if let RVal::Recs(ch) = &r.val {
            collect_panel_refs(ch, out);
        }
    }
}

pub fn bind_panels_spec_json(pic: &Path, prefix: &str, dst: Option<&str>) -> Result<(String, usize, usize, Vec<(String, String, String, String)>)> {
    let pf = PicFile::open(pic)?;
    let shape = pf.stream("Shape").ok_or_else(|| SdffError("missing Shape stream".into()))?;
    let mut items: Vec<&Vec<Rec>> = Vec::new();
    collect_panel_refs(shape, &mut items);
    let abs_src = std::fs::canonicalize(pic).unwrap_or_else(|_| pic.to_path_buf());
    let abs_dst = match dst {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(format!("{}.bound.pic", pic.with_extension("").to_string_lossy())),
    };
    let abs_dst = std::fs::canonicalize(&abs_dst).unwrap_or(abs_dst);
    let mut rows: Vec<JVal> = Vec::new();
    let mut ok = 0usize;
    let mut bad_rows: Vec<(String, String, String, String)> = Vec::new();
    for p in items {
        let name = get_str(p, "name");
        let tpl = get_str(p, "strRefTemplatePath");
        let kind = kind_of(&tpl).to_string();
        let dslot = display_slot(&kind);
        let disp = if kind.is_empty() { String::new() } else { current_display(p, &kind) };
        let cnt = count_of(p);
        let mut skip = String::new();
        if kind.is_empty() && cnt == 0 {
            skip = "无槽图元（箭头/装饰），不参与绑定".into();
        } else if kind.is_empty() {
            skip = "无配方：模板不在 slotspec.RECIPES 里".into();
        } else if dslot.is_empty() {
            skip = "该模板无显示名槽，需人工给 tag".into();
        } else if disp.is_empty() {
            skip = "显示名槽为空".into();
        } else if !is_taglike(&disp) {
            skip = "显示名不像位号（数值/含空格/含斜杠）".into();
        }
        let tag = if !disp.is_empty() && is_taglike(&disp) { tag_of(prefix, &disp) } else { String::new() };
        if skip.is_empty() { ok += 1; } else { bad_rows.push((name.clone(), kind.clone(), disp.clone(), skip.clone())); }
        rows.push(JVal::Obj(vec![
            ("name".into(), JVal::Str(name)),
            ("kind".into(), JVal::Str(kind)),
            ("count".into(), JVal::Num(cnt as f64)),
            ("display".into(), JVal::Str(disp)),
            ("tag".into(), JVal::Str(tag)),
            ("skip".into(), JVal::Str(skip)),
            ("note".into(), JVal::Str(String::new())),
        ]));
    }
    let total = rows.len();
    let doc = JVal::Obj(vec![
        ("src".into(), JVal::Str(abs_src.to_string_lossy().to_string())),
        ("dst".into(), JVal::Str(abs_dst.to_string_lossy().to_string())),
        ("prefix".into(), JVal::Str(prefix.to_string())),
        ("panels".into(), JVal::Arr(rows)),
    ]);
    Ok((dump_json(&doc), ok, total - ok, bad_rows))
}

pub struct BindOutcome {
    pub bound: Vec<(String, String, String, String, String)>, // name, kind, disp, tag, mode
    pub skipped: Vec<(String, String, String, String)>, // name, kind, disp, reason
    pub log_json: String,
    pub data: Vec<u8>,
}

fn apply_bind_nodes(recs: &mut [Rec], spec: &[(String, String, String, String)], prefix: &str, out: &mut Vec<(String, String, String, String, String)>, skipped: &mut Vec<(String, String, String, String)>) -> Result<()> {
    for r in recs.iter_mut() {
        if !matches!(r.tag, 0x03 | 0x04) { continue; }
        let is_group = r.name.to_lowercase().contains("group") || r.name.eq_ignore_ascii_case("group");
        let Some(children) = r.recs_mut() else { continue; };
        if is_panel_container(children) {
            let name = get_str(children, "name");
            if let Some((_, kind_s, disp, tag_s)) = spec.iter().find(|x| x.0 == name) {
                let kind = if kind_s.is_empty() { kind_of(&get_str(children, "strRefTemplatePath")).to_string() } else { kind_s.clone() };
                let tag = if tag_s.is_empty() { tag_of(prefix, disp) } else { tag_s.clone() };
                let mut pairs: Vec<(String, String)> = Vec::new();
                for (old, new) in recipe_of(&kind) {
                    pairs.push((old.to_string(), fill(new, disp, &tag)));
                }
                let pairs_ref: Vec<(&str, &str)> = pairs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
                let mode = set_slots(children, &pairs_ref)?;
                out.push((name, kind, disp.clone(), tag, mode.to_string()));
            }
        } else {
            // 容器节点（如 Group）继续下钻
            let _ = is_group;
            apply_bind_nodes(children, spec, prefix, out, skipped)?;
        }
    }
    Ok(())
}

pub fn bind_panels_apply(spec_path: &Path, dst_override: Option<&str>, dry_run: bool) -> Result<(String, BindOutcome)> {
    let text = std::fs::read_to_string(spec_path).map_err(|e| SdffError(format!("{}: {e}", spec_path.display())))?;
    let spec = parse_json(&text)?;
    let src_raw = spec.get("src").and_then(|v| v.as_str()).ok_or_else(|| SdffError("spec 缺少 src".into()))?;
    let src_path = {
        let p = PathBuf::from(src_raw);
        if p.is_absolute() || p.exists() { p }
        else if let Some(parent) = spec_path.parent() {
            let alt = parent.join(&p);
            if alt.exists() { alt } else { p }
        } else { p }
    };
    let prefix = spec.get("prefix").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let dst = match dst_override {
        Some(d) if !d.is_empty() => d.to_string(),
        _ => spec.get("dst").and_then(|v| v.as_str()).unwrap_or("").to_string(),
    };
    let dst = if dst.is_empty() { format!("{}.bound.pic", src_path.with_extension("").to_string_lossy()) } else { dst };
    if Path::new(&dst).canonicalize().ok() == src_path.canonicalize().ok() {
        return Err(SdffError("拒绝：dst 与 src 相同，会把源文件覆盖掉".into()));
    }
    let mut pf = PicFile::open(&src_path)?;
    // 面板名集合用于识别不在文件里的条目
    let existing: std::collections::HashSet<String> = list_panels(&pf)?.into_iter().map(|p| p.name).collect();
    let entries = spec.get("panels").and_then(|v| v.as_arr()).ok_or_else(|| SdffError("spec 缺少 panels".into()))?;
    let mut todo: Vec<(String, String, String, String)> = Vec::new();
    let mut skipped: Vec<(String, String, String, String)> = Vec::new();
    for e in entries {
        let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let kind = e.get("kind").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let disp = e.get("display").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let skip = e.get("skip").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let tag = e.get("tag").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !skip.is_empty() {
            skipped.push((name, kind, disp, skip));
            continue;
        }
        if !existing.contains(&name) {
            skipped.push((name, kind, disp, "面板不在文件里".into()));
            continue;
        }
        if disp.is_empty() {
            skipped.push((name, kind, String::new(), "display 为空".into()));
            continue;
        }
        todo.push((name, kind, disp, tag));
    }
    let mut bound: Vec<(String, String, String, String, String)> = Vec::new();
    let mut skip2: Vec<(String, String, String, String)> = Vec::new();
    {
        let items = shape_items_mut(&mut pf)?;
        apply_bind_nodes(items, &todo, &prefix, &mut bound, &mut skip2)?;
    }
    skipped.extend(skip2);
    let data = pf.build(true)?;
    let bound_rows: Vec<JVal> = bound.iter().map(|(n, k, d, t, m)| JVal::Arr(vec![JVal::Str(n.clone()), JVal::Str(k.clone()), JVal::Str(d.clone()), JVal::Str(t.clone()), JVal::Str(m.clone())])).collect();
    let skip_rows: Vec<JVal> = skipped.iter().map(|(n, k, d, r)| JVal::Arr(vec![JVal::Str(n.clone()), JVal::Str(k.clone()), JVal::Str(d.clone()), JVal::Str(r.clone())])).collect();
    let log = JVal::Obj(vec![("bound".into(), JVal::Arr(bound_rows)), ("skipped".into(), JVal::Arr(skip_rows))]);
    Ok((dst, BindOutcome { bound, skipped, log_json: dump_json(&log), data }))
}

// ---- fix_ai_names ----
const CODE_MAP: [(&str, &str, bool); 13] = [
    ("SISPI", "SIS_PI", false), ("SIS_PI", "SIS_PI", false), ("PDT", "PDT", false),
    ("PIP", "PI", true), ("PLP", "PI", true), ("PI", "PI", false), ("PL", "PI", false),
    ("TL", "TI", false), ("TI", "TI", false), ("T1", "TI", false),
    ("LL", "LI", false), ("LI", "LI", false), ("L", "LI", false),
];

pub fn norm_ai_name(name: &str) -> String {
    let mut s = name.trim().to_string();
    if s.ends_with('8') { s.pop(); s.push('B'); }
    for (src, code, add_p) in CODE_MAP {
        if s.starts_with(src) {
            let mut rest = s[src.len()..].to_string();
            if add_p { rest = format!("P{rest}"); }
            if rest.is_empty() { return s; }
            if src == "SISPI" { return format!("SIS_PI{rest}"); }
            return format!("{code}_{rest}");
        }
    }
    s
}

pub struct FixAiOutcome {
    pub panels: Vec<(String, i64, i64, String, String, String)>, // name, x, y, old, new, tag
    pub skipped: Vec<String>,
    pub log_json: String,
    pub data: Vec<u8>,
}

pub fn fix_ai_names_apply(src: &Path, prefix: &str) -> Result<FixAiOutcome> {
    let mut pf = PicFile::open(src)?;
    let mut panels = Vec::new();
    let mut skipped = Vec::new();
    {
        let items = shape_items_mut(&mut pf)?;
        for node in items.iter_mut() {
            let Some(recs) = node.recs_mut() else { continue; };
            if !is_panel_container(recs) { continue; }
            let tpl = get_str(recs, "strRefTemplatePath");
            if !kind_of(&tpl).contains("AI") { continue; }
            if get_str(recs, "OldTag0") != "NAME" {
                skipped.push(get_str(recs, "name"));
                continue;
            }
            let old = get_str(recs, "NewTag0");
            let new = norm_ai_name(&old);
            let tag = format!("{prefix}{new}");
            if get_str(recs, "OldTag1") == "VALUE" {
                set_str(recs, "NewTag1", &tag);
            }
            set_str(recs, "NewTag0", &new);
            let x = find(recs, "posX").map(num_val).unwrap_or(0.0) as i64;
            let y = find(recs, "posY").map(num_val).unwrap_or(0.0) as i64;
            panels.push((get_str(recs, "name"), x, y, old, new, tag));
        }
    }
    let data = pf.build(true)?;
    let rows: Vec<JVal> = panels.iter().map(|(n, x, y, o, nw, t)| JVal::Obj(vec![
        ("name".into(), JVal::Str(n.clone())),
        ("pos".into(), JVal::Arr(vec![JVal::Num(*x as f64), JVal::Num(*y as f64)])),
        ("old".into(), JVal::Str(o.clone())),
        ("new".into(), JVal::Str(nw.clone())),
        ("tag".into(), JVal::Str(t.clone())),
    ])).collect();
    let log = JVal::Obj(vec![("prefix".into(), JVal::Str(prefix.to_string())), ("panels".into(), JVal::Arr(rows))]);
    Ok(FixAiOutcome { panels, skipped, log_json: dump_json(&log), data })
}

// ---- bind_dio ----
pub struct BindDioOptions {
    pub skip: Vec<String>,
    pub label_prefixes: Vec<String>,
    pub dx: f64,
    pub dmin: f64,
    pub dmax: f64,
    pub dry: bool,
    pub nolog: bool,
}

impl Default for BindDioOptions {
    fn default() -> Self {
        Self { skip: Vec::new(), label_prefixes: vec!["XV".into()], dx: 20.0, dmin: 10.0, dmax: 50.0, dry: false, nolog: false }
    }
}

pub struct BindDioOutcome {
    pub bound: Vec<(String, String, String, String, String)>, // name, label, tag, mode, match
    pub no_label_valves: Vec<String>,
    pub no_valve_labels: Vec<String>,
    pub log_json: String,
    pub data: Vec<u8>,
}

pub fn bind_dio_apply(src: &Path, dst: &Path, prefix: &str, o: &BindDioOptions) -> Result<BindDioOutcome> {
    if src.canonicalize().ok() == dst.canonicalize().ok() {
        return Err(SdffError("拒绝：dst 与 src 相同".into()));
    }
    let mut pf = PicFile::open(src)?;
    let mut bound_rows: Vec<(String, String, String, String, String)> = Vec::new();
    let mut noform: Vec<String> = Vec::new();
    let mut novalve_names: Vec<String> = Vec::new();
    {
        let items = shape_items_mut(&mut pf)?;
        // 仅顶层图元（与 Python 一致）
        let mut labels: Vec<(String, String, f64, f64)> = Vec::new(); // name, text, cx, y
        let mut valves: Vec<(String, f64, f64)> = Vec::new();
        for node in items.iter() {
            if !matches!(node.tag, 0x03 | 0x04) { continue; }
            let Some(props) = node.recs() else { continue; };
            if let Some(content) = find(props, "content").and_then(|r| r.str_val()) {
                let t = content.to_uppercase();
                if o.label_prefixes.iter().any(|p| t.starts_with(p)) {
                    let nm = get_str(props, "name");
                    let sx = find(props, "startX").map(num_val).unwrap_or(0.0);
                    let ex = find(props, "endX").map(num_val).unwrap_or(0.0);
                    let sy = find(props, "startY").map(num_val).unwrap_or(0.0);
                    labels.push((nm, content, (sx + ex) / 2.0, sy));
                    continue;
                }
            }
            if is_panel_container(props) {
                let nm = get_str(props, "name");
                let tpl = get_str(props, "strRefTemplatePath");
                if kind_of(&tpl) == "DIO" {
                    if o.skip.iter().any(|s| s == &nm) { continue; }
                    if bound(props) { continue; }
                    let vx = find(props, "posX").map(num_val).unwrap_or(0.0);
                    let vy = find(props, "posY").map(num_val).unwrap_or(0.0);
                    valves.push((nm, vx, vy));
                }
            }
        }
        labels.sort_by(|a, b| (a.3, a.2).partial_cmp(&(b.3, b.2)).unwrap_or(std::cmp::Ordering::Equal));
        let mut disp_of: Vec<(String, String, String)> = Vec::new(); // valve name, label, how
        let mut novalve_labels: Vec<(String, String)> = Vec::new();
        for (lnm, ltext, cx, ly) in &labels {
            let mut best: Option<(f64, f64, String)> = None;
            for (vn, vx, vy) in &valves {
                if disp_of.iter().any(|d| &d.0 == vn) { continue; }
                let dy = ly - vy;
                let dx = (cx - vx).abs();
                if dx <= o.dx && dy >= o.dmin && dy <= o.dmax {
                    let cand = (dy, dx, vn.clone());
                    if best.as_ref().map(|b| (cand.0, cand.1, &cand.2) < (b.0, b.1, &b.2)).unwrap_or(true) {
                        best = Some(cand);
                    }
                }
            }
            if let Some((_, _, vn)) = best {
                disp_of.push((vn, ltext.clone(), "below".into()));
                continue;
            }
            let mut best2: Option<(f64, String)> = None;
            for (vn, vx, vy) in &valves {
                if disp_of.iter().any(|d| &d.0 == vn) { continue; }
                if (ly - vy).abs() <= 22.0 && (cx - vx).abs() > 0.0 && (cx - vx).abs() <= 40.0 {
                    let d2 = (cx - vx) * (cx - vx) + (ly - vy) * (ly - vy);
                    let cand = (d2, vn.clone());
                    if best2.as_ref().map(|b| (cand.0, &cand.1) < (b.0, &b.1)).unwrap_or(true) {
                        best2 = Some(cand);
                    }
                }
            }
            if let Some((_, vn)) = best2 {
                disp_of.push((vn, ltext.clone(), "side".into()));
            } else {
                novalve_labels.push((lnm.clone(), ltext.clone()));
            }
        }
        for (vn, _, _) in &valves {
            if !disp_of.iter().any(|d| &d.0 == vn) { noform.push(vn.clone()); }
        }
        novalve_names = novalve_labels.iter().map(|(n, _)| n.clone()).collect();
        // 执行绑定
        for node in items.iter_mut() {
            if !matches!(node.tag, 0x03 | 0x04) { continue; }
            let Some(props) = node.recs_mut() else { continue; };
            let nm = get_str(props, "name");
            if let Some((_, disp, how)) = disp_of.iter().find(|d| d.0 == nm) {
                let tag = tag_of(prefix, disp);
                let pairs: Vec<(String, String)> = recipe_of("DIO").iter().map(|(old, nv)| (old.to_string(), fill(nv, disp, &tag))).collect();
                let pairs_ref: Vec<(&str, &str)> = pairs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
                let mode = set_slots(props, &pairs_ref)?.to_string();
                if mode != "inplace" {
                    return Err(SdffError(format!("{nm} 槽结构异常，请人工检查")));
                }
                bound_rows.push((nm, disp.clone(), tag, mode, how.clone()));
            }
        }
    }
    let data = pf.build(true)?;
    let bound_json: Vec<JVal> = bound_rows.iter().map(|(n, l, t, m, how)| JVal::Obj(vec![
        ("name".into(), JVal::Str(n.clone())),
        ("label".into(), JVal::Str(l.clone())),
        ("tag".into(), JVal::Str(t.clone())),
        ("mode".into(), JVal::Str(m.clone())),
        ("match".into(), JVal::Str(how.clone())),
    ])).collect();
    let noform_json: Vec<JVal> = noform.iter().map(|n| JVal::Str(n.clone())).collect();
    let novalve_json: Vec<JVal> = novalve_names.iter().map(|n| JVal::Str(n.clone())).collect();
    let log = JVal::Obj(vec![
        ("bound".into(), JVal::Arr(bound_json)),
        ("no_label_valves".into(), JVal::Arr(noform_json)),
        ("no_valve_labels".into(), JVal::Arr(novalve_json)),
    ]);
    Ok(BindDioOutcome {
        bound: bound_rows,
        no_label_valves: noform,
        no_valve_labels: novalve_names,
        log_json: dump_json(&log),
        data,
    })
}

fn is_shape_record(r: &Rec) -> bool {
    matches!(r.tag, 0x03 | 0x04)
}


