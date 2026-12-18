//! sdff-cli — 基于 sdff / sdfx 核心库的命令行工具集。
//!
//! 设计原则：CLI 只负责「解析参数 + 调核心库 + 打印/落盘」，所有业务语义都在
//! `sdff` crate 里（见 `sdff::tools` / `sdff::template` / `sdff::font` / `sdff::edit`）。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use sdff::container::{load, loads, Document, Value};
use sdff::font::{process_file, FontOptions};
use sdff::render::{hex_to_colorref, to_svg, RenderOptions};
use sdff::shapes::{all_shapes, extract_page, shape_tag};
use sdff::template::{default_colors, flatten_3d, process_template_ex, remove_gradient_fields, RasterAction, COLOR_FIELDS};
use sdff::tools::{apply_line_mapping, extract_project_folders, line_styles, LineMappingValue};

const HELP: &str = r#"sdff-cli — SUPCON DCS 工具集（Rust 核心库 CLI）

用法: sdff-cli <命令> [参数...]

命令:
  info <file...>                       页面/模板摘要（格式、流、图元数、位号数）
  render <file> [-o out.svg]           渲染 SVG（--template tpl --ref-dir 模板目录 --no-datalink）
  xml <file> [-o out.xml]              sdfx：复刻原厂 SDFF2XMLD.exe 的 XML 导出
  json <file> [-o out.json]            sdfx：带类型信息的 JSON 导出
  tags <file...> [--json]              位号绑定台账（位号规范/3IN1 的输入）
  lines <file...> -o <outdir> [--set "COLOR:W=NEWCOLOR:NEWW" ...] [--dry-run]
                                       线段修改：按 (edgeColor, edgeWidth) 批量映射
  font <file...> -o <outdir> [--face 字体] [--size N] [--bold|--regular]
                                       字体修改：只重写 Shape 流负载（无损）
  template color <tpl> --out <dir> [--colors "backColor=#ffffff,edgeColor=#000000"]
                  [--flatten-3d] [--remove-gradient] [--raster keep|recolor|remove|replace|render --raster-image file.bmp] [--threshold 200]
                                       模板处理：批量改色 / 去 3D 化 / 删渐变 / 光栅拍平 / 写副本校验
  extract <root...> -o <outdir> [--folders BGTemplate,POPPIC,PIC] [--dry-run]
                                       快速解析：提取项目里 HMI/OA*/ 下的组态子文件夹
  3in1 <file...> -o <outdir> [--face 字体] [--size N] [--bold] [--set "C:W=NC:NW"]
                                       3IN1 组合：同一文档上串联 线段修改 + 字体修改
  norm <file|dir> -o <outdir> [--prefix 站号] [--prefix-sep hyphen|underscore|none]
                  [--number-sep hyphen|underscore|none] [--json]
                                       位号规范：规范化面板显示槽/数据槽并重写 Tag 流（写副本）
  norm <file> --scan [--json]          位号规范：只读扫描面板槽位状态
  swaptpl list <pic> [-v]              换模板：列出模板分布（-v 逐面板）
  swaptpl check <name...> --lib <dir>  换模板：量两个模板是否同形
  swaptpl apply <pic> --dst out --map FROM=TO [--map ...] [--names A,B]
                 [--where tag:模式|pos:x,y|all ...] [--lib dir] [--force] [--dry-run]
  valves spec --pic X --prefix 1113_ --out valve_spec.json
  valves apply --spec valve_spec.json [--dst out.pic] [--dry-run]
  bindp spec --pic X --prefix 1113_ --out spec.json   面板绑定：生成待填清单
  bindp apply --spec spec.json [--dst out.pic] [--dry-run]  面板绑定：按清单写槽位
  fixai <src.pic> <dst.pic> [prefix] [--dry-run]    修正 AI 面板显示名并绑 VALUE
  binddio <in.pic> <out.pic> <prefix> [skip=A,B] [label_prefix=XV,HV] [dx=20] [dmin=10] [dmax=50] [dry=1]
  fixpanel scan <pic> --out spec.json | apply --spec spec.json [--dst out] [--dry-run]  补面板（fix_panels）
  avoid <src> <dst> [--limit 12] [--scales 1.0,0.97,0.94] [--no-scale] [--only-bad] [--out-log f]  面板避让
  svg2png <in.svg> <out.png> [--width W] [--height H]  用本机 Chrome/Edge 无头模式把 SVG 转 PNG
  textcolor <src> <dst> --set Name=#RRGGBB [--set ...] [--spec f] [--dry-run]  静态文字颜色
  motor apply <spec> [--dst out] [--dry-run]        机泵替换（swap_motor）
  block scan <pic> [--out f]           状态块识别；block apply <spec> [--dst out] [--dry-run]
  vbar scan <pic> [--out f]            液位柱识别；vbar apply <spec> [--lib dir] [--dst out] [--dry-run]
  panelscale <src> <dst> [--scale-w N] [--scale-h N]  统一面板缩放上限
  delstack <src> <dst> [--extra A,B] [--report f]     删除堆叠乱码文本
  audit <pic>                          布局体检（压字/压线/面板互叠）
  slotdump <pic> [--stats]             面板槽位导出/统计
  deliv <pic> [--expect f] [--strict] [--json out]    交付自检与截图计数对账
  verify <a> <b>                       原图 vs 成品 三重校验
  inventory <pic> | picdump <pic>      顶层清单 / 全量节点 JSON 行
  roundtrip <file> [-o out]            验证 loads→dumps 是否与源文件逐字节一致
  -h | --help                          显示本帮助

说明: 任何会改内容的命令都写入新文件/新目录，绝不覆盖源文件。
"#;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let result = match args[0].as_str() {
        "info" => cmd_info(&args[1..]),
        "render" => cmd_render(&args[1..]),
        "xml" => cmd_xml(&args[1..]),
        "json" => cmd_json(&args[1..]),
        "tags" => cmd_tags(&args[1..]),
        "lines" => cmd_lines(&args[1..]),
        "font" => cmd_font(&args[1..]),
        "template" => cmd_template(&args[1..]),
        "extract" => cmd_extract(&args[1..]),
        "3in1" => cmd_3in1(&args[1..]),
        "norm" => cmd_norm(&args[1..]),
        "swaptpl" => cmd_swaptpl(&args[1..]),
        "valves" => cmd_valves(&args[1..]),
        "bindp" => cmd_bindp(&args[1..]),
        "fixai" => cmd_fixai(&args[1..]),
        "binddio" => cmd_binddio(&args[1..]),
        "fixpanel" => cmd_fixpanel(&args[1..]),
        "avoid" => cmd_avoid(&args[1..]),
        "svg2png" => cmd_svg2png(&args[1..]),
        "textcolor" => cmd_textcolor(&args[1..]),
        "motor" => cmd_motor(&args[1..]),
        "block" => cmd_block(&args[1..]),
        "vbar" => cmd_vbar(&args[1..]),
        "panelscale" => cmd_panelscale(&args[1..]),
        "delstack" => cmd_delstack(&args[1..]),
        "audit" => cmd_audit(&args[1..]),
        "slotdump" => cmd_slotdump(&args[1..]),
        "deliv" => cmd_deliv(&args[1..]),
        "verify" => cmd_verify(&args[1..]),
        "inventory" => cmd_inventory(&args[1..]),
        "picdump" => cmd_picdump(&args[1..]),
        "roundtrip" => cmd_roundtrip(&args[1..]),
        other => Err(format!("未知命令：{other}（用 --help 查看用法）")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("错误：{e}");
            ExitCode::FAILURE
        }
    }
}

fn opt_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}
fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}
fn positionals(args: &[String]) -> Vec<String> {
    let value_opts = ["-o", "--out", "--template", "--ref-dir", "--set", "--face", "--size", "--colors", "--raster", "--raster-image", "--folders", "--prefix", "--prefix-sep", "--number-sep", "--threshold", "--pic", "--dst", "--map", "--names", "--where", "--lib", "--spec", "--scale-w", "--scale-h", "--extra", "--report", "--expect", "--limit", "--scales", "--out-log", "--w-text", "--w-line", "--w-panel", "--w-shift", "--w-scale", "--width", "--height"];
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a.starts_with('-') {
            if value_opts.contains(&a.as_str()) && a != "--flatten-3d" && a != "--remove-gradient" && a != "--dry-run" && a != "--no-datalink" && a != "--bold" && a != "--regular" && a != "--json" && a != "--remove-raster" {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        out.push(a.clone());
        i += 1;
    }
    out
}
fn collect_all_values(args: &[String], name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == name {
            if let Some(v) = args.get(i + 1) {
                out.push(v.clone());
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}
fn collect_files(paths: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        let path = PathBuf::from(p);
        if path.is_dir() {
            let mut stack = vec![path];
            while let Some(d) = stack.pop() {
                if let Ok(rd) = std::fs::read_dir(&d) {
                    for e in rd.flatten() {
                        let c = e.path();
                        if c.is_dir() {
                            stack.push(c);
                        } else {
                            let ext = c.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
                            if ext == "pic" || ext == "template" {
                                out.push(c);
                            }
                        }
                    }
                }
            }
        } else if path.exists() {
            out.push(path);
        }
    }
    out.sort();
    out
}

// ============================ info ============================
fn cmd_info(args: &[String]) -> Result<(), String> {
    for p in positionals(args) {
        let path = PathBuf::from(&p);
        let data = std::fs::read(&path).map_err(|e| format!("{p}: {e}"))?;
        if data.len() < 4 {
            return Err(format!("{p}: 文件太短"));
        }
        if data[..4] == [0xD0, 0xCF, 0x11, 0xE0] {
            let ole = sdff::ole2::load_ole2_template(&path).map_err(|e| e.to_string())?;
            println!("== {p} ==");
            for (k, v) in ole.info() {
                println!("{k}: {v}");
            }
            continue;
        }
        let doc = loads(&data, Some(&p)).map_err(|e| format!("{p}: {e}"))?;
        let shapes = all_shapes(&doc);
        let tags: Vec<String> = shapes.iter().filter_map(|s| shape_tag(s)).collect();
        let kind = if sdff::render::is_template_doc(&doc) { "template" } else { "pic" };
        println!("== {p} ==");
        println!("format: SDFF ({kind})");
        println!("streams: {}", doc.stream_names().join(", "));
        println!("shapes: {}", shapes.len());
        println!("tag_bindings: {}", tags.len());
        if kind == "pic" {
            if let Some(pi) = doc.page_info() {
                let w = pi.get("docWidth").and_then(|v| v.as_i64()).unwrap_or(0);
                let h = pi.get("docHeight").and_then(|v| v.as_i64()).unwrap_or(0);
                let tpl = pi.get("strTemplateName").and_then(|v| v.as_str()).unwrap_or("");
                println!("page: {w}x{h}  template: {tpl}");
            }
        }
    }
    Ok(())
}

// ============================ render ============================
fn load_ref_bank(dir: &Path, out: &mut HashMap<String, Document>) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                load_ref_bank(&p, out);
                continue;
            }
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
            if ext == "template" {
                if let Ok(doc) = load(&p) {
                    if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                        out.insert(name.to_string(), doc);
                    }
                }
            }
        }
    }
}

fn find_template_for(pic: &Path, doc: &Document) -> Option<PathBuf> {
    let name = doc
        .page_info()
        .and_then(|pi| pi.get("strTemplateName"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())?;
    let dir = pic.parent()?;
    let mut candidates = vec![dir.join(&name), dir.join("BGTemplate").join(&name)];
    if let Some(parent) = dir.parent() {
        candidates.push(parent.join("BGTemplate").join(&name));
        candidates.push(parent.join("POPPIC").join(&name));
    }
    candidates.into_iter().find(|c| c.is_file())
}

fn cmd_render(args: &[String]) -> Result<(), String> {
    let files = positionals(args);
    let Some(input) = files.first() else { return Err("用法: sdff-cli render <file> -o out.svg".into()) };
    let path = PathBuf::from(input);
    let doc = load(&path).map_err(|e| e.to_string())?;
    let template = match opt_value(args, "--template") {
        Some(t) => Some(load(PathBuf::from(t)).map_err(|e| e.to_string())?),
        None => find_template_for(&path, &doc).and_then(|t| load(&t).ok()),
    };
    let mut opts = RenderOptions {
        debug_datalink: !has_flag(args, "--no-datalink"),
        ..Default::default()
    };
    if let Some(ref_dir) = opt_value(args, "--ref-dir") {
        load_ref_bank(Path::new(&ref_dir), &mut opts.ref_bank);
    }
    let svg = to_svg(&doc, template.as_ref(), &opts);
    let out = opt_value(args, "-o").or_else(|| opt_value(args, "--out"));
    match out {
        Some(o) => {
            if o.to_ascii_lowercase().ends_with(".png") {
                let (w, h) = render_svg_to_png(&svg, Path::new(&o))?;
                println!("{o}  ({w}x{h}, {} B)", std::fs::metadata(&o).map(|m| m.len()).unwrap_or(0));
            } else {
                std::fs::write(&o, svg).map_err(|e| format!("{o}: {e}"))?;
                println!("{o}  ({} B)", std::fs::metadata(&o).map(|m| m.len()).unwrap_or(0));
            }
        }
        None => println!("{svg}"),
    }
    Ok(())
}

// ============================ xml / json (sdfx) ============================
fn cmd_xml(args: &[String]) -> Result<(), String> {
    let Some(input) = positionals(args).first().cloned() else { return Err("用法: sdff-cli xml <file> [-o out.xml]".into()) };
    let path = PathBuf::from(&input);
    let doc = sdfx::load(&path).map_err(|e| e.to_string())?;
    match opt_value(args, "-o").or_else(|| opt_value(args, "--out")) {
        Some(o) => {
            sdfx::xml_writer::write(&doc, &o, Some(&path.to_string_lossy())).map_err(|e| e.to_string())?;
            println!("{o}");
        }
        None => print!("{}", sdfx::xml_writer::dumps(&doc, Some(&path.to_string_lossy()))),
    }
    Ok(())
}

fn cmd_json(args: &[String]) -> Result<(), String> {
    let Some(input) = positionals(args).first().cloned() else { return Err("用法: sdff-cli json <file> [-o out.json]".into()) };
    let path = PathBuf::from(&input);
    let doc = sdfx::load(&path).map_err(|e| e.to_string())?;
    match opt_value(args, "-o").or_else(|| opt_value(args, "--out")) {
        Some(o) => {
            sdfx::json_writer::write(&doc, &o).map_err(|e| e.to_string())?;
            println!("{o}");
        }
        None => println!("{}", sdfx::json_writer::dumps(&doc)),
    }
    Ok(())
}

// ============================ tags ============================
fn cmd_tags(args: &[String]) -> Result<(), String> {
    let files = collect_files(&positionals(args));
    if files.is_empty() {
        return Err("用法: sdff-cli tags <file...> [--json]".into());
    }
    let json_mode = has_flag(args, "--json");
    let mut all_rows: Vec<serde_rows::Row> = Vec::new();
    for f in &files {
        let doc = load(f).map_err(|e| format!("{}: {e}", f.display()))?;
        let page = f.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        let ex = extract_page(&doc, &page, None);
        for b in ex.bindings {
            all_rows.push(serde_rows::Row {
                page: b.page.clone(),
                tag: b.tag.clone(),
                shape: b.shape_name.clone(),
                field: b.field.clone(),
                nearest: b.nearest_label.clone(),
            });
        }
    }
    if json_mode {
        println!("[");
        for (i, r) in all_rows.iter().enumerate() {
            let comma = if i + 1 < all_rows.len() { "," } else { "" };
            println!(
                "  {{\"page\": \"{}\", \"tag\": \"{}\", \"shape\": \"{}\", \"field\": \"{}\", \"label\": \"{}\"}}{comma}",
                jesc(&r.page), jesc(&r.tag), jesc(&r.shape), jesc(&r.field), jesc(&r.nearest)
            );
        }
        println!("]");
    } else {
        println!("page\ttag\tshape\tfield\tnearest_label");
        for r in &all_rows {
            println!("{}\t{}\t{}\t{}\t{}", r.page, r.tag, r.shape, r.field, r.nearest);
        }
        println!("# total bindings: {}", all_rows.len());
    }
    Ok(())
}

mod serde_rows {
    #[derive(Debug, Clone)]
    pub struct Row {
        pub page: String,
        pub tag: String,
        pub shape: String,
        pub field: String,
        pub nearest: String,
    }
}

fn jesc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

// ============================ lines ============================
fn parse_line_set(spec: &str) -> Result<(sdff::tools::LineStyleKey, LineMappingValue), String> {
    // 形如 "#AABBCC:2=#112233:3" / "#AABBCC:2=-:3" / "#AABBCC:2=#112233:-"（- 表示保持原值）
    let (lhs, rhs) = spec.split_once('=').ok_or_else(|| format!("--set 需要 旧=新，收到 {spec}"))?;
    let parse_key = |t: &str| -> Result<(i64, i64), String> {
        let (c, w) = t.rsplit_once(':').ok_or_else(|| format!("应为 COLOR:WIDTH，收到 {t}"))?;
        let color = hex_to_colorref(c).ok_or_else(|| format!("颜色格式须为 #RRGGBB：{c}"))?;
        let width: i64 = w.trim().parse().map_err(|_| format!("宽度须为整数：{w}"))?;
        Ok((color, width))
    };
    let (old_c, old_w) = parse_key(lhs.trim())?;
    let (new_c, new_w) = rhs.trim().split_once(':').ok_or_else(|| format!("应为 NEWCOLOR:NEWWIDTH，收到 {}", rhs.trim()))?;
    let new_color = if new_c.trim() == "-" {
        None
    } else {
        Some(hex_to_colorref(new_c.trim()).ok_or_else(|| format!("颜色格式须为 #RRGGBB：{new_c}"))?)
    };
    let new_width = if new_w.trim() == "-" {
        None
    } else {
        Some(new_w.trim().parse::<i64>().map_err(|_| format!("宽度须为整数：{new_w}"))?)
    };
    Ok(((old_c, old_w), (new_color, new_width)))
}

fn cmd_lines(args: &[String]) -> Result<(), String> {
    let files = collect_files(&positionals(args));
    if files.is_empty() {
        return Err("用法: sdff-cli lines <file...> -o <outdir> --set \"#AABBCC:2=#112233:3\"".into());
    }
    let out_dir = opt_value(args, "-o").or_else(|| opt_value(args, "--out"));
    let dry = has_flag(args, "--dry-run");
    if out_dir.is_none() && !dry {
        return Err("lines 需要 -o <outdir>（或 --dry-run 仅统计）".into());
    }
    let sets = collect_all_values(args, "--set");
    let mut mapping: BTreeMap<sdff::tools::LineStyleKey, LineMappingValue> = BTreeMap::new();
    for s in &sets {
        let (k, v) = parse_line_set(s)?;
        mapping.insert(k, v);
    }
    if mapping.is_empty() {
        // 没有 --set：只输出样式统计
        for f in &files {
            let doc = load(f).map_err(|e| format!("{}: {e}", f.display()))?;
            println!("== {} ==", f.display());
            for ((c, w), n) in line_styles(&doc) {
                let hex = sdff::render::colorref(Some(&Value::Int(c as i32))).unwrap_or_else(|| format!("#{c:08X}"));
                println!("  edgeColor={hex}  edgeWidth={w}  lines={n}");
            }
        }
        return Ok(());
    }
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).map_err(|e| format!("{dir}: {e}"))?;
    }
    for f in &files {
        let mut doc = load(f).map_err(|e| format!("{}: {e}", f.display()))?;
        let stats = apply_line_mapping(&mut doc, &mapping);
        let name = f.file_name().unwrap_or_default().to_string_lossy().to_string();
        if dry {
            println!("{name}: lines={} color_changed={} width_changed={} (预演)", stats.lines, stats.color_changed, stats.width_changed);
            continue;
        }
        let target = Path::new(out_dir.as_ref().unwrap()).join(&name);
        sdff::container::write(&doc, &target.to_string_lossy()).map_err(|e| e.to_string())?;
        println!("{}: lines={} color_changed={} width_changed={} → {}", name, stats.lines, stats.color_changed, stats.width_changed, target.display());
    }
    Ok(())
}

// ============================ font ============================
fn collect_font_options(args: &[String]) -> Result<FontOptions, String> {
    let face = opt_value(args, "--face");
    let size = match opt_value(args, "--size") {
        Some(s) => Some(s.parse::<i32>().map_err(|_| format!("字号须为整数：{s}"))?),
        None => None,
    };
    let bold = if has_flag(args, "--bold") {
        Some(true)
    } else if has_flag(args, "--regular") {
        Some(false)
    } else {
        None
    };
    let opts = FontOptions { face, size, bold };
    opts.validate().map_err(|e| e.to_string())?;
    Ok(opts)
}

fn cmd_font(args: &[String]) -> Result<(), String> {
    let files = collect_files(&positionals(args));
    let Some(out_dir) = opt_value(args, "-o").or_else(|| opt_value(args, "--out")) else {
        return Err("用法: sdff-cli font <file...> -o <outdir> [--face 字体] [--size N] [--bold|--regular]".into());
    };
    if files.is_empty() {
        return Err("font 需要至少一个 .pic 文件".into());
    }
    let opts = collect_font_options(args)?;
    for f in &files {
        match process_file(f, Path::new(&out_dir), &opts) {
            Ok(res) => {
                println!(
                    "{}: {}  (total={} changed={} unsupported={}) {}",
                    f.display(),
                    res.status,
                    res.stats.total,
                    res.stats.changed,
                    res.stats.unsupported,
                    res.output.as_ref().map(|p| p.display().to_string()).unwrap_or_default()
                );
                if res.output.is_none() && res.status != "skipped" {
                    eprintln!("注意：{} 无改动", f.display());
                }
            }
            Err(e) => eprintln!("跳过 {}：{e}", f.display()),
        }
    }
    Ok(())
}

// ============================ template ============================
fn cmd_template(args: &[String]) -> Result<(), String> {
    // template color <tpl> --out <dir> [--colors ...] [--flatten-3d] [--remove-gradient] ...
    let pos = positionals(args);
    if pos.first().map(|s| s.as_str()) != Some("color") || pos.len() < 2 {
        return Err("用法: sdff-cli template color <tpl> --out <dir> [--colors backColor=#ffffff,...] [--flatten-3d] [--remove-gradient] [--raster keep|remove|replace --raster-image x.bmp]".into());
    }
    let tpl = PathBuf::from(&pos[1]);
    let out = opt_value(args, "--out").or_else(|| opt_value(args, "-o")).ok_or("缺少 --out <dir>")?;
    let mut colors: HashMap<String, String> = if has_flag(args, "--flatten-3d") {
        let mut m: HashMap<String, String> = default_colors().into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        flatten_3d(&mut m);
        m
    } else if let Some(spec) = opt_value(args, "--colors") {
        let mut m = HashMap::new();
        for pair in spec.split(',') {
            if pair.trim().is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').ok_or_else(|| format!("--colors 需 key=#RRGGBB，收到 {pair}"))?;
            if !COLOR_FIELDS.contains(&k.trim()) {
                return Err(format!("不支持的颜色字段：{}（允许：{}）", k.trim(), COLOR_FIELDS.join("/")));
            }
            m.insert(k.trim().to_string(), v.trim().to_string());
        }
        m
    } else {
        default_colors().into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    };
    let _ = &mut colors;
    let color_list: Vec<(String, String)> = colors.drain().collect();
    let raster_action = RasterAction::parse(&opt_value(args, "--raster").unwrap_or_else(|| "keep".into())).map_err(|e| e.to_string())?;
    let raster_image = opt_value(args, "--raster-image").map(PathBuf::from);
    let threshold: f64 = opt_value(args, "--threshold")
        .map(|s| s.parse::<f64>())
        .transpose()
        .map_err(|_| "--threshold 须为数字（0~255）".to_string())?
        .unwrap_or(200.0);
    let res = process_template_ex(&tpl, Path::new(&out), &color_list, raster_action, raster_image.as_deref(), threshold).map_err(|e| e.to_string())?;

    // --remove-gradient：写副本后再删渐变字段（保持与 Python 版分步语义一致）
    let mut target = res.target.clone();
    if has_flag(args, "--remove-gradient") {
        let mut doc = load(&target).map_err(|e| e.to_string())?;
        let removed = remove_gradient_fields(&mut doc, !has_flag(args, "--no-control"));
        let new_target = sdff::template::unique_output_path(Path::new(&out), Path::new(&target));
        let new_target_str = new_target.to_string_lossy().to_string();
        sdff::container::write(&doc, &new_target_str).map_err(|e| e.to_string())?;
        println!("remove-gradient: {:?}", removed);
        target = new_target_str;
    }
    println!("{target}");
    println!("colors: {}", res.counts.iter().map(|(f, n)| format!("{f}={n}")).collect::<Vec<_>>().join(" "));
    if res.raster_touched > 0 {
        println!("raster_touched: {}", res.raster_touched);
    }
    Ok(())
}

// ============================ extract ============================
fn cmd_extract(args: &[String]) -> Result<(), String> {
    let roots: Vec<PathBuf> = positionals(args).into_iter().map(PathBuf::from).collect();
    let Some(out) = opt_value(args, "-o").or_else(|| opt_value(args, "--out")) else {
        return Err("用法: sdff-cli extract <root...> -o <outdir> [--folders BGTemplate,POPPIC,PIC] [--dry-run]".into());
    };
    if roots.is_empty() {
        return Err("extract 需要至少一个项目根目录".into());
    }
    let folders: Vec<String> = match opt_value(args, "--folders") {
        Some(f) => f.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        None => sdff::tools::DEFAULT_TARGET_FOLDERS.iter().map(|s| s.to_string()).collect(),
    };
    let folder_refs: Vec<&str> = folders.iter().map(|s| s.as_str()).collect();
    let dry = has_flag(args, "--dry-run");
    let (copied, stats) = extract_project_folders(&roots, Path::new(&out), &folder_refs, dry);
    for (src, dst) in &copied {
        println!("{} -> {}{}", src.display(), dst.display(), if dry { "  (预演)" } else { "" });
    }
    println!(
        "项目数: {}  OA节点: {}  {}文件夹: {}  缺失跳过: {}  错误: {}",
        stats.projects,
        stats.oa_nodes,
        if dry { "待复制" } else { "已复制" },
        stats.folders,
        stats.skipped_missing,
        stats.errors
    );
    if stats.errors > 0 {
        return Err(format!("有 {} 个节点处理失败", stats.errors));
    }
    Ok(())
}

// ============================ 3in1 ============================
fn cmd_3in1(args: &[String]) -> Result<(), String> {
    let files = collect_files(&positionals(args));
    let Some(out_dir) = opt_value(args, "-o").or_else(|| opt_value(args, "--out")) else {
        return Err("用法: sdff-cli 3in1 <file...> -o <outdir> [--face 字体] [--size N] [--bold] [--set \"C:W=NC:NW\"]".into());
    };
    if files.is_empty() {
        return Err("3in1 需要至少一个文件".into());
    }
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("{out_dir}: {e}"))?;
    let opts = collect_font_options(args)?;
    let mut mapping: BTreeMap<sdff::tools::LineStyleKey, LineMappingValue> = BTreeMap::new();
    for s in collect_all_values(args, "--set") {
        let (k, v) = parse_line_set(&s)?;
        mapping.insert(k, v);
    }
    for f in &files {
        let mut doc = load(f).map_err(|e| format!("{}: {e}", f.display()))?;
        let res = sdff::tools::apply_line_and_font(&mut doc, &mapping, Some(&opts)).map_err(|e| e.to_string())?;
        let target = Path::new(&out_dir).join(f.file_name().unwrap_or_default());
        sdff::container::write(&doc, &target.to_string_lossy()).map_err(|e| e.to_string())?;
        println!(
            "{} → {}  lines(color={} width={}) fonts(changed={}/{})",
            f.display(),
            target.display(),
            res.lines.color_changed,
            res.lines.width_changed,
            res.fonts.changed,
            res.fonts.total
        );
    }
    Ok(())
}

// ============================ roundtrip ============================
fn cmd_roundtrip(args: &[String]) -> Result<(), String> {
    let Some(input) = positionals(args).first().cloned() else { return Err("用法: sdff-cli roundtrip <file> [-o out]".into()) };
    let path = PathBuf::from(&input);
    let original = std::fs::read(&path).map_err(|e| format!("{input}: {e}"))?;
    let doc = loads(&original, Some(&input)).map_err(|e| e.to_string())?;
    let rebuilt = sdff::container::dumps(&doc).map_err(|e| e.to_string())?;
    let same = rebuilt == original;
    if let Some(out) = opt_value(args, "-o").or_else(|| opt_value(args, "--out")) {
        std::fs::write(&out, &rebuilt).map_err(|e| format!("{out}: {e}"))?;
    }
    println!(
        "{input}: {}  (原 {} B → 重建 {} B)",
        if same { "字节一致 ✓" } else { "与源文件不同 ✗" },
        original.len(),
        rebuilt.len()
    );
    if same {
        Ok(())
    } else {
        Err("roundtrip 不一致".into())
    }
}

#[allow(dead_code)]
fn _assert_color(x: Option<i64>) -> Option<i64> {
    x
}

// ============================ norm（位号规范） ============================
fn parse_sep_opt(v: Option<String>, default: &str) -> Result<String, String> {
    match v {
        None => Ok(default.to_string()),
        Some(s) => match s.as_str() {
            "hyphen" | "-" => Ok("-".into()),
            "underscore" | "_" => Ok("_".into()),
            "none" | "" => Ok(String::new()),
            other => Err(format!("分隔符只能是 hyphen/underscore/none（或 -,_,空），收到 {other}")),
        },
    }
}

fn cmd_norm(args: &[String]) -> Result<(), String> {
    let files = collect_files(&positionals(args));
    if files.is_empty() {
        return Err("用法: sdff-cli norm <file|dir> -o <outdir> [--prefix X] [--prefix-sep ...] [--number-sep ...]；或 norm <file> --scan".into());
    }
    let json = has_flag(args, "--json");
    // 只读扫描
    if has_flag(args, "--scan") {
        for f in &files {
            let res = sdff::tag_norm::scan_pic(f).map_err(|e| format!("{}: {e}", f.display()))?;
            if json {
                let panels: Vec<String> = res
                    .panels
                    .iter()
                    .map(|p| {
                        format!(
                            "{{\"tag\":\"{}\",\"state\":\"{}\",\"tpl\":\"{}\",\"has_data\":{}}}",
                            json_escape(&p.tag),
                            p.state,
                            json_escape(&p.tpl),
                            p.has_data
                        )
                    })
                    .collect();
                println!(
                    "{{\"file\":\"{}\",\"panels\":[{}],\"unknown\":{}}}",
                    json_escape(&f.to_string_lossy()),
                    panels.join(","),
                    res.unknown
                );
            } else {
                println!("== {} ==  面板 {} 个，未识别 {}", f.display(), res.panels.len(), res.unknown);
                for p in &res.panels {
                    println!("  [{}] {}  ({}){}", p.state, p.tag, p.tpl, if p.has_data { " +data" } else { "" });
                }
            }
        }
        return Ok(());
    }
    let out_dir = opt_value(args, "-o").or_else(|| opt_value(args, "--out")).ok_or("norm 需要 -o <outdir>")?;
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("{out_dir}: {e}"))?;
    let opts = sdff::tag_norm::NormOptions {
        prefix: opt_value(args, "--prefix").unwrap_or_default().trim().to_string(),
        prefix_sep: parse_sep_opt(opt_value(args, "--prefix-sep"), "-")?,
        number_sep: parse_sep_opt(opt_value(args, "--number-sep"), "-")?,
    };
    for f in &files {
        let name = f.file_name().unwrap_or_default().to_string_lossy().to_string();
        let dst = Path::new(&out_dir).join(&name);
        if dst.canonicalize().ok() == f.canonicalize().ok() {
            return Err("输出路径与源文件相同，已阻止覆盖".into());
        }
        let st = sdff::tag_norm::normalize_pic(f, &dst, &opts).map_err(|e| format!("{}: {e}", f.display()))?;
        if json {
            let skipped: Vec<String> = st.skipped.iter().map(|s| format!("\"{}\"", json_escape(s))).collect();
            let changes: Vec<String> = st
                .changes
                .iter()
                .map(|(a, b, c)| format!("[\"{}\",\"{}\",\"{}\"]", json_escape(a), json_escape(b), json_escape(c)))
                .collect();
            println!(
                "{{\"file\":\"{}\",\"disp\":{},\"data\":{},\"tag_add\":{},\"ani_rm\":{},\"skipped\":[{}],\"size\":{},\"changes\":[{}],\"output\":\"{}\"}}",
                json_escape(&f.to_string_lossy()),
                st.disp, st.data, st.tag_add, st.ani_rm, skipped.join(","), st.size, changes.join(","), json_escape(&dst.to_string_lossy())
            );
        } else {
            println!(
                "{}: 显示 {} · 数据 {} · Tag+{} · 移ani {} · 跳过 {} → {}",
                name,
                st.disp,
                st.data,
                st.tag_add,
                st.ani_rm,
                if st.skipped.is_empty() { "无".into() } else { st.skipped.join(",") },
                dst.display()
            );
        }
    }
    Ok(())
}

fn json_escape(s: &str) -> String {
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
// ============================ swaptpl / valves（dcs-pic-restore 移植） ============================
fn opt_values(args: &[String], name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < args.len() {
        if args[i] == name {
            out.push(args[i + 1].clone());
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

fn cmd_swaptpl(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("");
    match sub {
        "list" => {
            let pos = positionals(&args[1..]);
            let pic = pos.first().ok_or("用法: sdff-cli swaptpl list <pic> [-v]")?;
            let pf = sdff::tag_norm::PicFile::open(Path::new(pic)).map_err(|e| e.to_string())?;
            let rows = sdff::restore::list_panels(&pf).map_err(|e| e.to_string())?;
            let mut counts: HashMap<String, usize> = HashMap::new();
            for r in &rows {
                *counts.entry(r.base.clone()).or_default() += 1;
            }
            let mut cs: Vec<(String, usize)> = counts.into_iter().collect();
            cs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            println!("{:<26} {:>5}", "模板", "数量");
            for (k, v) in &cs {
                println!("{:<26} {:>5}", k, v);
            }
            if has_flag(&args[1..], "-v") || has_flag(&args[1..], "--verbose") {
                println!("\n{:<15} {:<24} {:<14} {}", "面板", "模板", "位号", "位置");
                let mut sorted = rows.clone();
                sorted.sort_by(|a, b| (a.base.clone(), a.x, a.y).cmp(&(b.base.clone(), b.x, b.y)));
                for r in &sorted {
                    let tag = if r.tag.is_empty() { "-" } else { r.tag.as_str() };
                    println!("{:<15} {:<24} {:<14} ({},{})", r.name, r.base, tag, r.x, r.y);
                }
            }
            Ok(())
        }
        "check" => {
            let pos = positionals(&args[1..]);
            let lib = opt_value(&args[1..], "--lib").ok_or("swaptpl check 需要 --lib <模板库目录>")?;
            let libp = PathBuf::from(lib);
            println!("{:<22} {:>6} {:>9} {:<10} {}", "模板", "图元", "符号宽高", "膜头", "文件");
            let mut ms: Vec<(String, sdff::restore::TplMetrics)> = Vec::new();
            for name in &pos {
                match sdff::restore::tpl_metrics(&libp, name) {
                    None => println!("{:<22}  模板库里找不到 {}.template", name, name),
                    Some(m) => {
                        let dome = if m.dome.is_empty() { "-".to_string() } else { m.dome.clone() };
                        println!("{:<22} {:>6} {:>9} {:<10} {}", name, m.n, format!("{}x{}", m.w, m.h), dome, m.file);
                        ms.push((name.clone(), m));
                    }
                }
            }
            if ms.len() == 2 {
                let (_, m1) = &ms[0];
                let (_, m2) = &ms[1];
                let same_shape = m1.n == m2.n && (m1.w - m2.w).abs() <= 2 && (m1.h - m2.h).abs() <= 2;
                let same_dome = m1.dome == m2.dome;
                if !same_shape {
                    println!("\n同形？ 否（图元数或符号尺寸不一致 → 换型会改变显示，先人眼比对再决定）");
                } else if same_dome {
                    println!("\n同形？ 是，而且膜头填充相同 → **外观完全一致**，换型只改型号语义");
                } else {
                    println!(
                        "\n同形？ 是，膜头 {} → {}：**换型会改变显示**（这正是 FC↔FO 换型要的效果）",
                        m1.dome, m2.dome
                    );
                }
            }
            Ok(())
        }
        "apply" => {
            let pos = positionals(&args[1..]);
            let pic = pos.first().ok_or("用法: sdff-cli swaptpl apply <pic> --dst out --map FROM=TO")?;
            let dst = opt_value(&args[1..], "--dst").ok_or("swaptpl apply 需要 --dst <输出文件>")?;
            let raw_maps = opt_values(&args[1..], "--map");
            if raw_maps.is_empty() {
                return Err("swaptpl apply 需要 --map FROM=TO（可重复）".into());
            }
            let mut maps = Vec::new();
            for m in &raw_maps {
                let Some((f, t)) = m.split_once('=') else {
                    return Err("--map 要写成 FROM=TO，例如 CVLV_FC_U=CVLV_FO_U".into());
                };
                maps.push((f.to_string(), t.to_string()));
            }
            let names: Vec<String> = opt_value(&args[1..], "--names")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let mut wheres = opt_values(&args[1..], "--where");
            if wheres.is_empty() {
                wheres.push("all".into());
            }
            let lib = opt_value(&args[1..], "--lib").map(PathBuf::from);
            let force = has_flag(&args[1..], "--force");
            let dry_run = has_flag(&args[1..], "--dry-run");
            if Path::new(&dst).canonicalize().ok() == Path::new(pic).canonicalize().ok() {
                return Err("输出路径与源文件相同，已阻止覆盖".into());
            }
            let mut pf = sdff::tag_norm::PicFile::open(Path::new(pic)).map_err(|e| e.to_string())?;
            let opts = sdff::restore::SwapOptions { maps, names, wheres, lib, force, dry_run };
            let out = sdff::restore::swap_apply(&mut pf, &opts).map_err(|e| e.to_string())?;
            if !out.warnings.is_empty() {
                println!("⚠ 槽数不一致（换完位号可能错位）：");
                for w in &out.warnings {
                    println!("    {w}");
                }
            }
            println!("命中 {} 个，未命中但同模板 {} 个", out.hits.len(), out.skipped.len());
            for h in &out.hits {
                let tag = if h.tag.is_empty() { "-" } else { h.tag.as_str() };
                println!("  {:<15} {:<22} → {:<22} {}", h.name, base_name(&h.from), base_name(&h.to), tag);
            }
            if !out.skipped.is_empty() {
                let sample: Vec<&str> = out.skipped.iter().take(6).map(|s| s.as_str()).collect();
                println!("  未命中示例：{}", sample.join(", "));
            }
            if dry_run {
                println!("[dry-run] 未落盘，产物约 {} B", out.out_len);
                return Ok(());
            }
            std::fs::write(&dst, &out.data).map_err(|e| format!("{dst}: {e}"))?;
            println!("写出 {dst}：{} B", out.out_len);
            let logf = format!(
                "{}.swap_log.json",
                Path::new(&dst).with_extension("").to_string_lossy()
            );
            let items: Vec<String> = out
                .hits
                .iter()
                .map(|h| {
                    format!(
                        " {{\n  \"name\": \"{}\",\n  \"from\": \"{}\",\n  \"to\": \"{}\",\n  \"tag\": \"{}\",\n  \"pos\": [\n   {},\n   {}\n  ],\n  \"slots\": {}\n }}",
                        sdff::restore::json_escape(&h.name),
                        sdff::restore::json_escape(&h.from),
                        sdff::restore::json_escape(&h.to),
                        sdff::restore::json_escape(&h.tag),
                        h.x,
                        h.y,
                        h.n
                    )
                })
                .collect();
            std::fs::write(&logf, format!("[\n{}\n]", items.join(",\n"))).map_err(|e| format!("{logf}: {e}"))?;
            println!("明细 {logf}");
            Ok(())
        }
        _ => Err("用法: sdff-cli swaptpl list|check|apply ...".into()),
    }
}

fn base_name(path: &str) -> &str {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    file.strip_suffix(".template").unwrap_or(file)
}

fn cmd_valves(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("");
    match sub {
        "spec" => {
            let pic = opt_value(&args[1..], "--pic").or_else(|| opt_value(&args[1..], "-o")).ok_or("valves spec 需要 --pic <file>")?;
            let pic = if Path::new(&pic).is_file() { pic } else { positionals(&args[1..]).first().cloned().ok_or("valves spec 需要 --pic <file>")? };
            let prefix = opt_value(&args[1..], "--prefix").unwrap_or_default();
            let out = opt_value(&args[1..], "--out").unwrap_or_else(|| "valve_spec.json".into());
            let (text, total, unbound) =
                sdff::restore::valves_spec_json(Path::new(&pic), &prefix).map_err(|e| e.to_string())?;
            std::fs::write(&out, text).map_err(|e| format!("{out}: {e}"))?;
            println!("写出 {out}：{total} 个调节阀");
            println!("  已绑 {}，未绑 {}", total - unbound, unbound);
            Ok(())
        }
        "apply" => {
            let spec = opt_value(&args[1..], "--spec").ok_or("valves apply 需要 --spec <spec.json>")?;
            let dst = opt_value(&args[1..], "--dst");
            let dry_run = has_flag(&args[1..], "--dry-run");
            if let Some(d) = &dst {
                if Path::new(d).canonicalize().ok() == Path::new(&spec).canonicalize().ok() {
                    return Err("输出路径与 spec 相同".into());
                }
            }
            let (dst, out) = sdff::restore::valves_apply(Path::new(&spec), dst.as_deref(), dry_run)
                .map_err(|e| e.to_string())?;
            if dry_run {
                println!("[dry-run] 不落盘。将绑定 {}、跳过 {}，产物约 {} B", out.done, out.skipped, out.data.len());
                return Ok(());
            }
            std::fs::write(&dst, &out.data).map_err(|e| format!("{dst}: {e}"))?;
            println!("写出 {dst}：{} B", out.data.len());
            println!("  绑定 {}，跳过 {}", out.done, out.skipped);
            let logf = format!("{}.valve_log.json", Path::new(&dst).with_extension("").to_string_lossy());
            std::fs::write(&logf, &out.log_json).map_err(|e| format!("{logf}: {e}"))?;
            println!("  明细 {logf}");
            Ok(())
        }
        _ => Err("用法: sdff-cli valves spec --pic X --prefix P --out spec.json | valves apply --spec spec.json [--dst out.pic] [--dry-run]".into()),
    }
}

fn cmd_bindp(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("");
    match sub {
        "spec" => {
            let pos = positionals(&args[1..]);
            let pic = opt_value(&args[1..], "--pic").or_else(|| pos.first().cloned()).ok_or("bindp spec 需要 --pic <file>")?;
            let prefix = opt_value(&args[1..], "--prefix").unwrap_or_else(|| "1113_".into());
            let out = opt_value(&args[1..], "--out").unwrap_or_else(|| "spec.json".into());
            let dst = opt_value(&args[1..], "--dst");
            let (text, ok, bad, bad_rows) = sdff::restore::bind_panels_spec_json(Path::new(&pic), &prefix, dst.as_deref()).map_err(|e| e.to_string())?;
            std::fs::write(&out, text).map_err(|e| format!("{out}: {e}"))?;
            println!("spec -> {out}（可绑 {ok} 条 / 跳过 {bad} 条 / 合计 {}）", ok + bad);
            for (name, kind, disp, skip) in bad_rows {
                println!("   跳过 {:<16} {:<6} {:<16} {}", name, kind, disp, skip);
            }
            Ok(())
        }
        "apply" => {
            let spec = opt_value(&args[1..], "--spec").ok_or("bindp apply 需要 --spec <spec.json>")?;
            let dst = opt_value(&args[1..], "--dst");
            let dry = has_flag(&args[1..], "--dry-run");
            let (dst, out) = sdff::restore::bind_panels_apply(Path::new(&spec), dst.as_deref(), dry).map_err(|e| e.to_string())?;
            let inplace = out.bound.iter().filter(|x| x.4 == "inplace").count();
            let rebuild = out.bound.len() - inplace;
            println!("绑定 {} 条（原地改值 {} / 重建槽区 {}）", out.bound.len(), inplace, rebuild);
            if !out.skipped.is_empty() {
                println!("跳过 {} 条：", out.skipped.len());
                for (n, k, d, r) in &out.skipped {
                    println!("   {:<16} {:<6} {:<16} {}", n, k, d, r);
                }
            }
            if dry {
                println!("dry-run：未写文件");
                return Ok(());
            }
            std::fs::write(&dst, &out.data).map_err(|e| format!("{dst}: {e}"))?;
            println!("写出 {dst}：{} B", out.data.len());
            let logf = format!("{}.bindlog.json", Path::new(&dst).with_extension("").to_string_lossy());
            std::fs::write(&logf, &out.log_json).map_err(|e| format!("{logf}: {e}"))?;
            println!("log -> {logf}");
            Ok(())
        }
        _ => Err("用法: sdff-cli bindp spec --pic X --prefix P --out spec.json | bindp apply --spec spec.json [--dst out.pic] [--dry-run]".into()),
    }
}

fn cmd_fixai(args: &[String]) -> Result<(), String> {
    let pos = positionals(&args[0..]);
    let src = pos.first().ok_or("用法: sdff-cli fixai <src.pic> <dst.pic> [prefix] [--dry-run]")?;
    let dst = pos.get(1).ok_or("缺少 dst")?;
    if Path::new(src).canonicalize().ok() == Path::new(dst).canonicalize().ok() {
        return Err("拒绝：dst 与 src 相同".into());
    }
    let prefix = pos.get(2).cloned().unwrap_or_else(|| "2121_".into());
    let dry = has_flag(&args[0..], "--dry-run");
    let out = sdff::restore::fix_ai_names_apply(Path::new(src), &prefix).map_err(|e| e.to_string())?;
    for (n, x, y, old, new, tag) in &out.panels {
        println!("{:<13} -> {:<14} tag={:<18} @{},{}", old, new, tag, x, y);
        let _ = n;
    }
    for s in &out.skipped {
        println!("跳过：槽0 不是 NAME -> {s}");
    }
    println!("共 {} 个 AI 面板", out.panels.len());
    if dry {
        println!("dry-run：未写文件");
        return Ok(());
    }
    std::fs::write(dst, &out.data).map_err(|e| format!("{dst}: {e}"))?;
    println!("wrote {dst} {} bytes", out.data.len());
    let logf = format!("{}.ainamelog.json", Path::new(dst).with_extension("").to_string_lossy());
    std::fs::write(&logf, &out.log_json).map_err(|e| format!("{logf}: {e}"))?;
    Ok(())
}

fn cmd_binddio(args: &[String]) -> Result<(), String> {
    let pos = positionals(&args);
    let src = pos.first().ok_or("用法: sdff-cli binddio <in.pic> <out.pic> <prefix> [skip=A,B] [label_prefix=XV,HV] [dx=20] [dmin=10] [dmax=50] [nolog=1] [dry=1]")?;
    let dst = pos.get(1).ok_or("缺少 out.pic")?;
    let prefix = pos.get(2).cloned().unwrap_or_default();
    let mut o = sdff::restore::BindDioOptions::default();
    for a in args {
        if let Some((k, v)) = a.split_once('=') {
            match k {
                "skip" => o.skip = v.split(',').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect(),
                "label_prefix" => o.label_prefixes = v.split(',').filter(|s| !s.trim().is_empty()).map(|s| s.trim().to_uppercase()).collect(),
                "dx" => o.dx = v.parse().map_err(|_| "dx 必须是数字")?,
                "dmin" => o.dmin = v.parse().map_err(|_| "dmin 必须是数字")?,
                "dmax" => o.dmax = v.parse().map_err(|_| "dmax 必须是数字")?,
                "nolog" => o.nolog = v != "0",
                "dry" => o.dry = v != "0",
                _ => {}
            }
        }
    }
    if has_flag(args, "--dry") { o.dry = true; }
    if has_flag(args, "--nolog") { o.nolog = true; }
    let out = sdff::restore::bind_dio_apply(Path::new(src), Path::new(dst), &prefix, &o).map_err(|e| e.to_string())?;
    for (n, l, t, m, how) in &out.bound {
        println!("{:<15} DIO {:<12} -> {:<20} {}  [{}]", n, l, t, m, how);
    }
    for x in &out.no_valve_labels {
        println!("!! 标签 {x} 找不到相邻的阀");
    }
    for v in &out.no_label_valves {
        println!("!! 阀 {v} 找不到标签（或不绑名单），不绑");
    }
    println!("绑定 {} 个，未绑阀 {} 个，无阀标签 {} 个", out.bound.len(), out.no_label_valves.len(), out.no_valve_labels.len());
    if o.dry {
        println!("dry=1：未写文件");
        return Ok(());
    }
    std::fs::write(dst, &out.data).map_err(|e| format!("{dst}: {e}"))?;
    println!("wrote {dst} {} bytes", out.data.len());
    if !o.nolog {
        let logf = format!("{dst}.bindlog.json");
        std::fs::write(&logf, &out.log_json).map_err(|e| format!("{logf}: {e}"))?;
    }
    Ok(())
}


fn opt_f(args: &[String], k: &str) -> Result<Option<f64>, String> {
    match opt_value(args, k) {
        None => Ok(None),
        Some(v) => v.parse::<f64>().map(Some).map_err(|_| format!("{k} 必须是数字")),
    }
}

fn cmd_motor(args: &[String]) -> Result<(), String> {
    if args.first().map(|s| s.as_str()) != Some("apply") {
        return Err("用法: sdff-cli motor apply <spec.json> [--dst out.pic] [--dry-run]".into());
    }
    let spec = args.get(1).ok_or("缺少 spec.json")?;
    let dst = opt_value(args, "--dst");
    let o = sdff::restore_extra::swap_motor(Path::new(spec), dst.as_deref(), has_flag(args, "--dry-run"))?;
    for l in &o.lines { println!("{l}"); }
    if let Some((p, t)) = o.log {
        std::fs::write(&p, t).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}

fn cmd_block(args: &[String]) -> Result<(), String> {
    match args.first().map(|s| s.as_str()) {
        Some("scan") => {
            let pic = args.get(1).ok_or("缺少 pic")?;
            let out = opt_value(args, "--out");
            for l in sdff::restore_extra::swap_block_scan(Path::new(pic), out.as_deref())? { println!("{l}"); }
            Ok(())
        }
        Some("apply") => {
            let spec = args.get(1).ok_or("缺少 spec.json")?;
            let dst = opt_value(args, "--dst");
            let o = sdff::restore_extra::swap_block_apply(Path::new(spec), dst.as_deref(), has_flag(args, "--dry-run"))?;
            for l in &o.lines { println!("{l}"); }
            if let Some((p, t)) = o.log { std::fs::write(&p, t).map_err(|e| format!("{}: {e}", p.display()))?; }
            Ok(())
        }
        _ => Err("用法: sdff-cli block scan <pic> [--out f] | block apply <spec> [--dst out] [--dry-run]".into()),
    }
}

fn cmd_vbar(args: &[String]) -> Result<(), String> {
    match args.first().map(|s| s.as_str()) {
        Some("scan") => {
            let pic = args.get(1).ok_or("缺少 pic")?;
            let out = opt_value(args, "--out");
            for l in sdff::restore_extra::gen_vbar_scan(Path::new(pic), out.as_deref())? { println!("{l}"); }
            Ok(())
        }
        Some("apply") => {
            let spec = args.get(1).ok_or("缺少 spec.json")?;
            let dst = opt_value(args, "--dst");
            let lib = opt_value(args, "--lib");
            let o = sdff::restore_extra::gen_vbar_apply(Path::new(spec), dst.as_deref(), lib.as_deref(), has_flag(args, "--dry-run"))?;
            for l in &o.lines { println!("{l}"); }
            if let Some((p, t)) = o.log { std::fs::write(&p, t).map_err(|e| format!("{}: {e}", p.display()))?; }
            Ok(())
        }
        _ => Err("用法: sdff-cli vbar scan <pic> [--out f] | vbar apply <spec> [--lib dir] [--dst out] [--dry-run]".into()),
    }
}

fn cmd_panelscale(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let src = pos.first().ok_or("缺少 src")?;
    let dst = pos.get(1).ok_or("缺少 dst")?;
    let sw = opt_f(args, "--scale-w")?;
    let sh = opt_f(args, "--scale-h")?;
    let o = sdff::restore_extra::uniform_panel_scale(Path::new(src), Path::new(dst), sw, sh)?;
    for l in &o.lines { println!("{l}"); }
    Ok(())
}

fn cmd_delstack(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let src = pos.first().ok_or("缺少 src")?;
    let dst = pos.get(1).ok_or("缺少 dst")?;
    let extra = opt_value(args, "--extra").unwrap_or_default();
    let report = opt_value(args, "--report");
    let (lines, _) = sdff::restore_extra::del_stacked(Path::new(src), Path::new(dst), &extra, report.as_deref())?;
    for l in &lines { println!("{l}"); }
    Ok(())
}

fn cmd_audit(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let pic = pos.first().ok_or("缺少 pic")?;
    for l in sdff::restore_extra::audit_layout(Path::new(pic))? { println!("{l}"); }
    Ok(())
}

fn cmd_slotdump(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let pic = pos.first().ok_or("缺少 pic")?;
    for l in sdff::restore_extra::slotdump(Path::new(pic), has_flag(args, "--stats"))? { println!("{l}"); }
    Ok(())
}

fn cmd_deliv(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let pic = pos.first().ok_or("缺少 pic")?;
    let expect = opt_value(args, "--expect");
    let json = opt_value(args, "--json");
    let (lines, ok) = sdff::restore_extra::deliver_check(Path::new(pic), expect.as_deref(), has_flag(args, "--strict"), json.as_deref())?;
    for l in &lines { println!("{l}"); }
    if !ok { return Err("交付自检未通过".into()); }
    Ok(())
}

fn cmd_verify(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let a = pos.first().ok_or("缺少原图")?;
    let b = pos.get(1).ok_or("缺少成品")?;
    for l in sdff::restore_extra::verify_pic(Path::new(a), Path::new(b))? { println!("{l}"); }
    Ok(())
}

fn cmd_inventory(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let pic = pos.first().ok_or("缺少 pic")?;
    for l in sdff::restore_extra::pic_inventory(Path::new(pic))? { println!("{l}"); }
    Ok(())
}

fn cmd_picdump(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let pic = pos.first().ok_or("缺少 pic")?;
    for l in sdff::restore_extra::pic_dump(Path::new(pic))? { println!("{l}"); }
    Ok(())
}

fn cmd_fixpanel(args: &[String]) -> Result<(), String> {
    match args.first().map(|s| s.as_str()) {
        Some("scan") => {
            let pic = args.get(1).ok_or("缺少 pic")?;
            let out = opt_value(args, "--out").ok_or("scan 需要 --out spec.json")?;
            for l in sdff::restore_extra::fix_panels_scan(Path::new(pic), &out)? { println!("{l}"); }
            Ok(())
        }
        Some("apply") => {
            let spec = args.get(1).ok_or("缺少 spec.json")?;
            let dst = opt_value(args, "--dst");
            let o = sdff::restore_extra::fix_panels_apply(Path::new(spec), dst.as_deref(), has_flag(args, "--dry-run"))?;
            for l in &o.lines { println!("{l}"); }
            if let Some((p, t)) = o.log { std::fs::write(&p, t).map_err(|e| format!("{}: {e}", p.display()))?; }
            Ok(())
        }
        _ => Err("用法: sdff-cli fixpanel scan <pic> --out spec.json | fixpanel apply <spec.json> [--dst out.pic] [--dry-run]".into()),
    }
}

fn cmd_avoid(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let src = pos.first().ok_or("缺少 src")?;
    let dst = pos.get(1).ok_or("缺少 dst")?;
    let mut o = sdff::restore_extra::AvoidOpts::default();
    if let Some(v) = opt_value(args, "--limit") { o.limit = v.parse().map_err(|_| "--limit 必须是整数")?; }
    if has_flag(args, "--no-scale") { o.scales = vec![1.0]; }
    if let Some(v) = opt_value(args, "--scales") {
        let mut s: Vec<f64> = v.split(',').filter(|x| !x.trim().is_empty()).map(|x| x.trim().parse::<f64>().map_err(|_| "scales 非法")).collect::<Result<_, _>>()?;
        s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        s.dedup();
        o.scales = s;
    }
    o.only_bad = has_flag(args, "--only-bad");
    if let Some(v) = opt_value(args, "--w-text") { o.w_text = v.parse().map_err(|_| "w-text 非法")?; }
    if let Some(v) = opt_value(args, "--w-line") { o.w_line = v.parse().map_err(|_| "w-line 非法")?; }
    if let Some(v) = opt_value(args, "--w-panel") { o.w_panel = v.parse().map_err(|_| "w-panel 非法")?; }
    if let Some(v) = opt_value(args, "--w-shift") { o.w_shift = v.parse().map_err(|_| "w-shift 非法")?; }
    if let Some(v) = opt_value(args, "--w-scale") { o.w_scale = v.parse().map_err(|_| "w-scale 非法")?; }
    let out = sdff::restore_extra::avoid_layout(Path::new(src), Path::new(dst), &o)?;
    for l in &out.lines { println!("{l}"); }
    if let Some((_, t)) = out.log {
        if let Some(logf) = opt_value(args, "--out-log") {
            if !logf.is_empty() { std::fs::write(&logf, t).map_err(|e| format!("{logf}: {e}"))?; }
        }
    }
    Ok(())
}

fn cmd_textcolor(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let src = pos.first().ok_or("缺少 src")?;
    let dst = pos.get(1).ok_or("缺少 dst")?;
    let mut changes: Vec<(String, i64)> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--set" {
            let v = args.get(i + 1).ok_or("--set 缺少值")?;
            let (nm, col) = v.split_once('=').ok_or("--set 格式 Name=#RRGGBB")?;
            let c = sdff::restore_extra::parse_color_value(col)?;
            changes.push((nm.to_string(), c));
            i += 2; continue;
        }
        i += 1;
    }
    if let Some(sp) = opt_value(args, "--spec") {
        let text = std::fs::read_to_string(&sp).map_err(|e| format!("{sp}: {e}"))?;
        let j = sdff::restore::parse_json(&text).map_err(|e| e.to_string())?;
        fn add_item(j: &sdff::restore::JVal, out: &mut Vec<(String, i64)>) -> Result<(), String> {
            match j {
                sdff::restore::JVal::Obj(fields) => {
                    if let Some(changes) = j.get("changes").and_then(|v| v.as_arr()) {
                        for c in changes { add_item(c, out)?; }
                        return Ok(());
                    }
                    let nm = j.get("name").and_then(|v| v.as_str()).ok_or("spec 条目缺 name")?.to_string();
                    let cv = j.get("color").ok_or("spec 条目缺 color")?;
                    let col = match cv {
                        sdff::restore::JVal::Str(s) => sdff::restore_extra::parse_color_value(s)?,
                        sdff::restore::JVal::Num(n) => *n as i64,
                        _ => return Err("color 非法".into()),
                    };
                    out.push((nm, col));
                    Ok(())
                }
                sdff::restore::JVal::Arr(a) => { for c in a { add_item(c, out)?; } Ok(()) }
                _ => Err("spec 格式应为数组或对象".into()),
            }
        }
        add_item(&j, &mut changes)?;
    }
    let out = sdff::restore_extra::textcolor_apply(Path::new(src), Path::new(dst), &changes, has_flag(args, "--dry-run"))?;
    for l in &out.lines { println!("{l}"); }
    if let Some((p, t)) = out.log { std::fs::write(&p, t).map_err(|e| format!("{}: {e}", p.display()))?; }
    Ok(())
}

// ============================ SVG -> PNG（Chrome/Edge 无头模式） ============================

fn find_headless_browser() -> Option<PathBuf> {
    for envk in ["SDFF_BROWSER", "CHROME_PATH", "EDGE_PATH"] {
        if let Ok(v) = std::env::var(envk) {
            let p = PathBuf::from(v);
            if p.is_file() { return Some(p); }
        }
    }
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(pf) = std::env::var("ProgramFiles") {
        cands.push(PathBuf::from(&pf).join("Google\\Chrome\\Application\\chrome.exe"));
        cands.push(PathBuf::from(&pf).join("Microsoft\\Edge\\Application\\msedge.exe"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles(x86)") {
        cands.push(PathBuf::from(&pf).join("Google\\Chrome\\Application\\chrome.exe"));
        cands.push(PathBuf::from(&pf).join("Microsoft\\Edge\\Application\\msedge.exe"));
    }
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        cands.push(PathBuf::from(&la).join("Google\\Chrome\\Application\\chrome.exe"));
        cands.push(PathBuf::from(&la).join("Microsoft\\Edge\\Application\\msedge.exe"));
    }
    for c in ["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"] {
        cands.push(PathBuf::from(c));
    }
    for c in ["/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser", "/usr/bin/microsoft-edge"] {
        cands.push(PathBuf::from(c));
    }
    cands.into_iter().find(|p| p.is_file())
}

fn svg_size(svg: &str, ow: Option<u32>, oh: Option<u32>) -> (u32, u32) {
    let mut w = 1920u32; let mut h = 960u32;
    let head = &svg[..svg.len().min(800)];
    if let Some(i) = head.find("<svg") {
        let tag = &head[i..head[i..].find('>').map(|j| i + j).unwrap_or(head.len())];
        for (attr, slot) in [("width=\"", &mut w), ("height=\"", &mut h)] {
            if let Some(p) = tag.find(attr) {
                let rest = &tag[p + attr.len()..];
                let num: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
                if let Ok(v) = num.parse::<f64>() { if v > 0.0 { *slot = v.round() as u32; } }
            }
        }
    }
    (ow.unwrap_or(w), oh.unwrap_or(h))
}

fn file_url(p: &Path) -> String {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let s = abs.to_string_lossy().replace('\\', "/");
    let s = s.trim_start_matches('/');
    let mut out = String::from("file:///");
    for b in s.bytes() {
        let ok = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/' | b':');
        if ok { out.push(b as char); } else { out.push_str(&format!("%{b:02X}")); }
    }
    out
}

fn render_svg_to_png(svg: &str, out: &Path) -> Result<(u32, u32), String> {
    let (w, h) = svg_size(svg, None, None);
    let base = out.parent().filter(|p| !p.as_os_str().is_empty()).map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&base).map_err(|e| format!("创建输出目录失败: {e}"))?;
    let stamp = format!("{}_{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let svg_file = base.join(format!(".sdff_tmp_{stamp}.svg"));
    let shot = base.join(format!(".sdff_tmp_{stamp}.png"));
    let profile_root = base.join(".sdff_cache");
    std::fs::create_dir_all(&profile_root).map_err(|e| format!("创建浏览器缓存目录失败: {e}"))?;
    let res = (|| -> Result<(u32, u32), String> {
        std::fs::write(&svg_file, svg).map_err(|e| format!("写临时 SVG 失败: {e}"))?;
        let browser = find_headless_browser().ok_or("找不到 Chrome/Edge；可用环境变量 SDFF_BROWSER 指定可执行文件")?;
        let _ = std::process::Command::new(&browser)
            .arg("--headless=new")
            .arg("--disable-gpu")
            .arg("--no-sandbox")
            .arg("--hide-scrollbars")
            .arg("--no-first-run")
            .arg("--disable-extensions")
            .arg("--force-device-scale-factor=1")
            .arg(format!("--window-size={w},{h}"))
            .arg(format!("--user-data-dir={}", profile_root.display()))
            .arg(format!("--screenshot={}", shot.display()))
            .arg(file_url(&svg_file))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("启动浏览器失败 ({}): {e}", browser.display()))?;
        // 浏览器启动器会先返回，截图由浏览器进程异步写出：轮询等待文件落盘且大小稳定
        let start = std::time::Instant::now();
        let mut last_len = 0u64;
        while start.elapsed() < std::time::Duration::from_secs(25) {
            if let Ok(md) = std::fs::metadata(&shot) {
                let len = md.len();
                if len > 0 && len == last_len { break; }
                last_len = len;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        if !shot.is_file() {
            return Err("浏览器未生成 PNG（请确认 Chrome/Edge 可用，或设置 SDFF_BROWSER 指向浏览器 exe）".into());
        }
        if let Some(parent) = out.parent() { if !parent.as_os_str().is_empty() { std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?; } }
        if std::fs::rename(&shot, out).is_err() {
            std::fs::copy(&shot, out).map_err(|e| format!("{}: {e}", out.display()))?;
        }
        Ok((w, h))
    })();
    let _ = std::fs::remove_file(&svg_file);
    let _ = std::fs::remove_file(&shot);
    res
}
fn cmd_svg2png(args: &[String]) -> Result<(), String> {
    let pos = positionals(args);
    let (src, dst) = match (pos.first(), pos.get(1)) {
        (Some(a), Some(b)) => (a, b),
        _ => return Err("用法: sdff-cli svg2png <in.svg> <out.png> [--width W] [--height H]".into()),
    };
    let svg = std::fs::read_to_string(src).map_err(|e| format!("{src}: {e}"))?;
    let w = match opt_value(args, "--width") { Some(v) => Some(v.parse::<u32>().map_err(|_| "--width 非法")?), None => None };
    let h = match opt_value(args, "--height") { Some(v) => Some(v.parse::<u32>().map_err(|_| "--height 非法")?), None => None };
    let (bw, bh) = svg_size(&svg, w, h);
    // 若指定尺寸与 SVG 声明不同，注入 width/height 覆盖属性
    let svg2 = if (bw, bh) != svg_size(&svg, None, None) {
        let mut s = svg.clone();
        if let Some(i) = s.find("<svg") {
            if let Some(j0) = s[i..].find('>') {
                let j = i + j0;
                let mut tag = s[i..j].to_string();
                let pos_attr = tag.find("width=\"").map(|p| {
                    let rest = &tag[p + 7..];
                    p + 7 + rest.find('"').map(|q| q + 1).unwrap_or(0)
                });
                if let Some(p) = tag.find("width=\"") {
                    let e = tag[p + 7..].find('"').map(|q| p + 7 + q).unwrap_or(p + 7);
                    tag.replace_range(p + 7..e, &bw.to_string());
                } else { let _ = pos_attr; }
                if let Some(p) = tag.find("height=\"") {
                    let e = tag[p + 8..].find('"').map(|q| p + 8 + q).unwrap_or(p + 8);
                    tag.replace_range(p + 8..e, &bh.to_string());
                }
                s.replace_range(i..j, &tag);
            }
        }
        s
    } else { svg };
    let (rw, rh) = render_svg_to_png(&svg2, Path::new(dst))?;
    println!("{dst}  ({rw}x{rh}, {} B)", std::fs::metadata(dst).map(|m| m.len()).unwrap_or(0));
    Ok(())
}










