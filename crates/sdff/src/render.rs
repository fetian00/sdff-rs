//! 场景 → SVG 渲染（`render.py` 的 Rust 移植）。
//! 验证性渲染器：把解析出的几何/颜色/文字画成 SVG，与 DCS 截图并排对照。
//! 口径与 Python 版一致：文档类型感知（.template 套 VF 渐变，.pic 纯色）、
//! lstFill 多段色阶、GDI 网纹（backStyle 0~5）、curveX/Y 圆角控制点、
//! RefTemplate 展开、DataLink 调试框等。

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::container::{ArrayVal, Document, Value};
use crate::shapes::{bbox, iter_shapes, shape_tag};

pub const SKIP_PREFIXES: [&str; 1] = ["Group"];
pub const NO_FILL_STYLES: [i64; 2] = [-1, -2];
pub const DATALINK_STROKE: &str = "#ff3860";
pub const DEFAULT_BACKGROUND: &str = "#e0e0e0";
pub const DEFAULT_FONT: &str = "Noto Sans CJK SC, SimSun, sans-serif";
pub const PIPE_PEN: &str = " stroke-linecap=\"round\" stroke-linejoin=\"round\"";

fn gs<'a>(shape: &'a Value, k: &str) -> Option<&'a str> {
    shape.get(k).and_then(|v| v.as_str())
}
fn gi(shape: &Value, k: &str) -> Option<i64> {
    shape.get(k).and_then(|v| v.as_i64())
}
fn gf(shape: &Value, k: &str) -> Option<f64> {
    shape.get(k).and_then(|v| v.as_f64())
}

/// Windows COLORREF (`0x00BBGGRR`) → `#RRGGBB`
pub fn colorref(value: Option<&Value>) -> Option<String> {
    let v = value?.as_i64()?;
    if v < 0 {
        return None;
    }
    let b = (v >> 16) & 0xFF;
    let g = (v >> 8) & 0xFF;
    let r = v & 0xFF;
    Some(format!("#{:02x}{:02x}{:02x}", r, g, b))
}

/// Python 风格数值输出：整数值不带 `.0`（整型来源用；浮点来源用 [`pyfloat`]）
pub fn pynum(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Python `str(float)` 风格：整数值浮点输出带 `.0`（如 `218.0`）
pub fn pyfloat(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{:.1}", v)
    } else {
        format!("{v}")
    }
}

/// Python `f"{value}"` 的原始数值字段格式：整型原样、浮点带 `.0`
pub fn pynum_val(v: Option<&Value>) -> String {
    match v {
        Some(Value::Int(i)) => i.to_string(),
        Some(Value::Double(f)) => pyfloat(*f),
        Some(Value::Byte(b)) => b.to_string(),
        Some(other) => {
            if let Some(i) = other.as_i64() {
                i.to_string()
            } else if let Some(f) = other.as_f64() {
                pyfloat(f)
            } else {
                "0".to_string()
            }
        }
        None => "0".to_string(),
    }
}

/// `#RRGGBB` → COLORREF
pub fn hex_to_colorref(s: &str) -> Option<i64> {
    let t = s.trim().trim_start_matches('#');
    if t.len() != 6 || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = i64::from_str_radix(&t[0..2], 16).ok()?;
    let g = i64::from_str_radix(&t[2..4], 16).ok()?;
    let b = i64::from_str_radix(&t[4..6], 16).ok()?;
    Some((b << 16) | (g << 8) | r)
}

#[derive(Debug, Clone)]
pub struct LogFont {
    pub size: f64,
    pub weight: i64,
    pub italic: bool,
    pub angle: f64,
    pub face: String,
}

pub fn logfont(shape: &Value) -> Option<LogFont> {
    let raw = shape.get("logFont").and_then(|v| v.as_array())?.data.as_slice();
    if raw.len() < 60 {
        return None;
    }
    let i32_at = |o: usize| i32::from_le_bytes(raw[o..o + 4].try_into().unwrap()) as i64;
    let height = i32_at(0);
    let escapement = i32_at(8);
    let weight = i32_at(16);
    let italic = raw[20] != 0;
    let face_raw = &raw[28..60];
    let end = face_raw.iter().position(|&b| b == 0).unwrap_or(face_raw.len());
    let face = crate::gbk::gbk_decode(&face_raw[..end]);
    let size = if height.abs() == 0 { 12 } else { height.abs() };
    Some(LogFont {
        size: size as f64,
        weight,
        italic,
        angle: if escapement != 0 {
            -(escapement as f64) / 10.0
        } else {
            0.0
        },
        face,
    })
}

/// `arPoint`（或旋转后的 `arPointRotate`）裸字节 → 坐标序列
pub fn points(shape: &Value) -> Vec<(i64, i64)> {
    let mut arr: Option<&ArrayVal> = shape.get("arPoint").and_then(|v| v.as_array());
    if gi(shape, "oldAngle").unwrap_or(0) != 0 {
        if let Some(rot) = shape.get("arPointRotate").and_then(|v| v.as_array()) {
            arr = Some(rot);
        }
    }
    let raw = match arr {
        Some(a) => a.data.as_slice(),
        None => return Vec::new(),
    };
    let count = match gi(shape, "nCount") {
        Some(n) if n > 0 => n as usize,
        _ => raw.len() / 8,
    };
    let mut out = Vec::new();
    for i in 0..count {
        let off = i * 8;
        if off + 8 > raw.len() {
            break;
        }
        let x = i32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as i64;
        let y = i32::from_le_bytes(raw[off + 4..off + 8].try_into().unwrap()) as i64;
        out.push((x, y));
    }
    out
}

#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub debug_datalink: bool,
    pub blank_placeholder: bool,
    pub tag_units: HashMap<String, String>,
    pub show_embedded: bool,
    pub embedded_scale: String,
    /// UserTemplate 目录索引：{文件名: Document}
    pub ref_bank: HashMap<String, Document>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            debug_datalink: true,
            blank_placeholder: false,
            tag_units: HashMap::new(),
            show_embedded: true,
            embedded_scale: "fit".to_string(),
            ref_bank: HashMap::new(),
        }
    }
}

pub struct RenderCtx<'a> {
    pub in_template: bool,
    pub grad_seq: usize,
    pub opts: &'a RenderOptions,
    out: Vec<String>,
}

impl<'a> RenderCtx<'a> {
    fn push(&mut self, s: String) {
        self.out.push(s);
    }
}

/// 按文档流结构判断是否为 .template（有 PageInfo 即页面 .pic）
pub fn is_template_doc(doc: &Document) -> bool {
    doc.get_stream("PageInfo").is_none()
}

fn fill(shape: &Value, in_template: bool) -> String {
    if let Some(ts) = gi(shape, "transparentStyle") {
        if ts != 0 {
            return "none".to_string();
        }
    }
    let back_raw = shape.get("backColor").and_then(|v| v.as_i64());
    let fill_raw = shape.get("fillColor");
    if in_template {
        if back_raw == Some(0) {
            return colorref(fill_raw).unwrap_or_else(|| "none".into());
        }
        return colorref(shape.get("backColor"))
            .or_else(|| colorref(fill_raw))
            .unwrap_or_else(|| "none".into());
    }
    colorref(fill_raw)
        .or_else(|| colorref(shape.get("backColor")))
        .unwrap_or_else(|| "none".into())
}

fn poly_fill(shape: &Value) -> String {
    if let Some(ts) = gi(shape, "transparentStyle") {
        if ts != 0 {
            return "none".to_string();
        }
    }
    let back_raw = shape.get("backColor").and_then(|v| v.as_i64());
    if back_raw == Some(0) {
        return colorref(shape.get("fillColor")).unwrap_or_else(|| "none".into());
    }
    colorref(shape.get("backColor"))
        .or_else(|| colorref(shape.get("fillColor")))
        .unwrap_or_else(|| "none".into())
}

fn first_lstfill_color(shape: &Value) -> Option<String> {
    let lst = shape.get("lstFill")?.items()?;
    let first = lst.first()?.1.get("color")?;
    colorref(Some(first))
}

/// lstFill 多段色阶 → [(fL, fH, color)]
fn grad_bands(shape: &Value) -> Option<Vec<(f64, f64, String)>> {
    let lst = shape.get("lstFill")?.items()?;
    let mut segs = Vec::new();
    for (_, entry) in lst {
        if entry.items().is_none() {
            return None;
        }
        let color = colorref(entry.get("color"))?;
        let f_lo = entry
            .get("dbL")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let f_hi = entry.get("dbH").and_then(|v| v.as_f64()).unwrap_or(1.0);
        segs.push((f_lo.clamp(0.0, 1.0), f_hi.clamp(0.0, 1.0), color));
    }
    if segs.len() < 2 {
        return None;
    }
    Some(segs)
}

fn grad_vertical(shape: &Value) -> bool {
    gi(shape, "FillDirect").unwrap_or(1) == 2
}

fn dfour(v: f64) -> String {
    format!("{v:.4}")
}

const HATCH_STYLES: [(i64, &str); 6] = [
    (0, "h"),
    (1, "v"),
    (2, "fd"),
    (3, "bd"),
    (4, "cross"),
    (5, "diagcross"),
];

fn hatch_fill(shape: &Value, ctx: &mut RenderCtx) -> Option<(String, String)> {
    let style = gi(shape, "backStyle")?;
    let pat = HATCH_STYLES.iter().find(|(k, _)| *k == style)?.1;
    let step = match gf(shape, "nStep") {
        Some(s) if s >= 2.0 => s,
        _ => 8.0,
    };
    let line = colorref(shape.get("foreColor")).unwrap_or_else(|| "#000000".into());
    let bg = colorref(shape.get("fillColor"))
        .or_else(|| colorref(shape.get("backColor")))
        .unwrap_or_else(|| "#ffffff".into());
    let s = dfour(step);
    let d = match pat {
        "h" => format!("M 0,0 H {s}"),
        "v" => format!("M 0,0 V {s}"),
        "fd" => format!("M 0,{s} L {s},0"),
        "bd" => format!("M 0,0 L {s},{s}"),
        "cross" => format!("M 0,0 H {s} M 0,0 V {s}"),
        _ => format!("M 0,{s} L {s},0 M 0,0 L {s},{s}"),
    };
    ctx.grad_seq += 1;
    let pid = format!("h{}", ctx.grad_seq);
    let defs = format!(
        "<defs><pattern id=\"{pid}\" patternUnits=\"userSpaceOnUse\" data-hatch=\"{pat}\" \
         width=\"{s}\" height=\"{s}\">\
         <rect x=\"0\" y=\"0\" width=\"{s}\" height=\"{s}\" fill=\"{bg}\"/>\
         <path d=\"{d}\" fill=\"none\" stroke=\"{line}\" stroke-width=\"1\"/>\
         </pattern></defs>"
    );
    Some((defs, format!("url(#{pid})")))
}

/// VF 默认渐变：foreColor → backColor → foreColor（仅 .template 启用）
fn vf_ramp_bands(shape: &Value, in_template: bool) -> Option<Vec<(f64, f64, String)>> {
    if !in_template {
        return None;
    }
    if let Some(bs) = gi(shape, "backStyle") {
        if (0..=5).contains(&bs) {
            return None;
        }
    }
    if let Some(fp) = gf(shape, "fillPercent") {
        if fp > 0.0 && fp < 100.0 {
            return None;
        }
    }
    if let Some(ts) = gi(shape, "transparentStyle") {
        if ts != 0 {
            return None;
        }
    }
    if shape.get("backColor").and_then(|v| v.as_i64()) == Some(0) {
        return None;
    }
    let fore = colorref(shape.get("foreColor"))?;
    let back = colorref(shape.get("backColor"))?;
    if fore.eq_ignore_ascii_case(&back) {
        return None;
    }
    Some(vec![
        (0.0, 0.5, fore.clone()),
        (0.5, 1.0, back),
        (1.0, 1.0, fore),
    ])
}

fn grad_fill(
    shape: &Value,
    x: f64,
    y: f64,
    bw: f64,
    bh: f64,
    ctx: &mut RenderCtx,
) -> Option<(String, String)> {
    if let Some(h) = hatch_fill(shape, ctx) {
        return Some(h);
    }
    let bands = match grad_bands(shape) {
        Some(b) => b,
        None => vf_ramp_bands(shape, ctx.in_template)?,
    };
    ctx.grad_seq += 1;
    let gid = format!("g{}", ctx.grad_seq);
    let (x1, y1, x2, y2) = if grad_vertical(shape) {
        (x, y, x, y + bh)
    } else {
        (x, y, x + bw, y)
    };
    let mut stops = String::new();
    for (f_lo, _f_hi, color) in &bands {
        let _ = write!(
            stops,
            "<stop offset=\"{}\" stop-color=\"{}\"/>",
            dfour(*f_lo),
            color
        );
    }
    let _ = write!(
        stops,
        "<stop offset=\"1\" stop-color=\"{}\"/>",
        bands.last().unwrap().2
    );
    let defs = format!(
        "<defs><linearGradient id=\"{gid}\" gradientUnits=\"userSpaceOnUse\" \
         x1=\"{x1:.2}\" y1=\"{y1:.2}\" x2=\"{x2:.2}\" y2=\"{y2:.2}\">{stops}</linearGradient></defs>"
    );
    Some((defs, format!("url(#{gid})")))
}

fn opacity(shape: &Value) -> String {
    if gi(shape, "bSemiTransparent") == Some(1) {
        return " fill-opacity=\"0.5\" stroke-opacity=\"0.5\"".into();
    }
    if gi(shape, "bTransparent") == Some(1) {
        return " fill-opacity=\"0.3\" stroke-opacity=\"0.3\"".into();
    }
    if let Some(a) = gi(shape, "nAlpha") {
        if (0..255).contains(&a) {
            let op = a as f64 / 255.0;
            return format!(" fill-opacity=\"{op:.2}\" stroke-opacity=\"{op:.2}\"");
        }
    }
    String::new()
}

fn stroke_attrs(shape: &Value) -> String {
    let style = gi(shape, "edgeStyle").unwrap_or(0);
    if style == 2 || style == 5 {
        let step = gi(shape, "nStep").unwrap_or(8);
        return format!(" stroke-dasharray=\"0.1,{step}\" stroke-linecap=\"round\"");
    }
    if style == 4 {
        return " stroke-dasharray=\"8,4,2,4\"".into();
    }
    String::new()
}

fn curve_path(vertices: &[(i64, i64)], curve: Option<Vec<i64>>) -> String {
    let flags = match curve {
        Some(f) if f.len() >= 2 => f,
        _ => {
            let pts: Vec<String> = vertices.iter().map(|(x, y)| format!("{x},{y}")).collect();
            return format!("M {}", pts.join(" L "));
        }
    };
    let mut parts = vec![format!("M {},{}", vertices[0].0, vertices[0].1)];
    let n = vertices.len();
    let mut i = 0usize;
    while i < n - 1 {
        let c = *flags.get(i).unwrap_or(&0);
        if c != 0 && i + 2 < n {
            let p1 = vertices[i + 1];
            let p2 = vertices[i + 2];
            parts.push(format!(" Q {},{} {},{}", p1.0, p1.1, p2.0, p2.1));
            i += 2;
        } else {
            let p1 = vertices[i + 1];
            parts.push(format!(" L {},{}", p1.0, p1.1));
            i += 1;
        }
    }
    parts.join(" ")
}

fn curve_control_points(shape: &Value, vertices: &[(i64, i64)]) -> Option<Vec<(f64, f64)>> {
    let cx = shape.get("curveX")?.as_array()?;
    let cy = shape.get("curveY")?.as_array()?;
    let n = vertices.len();
    if n < 2 || cx.data.len() != cy.data.len() || cx.data.len() / 4 < n {
        return None;
    }
    let fx = cx.as_float32();
    let fy = cy.as_float32();
    if fx[..n].iter().any(|v| !v.is_finite()) || fy[..n].iter().any(|v| !v.is_finite()) {
        return None;
    }
    let (sx, sy, ex, ey) = (
        gi(shape, "startX"),
        gi(shape, "startY"),
        gi(shape, "endX"),
        gi(shape, "endY"),
    );
    let (left, top, w, h) = match (sx, sy, ex, ey) {
        (Some(sx), Some(sy), Some(ex), Some(ey)) => (
            sx.min(ex) as f64,
            sy.min(ey) as f64,
            (ex - sx).abs() as f64,
            (ey - sy).abs() as f64,
        ),
        _ => {
            let minx = vertices.iter().map(|p| p.0).min()?;
            let miny = vertices.iter().map(|p| p.1).min()?;
            let maxx = vertices.iter().map(|p| p.0).max()?;
            let maxy = vertices.iter().map(|p| p.1).max()?;
            (minx as f64, miny as f64, (maxx - minx) as f64, (maxy - miny) as f64)
        }
    };
    if w == 0.0 && h == 0.0 {
        return None;
    }
    Some(
        (0..n)
            .map(|i| {
                (
                    left + (fx[i] as f64) * w,
                    top + (fy[i] as f64) * h,
                )
            })
            .collect(),
    )
}

fn quad_path(vertices: &[(i64, i64)], cps: &[(f64, f64)], closed: bool) -> String {
    let n = vertices.len();
    if n < 2 {
        return String::new();
    }
    let corner = |i: usize| -> String {
        let v = vertices[i];
        let c = cps[i];
        let prev = if i > 0 {
            Some(vertices[i - 1])
        } else if closed {
            Some(vertices[n - 1])
        } else {
            None
        };
        let next = if i < n - 1 {
            Some(vertices[i + 1])
        } else if closed {
            Some(vertices[0])
        } else {
            None
        };
        let (prev, next) = match (prev, next) {
            (Some(p), Some(q)) => (p, q),
            _ => return String::new(),
        };
        let din = ((v.0 - prev.0) as f64, (v.1 - prev.1) as f64);
        let li = (din.0 * din.0 + din.1 * din.1).sqrt();
        let dout = ((next.0 - v.0) as f64, (next.1 - v.1) as f64);
        let lo = (dout.0 * dout.0 + dout.1 * dout.1).sqrt();
        if li < 1e-6 || lo < 1e-6 {
            return String::new();
        }
        let uin = (din.0 / li, din.1 / li);
        let uout = (dout.0 / lo, dout.1 / lo);
        let t_in = ((v.0 as f64 - c.0) * uin.0 + (v.1 as f64 - c.1) * uin.1).max(0.0);
        let t_out = ((c.0 - v.0 as f64) * uout.0 + (c.1 - v.1 as f64) * uout.1).max(0.0);
        if t_in < 0.01 && t_out < 0.01 {
            return format!(" L {},{}", v.0, v.1);
        }
        let (ax, ay) = (v.0 as f64 - t_in * uin.0, v.1 as f64 - t_in * uin.1);
        let (bx, by) = (v.0 as f64 + t_out * uout.0, v.1 as f64 + t_out * uout.1);
        format!(" L {ax:.1},{ay:.1} Q {:.1},{:.1} {bx:.1},{by:.1}", c.0, c.1)
    };
    let mut parts: Vec<String> = Vec::new();
    if closed {
        let v0 = vertices[0];
        let c0 = cps[0];
        let dout = ((vertices[1].0 - v0.0) as f64, (vertices[1].1 - v0.1) as f64);
        let mut lo = (dout.0 * dout.0 + dout.1 * dout.1).sqrt();
        if lo == 0.0 {
            lo = 1.0;
        }
        let uout = (dout.0 / lo, dout.1 / lo);
        let t0 = ((c0.0 - v0.0 as f64) * uout.0 + (c0.1 - v0.1 as f64) * uout.1).max(0.0);
        parts.push(format!(
            "M {:.1},{:.1}",
            v0.0 as f64 + t0 * uout.0,
            v0.1 as f64 + t0 * uout.1
        ));
        for i in 1..n {
            parts.push(corner(i));
        }
        parts.push(corner(0));
        parts.push(" Z".into());
    } else {
        parts.push(format!("M {},{}", vertices[0].0, vertices[0].1));
        for i in 1..n - 1 {
            parts.push(corner(i));
        }
        parts.push(format!(" L {},{}", vertices[n - 1].0, vertices[n - 1].1));
    }
    parts.concat()
}

/// 拼接若干属性串并丢弃同名属性（先出现者优先）
fn merge_attrs(chunks: &[&str]) -> String {
    let mut seen: Vec<String> = Vec::new();
    let mut parts = String::new();
    for chunk in chunks {
        let bytes = chunk.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            // 解析 name="value"
            while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            let start_name = i;
            while i < bytes.len() && bytes[i] != b'=' {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let name = &chunk[start_name..i];
            i += 1; // =
            if i < bytes.len() && bytes[i] == b'"' {
                i += 1;
                let start_val = i;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                let value = &chunk[start_val..i];
                i += 1;
                if !name.is_empty() && !seen.contains(&name.to_string()) {
                    seen.push(name.to_string());
                    let _ = write!(parts, " {name}=\"{value}\"");
                }
            }
        }
    }
    parts
}

fn pen_attrs(shape: &Value) -> String {
    let mut out = String::new();
    match gi(shape, "nEndCap") {
        Some(1) => out.push_str(" stroke-linecap=\"square\""),
        Some(2) => out.push_str(" stroke-linecap=\"butt\""),
        _ => {}
    }
    match gi(shape, "nJoin") {
        Some(1) => out.push_str(" stroke-linejoin=\"round\""),
        Some(2) => out.push_str(" stroke-linejoin=\"bevel\""),
        _ => {}
    }
    out
}

fn outline_points(shape: &Value) -> Vec<(i64, i64)> {
    let raw = match shape.get("rawData") {
        Some(r) if r.items().is_some() => r,
        _ => return Vec::new(),
    };
    let key = if gi(shape, "oldAngle").unwrap_or(0) != 0 {
        "pRotatedPtn"
    } else {
        "pPoint"
    };
    let arr = raw
        .get(key)
        .or_else(|| raw.get("pPoint"))
        .and_then(|v| v.as_array());
    let data = match arr {
        Some(a) => a.data.as_slice(),
        None => return Vec::new(),
    };
    let mut out = Vec::new();
    for c in data.chunks_exact(8) {
        let x = i32::from_le_bytes(c[0..4].try_into().unwrap()) as i64;
        let y = i32::from_le_bytes(c[4..8].try_into().unwrap()) as i64;
        out.push((x, y));
    }
    out
}

fn is_placeholder(content: &str) -> bool {
    !content.is_empty() && content.chars().all(|c| c == '?' || c == '.')
}

pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(c),
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn text_element(
    shape: &Value,
    box_: (i64, i64, i64, i64),
    tag: Option<&str>,
    unit: &str,
    blank_placeholder: bool,
    color_override: Option<&str>,
    out: &mut Vec<String>,
) {
    let mut content = match gs(shape, "content").or_else(|| gs(shape, "caption")) {
        Some(c) if !c.is_empty() => c.to_string(),
        _ => return,
    };
    if blank_placeholder && is_placeholder(&content) {
        content = if !unit.is_empty() && gi(shape, "bDisplayUnit") == Some(1) {
            unit.to_string()
        } else {
            String::new()
        };
    }
    if content.is_empty() {
        return;
    }
    let (x0, y0, width, height) = box_;
    let font = logfont(shape);
    let size = match &font {
        Some(f) => f.size,
        None => {
            let est = ((height as f64) * 0.8) as i64;
            let est = if est == 0 { 12 } else { est };
            est.clamp(9, 20) as f64
        }
    };
    let color = color_override
        .map(|s| s.to_string())
        .or_else(|| colorref(shape.get("fontColor")))
        .unwrap_or_else(|| "#ffffff".into());
    let weight = if font.as_ref().map_or(false, |f| f.weight >= 600) {
        " font-weight=\"bold\""
    } else {
        ""
    };
    let style = if font.as_ref().map_or(false, |f| f.italic) {
        " font-style=\"italic\""
    } else {
        ""
    };
    let mut baseline = if height != 0 {
        y0 as f64 + (height as f64 + size) / 2.0
    } else {
        y0 as f64 + size
    };
    let mut transforms: Vec<String> = Vec::new();
    if let Some(f) = &font {
        if f.angle != 0.0 {
            transforms.push(format!("rotate({:.1} {} {:.0})", f.angle, x0, baseline));
        }
    }
    if let Some(angle) = gf(shape, "nAngle") {
        if angle % 360.0 != 0.0 {
            transforms.push(format!(
                "rotate({angle:.1} {:.1} {:.1})",
                x0 as f64 + width as f64 / 2.0,
                y0 as f64 + height as f64 / 2.0
            ));
        }
    }
    let transform = if transforms.is_empty() {
        String::new()
    } else {
        format!(" transform=\"{}\"", transforms.join(" "))
    };
    let mut anchor = "";
    let x_str: String;
    match gi(shape, "alignment") {
        Some(2) => {
            anchor = " text-anchor=\"middle\"";
            x_str = pyfloat(x0 as f64 + width as f64 / 2.0);
        }
        Some(3) => {
            anchor = " text-anchor=\"end\"";
            x_str = (x0 + width).to_string();
        }
        _ => {
            x_str = x0.to_string();
        }
    }
    let data = match tag {
        Some(t) if !t.is_empty() => format!(" data-tag=\"{}\"", html_escape(t)),
        _ => String::new(),
    };
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    if lines.len() > 1 {
        baseline -= (lines.len() - 1) as f64 * size / 2.0;
    }
    let mut body = String::new();
    for (i, line) in lines.iter().enumerate() {
        let dy = if i == 0 { 0i64 } else { size as i64 };
        let _ = write!(
            body,
            "<tspan x=\"{}\" dy=\"{}\">{}</tspan>",
            x_str,
            dy,
            html_escape(line)
        );
    }
    out.push(format!(
        "<text x=\"{}\" y=\"{:.0}\" font-size=\"{:.0}\" fill=\"{}\" font-family=\"{}\"{}{}{}{}{}>{}</text>",
        x_str,
        baseline,
        size,
        color,
        DEFAULT_FONT,
        weight,
        style,
        anchor,
        transform,
        data,
        body
    ));
}

fn translate_tag(replace_map: &HashMap<String, String>, value: &str) -> String {
    if value.is_empty() || replace_map.is_empty() {
        return value.to_string();
    }
    if let Some(new) = replace_map.get(value) {
        return new.clone();
    }
    for (old, new) in replace_map {
        if let Some(rest) = value.strip_prefix(&format!("{old}.")) {
            return format!("{new}.{rest}");
        }
    }
    value.to_string()
}

fn clone_shape(v: &Value) -> Value {
    v.clone()
}

const X_COORD_KEYS: [&str; 8] = [
    "startX", "endX", "centerX", "posX", "left", "right", "rectLeft", "rectRight",
];
const Y_COORD_KEYS: [&str; 8] = [
    "startY", "endY", "centerY", "posY", "top", "bottom", "rectTop", "rectBottom",
];
const POINT_KEYS: [&str; 4] = ["arPoint", "arPointRotate", "pPoint", "pRotatedPtn"];

fn shift_points_array(arr: &ArrayVal, sw: f64, sh: f64, dx: f64, dy: f64) -> ArrayVal {
    let raw = &arr.data;
    let n = raw.len() / 8;
    if n == 0 {
        return arr.clone();
    }
    let mut out = raw.clone();
    for i in 0..n {
        let off = i * 8;
        let x = i32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as f64;
        let y = i32::from_le_bytes(raw[off + 4..off + 8].try_into().unwrap()) as f64;
        let nx = (x * sw + dx).round() as i32;
        let ny = (y * sh + dy).round() as i32;
        out[off..off + 4].copy_from_slice(&nx.to_le_bytes());
        out[off + 4..off + 8].copy_from_slice(&ny.to_le_bytes());
    }
    ArrayVal::new(arr.flag, out)
}

fn translate_sub_shape(node: &mut Value, sw: f64, sh: f64, dx: f64, dy: f64) {
    let keys: Vec<String> = match node.items() {
        Some(items) => items.iter().map(|(k, _)| k.clone()).collect(),
        None => return,
    };
    for k in keys {
        let Some(v) = node.get_mut(&k) else { continue };
        if X_COORD_KEYS.contains(&k.as_str()) && v.is_number() {
            if let Some(n) = v.as_f64() {
                *v = Value::Int((n * sw + dx).round() as i32);
            }
        } else if Y_COORD_KEYS.contains(&k.as_str()) && v.is_number() {
            if let Some(n) = v.as_f64() {
                *v = Value::Int((n * sh + dy).round() as i32);
            }
        } else if POINT_KEYS.contains(&k.as_str()) && v.as_array().is_some() {
            let shifted = shift_points_array(v.as_array().unwrap(), sw, sh, dx, dy);
            *v = Value::Array(shifted);
        } else if v.items().is_some() {
            translate_sub_shape(v, sw, sh, dx, dy);
        }
    }
}

fn template_origin(tpl: &Document) -> (i64, i64) {
    let mut ox: Option<i64> = None;
    let mut oy: Option<i64> = None;
    let top = tpl.shapes_refs();
    let mut all = Vec::new();
    for s in &top {
        iter_shapes(s, &mut all);
    }
    for sub in all {
        if let Some(b) = bbox(sub) {
            let x = b.0.min(b.2);
            let y = b.1.min(b.3);
            ox = Some(ox.map_or(x, |o| o.min(x)));
            oy = Some(oy.map_or(y, |o| o.min(y)));
        }
    }
    (ox.unwrap_or(0), oy.unwrap_or(0))
}

fn expand_ref_template(shape: &Value, ctx: &mut RenderCtx) {
    let (Some(px), Some(py)) = (gf(shape, "posX"), gf(shape, "posY")) else {
        return;
    };
    let mut sw = gf(shape, "dbScaleW").unwrap_or(1.0);
    if sw == 0.0 {
        sw = 1.0;
    }
    let mut sh = gf(shape, "dbScaleH").unwrap_or(1.0);
    if sh == 0.0 {
        sh = 1.0;
    }
    let tpl_path = gs(shape, "strRefTemplatePath").unwrap_or("");
    let tpl_name = tpl_path
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    let tpl = if tpl_name.is_empty() {
        None
    } else {
        ctx.opts.ref_bank.get(&tpl_name)
    };
    let Some(tpl) = tpl else {
        let skip = ["LL", "HH", "F", "H", "L", "%", ""];
        let mut main_tag = String::new();
        for i in 0..30 {
            if let Some(t) = gs(shape, &format!("NewTag{i}")) {
                if !t.is_empty() && !skip.contains(&t) && t.chars().count() > 2 {
                    main_tag = t.to_string();
                    break;
                }
            }
        }
        let (tw, th) = if tpl_path.contains("PID回路") {
            (86, 62)
        } else if tpl_path.contains("模拟量") {
            (68, 62)
        } else if tpl_path.contains("PVIEX") {
            (72, 32)
        } else {
            (70, 30)
        };
        let px_s = pynum_val(shape.get("posX"));
        let py_s = pynum_val(shape.get("posY"));
        let add = |raw: Option<&Value>, base: f64, delta: f64| -> String {
            match raw {
                Some(Value::Int(i)) => format!("{}", *i as f64 as i64 + delta as i64),
                _ => pyfloat(base + delta),
            }
        };
        ctx.push(format!(
            "<rect x=\"{px_s}\" y=\"{py_s}\" width=\"{tw}\" height=\"{th}\" fill=\"#f0f0f0\" stroke=\"#c0c0c0\" stroke-width=\"1\"/>"
        ));
        let label = if main_tag.is_empty() { "?" } else { &main_tag };
        ctx.push(format!(
            "<text x=\"{}\" y=\"{}\" font-size=\"10\" fill=\"#404040\" font-family=\"{DEFAULT_FONT}\">{}</text>",
            add(shape.get("posX"), px, 4.0),
            add(shape.get("posY"), py, 12.0),
            label
        ));
        return;
    };
    let mut replace_map: HashMap<String, String> = HashMap::new();
    for i in 0..40 {
        let old = gs(shape, &format!("OldTag{i}")).unwrap_or("");
        let new = gs(shape, &format!("NewTag{i}")).unwrap_or("");
        if !old.is_empty() && !new.is_empty() && old != new {
            replace_map.insert(old.to_string(), new.to_string());
        }
    }
    let (origin_x, origin_y) = template_origin(tpl);
    let dx = px - origin_x as f64 * sw;
    let dy = py - origin_y as f64 * sh;
    let mut subs: Vec<Value> = Vec::new();
    for s in tpl.shapes_refs() {
        let mut c = clone_shape(s);
        translate_sub_shape(&mut c, sw, sh, dx, dy);
        for k in ["strDLTag", "strTag", "strTagInitial"] {
            if let Some(v) = c.get(k).and_then(|v| v.as_str()).map(|s| s.to_string()) {
                c.set(k, Value::Str(translate_tag(&replace_map, &v)));
            }
        }
        if let Some(v) = c.get("content").and_then(|v| v.as_str()).map(|s| s.to_string()) {
            c.set("content", Value::Str(translate_tag(&replace_map, &v)));
        }
        subs.push(c);
    }
    for sub in &subs {
        emit(sub, ctx);
    }
}


/// 一个图元 → 若干 SVG 元素
pub fn emit(shape: &Value, ctx: &mut RenderCtx) {
    let name = gs(shape, "name").unwrap_or("");
    if SKIP_PREFIXES.iter().any(|p| name.starts_with(p)) || gi(shape, "bVisible") == Some(0) {
        return;
    }
    let in_template = ctx.in_template;
    let fill = fill(shape, in_template);
    let mut stroke = colorref(shape.get("edgeColor")).unwrap_or_else(|| "none".into());
    if name.starts_with("Pipe") && stroke == "none" {
        stroke = colorref(shape.get("backColor"))
            .or_else(|| first_lstfill_color(shape))
            .unwrap_or_else(|| "#808080".into());
    }
    let mut width: f64 = match gf(shape, "edgeWidth") {
        Some(w) if w != 0.0 => w,
        _ => 1.0,
    };
    let mut width_s: String = match shape.get("edgeWidth") {
        Some(v) if gf(shape, "edgeWidth").map_or(false, |w| w != 0.0) => pynum_val(Some(v)),
        _ => "1".to_string(),
    };
    let tag = shape_tag(shape);
    let op = opacity(shape);
    let vertices = points(shape);
    if !vertices.is_empty()
        && (name.starts_with("PolyLine") || name.starts_with("Polygon") || name.starts_with("Pipe"))
    {
        if name.starts_with("Pipe") {
            if let Some(pw) = gf(shape, "nPipeWidth") {
                if pw > 0.0 {
                    width = pw;
                    width_s = pynum_val(shape.get("nPipeWidth"));
                }
            }
        }
        let mut pen = if name.starts_with("Pipe") {
            PIPE_PEN.to_string()
        } else {
            String::new()
        };
        let cps = curve_control_points(shape, &vertices);
        let vx0 = vertices.iter().map(|p| p.0).min().unwrap();
        let vy0 = vertices.iter().map(|p| p.1).min().unwrap();
        let vx1 = vertices.iter().map(|p| p.0).max().unwrap();
        let vy1 = vertices.iter().map(|p| p.1).max().unwrap();
        let vw = (vx1 - vx0) as f64;
        let vh = (vy1 - vy0) as f64;
        if name.starts_with("Pipe") {
            let (mut gx, mut gy, mut gw, mut gh) = (vx0 as f64, vy0 as f64, vw, vh);
            let gwidth = width;
            if !grad_vertical(shape) {
                if gw < 1.0 && gwidth > 0.0 {
                    gx = vx0 as f64 - gwidth / 2.0;
                    gw = gwidth;
                }
            } else if gh < 1.0 && gwidth > 0.0 {
                gy = vy0 as f64 - gwidth / 2.0;
                gh = gwidth;
            }
            if let Some((defs, gs_)) = grad_fill(shape, gx, gy, gw, gh, ctx) {
                ctx.push(defs);
                stroke = gs_;
            }
        }
        if let Some(cps) = cps {
            let closed = name.starts_with("Polygon");
            if pen.is_empty() && !closed {
                pen = " stroke-linecap=\"round\" stroke-linejoin=\"round\"".into();
            }
            let d = quad_path(&vertices, &cps, closed);
            let fill_val = if closed {
                let grad = grad_fill(shape, vx0 as f64, vy0 as f64, vw, vh, ctx);
                if let Some((defs, gf_)) = grad {
                    ctx.push(defs);
                    gf_
                } else {
                    poly_fill(shape)
                }
            } else {
                "none".to_string()
            };
            let attrs = merge_attrs(&[&stroke_attrs(shape), &pen_attrs(shape), &pen]);
            ctx.push(format!(
                "<path d=\"{d}\" fill=\"{fill_val}\" stroke=\"{stroke}\" stroke-width=\"{}\"{attrs}{op}/>",
                width_s
            ));
            return;
        }
        let coords: Vec<String> = vertices.iter().map(|(x, y)| format!("{x},{y}")).collect();
        let coords = coords.join(" ");
        if name.starts_with("Polygon") {
            let grad = grad_fill(shape, vx0 as f64, vy0 as f64, vw, vh, ctx);
            let fill_val = if let Some((defs, gf_)) = grad {
                ctx.push(defs);
                gf_
            } else {
                poly_fill(shape)
            };
            ctx.push(format!(
                "<polygon points=\"{coords}\" fill=\"{fill_val}\" stroke=\"{stroke}\" stroke-width=\"{}\"{op}/>",
                width_s
            ));
        } else if name.starts_with("PolyLine") && shape.get("curve").is_some() {
            let curve: Option<Vec<i64>> = shape
                .get("curve")
                .and_then(|v| v.items())
                .map(|items| items.iter().filter_map(|(_, v)| v.as_i64()).collect());
            let d = curve_path(&vertices, curve);
            ctx.push(format!(
                "<path d=\"{d}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"{}\"{}{op}/>",
                width_s,
                stroke_attrs(shape)
            ));
        } else {
            ctx.push(format!(
                "<polyline points=\"{coords}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"{}\"{pen}{op}/>",
                width_s
            ));
        }
        return;
    }
    if name.starts_with("RefTempl") {
        expand_ref_template(shape, ctx);
        return;
    }
    if name.is_empty() {
        return;
    }
    let Some(box_) = bbox(shape) else { return };
    let (x0, y0, x1, y1) = box_;
    let x = x0.min(x1);
    let y = y0.min(y1);
    let bw = (x1 - x0).abs();
    let bh = (y1 - y0).abs();

    if name.starts_with("Chord") {
        let pts = outline_points(shape);
        if pts.len() >= 2 {
            let mut valid: Vec<(i64, i64)> = Vec::new();
            for p in pts {
                if valid.last() != Some(&p) {
                    valid.push(p);
                }
            }
            if valid.len() > 1 && valid.first() == valid.last() {
                valid.pop();
            }
            if valid.len() >= 2 {
                let start = valid[0];
                let end = valid[valid.len() - 1];
                let dx = (end.0 - start.0) as f64;
                let dy = (end.1 - start.1) as f64;
                let mut chord_len = (dx * dx + dy * dy).sqrt();
                if chord_len < 1e-6 {
                    chord_len = 1e-6;
                }
                let mut apex = valid[valid.len() / 2];
                let mut best_dist = -1.0;
                for p in &valid {
                    let perp = (dx * (p.1 - start.1) as f64 - dy * (p.0 - start.0) as f64).abs()
                        / chord_len;
                    if perp > best_dist {
                        best_dist = perp;
                        apex = *p;
                    }
                }
                let rx = chord_len / 2.0;
                let ry = best_dist;
                let cross = dx * (apex.1 - start.1) as f64 - dy * (apex.0 - start.0) as f64;
                let sweep = if cross < 0.0 { 1 } else { 0 };
                let d = format!(
                    "M {},{} A {:.2},{:.2} 0 0,{sweep} {},{} Z",
                    start.0, start.1, rx, ry, end.0, end.1
                );
                let grad = grad_fill(shape, x as f64, y as f64, bw as f64, bh as f64, ctx);
                let fill_val = if let Some((defs, gf_)) = grad {
                    ctx.push(defs);
                    gf_
                } else {
                    fill.clone()
                };
                ctx.push(format!(
                    "<path d=\"{d}\" fill=\"{fill_val}\" stroke=\"{stroke}\" stroke-width=\"{}\"{}{op}/>",
                    width_s,
                    stroke_attrs(shape)
                ));
                return;
            }
        }
    }
    if name.starts_with("SCArc") {
        let pts = outline_points(shape);
        if pts.len() >= 2 {
            let coords: Vec<String> = pts.iter().map(|(px, py)| format!("{px},{py}")).collect();
            let mut d = format!("M {}", coords.join(" L "));
            let closed = pts.first() == pts.last();
            if closed {
                d.push_str(" Z");
            }
            ctx.push(format!(
                "<path d=\"{d}\" fill=\"{}\" stroke=\"{stroke}\" stroke-width=\"{}\"{}{op}/>",
                if closed { fill.clone() } else { "none".into() },
                width_s,
                stroke_attrs(shape)
            ));
            return;
        }
    }
    if name.starts_with("Line") {
        ctx.push(format!(
            "<line x1=\"{x0}\" y1=\"{y0}\" x2=\"{x1}\" y2=\"{y1}\" stroke=\"{stroke}\" stroke-width=\"{}\"{}{op}/>",
            width_s,
            stroke_attrs(shape)
        ));
    } else if name.starts_with("Ellipse") {
        let grad = grad_fill(shape, x as f64, y as f64, bw as f64, bh as f64, ctx);
        let fill_val = if let Some((defs, gf_)) = grad {
            ctx.push(defs);
            gf_
        } else {
            fill.clone()
        };
        ctx.push(format!(
            "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"{fill_val}\" stroke=\"{stroke}\" stroke-width=\"{}\"{}{op}/>",
            pyfloat(x as f64 + bw as f64 / 2.0),
            pyfloat(y as f64 + bh as f64 / 2.0),
            pyfloat(bw as f64 / 2.0),
            pyfloat(bh as f64 / 2.0),
            width_s,
            stroke_attrs(shape)
        ));
    } else if name.starts_with("DataLink") {
        let tag_s = tag.clone().unwrap_or_default();
        let field = if tag_s.contains('.') {
            tag_s.splitn(2, '.').nth(1).unwrap_or("").to_string()
        } else {
            String::new()
        };
        let mut attrs = " class=\"datalink\"".to_string();
        if !tag_s.is_empty() {
            attrs.push_str(&format!(" data-tag=\"{}\"", html_escape(&tag_s)));
            if !field.is_empty() {
                attrs.push_str(&format!(" data-field=\"{}\"", html_escape(&field)));
            }
        }
        ctx.push(format!("<g{attrs}>"));
        if ctx.opts.debug_datalink {
            ctx.push(format!(
                "<rect x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{bh}\" fill=\"none\" stroke=\"{DATALINK_STROKE}\" stroke-width=\"1\" stroke-dasharray=\"3,2\"/>"
            ));
        }
        let base = tag_s.split('.').next().unwrap_or("");
        let unit = ctx.opts.tag_units.get(base).cloned().unwrap_or_default();
        let mut elems = Vec::new();
        text_element(
            shape,
            (x, y, bw, bh),
            if tag_s.is_empty() { None } else { Some(&tag_s) },
            &unit,
            ctx.opts.blank_placeholder,
            None,
            &mut elems,
        );
        for e in elems {
            ctx.push(e);
        }
        ctx.push("</g>".into());
    } else if name.starts_with("AlmIcon") {
        let symbol = if tag.as_deref().map_or(false, |t| t.ends_with("_A")) {
            "?"
        } else {
            "!"
        };
        ctx.push(format!(
            "<rect x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{bh}\" fill=\"#ff0000\"/>"
        ));
        let m = bw.min(bh);
        ctx.push(format!(
            "<text x=\"{:.0}\" y=\"{:.0}\" font-size=\"{}\" text-anchor=\"middle\" fill=\"#ffffff\" font-weight=\"bold\" font-family=\"{DEFAULT_FONT}\">{symbol}</text>",
            x as f64 + bw as f64 / 2.0,
            y as f64 + (bh as f64 + (m - 3) as f64) / 2.0,
            m - 4
        ));
    } else if name.starts_with("Bar") {
        let back = colorref(shape.get("backColor")).unwrap_or_else(|| "#ffffff".into());
        let level = colorref(shape.get("fillColor")).unwrap_or_else(|| "#008000".into());
        let edge = colorref(shape.get("edgeColor")).unwrap_or_else(|| "#000000".into());
        let mut frac = match gf(shape, "fillPercent") {
            Some(v) if v > 0.0 && v <= 1.0 => v,
            Some(v) if v > 1.0 => v / 100.0,
            _ => 0.35,
        };
        if !(0.0..=1.0).contains(&frac) {
            frac = 0.0;
        }
        let has_grad = grad_bands(shape).is_some();
        let gfill = if has_grad {
            if let Some((defs, g)) = grad_fill(shape, x as f64, y as f64, bw as f64, bh as f64, ctx) {
                ctx.push(defs);
                g
            } else {
                back.clone()
            }
        } else {
            back.clone()
        };
        ctx.push(format!(
            "<rect x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{bh}\" fill=\"{gfill}\"{op}/>"
        ));
        if !has_grad {
            if bh >= bw {
                let gh = bh as f64 * frac;
                ctx.push(format!(
                    "<rect x=\"{x}\" y=\"{:.0}\" width=\"{bw}\" height=\"{:.0}\" fill=\"{level}\"{op}/>",
                    y as f64 + bh as f64 - gh,
                    gh
                ));
            } else {
                let gw = bw as f64 * frac;
                ctx.push(format!(
                    "<rect x=\"{x}\" y=\"{y}\" width=\"{:.0}\" height=\"{bh}\" fill=\"{level}\"{op}/>",
                    gw
                ));
            }
        }
        ctx.push(format!(
            "<rect x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{bh}\" fill=\"none\" stroke=\"{edge}\" stroke-width=\"1\"{op}/>"
        ));
    } else if name.starts_with("Text") || name.starts_with("Button") {
        if name.starts_with("Button") {
            let face = colorref(shape.get("backColor")).unwrap_or_else(|| "#d0d0d0".into());
            let btn_stroke = if stroke != "none" {
                stroke.clone()
            } else {
                "#000000".to_string()
            };
            ctx.push(format!(
                "<rect x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{bh}\" fill=\"{face}\" stroke=\"{btn_stroke}\"{op}/>"
            ));
            let mut elems = Vec::new();
            text_element(
                shape,
                (x, y, bw, bh),
                tag.as_deref(),
                "",
                false,
                Some("#000000"),
                &mut elems,
            );
            for e in elems {
                ctx.push(e);
            }
        } else {
            let mut elems = Vec::new();
            text_element(shape, (x, y, bw, bh), tag.as_deref(), "", false, None, &mut elems);
            for e in elems {
                ctx.push(e);
            }
        }
    } else if name.starts_with("Image") {
        let data = shape
            .get("pic")
            .and_then(|v| v.as_array())
            .map(|a| a.data.clone())
            .unwrap_or_default();
        let jpeg: &[u8] = find_jpeg(&data).unwrap_or(&[]);
        if !jpeg.is_empty() {
            let b64 = base64_encode(jpeg);
            ctx.push(format!(
                "<image x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{bh}\" preserveAspectRatio=\"none\" href=\"data:image/jpeg;base64,{b64}\"/>"
            ));
        } else {
            ctx.push(format!(
                "<rect x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{bh}\" fill=\"none\" stroke=\"#888\" stroke-dasharray=\"6,3\"/>"
            ));
        }
    } else if name.starts_with("RoundRect") {
        let pts = outline_points(shape);
        let grad = grad_fill(shape, x as f64, y as f64, bw as f64, bh as f64, ctx);
        let gfill = if let Some((defs, gf_)) = grad {
            ctx.push(defs);
            gf_
        } else {
            fill.clone()
        };
        if pts.len() >= 3 {
            let coords: Vec<String> = pts.iter().map(|(px, py)| format!("{px},{py}")).collect();
            let d = format!("M {} Z", coords.join(" L "));
            ctx.push(format!(
                "<path d=\"{d}\" fill=\"{gfill}\" stroke=\"{stroke}\" stroke-width=\"{}\"{}{op}/>",
                width_s,
                stroke_attrs(shape)
            ));
            return;
        }
        ctx.push(format!(
            "<rect x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{bh}\" rx=\"4\" fill=\"{gfill}\" stroke=\"{stroke}\" stroke-width=\"{}\"{}{op}/>",
            width_s,
            stroke_attrs(shape)
        ));
    } else {
        let grad = grad_fill(shape, x as f64, y as f64, bw as f64, bh as f64, ctx);
        let gfill = if let Some((defs, gf_)) = grad {
            ctx.push(defs);
            gf_
        } else {
            fill.clone()
        };
        ctx.push(format!(
            "<rect x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{bh}\" fill=\"{gfill}\" stroke=\"{stroke}\" stroke-width=\"{}\"{}{op}/>",
            width_s,
            stroke_attrs(shape)
        ));
    }
}

fn find_jpeg(data: &[u8]) -> Option<&[u8]> {
    let s = data.windows(2).position(|w| w == [0xff, 0xd8])?;
    let e = data.windows(2).rposition(|w| w == [0xff, 0xd9])?;
    if s < e {
        Some(&data[s..e + 2])
    } else {
        None
    }
}

fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for c in data.chunks(3) {
        let b0 = c[0] as u32;
        let b1 = if c.len() > 1 { c[1] as u32 } else { 0 };
        let b2 = if c.len() > 2 { c[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        if c.len() > 1 {
            out.push(T[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if c.len() > 2 {
            out.push(T[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 一页 → SVG 字符串
///
/// * `template`: 引用的背景模板（`PageInfo.strTemplateName`），先画模板再画本页
/// * `opts.ref_bank`: UserTemplate 目录索引（展开 RefTemplate 位号面板/阀门）
///
/// 说明：Python 版还会把 Image 流内嵌 BMP 经 Pillow 转 PNG 并排在右侧；
/// Rust 核心库不依赖图像库，未实现该旁栏（保持矢量主体一致）。
pub fn to_svg(doc: &Document, template: Option<&Document>, opts: &RenderOptions) -> String {
    let in_template = is_template_doc(doc);
    let mut ctx = RenderCtx {
        in_template,
        grad_seq: 0,
        opts,
        out: Vec::new(),
    };
    let page_info = doc.page_info();

    // 内容包围盒跟踪
    let mut ex: [Option<i64>; 4] = [None, None, None, None];
    let track = |shape: &Value, ex: &mut [Option<i64>; 4]| {
        let mut pts: Vec<(i64, i64)> = Vec::new();
        if let Some(b) = bbox(shape) {
            pts.push((b.0, b.1));
            pts.push((b.2, b.3));
        }
        if let Some(a) = shape.get("arPoint").and_then(|v| v.as_array()) {
            for c in a.data.chunks_exact(8) {
                pts.push((
                    i32::from_le_bytes(c[0..4].try_into().unwrap()) as i64,
                    i32::from_le_bytes(c[4..8].try_into().unwrap()) as i64,
                ));
            }
        }
        for (x, y) in pts {
            ex[0] = Some(ex[0].map_or(x, |v| v.min(x)));
            ex[1] = Some(ex[1].map_or(y, |v| v.min(y)));
            ex[2] = Some(ex[2].map_or(x, |v| v.max(x)));
            ex[3] = Some(ex[3].map_or(y, |v| v.max(y)));
        }
    };

    for source in [template, Some(doc)].into_iter().flatten() {
        let top = source.shapes_refs();
        let mut all: Vec<&Value> = Vec::new();
        for s in &top {
            iter_shapes(s, &mut all);
        }
        for shape in all {
            track(shape, &mut ex);
            emit(shape, &mut ctx);
        }
    }

    let width_opt = page_info.and_then(|p| p.get("docWidth")).and_then(|v| v.as_i64());
    let height_opt = page_info.and_then(|p| p.get("docHeight")).and_then(|v| v.as_i64());
    let background = page_info
        .and_then(|p| colorref(p.get("backColor")))
        .unwrap_or_else(|| DEFAULT_BACKGROUND.to_string());

    let body = ctx.out.join("");
    let (width, height, view, bg) = match (width_opt, height_opt) {
        (Some(w), Some(h)) => (
            w,
            h,
            format!("0 0 {w} {h}"),
            format!("<rect width=\"{w}\" height=\"{h}\" fill=\"{background}\"/>"),
        ),
        _ => {
            let (vx, vy, vw, vh) = if let Some(minx) = ex[0] {
                let pad = 25;
                (
                    minx - pad,
                    ex[1].unwrap() - pad,
                    ex[2].unwrap() - minx + 2 * pad,
                    ex[3].unwrap() - ex[1].unwrap() + 2 * pad,
                )
            } else {
                (0, 0, 1920, 960)
            };
            (
                vw,
                vh,
                format!("{vx} {vy} {vw} {vh}"),
                format!("<rect x=\"{vx}\" y=\"{vy}\" width=\"{vw}\" height=\"{vh}\" fill=\"{background}\"/>"),
            )
        }
    };
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"{view}\">{bg}{body}</svg>"
    )
}

/// 多页 SVG 拼成图集（嵌套 svg 带 viewBox 裁剪）
pub fn to_atlas(pages: &[(String, String)], columns: usize, gap: i64) -> String {
    if pages.is_empty() {
        return "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"0\" height=\"0\"/>".into();
    }
    let label_h = 44i64;
    let cell_w = 1920i64;
    let cell_h = 960i64;
    let columns = columns.max(1);
    let rows = (pages.len() + columns - 1) / columns;
    let total_w = columns as i64 * cell_w + (columns as i64 + 1) * gap;
    let total_h = rows as i64 * (cell_h + label_h) + (rows as i64 + 1) * gap;
    let mut parts = vec![
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{total_w}\" height=\"{total_h}\" viewBox=\"0 0 {total_w} {total_h}\">"
        ),
        format!("<rect width=\"{total_w}\" height=\"{total_h}\" fill=\"#141414\"/>"),
    ];
    for (index, (title, svg)) in pages.iter().enumerate() {
        let col = (index % columns) as i64;
        let row = (index / columns) as i64;
        let x = gap + col * (cell_w + gap);
        let y = gap + row * (cell_h + label_h + gap);
        parts.push(format!(
            "<text x=\"{x}\" y=\"{}\" font-size=\"26\" fill=\"#7bd\" font-weight=\"bold\" font-family=\"{DEFAULT_FONT}\">{}</text>",
            y + 28,
            html_escape(title)
        ));
        let inner = svg
            .split_once('>')
            .map(|(_, rest)| rest.rsplit_once("</svg>").map(|(a, _)| a).unwrap_or(rest))
            .unwrap_or("");
        parts.push(format!(
            "<svg x=\"{x}\" y=\"{}\" width=\"{cell_w}\" height=\"{cell_h}\" viewBox=\"0 0 {cell_w} {cell_h}\">{inner}</svg>",
            y + label_h
        ));
        parts.push(format!(
            "<rect x=\"{x}\" y=\"{}\" width=\"{cell_w}\" height=\"{cell_h}\" fill=\"none\" stroke=\"#333\"/>",
            y + label_h
        ));
    }
    parts.push("</svg>".into());
    parts.concat()
}