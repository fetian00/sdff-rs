//! 模板统一处理操作（`模板处理/src/sdff/template_ops.py` 的 Rust 移植）：
//! 颜色字段批量修改、去 3D 化（backColor/foreColor=白）、删除渐变字段、写副本 + 写后校验。

use std::collections::HashMap;
use std::path::Path;

use crate::container::{load, write, Document, Result, SdffError, Value};
use crate::embedded;
use crate::render::{colorref, hex_to_colorref};
use crate::shapes::for_each_doc_shape_mut;

/// 工具只处理这四个颜色字段
pub const COLOR_FIELDS: [&str; 4] = ["backColor", "edgeColor", "foreColor", "fontColor"];
pub const GRADIENT_FIELDS: [&str; 3] = ["lstFill", "FillType", "FillDirect"];

pub fn default_colors() -> Vec<(&'static str, &'static str)> {
    vec![
        ("backColor", "#ffffff"),
        ("edgeColor", "#000000"),
        ("foreColor", "#808080"),
        ("fontColor", "#000000"),
    ]
}

/// 去 3D 化：backColor 与 foreColor 都设为白色，消除 VF 立体渐变
pub fn flatten_3d(colors: &mut HashMap<String, String>) {
    colors.insert("backColor".into(), "#ffffff".into());
    colors.insert("foreColor".into(), "#ffffff".into());
}

/// 按字段批量改色：只改已存在的字段，不新增缺失字段。返回 [(字段, 改动图元数)]
pub fn apply_color_fields(
    doc: &mut Document,
    colors: &[(String, String)],
) -> Result<Vec<(String, usize)>> {
    let mut converted: Vec<(String, i32, usize)> = Vec::new();
    for (field, hex) in colors {
        if !COLOR_FIELDS.contains(&field.as_str()) {
            return Err(SdffError(format!("不支持的颜色字段：{field}")));
        }
        let v = hex_to_colorref(hex)
            .ok_or_else(|| SdffError(format!("颜色格式须为 #RRGGBB：{hex}")))?;
        converted.push((field.clone(), v as i32, 0));
    }
    for_each_doc_shape_mut(doc, |shape| {
        for c in converted.iter_mut() {
            if let Some(slot) = shape.get_mut(&c.0) {
                *slot = Value::Int(c.1);
                c.2 += 1;
            }
        }
    });
    Ok(converted.into_iter().map(|(f, _, n)| (f, n)).collect())
}

/// 删除渐变字段；返回 [(字段, 删除数)]
pub fn remove_gradient_fields(doc: &mut Document, include_control: bool) -> Vec<(String, usize)> {
    let fields: &[&str] = if include_control {
        &GRADIENT_FIELDS
    } else {
        &GRADIENT_FIELDS[..1]
    };
    let mut counts: Vec<(String, usize)> = fields.iter().map(|f| (f.to_string(), 0)).collect();
    for_each_doc_shape_mut(doc, |shape| {
        for (f, n) in counts.iter_mut() {
            if shape.remove(f).is_some() {
                *n += 1;
            }
        }
    });
    counts
}

/// 统计每个颜色/样式字段的取值分布（降序）
pub fn color_field_stats(doc: &Document) -> Vec<(String, usize, Vec<(String, usize)>)> {
    let all = crate::shapes::all_shapes(doc);
    let fields: Vec<&str> = COLOR_FIELDS
        .iter()
        .copied()
        .chain(["transparentStyle", "fillPercent"].iter().copied())
        .collect();
    let mut out = Vec::new();
    for field in fields {
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut total = 0usize;
        for shape in &all {
            let Some(v) = shape.get(field) else { continue };
            total += 1;
            let key = if COLOR_FIELDS.contains(&field) && v.is_number() {
                colorref(Some(v)).unwrap_or_else(|| format!("0x{:08x}", v.as_i64().unwrap_or(0) as u32))
            } else {
                match v {
                    Value::Int(i) => i.to_string(),
                    Value::Double(d) => format!("{d}"),
                    Value::Str(s) => s.clone(),
                    _ => format!("{v:?}"),
                }
            };
            *counts.entry(key).or_default() += 1;
        }
        if total > 0 {
            let mut values: Vec<(String, usize)> = counts.into_iter().collect();
            values.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            out.push((field.to_string(), total, values));
        }
    }
    out
}

pub fn unique_output_path(output_dir: &Path, source: &Path) -> std::path::PathBuf {
    let _ = std::fs::create_dir_all(output_dir);
    let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or("out");
    let ext = source.extension().and_then(|s| s.to_str()).unwrap_or("");
    let suffix = if ext.is_empty() {
        String::new()
    } else {
        format!(".{ext}")
    };
    let mut candidate = output_dir.join(format!("{stem}_processed{suffix}"));
    let mut index = 2;
    while candidate.exists() {
        candidate = output_dir.join(format!("{stem}_processed_{index}{suffix}"));
        index += 1;
    }
    candidate
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RasterAction {
    Keep,
    Remove,
    Replace,
    Recolor,
    Render,
}

impl RasterAction {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "keep" => Ok(Self::Keep),
            "remove" => Ok(Self::Remove),
            "replace" => Ok(Self::Replace),
            "recolor" => Ok(Self::Recolor),
            "render" => Ok(Self::Render),
            other => Err(SdffError(format!(
                "未知的光栅操作：{other}（支持 keep/recolor/remove/replace/render）"
            ))),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProcessResult {
    pub target: String,
    pub counts: Vec<(String, usize)>,
    pub raster_touched: usize,
}

/// 修改 SDFF 模板并另存新副本 + 写后校验（图元数一致、光栅状态符合操作）。
pub fn process_template(
    source: &Path,
    output_dir: &Path,
    colors: &[(String, String)],
    raster_action: RasterAction,
    raster_image: Option<&Path>,
) -> Result<ProcessResult> {
    process_template_ex(source, output_dir, colors, raster_action, raster_image, 200.0)
}

/// 带光栅拍平阈值（recolor 用，默认 200）的完整版
pub fn process_template_ex(
    source: &Path,
    output_dir: &Path,
    colors: &[(String, String)],
    raster_action: RasterAction,
    raster_image: Option<&Path>,
    thumb_threshold: f64,
) -> Result<ProcessResult> {
    let head: Vec<u8> = std::fs::read(source)
        .map_err(|e| SdffError(format!("{}: {e}", source.display())))?
        .into_iter()
        .take(8)
        .collect();
    if head.len() < 4 || &head[..4] != b"SDFF" {
        if head.len() >= 4 && head[..4] == crate::ole2::OLE2_MAGIC[..4] {
            return Err(SdffError(
                "OLE2 模板目前只支持解析；安全修改需要 OLE2 写回器，未对原文件做改动。".into(),
            ));
        }
        return Err(SdffError(format!("不支持的模板格式：{}", source.display())));
    }
    let mut doc = load(source)?;
    let counts = apply_color_fields(&mut doc, colors)?;
    let had_raster = !embedded::iter_bitmaps(&doc).is_empty();
    let mut raster_touched = 0usize;
    match raster_action {
        RasterAction::Keep => {}
        RasterAction::Remove => {
            raster_touched = embedded::remove_bitmaps(&mut doc);
        }
        RasterAction::Replace => {
            let img = raster_image.ok_or_else(|| SdffError("替换光栅需要提供 .bmp 图片路径".into()))?;
            let bmp = std::fs::read(img).map_err(|e| SdffError(format!("{}: {e}", img.display())))?;
            if bmp.len() < 2 || &bmp[..2] != b"BM" {
                return Err(SdffError("替换光栅仅支持标准 BMP 文件（Rust 版不带 Pillow 图像转换）".into()));
            }
            for b in embedded::iter_bitmaps(&doc) {
                embedded::set_bitmap(&mut doc, &b.stream, &b.path, &bmp)?;
                raster_touched += 1;
                break;
            }
        }
        RasterAction::Recolor | RasterAction::Render => {
            // Rust 版无头环境无 Chrome/Pillow：render 与 Python 不可用时一致，降级为像素级拍平
            let bitmaps = embedded::iter_bitmaps(&doc);
            if let Some(b) = bitmaps.first() {
                let old = embedded::bitmap_bytes(&b.array).to_vec();
                let (flat, _n) = embedded::recolor_3d_to_flat(&old, thumb_threshold);
                embedded::set_bitmap(&mut doc, &b.stream, &b.path, &flat)?;
                raster_touched += 1;
            }
        }
    }
    let target = unique_output_path(output_dir, source);
    let target_str = target.to_string_lossy().to_string();
    write(&doc, &target_str)?;

    // 写后校验
    let check = load(&target)?;
    if crate::shapes::all_shapes(&check).len() != crate::shapes::all_shapes(&doc).len() {
        let _ = std::fs::remove_file(&target);
        return Err(SdffError("写后校验失败：图元数量不一致，输出副本已清理。".into()));
    }
    let has_raster = !embedded::iter_bitmaps(&check).is_empty();
    let raster_ok = match raster_action {
        RasterAction::Remove => !has_raster,
        RasterAction::Replace | RasterAction::Recolor | RasterAction::Render => has_raster,
        RasterAction::Keep => has_raster == had_raster,
    };
    if !raster_ok {
        let _ = std::fs::remove_file(&target);
        return Err(SdffError("写后校验失败：内嵌光栅状态与操作不符，输出副本已清理。".into()));
    }
    Ok(ProcessResult {
        target: target_str,
        counts,
        raster_touched,
    })
}