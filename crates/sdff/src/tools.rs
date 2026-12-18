//! 工具级 API：把核心库能力组合成各工具的业务语义。
//!
//! 这里没有 GUI，只有「工具真正做的事」——GUI 层（tkinter / web）只是这些函数的壳。
//! 这证明：只依赖 `sdff` crate 就能实现任意一个现有工具。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::container::{load, write, Document, Result, SdffError, Value};
use crate::font::{apply_fonts, FontOptions, FontStats};
use crate::shapes::iter_shapes;

// ============================================================
// 线段修改（`线段修改/src/线段修改工具.pyw`）
// ============================================================

/// (edgeColor, edgeWidth) → 线段条数
pub type LineStyleKey = (i64, i64);
/// 改后值：(新颜色, 新宽度)；None 表示保持原值
pub type LineMappingValue = (Option<i64>, Option<i64>);

#[derive(Debug, Clone, Default)]
pub struct LineStats {
    pub lines: usize,
    pub color_changed: usize,
    pub width_changed: usize,
}

/// 统计文档里 Line 图元的 (edgeColor, edgeWidth) 组合
pub fn line_styles(doc: &Document) -> BTreeMap<LineStyleKey, usize> {
    let mut styles: BTreeMap<LineStyleKey, usize> = BTreeMap::new();
    for top in doc.shapes_refs() {
        let mut shapes = Vec::new();
        iter_shapes(top, &mut shapes);
        for shape in shapes {
            let Some(name) = shape.get("name").and_then(|v| v.as_str()) else { continue };
            if !name.starts_with("Line") {
                continue;
            }
            let c = shape.get("edgeColor").and_then(|v| v.as_i64()).unwrap_or(0);
            let w = shape.get("edgeWidth").and_then(|v| v.as_i64()).unwrap_or(1);
            *styles.entry((c, w)).or_default() += 1;
        }
    }
    styles
}

/// 按「原始颜色+宽度」映射，就地修改 Line 图元的 edgeColor / edgeWidth
pub fn apply_line_mapping(
    doc: &mut Document,
    mapping: &BTreeMap<LineStyleKey, LineMappingValue>,
) -> LineStats {
    let mut stats = LineStats::default();
    crate::shapes::for_each_doc_shape_mut(doc, |shape| {
        let Some(name) = shape.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()) else {
            return;
        };
        if !name.starts_with("Line") {
            return;
        }
        stats.lines += 1;
        let c = shape.get("edgeColor").and_then(|v| v.as_i64()).unwrap_or(0);
        let w = shape.get("edgeWidth").and_then(|v| v.as_i64()).unwrap_or(1);
        let Some((new_color, new_width)) = mapping.get(&(c, w)) else {
            return;
        };
        if let Some(nc) = new_color {
            if shape.get("edgeColor").and_then(|v| v.as_i64()) != Some(*nc) {
                shape.set("edgeColor", Value::Int(*nc as i32));
                stats.color_changed += 1;
            }
        }
        if let Some(nw) = new_width {
            if shape.get("edgeWidth").and_then(|v| v.as_i64()) != Some(*nw) {
                shape.set("edgeWidth", Value::Int(*nw as i32));
                stats.width_changed += 1;
            }
        }
    });
    stats
}

// ============================================================
// 快速解析 · 项目文件夹提取（`快速解析` 的唯一核心业务）
// ============================================================

pub const DEFAULT_TARGET_FOLDERS: [&str; 3] = ["BGTemplate", "POPPIC", "PIC"];

#[derive(Debug, Clone)]
pub struct OaNode {
    pub project: String,
    pub oa: String,
    pub hmi_dir: PathBuf,
    pub oa_dir: PathBuf,
    pub found: Vec<(String, PathBuf)>,
}

fn is_oa_name(name: &str) -> bool {
    // ^OA\d*$  (忽略大小写)
    let up = name.to_ascii_uppercase();
    up.starts_with("OA") && up[2..].chars().all(|c| c.is_ascii_digit())
}

/// 在项目根目录下递归查找所有 HMI/OA* 节点（不进入 HMI 内部继续递归）
pub fn find_oa_nodes(project_root: &Path, target_folders: &[&str]) -> Result<Vec<OaNode>> {
    if !project_root.is_dir() {
        return Err(SdffError(format!("项目目录不存在：{}", project_root.display())));
    }
    let wanted: Vec<String> = target_folders.iter().map(|s| s.to_ascii_uppercase()).collect();
    let mut nodes = Vec::new();
    let mut stack = vec![project_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut children: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        children.sort();
        for child in children {
            if !child.is_dir() {
                continue;
            }
            let fname = child.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if fname.eq_ignore_ascii_case("hmi") {
                // 找 HMI 下的 OA*
                if let Ok(oa_rd) = std::fs::read_dir(&child) {
                    let mut oa_dirs: Vec<PathBuf> =
                        oa_rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
                    oa_dirs.sort();
                    for oa_dir in oa_dirs {
                        let oa_name = oa_dir.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
                        if !is_oa_name(&oa_name) {
                            continue;
                        }
                        let mut found = Vec::new();
                        if let Ok(sub_rd) = std::fs::read_dir(&oa_dir) {
                            let mut subs: Vec<PathBuf> =
                                sub_rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.is_dir()).collect();
                            subs.sort();
                            for sub in subs {
                                let sub_name = sub.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
                                if wanted.contains(&sub_name.to_ascii_uppercase()) {
                                    found.push((sub_name, sub));
                                }
                            }
                        }
                        nodes.push(OaNode {
                            project: project_root
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("")
                                .to_string(),
                            oa: oa_name,
                            hmi_dir: child.clone(),
                            oa_dir: oa_dir.clone(),
                            found,
                        });
                    }
                }
            } else {
                stack.push(child);
            }
        }
    }
    nodes.sort_by(|a, b| a.oa_dir.cmp(&b.oa_dir));
    Ok(nodes)
}

fn copy_dir_merge(src: &Path, dst: &Path) -> Result<usize> {
    let mut count = 0usize;
    std::fs::create_dir_all(dst).map_err(|e| SdffError(format!("{}: {e}", dst.display())))?;
    for entry in std::fs::read_dir(src).map_err(|e| SdffError(format!("{}: {e}", src.display())))? {
        let entry = entry.map_err(|e| SdffError(e.to_string()))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            count += copy_dir_merge(&from, &to)?;
        } else {
            std::fs::copy(&from, &to).map_err(|e| SdffError(format!("{}: {e}", to.display())))?;
            count += 1;
        }
    }
    Ok(count)
}

#[derive(Debug, Clone, Default)]
pub struct ExtractStats {
    pub projects: usize,
    pub oa_nodes: usize,
    pub folders: usize,
    pub skipped_missing: usize,
    pub errors: usize,
    pub files: usize,
}

/// 批量提取：输出结构 `<输出目录>/<项目名>/<OA编号>/<子文件夹名>/`
pub fn extract_project_folders(
    roots: &[PathBuf],
    output_dir: &Path,
    target_folders: &[&str],
    dry_run: bool,
) -> (Vec<(PathBuf, PathBuf)>, ExtractStats) {
    let _ = std::fs::create_dir_all(output_dir);
    let mut copied = Vec::new();
    let mut stats = ExtractStats::default();
    let mut used: BTreeMap<String, usize> = BTreeMap::new();
    for root in roots {
        let nodes = match find_oa_nodes(root, target_folders) {
            Ok(n) => n,
            Err(_) => {
                stats.errors += 1;
                continue;
            }
        };
        if nodes.is_empty() {
            continue;
        }
        stats.projects += 1;
        let base = root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("project")
            .to_string();
        let counter = used.entry(base.clone()).or_insert(0);
        *counter += 1;
        let proj_tag = if *counter > 1 {
            format!("{base}-{counter}")
        } else {
            base
        };
        for node in &nodes {
            stats.oa_nodes += 1;
            for target in target_folders {
                let Some((_, src)) = node
                    .found
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(target))
                else {
                    stats.skipped_missing += 1;
                    continue;
                };
                let dst = output_dir.join(&proj_tag).join(&node.oa).join(target);
                copied.push((src.clone(), dst.clone()));
                if dry_run {
                    continue;
                }
                match copy_dir_merge(src, &dst) {
                    Ok(n) => {
                        stats.folders += 1;
                        stats.files += n;
                    }
                    Err(_) => stats.errors += 1,
                }
            }
        }
    }
    (copied, stats)
}

// ============================================================
// 组合流水线：模拟「3IN1 位号线段字体」这类多工具串联
// ============================================================

#[derive(Debug, Clone, Default)]
pub struct PipelineResult {
    pub lines: LineStats,
    pub fonts: FontStats,
}

/// 在一个内存文档上同时执行：线段改色/改宽 + 字体批量修改。
/// （写盘由调用方决定，可在写前继续做位号规范化等任意操作。）
pub fn apply_line_and_font(
    doc: &mut Document,
    line_mapping: &BTreeMap<LineStyleKey, LineMappingValue>,
    font: Option<&FontOptions>,
) -> Result<PipelineResult> {
    let lines = apply_line_mapping(doc, line_mapping);
    let fonts = match font {
        Some(opts) if opts.face.is_some() || opts.size.is_some() || opts.bold.is_some() => {
            apply_fonts(doc, opts)?
        }
        _ => FontStats::default(),
    };
    Ok(PipelineResult { lines, fonts })
}

/// 读取文件 mtime（忽略错误）
pub fn mtime(path: &Path) -> Option<u64> {
    let meta = std::fs::metadata(path).ok()?;
    let t = meta.modified().ok()?;
    let d = t.duration_since(UNIX_EPOCH).ok()?;
    Some(d.as_secs())
}

/// 便捷函数：读文件 → 改线段映射 → 写副本
pub fn modify_lines_file(
    source: &Path,
    target: &Path,
    mapping: &BTreeMap<LineStyleKey, LineMappingValue>,
) -> Result<LineStats> {
    let mut doc = load(source)?;
    let stats = apply_line_mapping(&mut doc, mapping);
    if stats.color_changed + stats.width_changed > 0 {
        write(&doc, &target.to_string_lossy())?;
    }
    Ok(stats)
}