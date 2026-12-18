//! dcs-pic-restore 第二批移植：机泵/状态块/液位柱生成、布局体检、槽位导出、交付自检、verify 等。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::gbk::gbk_decode;
use crate::restore::{
    bind_panels_spec_json, current_display, fill, is_panel_container, kind_of, num_val, parse_json,
    recipe_of, set_slots, shape_items_mut, slot, slot_pairs, tag_of, JVal, is_taglike,
};
use crate::tag_norm::{
    find, find_mut, get_int, get_str, PicFile, RVal, Rec,
};

fn jget<'a>(v: &'a JVal, k: &str) -> Option<&'a JVal> {
    v.get(k)
}
fn jstr(v: &JVal, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}
fn jnum(v: &JVal, k: &str, d: f64) -> f64 {
    v.get(k).and_then(|x| x.as_num()).unwrap_or(d)
}

/// 按 JSON 输出（与 Python 类似缩进；dump_json 自带 1 空格缩进）
pub fn dump(v: &JVal) -> String {
    crate::restore::dump_json(v)
}

fn set_num(recs: &mut Vec<Rec>, key: &str, v: f64) {
    if let Some(r) = find_mut(recs, key) {
        match r.val {
            RVal::Int(_) => r.val = RVal::Int(v as i32),
            _ => {
                r.val = RVal::Double(v);
                r.tag = 0x01;
            }
        }
    } else {
        recs.push(Rec { tag: 0x10, name: key.to_string(), val: RVal::Int(v as i32) });
    }
}

fn set_num_int(recs: &mut Vec<Rec>, key: &str, v: i64) {
    if let Some(r) = find_mut(recs, key) {
        match r.val {
            RVal::Double(_) => {
                r.val = RVal::Double(v as f64);
                r.tag = 0x01;
            }
            _ => {
                r.val = RVal::Int(v as i32);
                r.tag = 0x10;
            }
        }
    } else {
        recs.push(Rec { tag: 0x10, name: key.to_string(), val: RVal::Int(v as i32) });
    }
}

fn set_double(recs: &mut Vec<Rec>, key: &str, v: f64) {
    if let Some(r) = find_mut(recs, key) {
        r.val = RVal::Double(v);
        r.tag = 0x01;
    } else {
        recs.push(Rec { tag: 0x01, name: key.to_string(), val: RVal::Double(v) });
    }
}

fn set_str_nul(recs: &mut Vec<Rec>, key: &str, v: &str) {
    crate::tag_norm::set_str(recs, key, v);
}

fn find_shape_rec<'a>(recs: &'a [Rec], name: &str) -> Option<&'a Rec> {
    for r in recs {
        if matches!(r.tag, 0x03 | 0x04) {
            if let Some(ch) = r.recs() {
                if get_str(ch, "name") == name {
                    return Some(r);
                }
                if let Some(f) = find_shape_rec(ch, name) {
                    return Some(f);
                }
            }
        }
    }
    None
}

fn remove_shape_node(recs: &mut Vec<Rec>, name: &str) -> bool {
    let mut i = 0;
    while i < recs.len() {
        if matches!(recs[i].tag, 0x03 | 0x04) {
            let hit = recs[i].recs().map(|ch| get_str(ch, "name") == name).unwrap_or(false);
            if hit {
                recs.remove(i);
                return true;
            }
            if let Some(ch) = recs[i].recs_mut() {
                if remove_shape_node(ch, name) {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn collect_shape_props<'a>(recs: &'a [Rec], out: &mut Vec<&'a Vec<Rec>>) {
    for r in recs {
        if matches!(r.tag, 0x03 | 0x04) {
            if let Some(ch) = r.recs() {
                out.push(ch);
                collect_shape_props(ch, out);
            }
        }
    }
}

fn max_id(items: &[Rec]) -> i64 {
    let mut m = 0i64;
    let mut props = Vec::new();
    collect_shape_props(items, &mut props);
    for p in props {
        if let Some(r) = find(p, "id") {
            let v = num_val(r) as i64;
            if v > m { m = v; }
        }
    }
    m
}

fn bump_lastid(pf: &mut PicFile, need: i64) -> Option<(i64, i64)> {
    let pi = pf.stream_mut("PageInfo")?;
    let r = find_mut(pi, "lastID")?;
    let old = r.int_val().unwrap_or(0) as i64;
    let new = old.max(need);
    if new != old {
        r.val = RVal::Int(new as i32);
        r.tag = 0x10;
    }
    Some((old, new))
}

fn same_file(a: &Path, b: &Path) -> bool {
    if !a.exists() {
        return false;
    }
    if let (Ok(x), Ok(y)) = (a.canonicalize(), b.canonicalize()) {
        return x == y;
    }
    match (a.canonicalize(), std::path::absolute(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

fn resolve_path(spec_path: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        return p;
    }
    if p.exists() {
        return p;
    }
    if let Some(parent) = spec_path.parent() {
        let alt = parent.join(&p);
        if alt.exists() { return alt; }
        if !raw.is_empty() { return alt; }
    }
    p
}

fn load_spec(spec_path: &Path) -> Result<JVal, String> {
    let text = std::fs::read_to_string(spec_path).map_err(|e| format!("{}: {e}", spec_path.display()))?;
    parse_json(&text).map_err(|e| e.to_string())
}

pub struct OpOutcome {
    pub lines: Vec<String>,
    pub data: Vec<u8>,
    pub log: Option<(PathBuf, String)>,
    pub fail: Option<String>,
}

// ============================ swap_motor ============================

pub fn swap_motor(spec_path: &Path, dst_override: Option<&str>, dry_run: bool) -> Result<OpOutcome, String> {
    let spec = load_spec(spec_path)?;
    let src = resolve_path(spec_path, &jstr(&spec, "src"));
    let dst = match dst_override {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => resolve_path(spec_path, &jstr(&spec, "dst")),
    };
    if same_file(&src, &dst) {
        return Err("拒绝：dst 与 src 相同".into());
    }
    let mut pf = PicFile::open(&src).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    let proto = jstr(&spec, "proto");
    let tpl = jstr(&spec, "tpl");
    let mut log_entries: Vec<JVal> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    let data;
    {
        let items = shape_items_mut(&mut pf).map_err(|e| e.to_string())?;
        let Some(proto_rec) = find_shape_rec(items, &proto) else {
            return Err(format!("拒绝：克隆源不存在 -> {proto}"));
        };
        let Some(pp) = proto_rec.recs() else { return Err("拒绝：克隆源不是 RefTemplate".into()); };
        if find(pp, "strRefTemplatePath").is_none() {
            return Err("拒绝：克隆源不是 RefTemplate".into());
        }
        let slotnames: Vec<String> = pp
            .iter()
            .filter_map(|r| r.name.strip_prefix("OldTag").map(|x| x.to_string()))
            .collect();
        if slotnames != vec!["0".to_string()] || get_str(pp, "OldTag0") != "MOTOR" {
            return Err(format!("拒绝：克隆源槽位不是单槽 MOTOR（实际 {:?}）", slotnames));
        }
        let pumps = spec.get("pumps").and_then(|v| v.as_arr()).ok_or("spec 缺少 pumps")?;
        // 先整体校验
        let mut seen: HashSet<String> = HashSet::new();
        for p in pumps {
            if let Some(arr) = p.get("drop").and_then(|v| v.as_arr()) {
                for d in arr {
                    let nm = d.as_str().unwrap_or("").to_string();
                    let Some(rec) = find_shape_rec(items, &nm) else {
                        return Err(format!("拒绝：要删的图元不存在 -> {nm}"));
                    };
                    let is_tpl = rec.recs().map(|ch| find(ch, "strRefTemplatePath").is_some()).unwrap_or(false);
                    if is_tpl {
                        return Err(format!("拒绝：{nm} 是 RefTemplate，不当手绘件删"));
                    }
                    if !seen.insert(nm.clone()) {
                        return Err(format!("拒绝：{nm} 被重复删"));
                    }
                }
            }
        }
        let proto_node = proto_rec.clone();
        let mut nid = max_id(items) + 1;
        for p in pumps {
            let disp = jstr(p, "disp");
            let tag = jstr(p, "tag");
            let cx = jnum(p, "cx", 0.0);
            let cy = jnum(p, "cy", 0.0);
            let dx = jnum(p, "dx", -15.0);
            let dy = jnum(p, "dy", -14.0);
            let x = (cx + dx) as i64;
            let y = (cy + dy).round() as i64;
            let mut node = proto_node.clone();
            {
                let pr = node.recs_mut().unwrap();
                set_num_int(pr, "id", nid);
                set_str_nul(pr, "name", &format!("RefTemplate{nid}"));
                set_num_int(pr, "posX", x);
                set_num_int(pr, "posY", y);
                set_str_nul(pr, "strRefTemplatePath", &tpl);
                set_str_nul(pr, "OldTag0", "MOTOR");
                set_str_nul(pr, "NewTag0", &tag);
                set_num_int(pr, "nTagReplaceCount", 1);
            }
            items.push(node);
            lines.push(format!("+ {:<8} -> {:<14} ({:>4},{:>4}) id={}", disp, tag, x, y, nid));
            log_entries.push(JVal::Obj(vec![
                ("op".into(), JVal::Str("add".into())),
                ("name".into(), JVal::Str(format!("RefTemplate{nid}"))),
                ("tpl".into(), JVal::Str(tpl.clone())),
                ("disp".into(), JVal::Str(disp)),
                ("tag".into(), JVal::Str(tag)),
                ("pos".into(), JVal::Arr(vec![JVal::Num(x as f64), JVal::Num(y as f64)])),
            ]));
            if let Some(arr) = p.get("drop").and_then(|v| v.as_arr()) {
                for d in arr {
                    let nm = d.as_str().unwrap_or("").to_string();
                    if remove_shape_node(items, &nm) {
                        dropped.push(nm);
                    }
                }
            }
            nid += 1;
        }
        let bump = spec.get("bump_lastid").and_then(|v| match v {
            JVal::Bool(b) => Some(*b),
            _ => None,
        }).unwrap_or(true);
        let last = if bump { bump_lastid(&mut pf, nid - 1) } else { None };
        lines.push(format!(
            "新增 {} 个机泵模板，删除 {} 个手绘件{}",
            log_entries.len(),
            dropped.len(),
            if dropped.is_empty() { String::new() } else { format!("：{}", dropped.join(", ")) }
        ));
        if let Some((o, n)) = last {
            lines.push(format!("lastID {} -> {}", o, n));
        }
        let log = JVal::Obj(vec![
            ("added".into(), JVal::Arr(log_entries)),
            ("dropped".into(), JVal::Arr(dropped.iter().map(|s| JVal::Str(s.clone())).collect())),
            ("lastid".into(), match last {
                Some((o, n)) => JVal::Obj(vec![("old".into(), JVal::Num(o as f64)), ("new".into(), JVal::Num(n as f64))]),
                None => JVal::Null,
            }),
        ]);
        if dry_run {
            lines.push("dry-run：未写文件".into());
            return Ok(OpOutcome { lines, data: Vec::new(), log: None, fail: None });
        }
        data = pf.build(true).map_err(|e| e.to_string())?;
        let lg = format!("{}.motorlog.json", dst.with_extension("").to_string_lossy());
        // store log text via temporary
        let log_text = dump(&log);
        std::fs::write(&dst, &data).map_err(|e| format!("{}: {e}", dst.display()))?;
        lines.push(format!("wrote {} {} bytes (src {})", dst.display(), data.len(), std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0)));
        return Ok(OpOutcome { lines, data, log: Some((PathBuf::from(lg), log_text)), fail: None });
    }
}

// ============================ swap_block ============================

const DEFAULT_BLOCK_TPL: &str = "机泵\\总貌图中的机泵\\MOTOR.template";

fn bbox_of(p: &[Rec]) -> Option<(f64, f64, f64, f64)> {
    if find(p, "startX").is_some() {
        let sx = find(p, "startX").map(num_val).unwrap_or(0.0);
        let ex = find(p, "endX").map(num_val).unwrap_or(0.0);
        let sy = find(p, "startY").map(num_val).unwrap_or(0.0);
        let ey = find(p, "endY").map(num_val).unwrap_or(0.0);
        return Some((sx.min(ex), sy.min(ey), sx.max(ex), sy.max(ey)));
    }
    if find(p, "left").is_some() {
        return Some((
            find(p, "left").map(num_val).unwrap_or(0.0),
            find(p, "top").map(num_val).unwrap_or(0.0),
            find(p, "right").map(num_val).unwrap_or(0.0),
            find(p, "bottom").map(num_val).unwrap_or(0.0),
        ));
    }
    None
}

fn is_taglike_label(c: &str) -> bool {
    let b = c.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_alphabetic() { i += 1; }
    if i < 1 || i > 3 { return false; }
    if i < b.len() && matches!(b[i], b'-' | b'_' | b' ') { i += 1; }
    let ds = i;
    while i < b.len() && b[i].is_ascii_digit() { i += 1; }
    let nd = i - ds;
    if !(2..=6).contains(&nd) { return false; }
    if i < b.len() && b[i].is_ascii_alphabetic() { i += 1; }
    i == b.len()
}

pub fn swap_block_scan(pic: &Path, out_path: Option<&str>) -> Result<Vec<String>, String> {
    let pf = PicFile::open(pic).map_err(|e| e.to_string())?;
    let shape = pf.stream("Shape").ok_or("没有 Shape 流")?;
    let items = shape
        .get(0)
        .and_then(|r| r.recs())
        .ok_or("Shape 流结构异常")?;
    let mut nodes: Vec<&Vec<Rec>> = Vec::new();
    collect_shape_props(items, &mut nodes);
    let mut lines: Vec<(String, (f64, f64, f64, f64), Option<f64>)> = Vec::new();
    let mut rects: Vec<(String, (f64, f64, f64, f64), Option<f64>)> = Vec::new();
    let mut texts: Vec<(String, (f64, f64, f64, f64), String)> = Vec::new();
    for p in &nodes {
        let nm = get_str(p, "name");
        let Some(bb) = bbox_of(p) else { continue; };
        if nm.starts_with("Line") {
            lines.push((nm, bb, find(p, "edgeColor").map(num_val)));
        } else if nm.starts_with("Rect") {
            let w = bb.2 - bb.0;
            let h = bb.3 - bb.1;
            if (14.0..=26.0).contains(&w) && (14.0..=26.0).contains(&h) {
                rects.push((nm, bb, find(p, "backColor").map(num_val)));
            }
        } else if find(p, "content").is_some() {
            texts.push((nm, bb, get_str(p, "content")));
        }
    }
    // line boxes
    let mut boxes: Vec<(f64, f64, f64, f64, String)> = Vec::new();
    let hs: Vec<(f64, f64, f64, String)> = lines
        .iter()
        .filter(|(_, b, _)| (b.3 - b.1).abs() <= 1.0 && (12.0..=30.0).contains(&(b.2 - b.0)))
        .map(|(nm, b, _)| (b.0, b.2, b.1, nm.clone()))
        .collect();
    for i in 0..hs.len() {
        for j in (i + 1)..hs.len() {
            let a1 = &hs[i];
            let a2 = &hs[j];
            let l = a1.0.max(a2.0);
            let r = a1.1.min(a2.1);
            if r - l < 12.0 { continue; }
            let (t, bo) = if a1.2 <= a2.2 { (a1.2, a2.2) } else { (a2.2, a1.2) };
            if !(14.0..=26.0).contains(&(bo - t)) { continue; }
            if !boxes.iter().any(|x| (l - x.0).abs() < 5.0 && (t - x.1).abs() < 5.0) {
                boxes.push((l, t, r, bo, "line".into()));
            }
        }
    }
    for (nm, b, bg) in &rects {
        let kind = if bg.map(|v| v as i64 == 32768).unwrap_or(false) { "rect".to_string() } else { "rect(灰)".to_string() };
        let _ = nm;
        boxes.push((b.0, b.1, b.2, b.3, kind));
    }
    boxes.sort_by(|a, b| {
        let ra = (a.1 / 6.0).floor();
        let rb = (b.1 / 6.0).floor();
        ra.partial_cmp(&rb).unwrap_or(std::cmp::Ordering::Equal).then(a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    // row groups
    let mut groups: Vec<Vec<(f64, f64, f64, f64, String)>> = Vec::new();
    for bx in &boxes {
        let mut placed = false;
        for g in groups.iter_mut() {
            let last = g.last().unwrap();
            if (last.1 - bx.1).abs() <= 4.0 && (bx.0 - last.0) >= 0.0 && (bx.0 - last.0) <= (last.2 - last.0) + 12.0 {
                g.push(bx.clone());
                placed = true;
                break;
            }
        }
        if !placed { groups.push(vec![bx.clone()]); }
    }
    // merge multi-row blocks
    let mut merged: Vec<Vec<(f64, f64, f64, f64, String)>> = Vec::new();
    for g in groups {
        let gx0 = g.iter().map(|b| b.0).fold(f64::INFINITY, f64::min);
        let gxminy = g.iter().map(|b| b.1).fold(f64::INFINITY, f64::min);
        let mut done = false;
        for m in merged.iter_mut() {
            let mx0 = m.iter().map(|b| b.0).fold(f64::INFINITY, f64::min);
            let mymax = m.iter().map(|b| b.3).fold(f64::NEG_INFINITY, f64::max);
            let mx0max = m.iter().map(|b| b.0).fold(f64::NEG_INFINITY, f64::max);
            let _ = mx0max;
            if (gx0 - mx0).abs() <= 30.0 && mymax <= gxminy && gxminy <= mymax + 26.0 {
                m.extend(g.clone());
                done = true;
                break;
            }
        }
        if !done { merged.push(g); }
    }
    let mut lines_out = Vec::new();
    lines_out.push(format!("== 候选状态块组 {} 组 ==", merged.len()));
    let mut out_rows: Vec<JVal> = Vec::new();
    for g in &merged {
        if g.is_empty() { continue; }
        let l = g.iter().map(|b| b.0).fold(f64::INFINITY, f64::min);
        let r = g.iter().map(|b| b.2).fold(f64::NEG_INFINITY, f64::max);
        let t = g.iter().map(|b| b.1).fold(f64::INFINITY, f64::min);
        let bo = g.iter().map(|b| b.3).fold(f64::NEG_INFINITY, f64::max);
        let mut cand: Vec<(f64, String)> = Vec::new();
        for (_, b, c) in &texts {
            if c.chars().count() < 2 || c.chars().count() > 14 { continue; }
            if b.0 > r + 120.0 || b.2 < l - 120.0 { continue; }
            if !(t - 90.0 <= b.1 && b.1 <= bo + 60.0) { continue; }
            let mut d = (b.0 - r).abs() + (b.1 - bo).abs().min((b.1 - t).abs());
            if is_taglike_label(c) { d -= 40.0; }
            cand.push((d, c.clone()));
        }
        cand.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
        let (ldist, label) = cand.first().cloned().unwrap_or((1e9, String::new()));
        let alt: Vec<String> = cand.iter().skip(1).take(2).map(|x| x.1.clone()).collect();
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for b in g { *kinds.entry(b.4.clone()).or_insert(0) += 1; }
        let mut rows_y: Vec<i64> = g.iter().map(|b| b.1 as i64).collect();
        rows_y.sort_unstable();
        rows_y.dedup();
        lines_out.push(format!(
            "  y={:<4} x={:<4}..{:<4} {} 块({} 行)  {:?}  候选位号={:?}(距{}) 次选{:?}",
            t as i64, l as i64, r as i64, g.len(), rows_y.len(), kinds, label, ldist as i64, alt
        ));
        out_rows.push(JVal::Obj(vec![
            ("y".into(), JVal::Num(t)),
            ("x0".into(), JVal::Num(l)),
            ("x1".into(), JVal::Num(r)),
            ("n".into(), JVal::Num(g.len() as f64)),
            ("boxes".into(), JVal::Arr(g.iter().map(|b| JVal::Arr(vec![JVal::Num(b.0), JVal::Num(b.1), JVal::Num(b.2), JVal::Num(b.3)])).collect())),
            ("kinds".into(), JVal::Obj(kinds.into_iter().map(|(k, v)| (k, JVal::Num(v as f64))).collect())),
            ("label".into(), JVal::Str(label)),
        ]));
    }
    if let Some(o) = out_path {
        if !o.is_empty() {
            std::fs::write(o, dump(&JVal::Arr(out_rows))).map_err(|e| format!("{o}: {e}"))?;
            lines_out.push(format!("-> {o}"));
        }
    }
    lines_out.push("提示：字母顺序通常左起 A/B/C/D；块数=字母数，别凭猜补字母。".into());
    lines_out.push("提示：候选位号只是\"离得近的文字\"，必须回截图核对。".into());
    Ok(lines_out)
}

pub fn swap_block_apply(spec_path: &Path, dst_override: Option<&str>, dry_run: bool) -> Result<OpOutcome, String> {
    let spec = load_spec(spec_path)?;
    let src = resolve_path(spec_path, &jstr(&spec, "src"));
    let dst = match dst_override {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => resolve_path(spec_path, &jstr(&spec, "dst")),
    };
    if same_file(&src, &dst) {
        return Err("拒绝：dst 与 src 相同".into());
    }
    let prefix = jstr(&spec, "prefix");
    let tpl = {
        let t = jstr(&spec, "block_tpl");
        if t.is_empty() { DEFAULT_BLOCK_TPL.to_string() } else { t }
    };
    let mut pf = PicFile::open(&src).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    let mut log: Vec<JVal> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    let data;
    {
        let items = shape_items_mut(&mut pf).map_err(|e| e.to_string())?;
        let proto = jstr(&spec, "proto");
        let Some(proto_rec) = find_shape_rec(items, &proto) else {
            return Err(format!("拒绝：克隆源不是 RefTemplate -> {proto}"));
        };
        if proto_rec.recs().map(|ch| find(ch, "strRefTemplatePath").is_none()).unwrap_or(true) {
            return Err(format!("拒绝：克隆源不是 RefTemplate -> {proto}"));
        }
        let groups = spec.get("groups").and_then(|v| v.as_arr()).cloned().unwrap_or_default();
        let symbols = spec.get("symbols").and_then(|v| v.as_arr()).cloned().unwrap_or_default();
        // 前置校验
        for g in &groups {
            if let Some(drops) = g.get("drop").and_then(|v| v.as_arr()) {
                for d in drops {
                    let nm = d.as_str().unwrap_or("").to_string();
                    let Some(rec) = find_shape_rec(items, &nm) else {
                        return Err(format!("拒绝：要删的图元不存在 -> {nm}"));
                    };
                    if rec.recs().map(|ch| find(ch, "strRefTemplatePath").is_some()).unwrap_or(false) {
                        return Err(format!("拒绝：{nm} 是 RefTemplate，不当死块删"));
                    }
                }
            }
        }
        for s in &symbols {
            let nm = jstr(s, "name");
            if find_shape_rec(items, &nm).is_none() {
                return Err(format!("拒绝：要换型的节点不存在 -> {nm}"));
            }
        }
        let snap = proto_rec.clone();
        let mut nid = max_id(items) + 1;
        let mut add_blocks = 0usize;
        for g in &groups {
            let disp = jstr(g, "disp");
            let mut base = jstr(g, "tag_base");
            if base.is_empty() { base = tag_of(&prefix, &disp); }
            let boxes = g.get("boxes").and_then(|v| v.as_arr()).cloned().unwrap_or_default();
            let letters = g.get("letters").and_then(|v| v.as_arr()).cloned().unwrap_or_default();
            for (boxv, letterv) in boxes.iter().zip(letters.iter()) {
                let letter = letterv.as_str().unwrap_or("").to_string();
                let b = boxv.as_arr().ok_or("boxes 元素应为 [x0,y0,x1,y1]")?;
                if b.len() < 4 { return Err("boxes 元素应为 [x0,y0,x1,y1]".into()); }
                let x0 = b[0].as_num().unwrap_or(0.0);
                let y0 = b[1].as_num().unwrap_or(0.0);
                let x1 = b[2].as_num().unwrap_or(0.0);
                let y1 = b[3].as_num().unwrap_or(0.0);
                let px = ((x0 + x1) / 2.0).floor() as i64 - 10;
                let py = ((y0 + y1) / 2.0).floor() as i64 - 10;
                let tag = format!("{base}{letter}");
                let mut node = snap.clone();
                {
                    let pr = node.recs_mut().unwrap();
                    set_num_int(pr, "id", nid);
                    set_str_nul(pr, "name", &format!("RefTemplate{nid}"));
                    set_num_int(pr, "posX", px);
                    set_num_int(pr, "posY", py);
                    set_str_nul(pr, "strRefTemplatePath", &tpl);
                    for k in ["dbScaleW", "dbScaleH"] {
                        if find(pr, k).is_some() { set_double(pr, k, 1.0); }
                    }
                    set_slots(pr, &[("A", letter.as_str()), ("MOTOR", tag.as_str())]).map_err(|e| e.to_string())?;
                }
                items.push(node);
                lines.push(format!("+ {:<8} {}  tag={:<16} pos({},{})", disp, letter, tag, px, py));
                log.push(JVal::Obj(vec![
                    ("op".into(), JVal::Str("add-block".into())),
                    ("name".into(), JVal::Str(format!("RefTemplate{nid}"))),
                    ("disp".into(), JVal::Str(disp.clone())),
                    ("letter".into(), JVal::Str(letter)),
                    ("tag".into(), JVal::Str(tag)),
                    ("pos".into(), JVal::Arr(vec![JVal::Num(px as f64), JVal::Num(py as f64)])),
                ]));
                add_blocks += 1;
                nid += 1;
            }
            if let Some(drops) = g.get("drop").and_then(|v| v.as_arr()) {
                for d in drops {
                    let nm = d.as_str().unwrap_or("").to_string();
                    if remove_shape_node(items, &nm) { dropped.push(nm); }
                }
            }
        }
        let mut swap_n = 0usize;
        for s in &symbols {
            let nm = jstr(s, "name");
            let Some(node) = find_shape_rec_mut(items, &nm) else {
                return Err(format!("拒绝：要换型的节点不存在 -> {nm}"));
            };
            let stpl = jstr(s, "tpl");
            let slots: Vec<(String, String)> = s
                .get("slots")
                .and_then(|v| v.as_arr())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_arr().and_then(|p| Some((p.first()?.as_str()?.to_string(), p.get(1)?.as_str()?.to_string()))))
                        .collect()
                })
                .unwrap_or_default();
            let pr = node.recs_mut().ok_or("节点结构异常")?;
            set_str_nul(pr, "strRefTemplatePath", &stpl);
            let pairs_ref: Vec<(&str, &str)> = slots.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            set_slots(pr, &pairs_ref).map_err(|e| e.to_string())?;
            let slots_json: Vec<JVal> = slots.iter().map(|(a, b)| JVal::Arr(vec![JVal::Str(a.clone()), JVal::Str(b.clone())])).collect();
            log.push(JVal::Obj(vec![
                ("op".into(), JVal::Str("swap".into())),
                ("name".into(), JVal::Str(nm.clone())),
                ("tpl".into(), JVal::Str(stpl.clone())),
                ("slots".into(), JVal::Arr(slots_json)),
            ]));
            let base = stpl.rsplit(['\\', '/']).next().unwrap_or(&stpl);
            lines.push(format!("~ {:<14} -> {:<26} {:?}", nm, base, slots));
            swap_n += 1;
        }
        let bump = spec.get("bump_lastid").and_then(|v| match v { JVal::Bool(b) => Some(*b), _ => None }).unwrap_or(true);
        let last = if bump { bump_lastid(&mut pf, nid - 1) } else { None };
        lines.push(format!(
            "新增状态块 {}，删除死块 {} 条，换型 {} 台；lastID {:?}",
            add_blocks, dropped.len(), swap_n, last
        ));
        let logv = JVal::Obj(vec![
            ("log".into(), JVal::Arr(log)),
            ("dropped".into(), JVal::Arr(dropped.iter().map(|s| JVal::Str(s.clone())).collect())),
            ("lastid".into(), match last {
                Some((o, n)) => JVal::Obj(vec![("old".into(), JVal::Num(o as f64)), ("new".into(), JVal::Num(n as f64))]),
                None => JVal::Null,
            }),
        ]);
        if dry_run {
            lines.push("dry-run：未写文件".into());
            return Ok(OpOutcome { lines, data: Vec::new(), log: None, fail: None });
        }
        data = pf.build(true).map_err(|e| e.to_string())?;
        std::fs::write(&dst, &data).map_err(|e| format!("{}: {e}", dst.display()))?;
        lines.push(format!("wrote {} {} bytes", dst.display(), data.len()));
        let lg = format!("{}.blocklog.json", dst.with_extension("").to_string_lossy());
        return Ok(OpOutcome { lines, data, log: Some((PathBuf::from(lg), dump(&logv))), fail: None });
    }
}

fn find_shape_rec_mut<'a>(recs: &'a mut [Rec], name: &str) -> Option<&'a mut Rec> {
    for r in recs.iter_mut() {
        if matches!(r.tag, 0x03 | 0x04) {
            let hit = r.recs().map(|ch| get_str(ch, "name") == name).unwrap_or(false);
            if hit { return Some(r); }
            if let Some(ch) = r.recs_mut() {
                if let Some(f) = find_shape_rec_mut(ch, name) { return Some(f); }
            }
        }
    }
    None
}

// ============================ gen_vbar ============================

fn vbar_code_of(disp: &str) -> String {
    let head = disp.split('_').next().unwrap_or("").to_uppercase();
    if matches!(head.as_str(), "LIC" | "LICA" | "LI" | "LL" | "LA") {
        return head;
    }
    let u = disp.to_uppercase();
    if u.starts_with("LIC") { return "LIC".into(); }
    if u.starts_with("LI") || u.starts_with("LL") || u.starts_with("LA") { return "LI".into(); }
    head
}

fn tpl_bbox_ph(path: &Path) -> Result<(f64, f64, String), String> {
    let pf = PicFile::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let shape = pf.stream("Shape").ok_or("模板缺少 Shape")?;
    let items = shape.get(0).and_then(|r| r.recs()).ok_or("模板 Shape 异常")?;
    let mut props = Vec::new();
    collect_shape_props(items, &mut props);
    let mut minx = f64::INFINITY; let mut maxx = f64::NEG_INFINITY;
    let mut miny = f64::INFINITY; let mut maxy = f64::NEG_INFINITY;
    let mut ph = String::new();
    for p in props {
        if find(p, "startX").is_some() {
            let sx = find(p, "startX").map(num_val).unwrap_or(0.0);
            let ex = find(p, "endX").map(num_val).unwrap_or(0.0);
            let sy = find(p, "startY").map(num_val).unwrap_or(0.0);
            let ey = find(p, "endY").map(num_val).unwrap_or(0.0);
            minx = minx.min(sx).min(ex);
            maxx = maxx.max(sx).max(ex);
            miny = miny.min(sy).min(ey);
            maxy = maxy.max(sy).max(ey);
        }
        if ph.is_empty() {
            if let Some(v) = find(p, "AniFillExpression") {
                if let Some(s) = v.str_val() {
                    if !s.is_empty() {
                        ph = s.split('.').next().unwrap_or("").to_string();
                    }
                }
            }
        }
    }
    if !minx.is_finite() || maxx <= minx { return Err("读不到模板包围盒".into()); }
    Ok((maxx - minx, maxy - miny, ph))
}

fn find_template_file(lib: &Path, rel: &str) -> PathBuf {
    let cand = lib.join("UserTemplate").join(rel);
    if cand.exists() { return cand; }
    let mut cur = lib.to_path_buf();
    let parts: Vec<&str> = rel.split(['\\', '/']).collect();
    cur.push(parts[0]);
    let name = parts.last().copied().unwrap_or(rel);
    // 递归找同名文件
    fn walk(dir: &Path, name: &str) -> Option<PathBuf> {
        let rd = std::fs::read_dir(dir).ok()?;
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if let Some(f) = walk(&p, name) { return Some(f); }
            } else if p.file_name().and_then(|s| s.to_str()) == Some(name) {
                return Some(p);
            }
        }
        None
    }
    walk(lib, name).unwrap_or(cand)
}

pub fn gen_vbar_scan(pic: &Path, out_path: Option<&str>) -> Result<Vec<String>, String> {
    let pf = PicFile::open(pic).map_err(|e| e.to_string())?;
    let shape = pf.stream("Shape").ok_or("没有 Shape 流")?;
    let items = shape.get(0).and_then(|r| r.recs()).ok_or("Shape 流异常")?;
    let mut panels: Vec<(String, String, f64, f64)> = Vec::new();
    let mut bars: Vec<(String, f64, f64, f64, f64)> = Vec::new();
    for node in items {
        if !matches!(node.tag, 0x03 | 0x04) { continue; }
        let Some(p) = node.recs() else { continue; };
        let nm = get_str(p, "name");
        let tpl = get_str(p, "strRefTemplatePath");
        if !tpl.is_empty() && kind_of(&tpl) == "AI" {
            let disp = current_display(p, "AI");
            let code = vbar_code_of(&disp);
            if matches!(code.as_str(), "LIC" | "LICA" | "LI" | "LL" | "LA") {
                panels.push((nm, disp, find(p, "posX").map(num_val).unwrap_or(0.0), find(p, "posY").map(num_val).unwrap_or(0.0)));
            }
        } else if nm.contains("Bar") && find(p, "startX").is_some() {
            let x0 = find(p, "startX").map(num_val).unwrap_or(0.0);
            let y0 = find(p, "startY").map(num_val).unwrap_or(0.0);
            let x1 = find(p, "endX").map(num_val).unwrap_or(0.0);
            let y1 = find(p, "endY").map(num_val).unwrap_or(0.0);
            if (y1 - y0) >= (x1 - x0) * 2.0 && (y1 - y0) >= 30.0 {
                bars.push((nm, x0, y0, x1, y1));
            }
        } else if (nm.starts_with("Bar") || nm.starts_with("Rect")) && find(p, "startX").is_some() {
            let x0 = find(p, "startX").map(num_val).unwrap_or(0.0);
            let y0 = find(p, "startY").map(num_val).unwrap_or(0.0);
            let x1 = find(p, "endX").map(num_val).unwrap_or(0.0);
            let y1 = find(p, "endY").map(num_val).unwrap_or(0.0);
            if (8.0..=40.0).contains(&(x1 - x0)) && (y1 - y0) >= 40.0 {
                bars.push((nm, x0, y0, x1, y1));
            }
        }
    }
    let mut lines = Vec::new();
    lines.push(format!("== LI/LIC 面板 {} 个 ==", panels.len()));
    for (nm, disp, x, y) in &panels {
        let mut sorted = bars.clone();
        sorted.sort_by(|a, b| {
            let da = (a.1 - x).abs() + (a.2 + (a.4 - a.2) / 2.0 - y).abs();
            let db = (b.1 - x).abs() + (b.2 + (b.4 - b.2) / 2.0 - y).abs();
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        });
        let near = sorted.first().map(|b| format!("{} ({},{})-({},{})", b.0, b.1 as i64, b.2 as i64, b.3 as i64, b.4 as i64)).unwrap_or_else(|| "无".into());
        lines.push(format!("  {:<14} {:<12} ({:>4},{:>4})  最近柱: {}", nm, disp, *x as i64, *y as i64, near));
    }
    lines.push(format!("== 候选柱矩形 {} 个 ==", bars.len()));
    for b in &bars {
        lines.push(format!("  {:<10} ({},{})-({},{})  {}x{}", b.0, b.1 as i64, b.2 as i64, b.3 as i64, b.4 as i64, (b.3 - b.1) as i64, (b.4 - b.2) as i64));
    }
    if let Some(o) = out_path {
        if !o.is_empty() {
            let pv: Vec<JVal> = panels.iter().map(|(n, d, x, y)| JVal::Obj(vec![
                ("name".into(), JVal::Str(n.clone())), ("disp".into(), JVal::Str(d.clone())),
                ("x".into(), JVal::Num(*x)), ("y".into(), JVal::Num(*y)),
            ])).collect();
            let bv: Vec<JVal> = bars.iter().map(|b| JVal::Obj(vec![
                ("name".into(), JVal::Str(b.0.clone())), ("x0".into(), JVal::Num(b.1)), ("y0".into(), JVal::Num(b.2)),
                ("x1".into(), JVal::Num(b.3)), ("y1".into(), JVal::Num(b.4)),
            ])).collect();
            let doc = JVal::Obj(vec![("panels".into(), JVal::Arr(pv)), ("bars".into(), JVal::Arr(bv))]);
            std::fs::write(o, dump(&doc)).map_err(|e| format!("{o}: {e}"))?;
            lines.push(format!("scan -> {o}"));
        }
    }
    Ok(lines)
}

pub fn gen_vbar_apply(spec_path: &Path, dst_override: Option<&str>, lib: Option<&str>, dry_run: bool) -> Result<OpOutcome, String> {
    let spec = load_spec(spec_path)?;
    let src = resolve_path(spec_path, &jstr(&spec, "src"));
    let dst = match dst_override {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => resolve_path(spec_path, &jstr(&spec, "dst")),
    };
    if same_file(&src, &dst) {
        return Err("拒绝：dst 与 src 相同".into());
    }
    let libp = PathBuf::from(lib.unwrap_or("."));
    let prefix = jstr(&spec, "prefix");
    let proto = jstr(&spec, "proto");
    let bars = spec.get("bars").and_then(|v| v.as_arr()).cloned().unwrap_or_default();
    let mut pf = PicFile::open(&src).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    let mut log: Vec<JVal> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    let data;
    {
        let items = shape_items_mut(&mut pf).map_err(|e| e.to_string())?;
        let Some(proto_rec) = find_shape_rec(items, &proto) else {
            return Err(format!("拒绝：克隆源不是 RefTemplate -> {:?}", proto));
        };
        if proto_rec.recs().map(|ch| find(ch, "strRefTemplatePath").is_none()).unwrap_or(true) {
            return Err(format!("拒绝：克隆源不是 RefTemplate -> {:?}", proto));
        }
        for b in &bars {
            let panel = jstr(b, "panel");
            if find_shape_rec(items, &panel).is_none() {
                return Err(format!("拒绝：面板不存在 -> {panel}"));
            }
            if let Some(drops) = b.get("drop").and_then(|v| v.as_arr()) {
                for d in drops {
                    let nm = d.as_str().unwrap_or("").to_string();
                    let Some(rec) = find_shape_rec(items, &nm) else {
                        return Err(format!("拒绝：要删的图元不存在 -> {nm}"));
                    };
                    if rec.recs().map(|ch| find(ch, "strRefTemplatePath").is_some()).unwrap_or(false) {
                        return Err(format!("拒绝：{nm} 是 RefTemplate，不当手绘件删"));
                    }
                }
            }
        }
        let snap = proto_rec.clone();
        let mut nid = max_id(items) + 1;
        for b in &bars {
            let panel = jstr(b, "panel");
            let prep = find_shape_rec(items, &panel).unwrap().recs().unwrap();
            let kind = kind_of(&get_str(prep, "strRefTemplatePath"));
            let disp = current_display(prep, kind);
            if disp.is_empty() { return Err(format!("拒绝：面板 {panel} 读不到显示名")); }
            let code = vbar_code_of(&disp);
            let mut tname = jstr(b, "tpl");
            if tname.is_empty() {
                tname = if code.contains('C') { "过程值\\V_BAR_LIC.template".into() } else { "过程值\\V_BAR.template".into() };
            }
            let tfile = find_template_file(&libp, &tname);
            let (w, h, ph) = tpl_bbox_ph(&tfile)?;
            if ph.is_empty() {
                return Err(format!("拒绝：模板里读不到占位符（AniFillExpression）-> {tname}"));
            }
            let mut tag = jstr(b, "tag");
            if tag.is_empty() { tag = tag_of(&prefix, &disp); }
            let x0 = jnum(b, "x0", 0.0); let y0 = jnum(b, "y0", 0.0);
            let x1 = jnum(b, "x1", 0.0); let y1 = jnum(b, "y1", 0.0);
            let sw = (x1 - x0) / w;
            let sh = (y1 - y0) / h;
            let mut node = snap.clone();
            {
                let pr = node.recs_mut().unwrap();
                set_num_int(pr, "id", nid);
                set_str_nul(pr, "name", &format!("RefTemplate{nid}"));
                set_num_int(pr, "posX", x0 as i64);
                set_num_int(pr, "posY", y0 as i64);
                set_str_nul(pr, "strRefTemplatePath", &tname.replace('/', "\\"));
                set_double(pr, "dbScaleW", sw);
                set_double(pr, "dbScaleH", sh);
                set_str_nul(pr, "OldTag0", &ph);
                set_str_nul(pr, "NewTag0", &tag);
                set_num_int(pr, "nTagReplaceCount", 1);
            }
            items.push(node);
            lines.push(format!("+ {:<8} {:<12} {}  scale W{:.4} H{:.4}  id={}", disp, tag, tname, sw, sh, nid));
            log.push(JVal::Obj(vec![
                ("name".into(), JVal::Str(format!("RefTemplate{nid}"))),
                ("panel".into(), JVal::Str(panel)),
                ("disp".into(), JVal::Str(disp)),
                ("tpl".into(), JVal::Str(tname)),
                ("tag".into(), JVal::Str(tag)),
                ("rect".into(), JVal::Arr(vec![JVal::Num(x0), JVal::Num(y0), JVal::Num(x1), JVal::Num(y1)])),
                ("scale".into(), JVal::Arr(vec![JVal::Num(sw), JVal::Num(sh)])),
                ("why".into(), JVal::Str(jstr(b, "why"))),
            ]));
            if let Some(drops) = b.get("drop").and_then(|v| v.as_arr()) {
                for d in drops {
                    let nm = d.as_str().unwrap_or("").to_string();
                    if remove_shape_node(items, &nm) { dropped.push(nm); }
                }
            }
            nid += 1;
        }
        let bump = spec.get("bump_lastid").and_then(|v| match v { JVal::Bool(b) => Some(*b), _ => None }).unwrap_or(true);
        let last = if bump { bump_lastid(&mut pf, nid - 1) } else { None };
        lines.push(format!("新增 {} 个液位柱，删除 {} 个手绘件{}", log.len(), dropped.len(), if dropped.is_empty() { String::new() } else { format!("：{}", dropped.join(", ")) }));
        if let Some((o, n)) = last { lines.push(format!("lastID {} -> {}", o, n)); }
        let logv = JVal::Obj(vec![
            ("added".into(), JVal::Arr(log)),
            ("dropped".into(), JVal::Arr(dropped.iter().map(|s| JVal::Str(s.clone())).collect())),
            ("lastid".into(), match last {
                Some((o, n)) => JVal::Obj(vec![("old".into(), JVal::Num(o as f64)), ("new".into(), JVal::Num(n as f64))]),
                None => JVal::Null,
            }),
        ]);
        if dry_run {
            lines.push("dry-run：未写文件".into());
            return Ok(OpOutcome { lines, data: Vec::new(), log: None, fail: None });
        }
        data = pf.build(true).map_err(|e| e.to_string())?;
        std::fs::write(&dst, &data).map_err(|e| format!("{}: {e}", dst.display()))?;
        lines.push(format!("wrote {} {} bytes", dst.display(), data.len()));
        let lg = format!("{}.vbarlog.json", dst.with_extension("").to_string_lossy());
        return Ok(OpOutcome { lines, data, log: Some((PathBuf::from(lg), dump(&logv))), fail: None });
    }
}

// ============================ uniform_panel_scale ============================

pub fn uniform_panel_scale(src: &Path, dst: &Path, scale_w: Option<f64>, scale_h: Option<f64>) -> Result<OpOutcome, String> {
    if same_file(&src, &dst) {
        return Err("拒绝：dst 与 src 相同".into());
    }
    if scale_w.is_none() && scale_h.is_none() {
        return Err("至少给 --scale-w 或 --scale-h".into());
    }
    let mut pf = PicFile::open(src).map_err(|e| e.to_string())?;
    let mut n_panel = 0usize;
    let mut n_changed = 0usize;
    {
        let items = shape_items_mut(&mut pf).map_err(|e| e.to_string())?;
        let mut props_list: Vec<*mut Vec<Rec>> = Vec::new();
        collect_shape_props_mut(items, &mut props_list);
        for ptr in props_list {
            let pr = unsafe { &mut *ptr };
            if find(pr, "posX").is_none() || find(pr, "strRefTemplatePath").is_none() { continue; }
            let k = kind_of(&get_str(pr, "strRefTemplatePath"));
            if k != "AI" && k != "PID" { continue; }
            n_panel += 1;
            for (key, target) in [("dbScaleW", scale_w), ("dbScaleH", scale_h)] {
                let Some(tval) = target else { continue; };
                if find(pr, key).is_none() { continue; }
                let cur = find(pr, key).map(num_val).unwrap_or(1.0);
                let newv = (cur.min(tval) * 10000.0).round() / 10000.0;
                if (newv - cur).abs() > 1e-9 {
                    set_num(pr, key, newv);
                    n_changed += 1;
                }
            }
        }
    }
    let data = pf.build(true).map_err(|e| e.to_string())?;
    std::fs::write(dst, &data).map_err(|e| format!("{}: {e}", dst.display()))?;
    Ok(OpOutcome {
        lines: vec![format!("面板 {} 块，改字段 {} 处 → {} ({} B)", n_panel, n_changed, dst.display(), data.len())],
        data,
        log: None,
        fail: None,
    })
}

fn collect_shape_props_mut<'a>(recs: &'a mut Vec<Rec>, out: &mut Vec<*mut Vec<Rec>>) {
    for r in recs.iter_mut() {
        if matches!(r.tag, 0x03 | 0x04) {
            if let Some(ch) = r.recs_mut() {
                out.push(ch as *mut Vec<Rec>);
                collect_shape_props_mut(ch, out);
            }
        }
    }
}

// ============================ del_stacked ============================

pub fn del_stacked(src: &Path, dst: &Path, extra: &str, report: Option<&str>) -> Result<(Vec<String>, Option<JVal>), String> {
    if same_file(&src, &dst) {
        return Err("拒绝：dst 与 src 相同（本工具不回写原文件）".into());
    }
    let extras: HashSet<String> = extra.replace('，', ",").split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
    let mut pf = PicFile::open(src).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    let mut dropped: Vec<(String, String)> = Vec::new();
    {
        let items = shape_items_mut(&mut pf).map_err(|e| e.to_string())?;
        let mut keep: Vec<Rec> = Vec::new();
        for it in items.drain(..) {
            if !matches!(it.tag, 0x03 | 0x04) { keep.push(it); continue; }
            let props = it.recs().cloned().unwrap_or_default();
            let nm = get_str(&props, "name");
            let content = find(&props, "content").and_then(|r| r.str_val()).unwrap_or_default();
            let is_text = it.tag == 0x02 || true; // 内容判定与名字前缀同 Python
            if nm.starts_with("Text") && is_text && (content.contains('\n') || extras.contains(&nm)) {
                dropped.push((nm, content.replace('\n', "/")));
            } else {
                keep.push(it);
            }
        }
        *items = keep;
    }
    let missing: Vec<String> = extras.iter().filter(|e| !dropped.iter().any(|(n, _)| n == *e)).cloned().collect();
    if !missing.is_empty() {
        lines.push(format!("!! --extra 里没找到：{}", missing.join(" ")));
    }
    let total_top: usize = {
        let items = shape_items_mut(&mut pf).map_err(|e| e.to_string())?;
        items.len()
    };
    lines.push(format!("删除 {} 条，保留 {} 个顶层图元", dropped.len(), total_top));
    for (n, c) in &dropped {
        let short: String = c.chars().take(28).collect();
        lines.push(format!("  {:<9} {:?}", n, short));
    }
    let data = pf.build(true).map_err(|e| e.to_string())?;
    std::fs::write(dst, &data).map_err(|e| format!("{}: {e}", dst.display()))?;
    lines.push(format!("wrote {} {} bytes (src {})", dst.display(), data.len(), std::fs::metadata(src).map(|m| m.len()).unwrap_or(0)));
    let rep = if let Some(r) = report {
        if !r.is_empty() {
            let doc = JVal::Obj(vec![
                ("src".into(), JVal::Str(src.to_string_lossy().to_string())),
                ("dst".into(), JVal::Str(dst.to_string_lossy().to_string())),
                ("dropped".into(), JVal::Arr(dropped.iter().map(|(n, c)| JVal::Obj(vec![("name".into(), JVal::Str(n.clone())), ("content".into(), JVal::Str(c.clone()))])).collect())),
                ("extras".into(), JVal::Arr(missing.is_empty().then(|| extras.iter().cloned().map(JVal::Str).collect()).unwrap_or_default())),
            ]);
            std::fs::write(r, dump(&doc)).map_err(|e| format!("{r}: {e}"))?;
            Some(doc)
        } else { None }
    } else { None };
    Ok((lines, rep))
}

// ============================ audit_layout ============================

struct PanelAudit {
    name: String,
    x: f64,
    y: f64,
    tpl: String,
    sw: f64,
    sh: f64,
    disp: String,
}

fn audit_frame(p: &PanelAudit) -> Option<(f64, f64, f64, f64, String)> {
    let k = kind_of(&p.tpl);
    let (ox, oy, w, h) = match k {
        "AI" => (14.0, 3.0, 98.0, 35.0),
        "PID" => (19.0, 7.0, 105.0, 37.0),
        _ => return None,
    };
    let x0 = p.x + (ox * p.sw).round();
    let y0 = p.y + (oy * p.sh).round();
    Some((x0, y0, x0 + (w * p.sw).round(), y0 + (h * p.sh).round(), k.to_string()))
}

fn rect_inter(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> f64 {
    let w = a.2.min(b.2) - a.0.max(b.0);
    let h = a.3.min(b.3) - a.1.max(b.1);
    if w > 0.0 && h > 0.0 { w * h } else { 0.0 }
}

fn seg_hit(l: (f64, f64, f64, f64), r: (f64, f64, f64, f64)) -> bool {
    let n = (l.2 - l.0).abs().max((l.3 - l.1).abs()).max(1.0) as i64;
    for i in 0..=n {
        let t = i as f64 / n as f64;
        let x = l.0 + (l.2 - l.0) * t;
        let y = l.1 + (l.3 - l.1) * t;
        if x >= r.0 && x <= r.2 && y >= r.1 && y <= r.3 { return true; }
    }
    false
}

pub fn audit_layout(pic: &Path) -> Result<Vec<String>, String> {
    let pf = PicFile::open(pic).map_err(|e| e.to_string())?;
    let shape = pf.stream("Shape").ok_or("没有 Shape 流")?;
    let items = shape.get(0).and_then(|r| r.recs()).ok_or("Shape 流异常")?;
    let mut nodes: Vec<&Vec<Rec>> = Vec::new();
    collect_shape_props(items, &mut nodes);
    let mut texts: Vec<(String, f64, f64, f64, f64, String)> = Vec::new();
    let mut lines: Vec<(String, f64, f64, f64, f64)> = Vec::new();
    let mut panels: Vec<PanelAudit> = Vec::new();
    for p in nodes {
        if find(p, "content").is_some() && find(p, "fontColor").is_some() {
            texts.push((
                get_str(p, "name"),
                find(p, "startX").map(num_val).unwrap_or(0.0),
                find(p, "startY").map(num_val).unwrap_or(0.0),
                find(p, "endX").map(num_val).unwrap_or(0.0),
                find(p, "endY").map(num_val).unwrap_or(0.0),
                get_str(p, "content"),
            ));
        } else if find(p, "startX").is_some() && find(p, "endX").is_some() {
            lines.push((
                get_str(p, "name"),
                find(p, "startX").map(num_val).unwrap_or(0.0),
                find(p, "startY").map(num_val).unwrap_or(0.0),
                find(p, "endX").map(num_val).unwrap_or(0.0),
                find(p, "endY").map(num_val).unwrap_or(0.0),
            ));
        }
        if find(p, "posX").is_some() && find(p, "posY").is_some() && find(p, "strRefTemplatePath").is_some() {
            let tpl = get_str(p, "strRefTemplatePath");
            let k = kind_of(&tpl);
            let disp = if k == "AI" { slot(p, "VALUE") } else if k == "PID" { slot(p, "PIC10101") } else { String::new() };
            panels.push(PanelAudit {
                name: get_str(p, "name"),
                x: find(p, "posX").map(num_val).unwrap_or(0.0),
                y: find(p, "posY").map(num_val).unwrap_or(0.0),
                tpl,
                sw: find(p, "dbScaleW").map(num_val).unwrap_or(1.0),
                sh: find(p, "dbScaleH").map(num_val).unwrap_or(1.0),
                disp,
            });
        }
    }
    let frames: Vec<(usize, (f64, f64, f64, f64, String))> = panels.iter().enumerate().filter_map(|(i, p)| audit_frame(p).map(|f| (i, f))).collect();
    let mut out = vec![format!("面板 {}  文字 {}  线段 {}", panels.len(), texts.len(), lines.len())];
    let mut bad_text = Vec::new();
    let mut bad_line = Vec::new();
    for (i, f) in &frames {
        let r = (f.0, f.1, f.2, f.3);
        let mut hits = Vec::new();
        for (tn, tx0, ty0, tx1, ty1, txt) in &texts {
            let ov = rect_inter(r, (*tx0, *ty0, *tx1, *ty1));
            if ov > 0.0 { hits.push((tn.clone(), txt.clone(), ov)); }
        }
        if !hits.is_empty() { bad_text.push((panels[*i].name.clone(), panels[*i].disp.clone(), r, hits)); }
        let mut ln = Vec::new();
        for (lnm, x0, y0, x1, y1) in &lines {
            if seg_hit((*x0, *y0, *x1, *y1), r) { ln.push(lnm.clone()); }
        }
        if !ln.is_empty() { bad_line.push((panels[*i].name.clone(), panels[*i].disp.clone(), r, ln.len())); }
    }
    let mut bad_pair = Vec::new();
    for a in 0..frames.len() {
        for b in (a + 1)..frames.len() {
            let fa = frames[a].1.clone();
            let fb = frames[b].1.clone();
            let ov = rect_inter((fa.0, fa.1, fa.2, fa.3), (fb.0, fb.1, fb.2, fb.3));
            if ov > 60.0 {
                bad_pair.push((panels[frames[a].0].name.clone(), panels[frames[b].0].name.clone(), ov));
            }
        }
    }
    out.push(format!("压到文字的面板: {}", bad_text.len()));
    for (n, d, r, hits) in bad_text.iter().take(20) {
        let hh: Vec<String> = hits.iter().map(|(a, b, c)| format!("({:?},{:?},{})", a, b, *c as i64)).collect();
        out.push(format!("   {} {} ({},{},{},{}) [{}]", n, d, r.0 as i64, r.1 as i64, r.2 as i64, r.3 as i64, hh.join(", ")));
    }
    out.push(format!("压到线段的面板: {}   线段被压总数: {}", bad_line.len(), bad_line.iter().map(|x| x.3).sum::<usize>()));
    for (n, d, r, c) in bad_line.iter().take(20) {
        out.push(format!("   {} {} ({},{},{},{}) {}", n, d, r.0 as i64, r.1 as i64, r.2 as i64, r.3 as i64, c));
    }
    out.push(format!("互相叠压的面板对(>60px²): {}", bad_pair.len()));
    for (a, b, ov) in bad_pair.iter().take(20) {
        out.push(format!("    {} {} {}", a, b, *ov as i64));
    }
    Ok(out)
}

// ============================ slotdump / deliver_check ============================

pub fn slotdump(pic: &Path, stats_only: bool) -> Result<Vec<String>, String> {
    let pf = PicFile::open(pic).map_err(|e| e.to_string())?;
    let shape = pf.stream("Shape").ok_or("没有 Shape 流")?;
    let items = shape.get(0).and_then(|r| r.recs()).ok_or("Shape 流异常")?;
    let mut panels: Vec<(String, String, String, usize, f64, f64, Vec<(String, String)>, bool)> = Vec::new();
    for (node, p) in iter_panels(items) {
        let _ = node;
        let nm = get_str(p, "name");
        let path = get_str(p, "strRefTemplatePath");
        let kind = {
            let k = kind_of(&path);
            if !k.is_empty() { k.to_string() }
            else if path.contains("ARROW") { "ARROW".to_string() }
            else { path.rsplit(['\\', '/']).next().unwrap_or(&path).replace(".template", "") }
        };
        panels.push((
            nm, kind, path, crate::restore::count_of(p),
            find(p, "posX").map(num_val).unwrap_or(0.0),
            find(p, "posY").map(num_val).unwrap_or(0.0),
            slot_pairs(p),
            crate::restore::bound(p),
        ));
    }
    let mut out = Vec::new();
    if stats_only {
        let mut per: std::collections::BTreeMap<String, [usize; 2]> = std::collections::BTreeMap::new();
        for (_, _, path, _, _, _, _, isb) in &panels {
            let k = {
                let kk = kind_of(path);
                if !kk.is_empty() { kk.to_string() } else if path.contains("ARROW") { "ARROW".into() } else { "?".into() }
            };
            let e = per.entry(k).or_insert([0, 0]);
            e[if *isb { 0 } else { 1 }] += 1;
        }
        out.push(format!("{:<8} {:>6} {:>6}", "类型", "已绑", "未绑"));
        for (k, v) in &per {
            out.push(format!("{:<8} {:>6} {:>6}", k, v[0], v[1]));
        }
        let tag = pf.raw_stream("Tag").cloned().unwrap_or_default();
        out.push(format!("\nTag 段 {} 字节", tag.len()));
        for kw in [b"VALUE.PV".as_slice(), b"VALUE.MV".as_slice()] {
            let cnt = tag.windows(kw.len()).filter(|w| *w == kw).count();
            out.push(format!("  含 {:<9} {} 次", String::from_utf8_lossy(kw), cnt));
        }
    } else {
        out.push(format!("{:<16} {:<6} {:<4} {:<11} {}", "name", "类型", "count", "坐标", "槽序（Old->New）"));
        for (nm, kind, _, cnt, x, y, pairs, isb) in &panels {
            let txt = if pairs.is_empty() { "(无槽)".to_string() } else { pairs.iter().map(|(o, n)| format!("{}->{}", o, n)).collect::<Vec<_>>().join(" | ") };
            out.push(format!("{:<16} {:<6} {:<4} ({:>4},{:>4}) {}{}", nm, kind, cnt, *x as i64, *y as i64, txt, if *isb { "" } else { "   <<未绑" }));
        }
    }
    Ok(out)
}

fn iter_panels<'a>(recs: &'a Vec<Rec>) -> Vec<(&'a Rec, &'a Vec<Rec>)> {
    let mut out = Vec::new();
    fn walk<'a>(recs: &'a Vec<Rec>, out: &mut Vec<(&'a Rec, &'a Vec<Rec>)>) {
        for r in recs {
            if matches!(r.tag, 0x03 | 0x04) {
                if let Some(ch) = r.recs() {
                    if is_panel_container(ch) {
                        out.push((r, ch));
                    }
                    walk(ch, out);
                }
            }
        }
    }
    walk(recs, &mut out);
    out
}

fn valve_kind(name: &str) -> (String, String) {
    let parts: Vec<String> = name.to_uppercase().split('_').map(|s| s.to_string()).collect();
    let mode = parts.iter().find(|p| ["FC", "FO", "FL"].contains(&p.as_str())).cloned().unwrap_or_default();
    let orient = parts.iter().rev().find(|p| ["U", "L", "R", "D"].contains(&p.as_str())).cloned().unwrap_or_default();
    (mode, orient)
}

fn motor_kind(tpl: &str) -> String {
    let b = tpl.replace(['\\', '/'], "/").rsplit('/').next().unwrap_or(tpl).replace(".template", "").to_uppercase();
    let up = tpl.to_uppercase();
    for (tag, key) in [("FOUR", "FOUR_MOTOR"), ("THREE", "THREE_MOTOR"), ("TWO", "TWO_MOTOR")] {
        if up.contains(key) { return tag.into(); }
    }
    if tpl.contains("控制泵") { return "SINGLE".into(); }
    if b == "MOTOR" { return "BLK".into(); }
    "OTHER".into()
}

pub fn deliver_check(pic: &Path, expect_path: Option<&str>, strict: bool, json_out: Option<&str>) -> Result<(Vec<String>, bool), String> {
    let pf = PicFile::open(pic).map_err(|e| e.to_string())?;
    let shape = pf.stream("Shape").ok_or("没有 Shape 流")?;
    let items = shape.get(0).and_then(|r| r.recs()).ok_or("Shape 流异常")?;
    let mut rows: Vec<(String, String, &Vec<Rec>)> = Vec::new();
    for (_, p) in iter_panels(items) {
        rows.push((get_str(p, "name"), get_str(p, "strRefTemplatePath"), p));
    }
    let mut cnt: BTreeMap<String, usize> = BTreeMap::new();
    let mut sub: BTreeMap<String, usize> = BTreeMap::new();
    let mut unb: BTreeMap<String, usize> = BTreeMap::new();
    let mut detail: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (nm, tpl, p) in &rows {
        let kind = kind_of(tpl);
        let b = tpl.replace(['\\', '/'], "/").rsplit('/').next().unwrap_or(tpl).replace(".template", "");
        let mut k = if !kind.is_empty() { kind.to_string() } else { format!("OTHER:{b}") };
        if kind.is_empty() && b.to_uppercase().starts_with("ARROW") { k = "ARROW".into(); }
        if b.to_uppercase().contains("MOTOR") && k == format!("OTHER:{b}") { k = "MOTOR".into(); }
        *cnt.entry(k.clone()).or_insert(0) += 1;
        detail.entry(k.clone()).or_default().push(nm.clone());
        if kind == "VALVE" {
            let (m, o) = valve_kind(&b);
            *sub.entry(format!("VALVE_{}", if m.is_empty() { "?" } else { &m })).or_insert(0) += 1;
            *sub.entry(format!("VALVE_ORIENT_{}", if o.is_empty() { "?" } else { &o })).or_insert(0) += 1;
        } else if kind == "MOTOR" || k == "MOTOR" {
            *sub.entry(format!("MOTOR_{}", motor_kind(tpl))).or_insert(0) += 1;
        } else if kind == "V_BAR" || kind == "BAR" {
            *sub.entry(format!("{}_{}", kind, if b.contains("LIC") { "LIC" } else { "LI" })).or_insert(0) += 1;
        } else if k == "ARROW" {
            *sub.entry(format!("ARROW_{}", if b.to_uppercase().contains("_L") { "L" } else { "R" })).or_insert(0) += 1;
        } else if kind == "PID" || kind == "AI" {
            let n2 = get_int(p, "nTagReplaceCount");
            *sub.entry(format!("{}_COUNT{}", kind, n2)).or_insert(0) += 1;
        }
        let ts = crate::restore::tag_slot(kind);
        if !ts.is_empty() {
            let v = slot(p, ts);
            if v.is_empty() || v == ts { *unb.entry(k.clone()).or_insert(0) += 1; }
        }
    }
    let mut out = Vec::new();
    out.push(format!("== 类型盘点：{} ==", pic.file_name().and_then(|s| s.to_str()).unwrap_or("")));
    out.push(format!("{:<22} {:>5} {:>5} {}", "类型", "数量", "未绑", "子类型分布"));
    let mut ks: Vec<&String> = cnt.keys().collect();
    ks.sort_by(|a, b| cnt[*b].cmp(&cnt[*a]).then(a.cmp(b)));
    for k in ks {
        let mut subs = BTreeMap::new();
        let prefix = format!("{k}_");
        for (kk, v) in &sub {
            if kk.starts_with(&prefix) { subs.insert(kk[prefix.len()..].to_string(), *v); }
        }
        out.push(format!("{:<22} {:>5} {:>5} {}", k, cnt[k], unb.get(k).unwrap_or(&0), if subs.is_empty() { String::new() } else { format!("{:?}", subs) }));
    }
    let sum_cnt: usize = cnt.values().sum();
    let sum_unb: usize = unb.values().sum();
    out.push(format!("合计 {} 个模板实例；未绑槽合计 {} 个", sum_cnt, sum_unb));
    let mut got: HashMap<String, usize> = cnt.iter().map(|(k, v)| (k.clone(), *v)).collect();
    for (k, v) in &sub { got.insert(k.clone(), *v); }
    if let Some(j) = json_out {
        if !j.is_empty() {
            let doc = JVal::Obj(vec![
                ("count".into(), JVal::Obj(cnt.iter().map(|(k, v)| (k.clone(), JVal::Num(*v as f64))).collect())),
                ("subtype".into(), JVal::Obj(sub.iter().map(|(k, v)| (k.clone(), JVal::Num(*v as f64))).collect())),
                ("unbound".into(), JVal::Obj(unb.iter().map(|(k, v)| (k.clone(), JVal::Num(*v as f64))).collect())),
                ("detail".into(), JVal::Obj(detail.iter().map(|(k, v)| (k.clone(), JVal::Arr(v.iter().map(|s| JVal::Str(s.clone())).collect()))).collect())),
            ]);
            std::fs::write(j, dump(&doc)).map_err(|e| format!("{j}: {e}"))?;
            out.push(format!("明细 -> {j}"));
        }
    }
    let mut bad: Vec<String> = Vec::new();
    if let Some(ep) = expect_path {
        let text = std::fs::read_to_string(ep).map_err(|e| format!("{ep}: {e}"))?;
        let exp = parse_json(&text).map_err(|e| e.to_string())?;
        out.push("\n== 与截图计数对账 ==".into());
        if let JVal::Obj(items) = &exp {
            for (k, wantv) in items {
                let want = wantv.as_num().unwrap_or(0.0) as usize;
                let have = got.get(k).copied().unwrap_or(0);
                let ok = have == want;
                out.push(format!("  {} {:<16} 截图 {:>3} / 文件 {:>3}", if ok { "OK " } else { "!! " }, k, want, have));
                if !ok { bad.push(k.clone()); }
            }
        }
    }
    if strict && sum_unb > 0 {
        bad.push(format!("未绑槽 {} 个", sum_unb));
    }
    let ok = bad.is_empty();
    if !ok {
        out.push(format!("\n!! 自检不通过：{:?}", bad));
    } else if expect_path.is_some() || strict {
        out.push("\n自检通过".into());
    } else {
        out.push("\n盘点完成（未给 --expect，未做对账）".into());
    }
    Ok((out, ok))
}

// ============================ verify ============================

pub fn verify_pic(a_path: &Path, b_path: &Path) -> Result<Vec<String>, String> {
    let a = PicFile::open(a_path).map_err(|e| e.to_string())?;
    let mut b = PicFile::open(b_path).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    // 1) 语义 round-trip（Rust 重新压缩后与原文件解压流比较）
    let rebuild = b.build(true).map_err(|e| e.to_string())?;
    let b2 = PicFile::from_bytes(rebuild.clone()).map_err(|e| e.to_string())?;
    let mut rt_ok = true;
    for n in b.order() {
        let s1 = b.raw_stream(n).cloned().unwrap_or_default();
        let s2 = b2.raw_stream(n).cloned().unwrap_or_default();
        if s1 != s2 { rt_ok = false; }
    }
    out.push(format!("round-trip: {}", if rt_ok { "OK 无损" } else { "!! 不一致" }));
    // 3) 段落比较
    let mut bad = Vec::new();
    for k in b.order() {
        if k == "Shape" || k == "Text" || k == "DocInfo" && false { continue; }
        if k == "Text" { continue; }
        if a.raw_stream(k) != b.raw_stream(k) {
            bad.push(k.clone());
        }
    }
    for k in ["Text"] {
        if b.raw_stream(k).is_some() && a.raw_stream(k) != b.raw_stream(k) {
            out.push(format!("  段落 {}（字符串池）随改字变化：{} -> {} B，正常", k, a.raw_stream(k).map(|v| v.len()).unwrap_or(0), b.raw_stream(k).map(|v| v.len()).unwrap_or(0)));
        }
    }
    if bad.is_empty() {
        out.push("段落比对: DocInfo/PageInfo/Tag 等非 Shape 非文字池段落全部逐字节一致".into());
    } else {
        out.push(format!("!! 段落变化: {}", bad.join(", ")));
    }
    // 2) 节点快照比较
    fn snap(pf: &PicFile) -> BTreeMap<String, BTreeMap<String, String>> {
        let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        if let Some(shape) = pf.stream("Shape") {
            if let Some(items) = shape.get(0).and_then(|r| r.recs()) {
                for (_, p) in iter_panels(items) {
                    let nm = get_str(p, "name");
                    let mut d = BTreeMap::new();
                    for f in p {
                        if !matches!(f.tag, 0x03 | 0x04) {
                            d.insert(f.name.clone(), prop_to_string(f));
                        }
                    }
                    out.insert(format!("P:{nm}"), d);
                }
                fn rec(recs: &Vec<Rec>, out: &mut BTreeMap<String, BTreeMap<String, String>>) {
                    for r in recs {
                        if matches!(r.tag, 0x03 | 0x04) {
                            if let Some(p) = r.recs() {
                                let nm = get_str(p, "name");
                                if !nm.is_empty() {
                                    let mut d = BTreeMap::new();
                                    for f in p {
                                        if !matches!(f.tag, 0x03 | 0x04) {
                                            d.insert(f.name.clone(), prop_to_string(f));
                                        }
                                    }
                                    out.entry(format!("N:{nm}")).or_insert(d);
                                }
                                rec(p, out);
                            }
                        }
                    }
                }
                rec(items, &mut out);
            }
        }
        out
    }
    let sa = snap(&a);
    let sb = snap(&b);
    let added: Vec<&String> = sb.keys().filter(|k| !sa.contains_key(*k)).collect();
    let removed: Vec<&String> = sa.keys().filter(|k| !sb.contains_key(*k)).collect();
    let mut changed = Vec::new();
    for (k, av) in &sa {
        if let Some(bv) = sb.get(k) {
            if av != bv {
                let mut diff = Vec::new();
                for fk in av.keys().chain(bv.keys()).collect::<HashSet<_>>() {
                    if av.get(fk) != bv.get(fk) {
                        diff.push(format!("{}: {:?} -> {:?}", fk, av.get(fk), bv.get(fk)));
                    }
                }
                changed.push((k.clone(), diff));
            }
        }
    }
    out.push(format!("节点总数 {} -> {}", sa.len(), sb.len()));
    out.push(format!("新增 {}：{:?}", added.len(), added.iter().take(10).collect::<Vec<_>>()));
    out.push(format!("删除 {}：{:?}", removed.len(), removed.iter().take(10).collect::<Vec<_>>()));
    out.push(format!("修改 {}：", changed.len()));
    for (k, d) in changed {
        out.push(format!("   {:<20} [{}]", k, d.join(", ")));
    }
    Ok(out)
}

fn prop_to_string_or_empty(p: &Vec<Rec>, key: &str) -> String {
    find(p, key).map(prop_to_string).unwrap_or_default()
}

fn prop_to_string(f: &Rec) -> String {
    match &f.val {
        RVal::Str(b) => {
            let mut end = b.len();
            while end > 0 && b[end - 1] == 0 { end -= 1; }
            gbk_decode(&b[..end])
        }
        RVal::Int(v) => v.to_string(),
        RVal::Double(v) => format!("{v}"),
        RVal::Byte(v) => v.to_string(),
        RVal::Blob(flag, d) => format!("blob:{flag}:{}", d.len()),
        RVal::Recs(_) => "<recs>".into(),
    }
}

// ============================ pic_inventory / pic_dump ============================

pub fn pic_dump(pic: &Path) -> Result<Vec<String>, String> {
    let pf = PicFile::open(pic).map_err(|e| e.to_string())?;
    let shape = pf.stream("Shape").ok_or("没有 Shape 流")?;
    let root = shape.get(0).and_then(|r| r.recs()).ok_or("Shape 流异常")?;
    let mut out = Vec::new();
    fn rec(recs: &Vec<Rec>, depth: usize, out: &mut Vec<String>) {
        for r in recs {
            if !matches!(r.tag, 0x03 | 0x04) { continue; }
            let Some(p) = r.recs() else { continue; };
            let nm = get_str(p, "name");
            let mut obj: Vec<(String, JVal)> = Vec::new();
            obj.push(("name".into(), JVal::Str(nm.clone())));
            obj.push(("depth".into(), JVal::Num(depth as f64)));
            let prefer = ["posX", "posY", "startX", "startY", "endX", "endY", "fontColor", "backColor", "edgeColor", "fillColor", "edgeStyle", "edgeWidth", "content", "strMax", "strRefTemplatePath", "nTagReplaceCount", "caption", "nCount"];
            for k in prefer {
                if let Some(f) = find(p, k) {
                    if !matches!(f.val, RVal::Blob(..) | RVal::Recs(_)) { obj.push((k.into(), rec_to_jval(f))); }
                }
            }
            for i in 0..10 {
                for pre in ["OldTag", "NewTag"] {
                    let k = format!("{pre}{i}");
                    if let Some(f) = find(p, &k) {
                        if !matches!(f.val, RVal::Blob(..) | RVal::Recs(_)) { obj.push((k, rec_to_jval(f))); }
                    }
                }
            }
            let known: HashSet<String> = obj.iter().map(|(k, _)| k.clone()).collect();
            for f in p {
                if matches!(f.tag, 0x03 | 0x04) || known.contains(&f.name) { continue; }
                if matches!(f.val, RVal::Blob(..) | RVal::Recs(_)) { continue; }
                obj.push((f.name.clone(), rec_to_jval(f)));
            }
            out.push(compact_json(&JVal::Obj(obj)));
            rec(p, depth + 1, out);
        }
    }
    rec(root, 0, &mut out);
    Ok(out)
}

fn compact_json(v: &JVal) -> String {
    fn esc(s: &str) -> String {
        let mut o = String::new();
        for ch in s.chars() {
            match ch {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                '\n' => o.push_str("\\n"),
                '\r' => o.push_str("\\r"),
                '\t' => o.push_str("\\t"),
                c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
                c => o.push(c),
            }
        }
        o
    }
    match v {
        JVal::Null => "null".into(),
        JVal::Bool(b) => b.to_string(),
        JVal::Num(n) => {
            if n.fract() == 0.0 && n.abs() < 9e15 { format!("{}", *n as i64) } else { format!("{n}") }
        }
        JVal::Str(s) => format!("\"{}\"", esc(s)),
        JVal::Arr(a) => format!("[{}]", a.iter().map(compact_json).collect::<Vec<_>>().join(", ")),
        JVal::Obj(o) => format!("{{{}}}", o.iter().map(|(k, v)| format!("\"{}\": {}", esc(k), compact_json(v))).collect::<Vec<_>>().join(", ")),
    }
}

fn rec_to_jval(f: &Rec) -> JVal {
    match &f.val {
        RVal::Str(b) => {
            let mut end = b.len();
            while end > 0 && b[end - 1] == 0 { end -= 1; }
            JVal::Str(gbk_decode(&b[..end]))
        }
        RVal::Int(v) => JVal::Num(*v as f64),
        RVal::Double(v) => JVal::Num(*v),
        RVal::Byte(v) => JVal::Num(*v as f64),
        RVal::Blob(flag, d) => JVal::Str(format!("blob:{flag}:{}", d.len())),
        RVal::Recs(_) => JVal::Str("<recs>".into()),
    }
}

pub fn pic_inventory(pic: &Path) -> Result<Vec<String>, String> {
    let pf = PicFile::open(pic).map_err(|e| e.to_string())?;
    let shape = pf.stream("Shape").ok_or("没有 Shape 流")?;
    let items = shape.get(0).and_then(|r| r.recs()).ok_or("Shape 流异常")?;
    let mut cls: BTreeMap<String, usize> = BTreeMap::new();
    let mut rows: Vec<(f64, f64, String)> = Vec::new();
    for it in items {
        if !matches!(it.tag, 0x03 | 0x04) { continue; }
        let Some(p) = it.recs() else { continue; };
        let nm = get_str(p, "name");
        let base: String = nm.trim_end_matches(|c: char| c.is_ascii_digit()).to_string();
        *cls.entry(base).or_insert(0) += 1;
        if nm.starts_with("Text") {
            let y = find(p, "startY").map(num_val).unwrap_or(0.0);
            let x = find(p, "startX").map(num_val).unwrap_or(0.0);
            rows.push((y, x, format!("{:?}", (y as i64, x as i64, &nm, get_str(p, "content"), prop_to_string_or_empty(p, "fontColor"), prop_to_string_or_empty(p, "nTextType"), prop_to_string_or_empty(p, "alignment"), prop_to_string_or_empty(p, "nLineCount")))));
        } else if nm.starts_with("RefTemplate") {
            let y = find(p, "posY").map(num_val).unwrap_or(0.0);
            let x = find(p, "posX").map(num_val).unwrap_or(0.0);
            let mut tags: Vec<(String, String)> = Vec::new();
            for f in p {
                if f.name.starts_with("OldTag") || f.name.starts_with("NewTag") {
                    tags.push((f.name.clone(), prop_to_string(f)));
                }
            }
            rows.push((y, x, format!("{:?}", (y as i64, x as i64, &nm, get_str(p, "strRefTemplatePath"), tags, find(p, "nTagReplaceCount").map(num_val).unwrap_or(0.0) as i64))));
        } else if nm.starts_with("Rect") {
            let y = find(p, "startY").map(num_val).unwrap_or(0.0);
            let x = find(p, "startX").map(num_val).unwrap_or(0.0);
            rows.push((y, x, format!("{:?}", (y as i64, x as i64, &nm, "RECT", prop_to_string_or_empty(p, "backColor"), prop_to_string_or_empty(p, "edgeColor"), prop_to_string_or_empty(p, "endX"), prop_to_string_or_empty(p, "endY")))));
        }
    }
    rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)));
    let mut out = vec![format!("== classes {:?}", cls)];
    for (_, _, r) in rows { out.push(r); }
    for sec in ["Text", "Tag"] {
        if let Some(st) = pf.stream(sec) {
            if let Some(root) = st.get(0).and_then(|r| r.recs()) {
                let vals: Vec<String> = root.iter().map(prop_to_string).collect();
                out.push(format!("== pool {} {}", sec, vals.len()));
                out.push(format!("{:?}", vals.iter().take(80).collect::<Vec<_>>()));
            }
        }
    }
    if let Some(pi) = pf.stream("PageInfo") {
        let map: Vec<(String, String)> = pi.iter().filter(|n| !matches!(n.tag, 3 | 4)).map(|n| (n.name.clone(), prop_to_string(n))).collect();
        out.push(format!("== PageInfo {:?}", map));
    }
    Ok(out)
}


// ============================ fix_panels（补面板） ============================

fn fp_num(p: &Vec<Rec>, key: &str, d: f64) -> f64 {
    find(p, key).map(|r| num_val(r).trunc()).unwrap_or(d)
}

fn fp_box(p: &Vec<Rec>) -> (f64, f64, f64, f64) {
    (fp_num(p, "startX", 0.0), fp_num(p, "startY", 0.0), fp_num(p, "endX", 0.0), fp_num(p, "endY", 0.0))
}

fn fp_guess_kind(disp: &str) -> &'static str {
    let d = disp.to_uppercase();
    for h in ["AIC", "FIC", "PIC", "TIC", "LIC", "SIC", "XIC", "FFIC", "PDIC"] {
        if d.starts_with(h) { return "PID"; }
    }
    for h in ["TXI", "TI", "PI", "FI", "LI", "PDI", "PT", "TE", "TT", "FT", "LT"] {
        if d.starts_with(h) { return "AI"; }
    }
    ""
}

fn fp_taglike(c: &str) -> bool {
    let b = c.as_bytes();
    let mut i = 0;
    while i < b.len() && b[i].is_ascii_alphabetic() { i += 1; }
    if i < 1 || i > 3 { return false; }
    if i < b.len() && matches!(b[i], b'-' | b'_' | b' ') { i += 1; }
    let ds = i;
    while i < b.len() && b[i].is_ascii_digit() { i += 1; }
    let nd = i - ds;
    if !(2..=6).contains(&nd) { return false; }
    if i < b.len() && b[i].is_ascii_alphabetic() { i += 1; }
    i == b.len()
}

fn fp_collect<'a>(recs: &'a [Rec], texts: &mut Vec<&'a Vec<Rec>>, rects: &mut Vec<&'a Vec<Rec>>, panels: &mut Vec<&'a Vec<Rec>>) {
    for r in recs {
        if !matches!(r.tag, 0x03 | 0x04) { continue; }
        let Some(p) = r.recs() else { continue; };
        let nm = get_str(p, "name");
        if nm.starts_with("Text") { texts.push(p); }
        else if nm.starts_with("Rect") { rects.push(p); }
        else if nm.starts_with("RefTemplate") { panels.push(p); }
        fp_collect(p, texts, rects, panels);
    }
}

pub fn fix_panels_scan(pic: &Path, out_path: &str) -> Result<Vec<String>, String> {
    let pf = PicFile::open(pic).map_err(|e| e.to_string())?;
    let shape = pf.stream("Shape").ok_or("没有 Shape 流")?;
    let items = shape.get(0).and_then(|r| r.recs()).ok_or("Shape 流异常")?;
    let mut texts = Vec::new(); let mut rects = Vec::new(); let mut panels = Vec::new();
    fp_collect(items, &mut texts, &mut rects, &mut panels);
    let pinfo: Vec<(String, String, f64, f64)> = panels.iter().map(|pp| {
        (get_str(pp, "name"), kind_of(&get_str(pp, "strRefTemplatePath")).to_string(),
         fp_num(pp, "posX", 0.0), fp_num(pp, "posY", 0.0))
    }).collect();
    let mut cells: Vec<JVal> = Vec::new();
    let mut skipped: Vec<(String, String, f64, f64, String)> = Vec::new();
    for rp in &rects {
        let (x0, y0, x1, y1) = fp_box(rp);
        if (x1 - x0) < 60.0 || (y1 - y0) < 8.0 { continue; }
        let mut inside: Vec<&Vec<Rec>> = Vec::new();
        let mut near: Vec<&Vec<Rec>> = Vec::new();
        for tp in &texts {
            let (tx0, ty0, tx1, ty1) = fp_box(tp);
            let cx = ((tx0 + tx1) / 2.0).floor();
            let cy = ((ty0 + ty1) / 2.0).floor();
            if x0 - 4.0 <= cx && cx <= x1 + 4.0 && y0 - 4.0 <= cy && cy <= y1 + 4.0 {
                inside.push(tp);
            } else if x0 - 4.0 <= cx && cx <= x1 + 4.0 && y1 <= ty0 && ty0 <= y1 + 24.0 {
                near.push(tp);
            }
        }
        let tags: Vec<&Vec<Rec>> = inside.iter().chain(near.iter()).cloned()
            .filter(|tp| fp_taglike(&get_str(tp, "content"))).collect();
        if tags.is_empty() { continue; }
        let disp = get_str(tags[0], "content");
        let title_y = tags.iter().map(|tp| fp_num(tp, "startY", y0)).fold(f64::INFINITY, f64::min);
        let mut kind = fp_guess_kind(&disp).to_string();
        if kind.is_empty() {
            let mut nearp: Vec<(f64, String)> = pinfo.iter()
                .filter(|(_, k, px, py)| !k.is_empty() && (px - x0).abs() <= 60.0 && (py - y0).abs() <= 220.0)
                .map(|(_, k, px, py)| ((py - y0).abs(), k.clone())).collect();
            nearp.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)));
            kind = nearp.first().map(|x| x.1.clone()).unwrap_or_default();
        }
        if kind.is_empty() { continue; }
        let col: Vec<f64> = pinfo.iter()
            .filter(|(_, _, px, py)| (px - x0).abs() <= 60.0 && (py - y0).abs() <= 300.0)
            .map(|(_, _, px, _)| *px).collect();
        let x = if col.is_empty() { x0 } else {
            let mut best = col[0]; let mut bestn = 0usize;
            for cand in &col {
                let n = col.iter().filter(|v| *v == cand).count();
                if n > bestn { best = *cand; bestn = n; }
            }
            best
        };
        let base_y = if kind == "PID" { title_y - 10.0 } else { y0 - 6.0 };
        let mut snap: Option<(f64, String, f64)> = None;
        for (nm2, k2, px2, py2) in &pinfo {
            if *k2 != kind || (px2 - x).abs() < 50.0 { continue; }
            let d = (py2 - base_y).abs();
            if d <= 12.0 && (snap.is_none() || d < snap.as_ref().unwrap().0) {
                snap = Some((d, nm2.clone(), *py2));
            }
        }
        let y = snap.as_ref().map(|s| s.2).unwrap_or(base_y);
        let cand: Vec<&(String, String, f64, f64)> = pinfo.iter().filter(|(_, k, _, _)| *k == kind).collect();
        let same_col: Vec<&(String, String, f64, f64)> = cand.iter().cloned().filter(|(_, _, px, _)| (px - x).abs() <= 40.0).collect();
        let pool = if !same_col.is_empty() { same_col } else { cand };
        if pool.is_empty() { continue; }
        let clone = pool.iter().min_by(|a, b| ((a.3 - y).abs()).partial_cmp(&(b.3 - y).abs()).unwrap_or(std::cmp::Ordering::Equal)).unwrap().0.clone();
        let mut drop: Vec<JVal> = vec![JVal::Str(get_str(rp, "name"))];
        for tp in inside.iter().chain(near.iter()) { drop.push(JVal::Str(get_str(tp, "name"))); }
        let why = format!("底带 {} 顶 {}{}；克隆 {}",
            get_str(rp, "name"), y0 as i64,
            if let Some(s) = &snap { format!("，行对齐到 {}（估 {}）", s.2 as i64, base_y as i64) } else { format!("，估算 -{}", if kind != "PID" { 6 } else { 10 }) },
            clone);
        let dup = pinfo.iter().find(|(_, k, px, py)| *k == kind && (px - x).abs() <= 40.0 && (py - y).abs() <= 12.0);
        if let Some(d) = dup {
            let sk = format!("({},{}) 已有 {} 面板：这是重复标题/残留底带，应删不应补", d.2 as i64, d.3 as i64, d.0);
            skipped.push((disp, kind, x, y, sk));
        } else {
            cells.push(JVal::Obj(vec![
                ("disp".into(), JVal::Str(disp)),
                ("kind".into(), JVal::Str(kind)),
                ("clone".into(), JVal::Str(clone)),
                ("x".into(), JVal::Num(x)),
                ("y".into(), JVal::Num(y)),
                ("tag".into(), JVal::Str(String::new())),
                ("drop".into(), JVal::Arr(drop)),
                ("why".into(), JVal::Str(why)),
            ]));
        }
    }
    let mut lines = vec![format!("候选格 {} 个：", cells.len())];
    for c in &cells {
        if let JVal::Obj(fields) = c {
            let g = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v);
            let disp = g("disp").and_then(|v| v.as_str()).unwrap_or("");
            let kind = g("kind").and_then(|v| v.as_str()).unwrap_or("");
            let clone = g("clone").and_then(|v| v.as_str()).unwrap_or("");
            let x = g("x").and_then(|v| v.as_num()).unwrap_or(0.0);
            let y = g("y").and_then(|v| v.as_num()).unwrap_or(0.0);
            let dn = g("drop").and_then(|v| v.as_arr()).map(|a| a.len()).unwrap_or(0);
            lines.push(format!("  {:<12} {:<5} 克隆 {:<14} ({},{})  删 {} 个", disp, kind, clone, x as i64, y as i64, dn));
        }
    }
    if cells.is_empty() {
        lines.push("  （没找到：可能这张图没有漏转格，或静态块没有矩形底带）".into());
    }
    if !skipped.is_empty() {
        lines.push(format!("跳过 {} 个（已有面板，属残留）：", skipped.len()));
        for (disp, kind, x, y, sk) in &skipped {
            lines.push(format!("  {:<12} {:<5} ({},{})  {}", disp, kind, *x as i64, *y as i64, sk));
        }
    }
    let src = std::fs::canonicalize(pic).unwrap_or_else(|_| std::path::absolute(pic).unwrap_or_else(|_| pic.to_path_buf()));
    let doc = JVal::Obj(vec![
        ("src".into(), JVal::Str(src.to_string_lossy().to_string())),
        ("prefix".into(), JVal::Str(String::new())),
        ("cells".into(), JVal::Arr(cells)),
    ]);
    std::fs::write(out_path, dump(&doc)).map_err(|e| format!("{out_path}: {e}"))?;
    lines.push(format!("spec 草稿 -> {}（补齐 prefix / 逐个核对坐标后可 apply）", out_path));
    Ok(lines)
}

pub fn fix_panels_apply(spec_path: &Path, dst_override: Option<&str>, dry_run: bool) -> Result<OpOutcome, String> {
    let spec = load_spec(spec_path)?;
    let src = resolve_path(spec_path, &jstr(&spec, "src"));
    let dst = match dst_override {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => {
            let d = jstr(&spec, "dst");
            if !d.is_empty() { resolve_path(spec_path, &d) }
            else { src.with_extension("panels.pic") }
        }
    };
    if same_file(&src, &dst) {
        return Err("拒绝：dst 与 src 相同，会把源文件覆盖掉".into());
    }
    let cells = spec.get("cells").and_then(|v| v.as_arr()).cloned().unwrap_or_default();
    if cells.is_empty() {
        return Err("spec 里没有 cells".into());
    }
    let prefix = jstr(&spec, "prefix");
    let mut pf = PicFile::open(&src).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    let mut log: Vec<JVal> = Vec::new();
    let mut drop_log: Vec<String> = Vec::new();
    let data;
    {
        let items = shape_items_mut(&mut pf).map_err(|e| e.to_string())?;
        for c in &cells {
            let clone = jstr(c, "clone");
            if clone.is_empty() { return Err(format!("拒绝：克隆源不在文件里 -> {:?}", clone)); }
            let Some(crec) = find_shape_rec(items, &clone) else {
                return Err(format!("拒绝：克隆源不在文件里 -> {:?}", clone));
            };
            let cp = crec.recs().ok_or("克隆源结构异常")?;
            let pkind = kind_of(&get_str(cp, "strRefTemplatePath")).to_string();
            let ck = jstr(c, "kind");
            if (!ck.is_empty() && ck != pkind) || ck.is_empty() && pkind.is_empty() {
                // 对应 Python (c.kind or pkind) != pkind
            }
            if (!ck.is_empty() && ck != pkind) || (ck.is_empty() && !pkind.is_empty() && false) {
                return Err(format!("拒绝：{} 是 {} 型，spec 写的是 {}", clone, pkind, ck));
            }
            if ck.is_empty() && false {}
            // Python: (c.get('kind') or pkind) != pkind
            if { let k = if ck.is_empty() { pkind.clone() } else { ck.clone() }; k != pkind } {
                return Err(format!("拒绝：{} 是 {} 型，spec 写的是 {}", clone, pkind, ck));
            }
            if recipe_of(&pkind).is_empty() {
                return Err(format!("拒绝：slotspec 里没有 {} 的槽位配方，先补配方再补面板", pkind));
            }
            if let Some(drops) = c.get("drop").and_then(|v| v.as_arr()) {
                for d in drops {
                    let nm = d.as_str().unwrap_or("");
                    let Some(rec) = find_shape_rec(items, nm) else {
                        return Err(format!("拒绝：要删的图元不存在 -> {}", nm));
                    };
                    if rec.recs().map(|ch| find(ch, "strRefTemplatePath").is_some()).unwrap_or(false) {
                        return Err(format!("拒绝：{} 是 RefTemplate 面板，不当手绘图元删", nm));
                    }
                }
            }
        }
        let mut nid = max_id(items) + 1;
        for c in &cells {
            let disp = jstr(c, "disp");
            let clone = jstr(c, "clone");
            if disp.is_empty() || clone.is_empty() {
                lines.push(format!("跳过（缺 disp/clone）：{:?}", c));
                continue;
            }
            let Some(proto) = find_shape_rec(items, &clone).cloned() else {
                return Err(format!("拒绝：克隆源不在文件里 -> {:?}", clone));
            };
            let pkind = kind_of(&get_str(proto.recs().unwrap(), "strRefTemplatePath")).to_string();
            let ck = jstr(c, "kind");
            let kind = if ck.is_empty() { pkind } else { ck };
            let mut node = proto;
            {
                let pr = node.recs_mut().unwrap();
                set_num_int(pr, "id", nid);
                set_str_nul(pr, "name", &format!("RefTemplate{nid}"));
                let cx = jnum(c, "x", 0.0);
                let cy = jnum(c, "y", 0.0);
                set_num_int(pr, "posX", cx.trunc() as i64);
                set_num_int(pr, "posY", cy.trunc() as i64);
                let mut tag = jstr(c, "tag");
                if tag.is_empty() { tag = tag_of(&prefix, &disp); }
                let pairs_owned: Vec<(String, String)> = recipe_of(&kind).iter()
                    .map(|(old, nv)| (old.to_string(), fill(nv, &disp, &tag))).collect();
                let pairs: Vec<(&str, &str)> = pairs_owned.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
                let mode = set_slots(pr, &pairs).map_err(|e| e.to_string())?;
                let posx = cx.trunc() as i64; let posy = cy.trunc() as i64;
                lines.push(format!("+ {:<12} {:<6} ({},{}) id={}  克隆 {}  槽位 {}", disp, kind, posx, posy, nid, clone, mode));
                log.push(JVal::Obj(vec![
                    ("op".into(), JVal::Str("add".into())),
                    ("name".into(), JVal::Str(format!("RefTemplate{nid}"))),
                    ("kind".into(), JVal::Str(kind.clone())),
                    ("disp".into(), JVal::Str(disp.clone())),
                    ("tag".into(), JVal::Str(tag.clone())),
                    ("pos".into(), JVal::Arr(vec![JVal::Num(posx as f64), JVal::Num(posy as f64)])),
                    ("clone".into(), JVal::Str(clone.clone())),
                    ("slots".into(), JVal::Str(mode.to_string())),
                    ("why".into(), JVal::Str(jstr(c, "why"))),
                ]));
            }
            items.push(node);
            nid += 1;
            if let Some(drops) = c.get("drop").and_then(|v| v.as_arr()) {
                for d in drops {
                    let nm = d.as_str().unwrap_or("").to_string();
                    let Some(rec) = find_shape_rec(items, &nm) else {
                        return Err(format!("拒绝：要删的图元不存在 -> {}", nm));
                    };
                    if rec.recs().map(|ch| find(ch, "strRefTemplatePath").is_some()).unwrap_or(false) {
                        return Err(format!("拒绝：{} 是 RefTemplate 面板，不当手绘图元删", nm));
                    }
                    remove_shape_node(items, &nm);
                    drop_log.push(nm);
                }
            }
        }
        let bump = spec.get("bump_lastid").and_then(|v| match v { JVal::Bool(b) => Some(*b), _ => None }).unwrap_or(true);
        let last = if bump { bump_lastid(&mut pf, nid - 1) } else { None };
        if let Some((o, n)) = last {
            lines.push(format!("lastID {} -> {}（新最大 id {}）", o, n, nid - 1));
        }
        lines.push(format!("新增 {} 个面板，删除 {} 个手绘图元{}", log.len(), drop_log.len(), if drop_log.is_empty() { String::new() } else { format!("：{}", drop_log.join(", ")) }));
        let logv = JVal::Obj(vec![
            ("added".into(), JVal::Arr(log)),
            ("dropped".into(), JVal::Arr(drop_log.iter().map(|s| JVal::Str(s.clone())).collect())),
            ("lastid".into(), match last {
                Some((o, n)) => JVal::Obj(vec![("old".into(), JVal::Num(o as f64)), ("new".into(), JVal::Num(n as f64))]),
                None => JVal::Null,
            }),
        ]);
        if dry_run {
            lines.push("dry-run：未写文件".into());
            return Ok(OpOutcome { lines, data: Vec::new(), log: None, fail: None });
        }
        data = pf.build(true).map_err(|e| e.to_string())?;
        std::fs::write(&dst, &data).map_err(|e| format!("{}: {e}", dst.display()))?;
        lines.push(format!("wrote {} {} bytes (src {})", dst.display(), data.len(), std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0)));
        let lg = format!("{}.panellog.json", dst.with_extension("").to_string_lossy());
        return Ok(OpOutcome { lines, data, log: Some((PathBuf::from(lg), dump(&logv))), fail: None });
    }
}

// ============================ avoid_layout（面板避让） ============================

fn np_rint(v: f64) -> f64 {
    let f = v.floor();
    let d = v - f;
    if d > 0.5 { f + 1.0 }
    else if d < 0.5 { f }
    else if (f as i64) % 2 == 0 { f } else { f + 1.0 }
}

fn py_round(v: f64) -> f64 { np_rint(v) }

fn integral_grid(mask: &Vec<u8>, w: usize, h: usize) -> Vec<i64> {
    let stride = w + 1;
    let mut ii = vec![0i64; stride * (h + 1)];
    for y in 0..h {
        let mut row = 0i64;
        for x in 0..w {
            row += mask[y * w + x] as i64;
            ii[(y + 1) * stride + (x + 1)] = ii[y * stride + (x + 1)] + row;
        }
    }
    ii
}

fn box_sum(ii: &[i64], stride: usize, x0: i64, y0: i64, x1: i64, y1: i64, w: i64, h: i64) -> i64 {
    let x0 = x0.clamp(0, w) as usize;
    let y0 = y0.clamp(0, h) as usize;
    let x1 = x1.clamp(0, w) as usize;
    let y1 = y1.clamp(0, h) as usize;
    ii[y1 * stride + x1] - ii[y0 * stride + x1] - ii[y1 * stride + x0] + ii[y0 * stride + x0]
}

pub struct AvoidOpts {
    pub limit: i64,
    pub scales: Vec<f64>,
    pub only_bad: bool,
    pub w_text: f64,
    pub w_line: f64,
    pub w_panel: f64,
    pub w_shift: f64,
    pub w_scale: f64,
}

impl Default for AvoidOpts {
    fn default() -> Self {
        Self { limit: 12, scales: vec![0.94, 0.97, 1.0], only_bad: false,
               w_text: 14.0, w_line: 1.2, w_panel: 7.0, w_shift: 1.0, w_scale: 30.0 }
    }
}

struct AvPanel {
    name: String,
    kind: String,
    disp: String,
    x: f64,
    y: f64,
    sw: f64,
    sh: f64,
}

fn av_frame(p: &AvPanel, dx: i64, dy: i64, sw: f64, sh: f64) -> (i64, i64, i64, i64) {
    let (ox, oy, w, h) = match p.kind.as_str() {
        "AI" => (14.0, 3.0, 98.0, 35.0),
        _ => (19.0, 7.0, 105.0, 37.0),
    };
    let x0 = p.x + dx as f64 + py_round(ox * sw);
    let y0 = p.y + dy as f64 + py_round(oy * sh);
    (x0 as i64, y0 as i64, x0 as i64 + py_round(w * sw) as i64, y0 as i64 + py_round(h * sh) as i64)
}

pub fn avoid_layout(src: &Path, dst: &Path, opt: &AvoidOpts) -> Result<OpOutcome, String> {
    if same_file(src, dst) {
        return Err("拒绝：dst 与 src 相同".into());
    }
    const W: usize = 1920;
    const H: usize = 960;
    let mut pf = PicFile::open(src).map_err(|e| e.to_string())?;
    let mut texts: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut lines: Vec<(f64, f64, f64, f64)> = Vec::new();
    let mut panels: Vec<AvPanel> = Vec::new();
    {
        let shape = pf.stream("Shape").ok_or("没有 Shape 流")?;
        let items = shape.get(0).and_then(|r| r.recs()).ok_or("Shape 流异常")?;
        let mut props: Vec<&Vec<Rec>> = Vec::new();
        collect_shape_props(items, &mut props);
        for p in props {
            if find(p, "content").is_some() && find(p, "fontColor").is_some() {
                texts.push((find(p, "startX").map(num_val).unwrap_or(0.0), find(p, "startY").map(num_val).unwrap_or(0.0),
                            find(p, "endX").map(num_val).unwrap_or(0.0), find(p, "endY").map(num_val).unwrap_or(0.0)));
            } else if find(p, "startX").is_some() && find(p, "endX").is_some() {
                lines.push((find(p, "startX").map(num_val).unwrap_or(0.0), find(p, "startY").map(num_val).unwrap_or(0.0),
                            find(p, "endX").map(num_val).unwrap_or(0.0), find(p, "endY").map(num_val).unwrap_or(0.0)));
            }
            if find(p, "posX").is_some() && find(p, "posY").is_some() && find(p, "strRefTemplatePath").is_some() {
                let tpl = get_str(p, "strRefTemplatePath");
                let k = kind_of(&tpl);
                if k == "AI" || k == "PID" {
                    panels.push(AvPanel {
                        name: get_str(p, "name"),
                        disp: if k == "AI" { slot(p, "VALUE") } else { slot(p, "PIC10101") },
                        kind: k.to_string(),
                        x: find(p, "posX").map(num_val).unwrap_or(0.0),
                        y: find(p, "posY").map(num_val).unwrap_or(0.0),
                        sw: find(p, "dbScaleW").map(num_val).unwrap_or(1.0),
                        sh: find(p, "dbScaleH").map(num_val).unwrap_or(1.0),
                    });
                }
            }
        }
    }
    let mut lines_out = vec![format!("面板 {}  文字 {}  线段 {}  位移上限 ±{}  缩放档 {:?}", panels.len(), texts.len(), lines.len(), opt.limit, opt.scales)];

    let mut tmask = vec![0u8; W * H];
    for (x0, y0, x1, y1) in &texts {
        let xa = (*x0 as i64 - 1).max(0).min(W as i64) as usize;
        let xb = (*x1 as i64 + 1).max(0).min(W as i64) as usize;
        let ya = (*y0 as i64 - 1).max(0).min(H as i64) as usize;
        let yb = (*y1 as i64 + 1).max(0).min(H as i64) as usize;
        for yy in ya..yb { for xx in xa..xb { tmask[yy * W + xx] = 1; } }
    }
    let mut lmask = vec![0u8; W * H];
    for (x0, y0, x1, y1) in &lines {
        let n = (x1 - x0).abs().max((y1 - y0).abs()).max(1.0);
        let ni = n as i64;
        for k in 0..=ni {
            let t = k as f64 / n;
            let xs = np_rint(x0 + (x1 - x0) * t) as i64;
            let ys = np_rint(y0 + (y1 - y0) * t) as i64;
            if xs >= 0 && xs < W as i64 && ys >= 0 && ys < H as i64 {
                lmask[ys as usize * W + xs as usize] = 1;
            }
        }
    }
    // 3x3 dilation: vertical then horizontal
    let mut d = lmask.clone();
    for y in 1..H { for x in 0..W { if lmask[(y - 1) * W + x] != 0 { d[y * W + x] = 1; } } }
    for y in 0..H - 1 { for x in 0..W { if lmask[(y + 1) * W + x] != 0 { d[y * W + x] = 1; } } }
    let mut e = d.clone();
    for y in 0..H { for x in 1..W { if d[y * W + (x - 1)] != 0 { e[y * W + x] = 1; } } }
    for y in 0..H { for x in 0..W - 1 { if d[y * W + (x + 1)] != 0 { e[y * W + x] = 1; } } }
    let lmask = e;
    let mut omask = vec![0u8; W * H];
    for p in &panels {
        let r = av_frame(p, 0, 0, p.sw, p.sh);
        let xa = r.0.max(0).min(W as i64) as usize;
        let xb = r.2.max(0).min(W as i64) as usize;
        let ya = r.1.max(0).min(H as i64) as usize;
        let yb = r.3.max(0).min(H as i64) as usize;
        for yy in ya..yb { for xx in xa..xb { omask[yy * W + xx] = 1; } }
    }
    let it = integral_grid(&tmask, W, H);
    let il = integral_grid(&lmask, W, H);
    let io = integral_grid(&omask, W, H);
    let stride = W + 1;

    let l = opt.limit;
    let mut dxs: Vec<i64> = Vec::new();
    let mut dys: Vec<i64> = Vec::new();
    let mut shift = Vec::new();
    for dy in -l..=l {
        for dx in -l..=l {
            dxs.push(dx); dys.push(dy);
            shift.push(opt.w_shift * (1.2 * (dx.abs() as f64) + 0.7 * (dy.abs() as f64)));
        }
    }
    let cur_bad = |q: &AvPanel| -> f64 {
        let r = av_frame(q, 0, 0, q.sw, q.sh);
        opt.w_text * box_sum(&it, stride, r.0, r.1, r.2, r.3, W as i64, H as i64) as f64
            + opt.w_line * box_sum(&il, stride, r.0, r.1, r.2, r.3, W as i64, H as i64) as f64
    };
    let mut order_idx: Vec<usize> = (0..panels.len()).collect();
    order_idx.sort_by(|&a, &b| cur_bad(&panels[b]).partial_cmp(&cur_bad(&panels[a])).unwrap_or(std::cmp::Ordering::Equal));
    let mut logs: Vec<JVal> = Vec::new();
    let mut new_state: HashMap<String, (f64, f64, f64, f64)> = HashMap::new();

    for &pi in &order_idx {
        let p = &mut panels[pi];
        let sf = av_frame(p, 0, 0, p.sw, p.sh);
        if opt.only_bad && box_sum(&it, stride, sf.0, sf.1, sf.2, sf.3, W as i64, H as i64) == 0 {
            continue;
        }
        let (ox, oy, w, h) = if p.kind == "AI" { (14.0, 3.0, 98.0, 35.0) } else { (19.0, 7.0, 105.0, 37.0) };
        let mut best_c: Option<f64> = None;
        let mut best = (0i64, 0i64, p.sw, p.sh);
        for &sh in &opt.scales {
            if sh > p.sh + 1e-9 { continue; }
            for &sw in &opt.scales {
                if sw > p.sw + 1e-9 { continue; }
                let pen = opt.w_scale * ((1.0 - sw) + (1.0 - sh)) * 10.0;
                let offx = py_round(ox * sw) as i64;
                let offy = py_round(oy * sh) as i64;
                let ww = py_round(w * sw) as i64;
                let hh = py_round(h * sh) as i64;
                for j in 0..dxs.len() {
                    let x0 = p.x as i64 + dxs[j] + offx;
                    let y0 = p.y as i64 + dys[j] + offy;
                    let x1 = x0 + ww;
                    let y1 = y0 + hh;
                    if !(x0 >= 0 && y0 >= 0 && x1 <= W as i64 && y1 <= H as i64) { continue; }
                    let bt = box_sum(&it, stride, x0, y0, x1, y1, W as i64, H as i64);
                    let bl = box_sum(&il, stride, x0, y0, x1, y1, W as i64, H as i64);
                    let bo = box_sum(&io, stride, x0, y0, x1, y1, W as i64, H as i64);
                    let ow = (x1.min(sf.2) - x0.max(sf.0)).max(0);
                    let oh = (y1.min(sf.3) - y0.max(sf.1)).max(0);
                    let cost = opt.w_text * bt as f64 + opt.w_line * bl as f64
                        + opt.w_panel * (bo as f64 - (ow * oh) as f64) + pen + shift[j];
                    if best_c.is_none() || cost < best_c.unwrap() - 1e-12 {
                        best_c = Some(cost);
                        best = (dxs[j], dys[j], sw, sh);
                    }
                }
            }
        }
        let (dx, dy, sw, sh) = best;
        if dx != 0 || dy != 0 || (sw - p.sw).abs() > 1e-9 || (sh - p.sh).abs() > 1e-9 {
            p.x += dx as f64;
            p.y += dy as f64;
            p.sw = sw; p.sh = sh;
            logs.push(JVal::Obj(vec![
                ("name".into(), JVal::Str(p.name.clone())),
                ("disp".into(), JVal::Str(p.disp.clone())),
                ("dx".into(), JVal::Num(dx as f64)),
                ("dy".into(), JVal::Num(dy as f64)),
                ("scaleW".into(), JVal::Num(sw)),
                ("scaleH".into(), JVal::Num(sh)),
            ]));
            lines_out.push(format!("  {:<18} {:<18} d=({:+},{:+}) scale=({:.2},{:.2})", p.name, p.disp, dx, dy, sw, sh));
        }
        new_state.insert(p.name.clone(), (p.x, p.y, p.sw, p.sh));
    }

    {
        let items = shape_items_mut(&mut pf).map_err(|e| e.to_string())?;
        let mut ptrs: Vec<*mut Vec<Rec>> = Vec::new();
        collect_shape_props_mut(items, &mut ptrs);
        for ptr in ptrs {
            let pr = unsafe { &mut *ptr };
            if find(pr, "posX").is_none() || find(pr, "strRefTemplatePath").is_none() { continue; }
            let nm = get_str(pr, "name");
            let Some(st) = new_state.get(&nm) else { continue; };
            set_num_int(pr, "posX", st.0.round() as i64);
            set_num_int(pr, "posY", st.1.round() as i64);
            if find(pr, "dbScaleW").is_some() { set_double(pr, "dbScaleW", (st.2 * 10000.0).round() / 10000.0); }
            if find(pr, "dbScaleH").is_some() { set_double(pr, "dbScaleH", (st.3 * 10000.0).round() / 10000.0); }
        }
    }
    let data = pf.build(true).map_err(|e| e.to_string())?;
    std::fs::write(dst, &data).map_err(|e| format!("{}: {e}", dst.display()))?;
    lines_out.push(format!("调整 {} 块 → {} ({} B)", logs.len(), dst.display(), data.len()));
    Ok(OpOutcome { lines: lines_out, data, log: Some((PathBuf::new(), dump(&JVal::Arr(logs)))), fail: None })
}

// ============================ textcolor（静态文字颜色） ============================

pub fn parse_color_value(raw: &str) -> Result<i64, String> { parse_colorref(raw) }

fn parse_colorref(raw: &str) -> Result<i64, String> {
    let s = raw.trim();
    if let Some(h) = s.strip_prefix('#') {
        if h.len() == 6 {
            let r = u32::from_str_radix(&h[0..2], 16).map_err(|_| format!("颜色非法: {raw}"))?;
            let g = u32::from_str_radix(&h[2..4], 16).map_err(|_| format!("颜色非法: {raw}"))?;
            let b = u32::from_str_radix(&h[4..6], 16).map_err(|_| format!("颜色非法: {raw}"))?;
            return Ok((r | (g << 8) | (b << 16)) as i64);
        }
        return Err(format!("颜色非法（要 #RRGGBB）: {raw}"));
    }
    let t = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    let v = if s.starts_with("0x") || s.starts_with("0X") {
        i64::from_str_radix(t, 16).map_err(|_| format!("颜色非法: {raw}"))?
    } else {
        s.parse::<i64>().map_err(|_| format!("颜色非法: {raw}"))?
    };
    Ok(v)
}

pub fn textcolor_apply(src: &Path, dst: &Path, changes: &[(String, i64)], dry_run: bool) -> Result<OpOutcome, String> {
    if same_file(src, dst) {
        return Err("拒绝：dst 与 src 相同".into());
    }
    if changes.is_empty() {
        return Err("没有给颜色修改（用 --set Text123=#RRGGBB 或 --spec 文件）".into());
    }
    let mut pf = PicFile::open(src).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    let mut log: Vec<JVal> = Vec::new();
    let mut changed = 0usize;
    let mut missing: Vec<String> = Vec::new();
    let data;
    {
        let items = shape_items_mut(&mut pf).map_err(|e| e.to_string())?;
        for (nm, color) in changes {
            let Some(node) = find_shape_rec_mut(items, nm) else {
                missing.push(nm.clone());
                continue;
            };
            let Some(pr) = node.recs_mut() else { missing.push(nm.clone()); continue; };
            let Some(f) = find_mut(pr, "fontColor") else {
                return Err(format!("拒绝：{nm} 不是带 fontColor 的文字节点"));
            };
            let old = num_val(f) as i64;
            f.val = RVal::Int(*color as i32);
            f.tag = 0x10;
            changed += 1;
            lines.push(format!("~ {:<10} {} -> {} (0x{:08X})", nm, old, color, *color as u32));
            log.push(JVal::Obj(vec![
                ("name".into(), JVal::Str(nm.clone())),
                ("old".into(), JVal::Num(old as f64)),
                ("new".into(), JVal::Num(*color as f64)),
            ]));
        }
    }
    for m in &missing {
        lines.push(format!("!! 找不到文字节点：{m}"));
    }
    lines.push(format!("修改 {} 条，未找到 {} 条", changed, missing.len()));
    let logv = JVal::Obj(vec![("changes".into(), JVal::Arr(log)), ("missing".into(), JVal::Arr(missing.iter().map(|s| JVal::Str(s.clone())).collect()))]);
    if dry_run {
        lines.push("dry-run：未写文件".into());
        return Ok(OpOutcome { lines, data: Vec::new(), log: None, fail: None });
    }
    data = pf.build(true).map_err(|e| e.to_string())?;
    std::fs::write(dst, &data).map_err(|e| format!("{}: {e}", dst.display()))?;
    let lg = format!("{}.textcolorlog.json", dst.with_extension("").to_string_lossy());
    return Ok(OpOutcome { lines: lines.clone(), data, log: Some((PathBuf::from(lg), dump(&logv))), fail: None });
}

