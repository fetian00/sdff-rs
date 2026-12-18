//! L3 语义化编辑层（`edit.py` 的 Rust 移植）：对 Document 的 in-memory 修改 +
//! 操作历史栈（undo/redo）+ 事务（begin/commit/rollback），保存默认写
//! `.ai_draft` 副本，绝不覆盖原文件。
//!
//! 图元地址用「路径」表示：从 `Shape.lstShape` 起每层子容器索引组成的 `Vec<usize>`，
//! 例如 `[0]` 是第一个顶层图元，`[3, 0]` 是第 4 个图元（Group）的第 1 个子图元。

use std::collections::HashMap;

use crate::container::{write_with, Document, Result, SdffError, Value};
use crate::shapes::TAG_FIELDS;

#[derive(Debug, Clone)]
struct Change {
    path: Vec<usize>,
    field: String,
    old: Option<Value>,
    new: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct ValidateInfo {
    pub shape_count: usize,
    pub tag_bindings: usize,
    pub unique_tags: usize,
    pub duplicates: Vec<(String, usize)>,
}

pub struct EditSession {
    pub doc: Document,
    undo: Vec<Vec<Change>>,
    redo: Vec<Vec<Change>>,
    current: Option<Vec<Change>>,
}

fn resolve<'a>(doc: &'a Document, path: &[usize]) -> Option<&'a Value> {
    let root = doc.get_stream("Shape")?.get("lstShape")?;
    let mut cur: &Value = &root.items()?.get(*path.first()?)?.1;
    for &idx in &path[1..] {
        let mut next: Option<&Value> = None;
        for key in ["shapes", "lstShape"] {
            if let Some(items) = cur.get(key).and_then(|v| v.items()) {
                if let Some((_, v)) = items.get(idx) {
                    next = Some(v);
                    break;
                }
            }
        }
        cur = next?;
    }
    Some(cur)
}

fn descend_mut<'a>(node: &'a mut Value, rest: &[usize]) -> Option<&'a mut Value> {
    if rest.is_empty() {
        return Some(node);
    }
    let idx = rest[0];
    // 先只读判断走 shapes 还是 lstShape（不可变借用结束于块尾）
    let use_shapes = node
        .get("shapes")
        .and_then(|v| v.items())
        .map_or(false, |items| idx < items.len());
    let key = if use_shapes { "shapes" } else { "lstShape" };
    let Value::Container { items, .. } = node else {
        return None;
    };
    let (_, Value::Container { items: sub, .. }) = items.iter_mut().find(|(k, _)| k == key)? else {
        return None;
    };
    let (_, child) = sub.get_mut(idx)?;
    descend_mut(child, &rest[1..])
}

fn resolve_mut<'a>(doc: &'a mut Document, path: &[usize]) -> Option<&'a mut Value> {
    let first = *path.first()?;
    let lst = doc
        .get_stream_mut("Shape")?
        .get_mut("lstShape")?
        .items_mut()?;
    if first >= lst.len() {
        return None;
    }
    descend_mut(&mut lst[first].1, &path[1..])
}

/// 收集所有图元路径（DFS，先自身再子图元）
pub fn shape_paths(doc: &Document) -> Vec<Vec<usize>> {
    fn walk(node: &Value, path: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if node.get("clsid").is_some() && node.get("id").is_some() {
            out.push(path.clone());
        }
        for key in ["shapes", "lstShape"] {
            if let Some(items) = node.get(key).and_then(|v| v.items()) {
                for (i, (_, v)) in items.iter().enumerate() {
                    path.push(i);
                    walk(v, path, out);
                    path.pop();
                }
            }
        }
    }
    let mut out = Vec::new();
    if let Some(items) = doc
        .get_stream("Shape")
        .and_then(|s| s.get("lstShape"))
        .and_then(|v| v.items())
    {
        for (i, (_, v)) in items.iter().enumerate() {
            let mut p = vec![i];
            walk(v, &mut p, &mut out);
        }
    }
    out
}

impl EditSession {
    pub fn new(doc: Document) -> Self {
        Self {
            doc,
            undo: Vec::new(),
            redo: Vec::new(),
            current: None,
        }
    }

    // ============== 事务 ==============
    pub fn begin(&mut self) -> Result<()> {
        if self.current.is_some() {
            return Err(SdffError("nested begin() — commit or rollback first".into()));
        }
        self.current = Some(Vec::new());
        Ok(())
    }

    pub fn commit(&mut self) -> Result<()> {
        match self.current.take() {
            None => Err(SdffError("commit() without begin()".into())),
            Some(op) => {
                if !op.is_empty() {
                    self.undo.push(op);
                    self.redo.clear();
                }
                Ok(())
            }
        }
    }

    pub fn rollback(&mut self) {
        if let Some(op) = self.current.take() {
            for c in op.into_iter().rev() {
                apply(&mut self.doc, &c.path, &c.field, c.old);
            }
        }
    }

    fn set(&mut self, path: &[usize], field: &str, new: Option<Value>) {
        let old = resolve(&self.doc, path).and_then(|s| s.get(field)).cloned();
        let change = Change {
            path: path.to_vec(),
            field: field.to_string(),
            old,
            new: new.clone(),
        };
        match &mut self.current {
            Some(op) => op.push(change),
            None => {
                self.undo.push(vec![change]);
                self.redo.clear();
            }
        }
        apply(&mut self.doc, path, field, new);
    }

    // ============== 通用字段 API ==============
    pub fn set_field(&mut self, path: &[usize], field: &str, value: Value) {
        self.set(path, field, Some(value));
    }

    pub fn remove_field(&mut self, path: &[usize], field: &str) {
        if resolve(&self.doc, path).map_or(false, |s| s.has(field)) {
            self.set(path, field, None);
        }
    }

    // ============== 位号 API ==============
    pub fn bind_tag(&mut self, path: &[usize], tag: &str, field: &str, which: &str) {
        let full = if tag.contains('.') {
            tag.to_string()
        } else if !field.is_empty() {
            format!("{tag}.{field}")
        } else {
            tag.to_string()
        };
        self.set(path, which, Some(Value::Str(full)));
    }

    pub fn unbind_tag(&mut self, path: &[usize], which: &str) {
        if resolve(&self.doc, path).map_or(false, |s| s.has(which)) {
            self.set(path, which, None);
        }
    }

    /// 列出当前所有位号绑定：(图元路径, 字段名, 位号值)
    pub fn list_bindings(&self) -> Vec<(Vec<usize>, String, String)> {
        let mut out = Vec::new();
        for p in shape_paths(&self.doc) {
            if let Some(s) = resolve(&self.doc, &p) {
                for f in TAG_FIELDS {
                    if let Some(v) = s.get(f).and_then(|v| v.as_str()) {
                        if !v.is_empty() {
                            out.push((p.clone(), f.to_string(), v.to_string()));
                        }
                    }
                }
            }
        }
        out
    }

    // ============== 几何 API ==============
    pub fn move_shape(&mut self, path: &[usize], dx: i64, dy: i64) -> Result<()> {
        self.begin()?;
        // 字段集合在修改前快照，避免边改边算
        let (has, raw_has) = {
            let s = resolve(&self.doc, path).ok_or_else(|| SdffError("shape not found".into()))?;
            let mut hs = Vec::new();
            for f in ["left", "right", "startX", "endX", "top", "bottom", "startY", "endY"] {
                if let Some(v) = s.get(f).filter(|v| v.is_number()) {
                    hs.push((f.to_string(), v.clone()));
                }
            }
            let mut rhs = Vec::new();
            if let Some(raw) = s.get("rawData") {
                if raw.items().is_some() {
                    for f in ["rectLeft", "rectRight", "rectTop", "rectBottom"] {
                        if let Some(v) = raw.get(f).filter(|v| v.is_number()) {
                            rhs.push((f.to_string(), v.clone()));
                        }
                    }
                }
            }
            (hs, rhs)
        };
        for (f, v) in has {
            let delta = match f.as_str() {
                "left" | "right" | "startX" | "endX" => dx,
                _ => dy,
            };
            let nv = match v {
                Value::Int(i) => Value::Int(i.saturating_add(delta as i32)),
                Value::Double(d) => Value::Double(d + delta as f64),
                Value::Byte(b) => Value::Int(b as i32 + delta as i32),
                other => other,
            };
            self.set(path, &f, Some(nv));
        }
        for (f, v) in raw_has {
            let delta = match f.as_str() {
                "rectLeft" | "rectRight" => dx,
                _ => dy,
            };
            let nv = match v {
                Value::Int(i) => Value::Int(i.saturating_add(delta as i32)),
                Value::Double(d) => Value::Double(d + delta as f64),
                other => other,
            };
            // rawData 子字段：直接改（不入 undo 路径——与 Python 一致也记录了 raw dict）
            if let Some(s) = resolve_mut(&mut self.doc, path) {
                if let Some(raw) = s.get_mut("rawData") {
                    raw.set(&f, nv);
                }
            }
        }
        self.commit()
    }

    pub fn resize_shape(&mut self, path: &[usize], w: i64, h: i64) -> Result<()> {
        self.begin()?;
        let (left, top) = {
            let s = resolve(&self.doc, path).ok_or_else(|| SdffError("shape not found".into()))?;
            (
                s.get("left").and_then(|v| v.as_i64()).filter(|_| s.has("right")),
                s.get("top").and_then(|v| v.as_i64()).filter(|_| s.has("bottom")),
            )
        };
        if let Some(l) = left {
            self.set(path, "right", Some(Value::Int((l + w) as i32)));
        }
        if let Some(t) = top {
            self.set(path, "bottom", Some(Value::Int((t + h) as i32)));
        }
        self.commit()
    }

    // ============== 批量 ==============
    /// 整文档级批量 OldTag→NewTag 子串替换，返回被改字段数
    pub fn replace_tags(&mut self, mapping: &HashMap<String, String>) -> Result<usize> {
        self.replace_tags_in_fields(mapping, &TAG_FIELDS)
    }

    pub fn replace_tags_in_fields(
        &mut self,
        mapping: &HashMap<String, String>,
        fields: &[&str],
    ) -> Result<usize> {
        if mapping.is_empty() {
            return Ok(0);
        }
        self.begin()?;
        let mut count = 0usize;
        let paths = shape_paths(&self.doc);
        for p in paths {
            for f in fields {
                let cur = resolve(&self.doc, &p)
                    .and_then(|s| s.get(f))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                if let Some(v) = cur {
                    if v.is_empty() {
                        continue;
                    }
                    let mut new_v = v.clone();
                    for (old, new) in mapping {
                        if !old.is_empty() && new_v.contains(old.as_str()) {
                            new_v = new_v.replace(old.as_str(), new);
                        }
                    }
                    if new_v != v {
                        self.set(&p, f, Some(Value::Str(new_v)));
                        count += 1;
                    }
                }
            }
        }
        self.commit()?;
        Ok(count)
    }

    // ============== 校验 ==============
    pub fn validate(&self) -> ValidateInfo {
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut shape_count = 0usize;
        for p in shape_paths(&self.doc) {
            shape_count += 1;
            if let Some(s) = resolve(&self.doc, &p) {
                for f in TAG_FIELDS {
                    if let Some(t) = s.get(f).and_then(|v| v.as_str()) {
                        if !t.is_empty() {
                            *counts.entry(t.to_string()).or_default() += 1;
                        }
                    }
                }
            }
        }
        // 去重：同一图元两个字段同 tag 只算一次绑定（对齐 Python shape_tag 口径）
        let mut tag_per_shape: HashMap<String, usize> = HashMap::new();
        for p in shape_paths(&self.doc) {
            if let Some(s) = resolve(&self.doc, &p) {
                if let Some(t) = crate::shapes::shape_tag(s) {
                    *tag_per_shape.entry(t).or_default() += 1;
                }
            }
        }
        let duplicates: Vec<(String, usize)> = tag_per_shape
            .iter()
            .filter(|(_, &n)| n > 1)
            .map(|(t, &n)| (t.clone(), n))
            .collect();
        ValidateInfo {
            shape_count,
            tag_bindings: tag_per_shape.values().sum(),
            unique_tags: tag_per_shape.len(),
            duplicates,
        }
    }

    // ============== 撤销/重做 ==============
    pub fn undo(&mut self) -> bool {
        if self.current.is_some() {
            self.rollback();
            return true;
        }
        match self.undo.pop() {
            None => false,
            Some(op) => {
                for c in op.iter().rev() {
                    apply(&mut self.doc, &c.path, &c.field, c.old.clone());
                }
                self.redo.push(op);
                true
            }
        }
    }

    pub fn redo(&mut self) -> bool {
        match self.redo.pop() {
            None => false,
            Some(op) => {
                for c in op.iter() {
                    apply(&mut self.doc, &c.path, &c.field, c.new.clone());
                }
                self.undo.push(op);
                true
            }
        }
    }

    pub fn history_depth(&self) -> (usize, usize) {
        (
            self.undo.len() + usize::from(self.current.as_ref().map_or(false, |c| !c.is_empty())),
            self.redo.len(),
        )
    }

    // ============== 保存 ==============
    /// 写到磁盘：默认 as_draft=true 追加 `.ai_draft` 后缀，绝不覆盖原文件。
    /// 返回实际写入路径。
    pub fn save(&self, path: Option<&str>, preserve_header: bool, as_draft: bool) -> Result<String> {
        let target = match path {
            Some(p) => p.to_string(),
            None => self
                .doc
                .path
                .clone()
                .ok_or_else(|| SdffError("EditSession.save: no path".into()))?,
        };
        let target = if as_draft && path.is_none() {
            format!("{target}.ai_draft")
        } else {
            target
        };
        write_with(&self.doc, &target, preserve_header)?;
        Ok(target)
    }
}

fn apply(doc: &mut Document, path: &[usize], field: &str, value: Option<Value>) {
    if let Some(s) = resolve_mut(doc, path) {
        match value {
            Some(v) => s.set(field, v),
            None => {
                s.remove(field);
            }
        }
    }
}