//! 图元遍历与位号抽取（`shapes.py` 的 Rust 移植）。

use crate::container::{Document, Value};

/// 图元上承载位号的字段名（两个都要看，只看 strDLTag 会漏掉约 1% 的绑定）。
pub const TAG_FIELDS: [&str; 2] = ["strDLTag", "strTag"];

fn is_placeholder_only(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c == '?' || c == '.')
}

fn is_shape(node: &Value) -> bool {
    node.get("clsid").is_some() && node.get("id").is_some()
}

fn is_numeric_key(k: &str) -> bool {
    !k.is_empty() && k.chars().all(|c| c.is_ascii_digit())
}

/// 深度优先遍历图元树（递归收集引用）。
/// 与 Python 版一致：图元自身 yield 后只沿 `shapes` / `lstShape` 下钻；
/// 非图元容器（如 Group 的子容器，键为 "0","1"…）则遍历其全部子值。
pub fn iter_shapes<'a>(node: &'a Value, out: &mut Vec<&'a Value>) {
    let Some(items) = node.items() else {
        return;
    };
    if is_shape(node) {
        out.push(node);
        for (key, value) in items {
            if key == "shapes" || key == "lstShape" {
                iter_shapes(value, out);
            }
        }
    } else {
        for (key, value) in items {
            if key == "shapes" || key == "lstShape" || is_numeric_key(key) {
                iter_shapes(value, out);
            }
        }
    }
}

/// 可变深度优先遍历（组合图元自身与子图元）。借用安全版本：用回调代替返回引用列表。
pub fn for_each_shape_mut<F: FnMut(&mut Value)>(node: &mut Value, f: &mut F) {
    let shape_like = is_shape(node);
    if shape_like {
        f(node);
    }
    if let Some(items) = node.items_mut() {
        let keys: Vec<String> = items
            .iter()
            .filter(|(k, _)| {
                if shape_like {
                    k == "shapes" || k == "lstShape"
                } else {
                    k == "shapes" || k == "lstShape" || is_numeric_key(k)
                }
            })
            .map(|(k, _)| k.clone())
            .collect();
        for (key, value) in items.iter_mut() {
            if keys.iter().any(|k| k == key) {
                for_each_shape_mut(value, f);
            }
        }
    }
}

/// 文档全部图元（含嵌套），可变回调版。
pub fn for_each_doc_shape_mut<F: FnMut(&mut Value)>(doc: &mut Document, mut f: F) {
    if let Some(shape_stream) = doc.get_stream_mut("Shape") {
        if let Some(lst) = shape_stream.get_mut("lstShape") {
            if let Some(items) = lst.items_mut() {
                for (_, v) in items.iter_mut() {
                    for_each_shape_mut(v, &mut f);
                }
            }
        }
    }
}

/// 文档全部图元（含嵌套）
pub fn all_shapes<'a>(doc: &'a Document) -> Vec<&'a Value> {
    let mut out = Vec::new();
    for s in doc.shapes_refs() {
        iter_shapes(s, &mut out);
    }
    out
}

pub fn bbox(shape: &Value) -> Option<(i64, i64, i64, i64)> {
    if let Some(raw) = shape.get("rawData") {
        if let (Some(l), Some(t), Some(r), Some(b)) = (
            raw.get("rectLeft").and_then(|v| v.as_i64()),
            raw.get("rectTop").and_then(|v| v.as_i64()),
            raw.get("rectRight").and_then(|v| v.as_i64()),
            raw.get("rectBottom").and_then(|v| v.as_i64()),
        ) {
            return Some((l, t, r, b));
        }
    }
    if let Some(sx) = shape.get("startX").and_then(|v| v.as_i64()) {
        let sy = shape.get("startY").and_then(|v| v.as_i64()).unwrap_or(0);
        let ex = shape.get("endX").and_then(|v| v.as_i64()).unwrap_or(sx);
        let ey = shape.get("endY").and_then(|v| v.as_i64()).unwrap_or(sy);
        return Some((sx, sy, ex, ey));
    }
    if let Some(l) = shape.get("left").and_then(|v| v.as_i64()) {
        let t = shape.get("top").and_then(|v| v.as_i64()).unwrap_or(0);
        let r = shape.get("right").and_then(|v| v.as_i64()).unwrap_or(l);
        let b = shape.get("bottom").and_then(|v| v.as_i64()).unwrap_or(t);
        return Some((l, t, r, b));
    }
    None
}

pub fn center(b: (i64, i64, i64, i64)) -> (f64, f64) {
    ((b.0 + b.2) as f64 / 2.0, (b.1 + b.3) as f64 / 2.0)
}

pub fn shape_tag(shape: &Value) -> Option<String> {
    for f in TAG_FIELDS {
        if let Some(v) = shape.get(f).and_then(|v| v.as_str()) {
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

pub fn is_static_label(shape: &Value) -> bool {
    let content = match shape.get("content").and_then(|v| v.as_str()) {
        Some(c) if !c.is_empty() => c,
        _ => return false,
    };
    if shape_tag(shape).is_some() {
        return false;
    }
    !is_placeholder_only(content)
}

#[derive(Debug, Clone)]
pub struct TagBinding {
    pub page: String,
    pub tag: String,
    pub shape_name: String,
    pub layer: Option<i64>,
    pub x: Option<i64>,
    pub y: Option<i64>,
    pub nearest_label: String,
    pub nearest_distance: Option<f64>,
    pub field: String,
}

impl TagBinding {
    pub fn base_tag(&self) -> &str {
        self.tag.split('.').next().unwrap_or("")
    }
}

#[derive(Debug, Clone, Default)]
pub struct PageExtract {
    pub page: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub template: String,
    pub bindings: Vec<TagBinding>,
    pub labels: Vec<String>,
}

/// 从一个 Document 抽出位号绑定台账。
pub fn extract_page(doc: &Document, page: &str, label_radius: Option<f64>) -> PageExtract {
    let all = all_shapes(doc);
    let mut labels: Vec<(String, (i64, i64, i64, i64))> = Vec::new();
    let mut tagged: Vec<(String, &Value, Option<(i64, i64, i64, i64)>)> = Vec::new();
    for shape in &all {
        let box_ = bbox(shape);
        if let Some(tag) = shape_tag(shape) {
            tagged.push((tag, shape, box_));
        } else if let Some(b) = box_ {
            if is_static_label(shape) {
                if let Some(c) = shape.get("content").and_then(|v| v.as_str()) {
                    labels.push((c.to_string(), b));
                }
            }
        }
    }
    let pi = doc.page_info();
    let mut result = PageExtract {
        page: page.to_string(),
        width: pi.and_then(|p| p.get("docWidth")).and_then(|v| v.as_i64()),
        height: pi.and_then(|p| p.get("docHeight")).and_then(|v| v.as_i64()),
        template: pi
            .and_then(|p| p.get("strTemplateName"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        bindings: Vec::new(),
        labels: labels.iter().map(|(t, _)| t.clone()).collect(),
    };
    for (tag, shape, b) in tagged {
        let mut nearest = String::new();
        let mut distance: Option<f64> = None;
        if let Some(b) = b {
            let (cx, cy) = center(b);
            for (text, lb) in &labels {
                let (lx, ly) = center(*lb);
                let d = ((cx - lx).powi(2) + (cy - ly).powi(2)).sqrt();
                if distance.map_or(true, |best| d < best) {
                    nearest = text.clone();
                    distance = Some(d);
                }
            }
            if let (Some(radius), Some(d)) = (label_radius, distance) {
                if d > radius {
                    nearest = String::new();
                    distance = None;
                }
            }
        }
        let field = tag.splitn(2, '.').nth(1).unwrap_or("").to_string();
        result.bindings.push(TagBinding {
            page: page.to_string(),
            tag: tag.clone(),
            shape_name: shape
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            layer: shape.get("layer").and_then(|v| v.as_i64()),
            x: b.map(|v| v.0),
            y: b.map(|v| v.1),
            nearest_label: nearest,
            nearest_distance: distance.map(|d| (d * 10.0).round() / 10.0),
            field,
        });
    }
    result
}

/// `Tag` 流里登记的全部位号（含 `tag` 与 `ani` 两组）。
pub fn referenced_tags(doc: &Document) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(node: &Value, out: &mut Vec<String>) {
        match node {
            Value::Str(s) => out.push(s.clone()),
            Value::Container { items, .. } => {
                for (_, v) in items {
                    walk(v, out);
                }
            }
            _ => {}
        }
    }
    if let Some(t) = doc.tags() {
        walk(t, &mut out);
    }
    out
}