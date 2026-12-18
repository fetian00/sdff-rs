# sdff-rs — SUPCON DCS 工具集 Rust 重构

用 Rust 重写的 SUPCON VisualField `.pic` / `.template` 处理核心，目标是把 `sdff` 做成一个足够完整的核心库，让原有各 Python 工具（快速解析 / 模板处理 / 线段修改 / 字体修改 / 3IN1 / PIC 画板）的核心能力都只依赖它实现。

> 原 `C:\Users\Lenovo\Desktop\Supcon\工具` 下的 Python 代码**未做任何改动**，本工程为独立目录。

## 工作区结构

```
sdff-rs/
├─ Cargo.toml                 # workspace（release: opt-level=2, lto=thin, strip）
└─ crates/
   ├─ sdff/                   # 核心库：解析 / 写回 / 渲染 / 编辑 / 业务工具
   │  └─ src/
   │     ├─ container.rs      # SDFF 容器、TLV 解析与写回（保留头/目录项/尾部，未改流复用原始负载）
   │     ├─ gbk.rs            # GBK 编解码（encoding_rs）
   │     ├─ shapes.rs         # 图元遍历、bbox、位号台账 extract_page / referenced_tags
   │     ├─ render.rs         # 场景 → SVG（整份 render.py 移植）
   │     ├─ edit.rs           # EditSession：路径寻址、事务、undo/redo、校验、另存 .ai_draft
   │     ├─ embedded.rs       # Image 流内嵌位图读取 / 替换 / 删除
   │     ├─ ole2.rs           # OLE2(CFB) 模板解析（只读）
   │     ├─ template.rs       # 模板处理：改色 / 去渐变 / 去 3D 化 / 光栅 keep|remove|replace
   │     ├─ font.rs           # 字体修改：无损只替换 Shape 流负载 + 回读校验
   │     ├─ tools.rs          # 线段修改、快速解析（OA 文件夹提取）、3IN1 流水线
   │     └─ lib.rs
   ├─ sdfx/                   # 原厂 SDFF2XMLD 导出复刻（sdff 之上的独立 crate）
   │  └─ src/{container,xml_writer,json_writer}.rs
   └─ sdff-cli/               # 命令行入口（手写参数解析，无 clap）
      └─ src/main.rs
```

依赖只有 `flate2`（zlib）和 `encoding_rs`（GBK）。

## 构建与运行

需要 Rust 工具链（rustup，stable）。本机安装路径：`%USERPROFILE%\.cargo\bin`。

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
cd C:\Users\Lenovo\Desktop\Supcon\sdff-rs
cargo build --release
.\target\release\sdff-cli.exe --help
```

已构建产物：`target/release/sdff-cli.exe`（约 1.1 MB，strip 后），调试版在 `target/debug/`。

## 与原 Python 工具的对应关系

| 原工具 | 核心 API（`sdff` / `sdfx`） | CLI 子命令 |
|---|---|---|
| 快速解析 | `tools::find_oa_nodes` / `tools::extract_project_folders` | `extract <root...> -o <outdir> [--folders ...] [--dry-run]` |
| 线段修改 | `tools::line_styles` / `tools::apply_line_mapping` / `tools::modify_lines_file` | `lines <file...> -o <outdir> --set "#AABBCC:2=#112233:3"` |
| 字体修改 | `font::apply_fonts` / `font::replace_shape_stream` / `font::process_file` | `font <file...> -o <outdir> [--face 黑体] [--size 14] [--bold\|--regular]` |
| 模板处理 | `template::apply_color_fields` / `flatten_3d` / `remove_gradient_fields` / `process_template`；`embedded::{flatten_bitmap,recolor_3d_to_flat,recolor_bitmap}` | `template color <tpl> --out <dir> [--colors ...] [--flatten-3d] [--remove-gradient] [--raster keep\|recolor\|remove\|replace\|render --threshold 200]` |
| 位号规范 | `tag_norm::{split_tag,format_tags,canonical_tag,scan_pic,normalize_doc,normalize_pic}` | `norm <file\|dir> --scan [--json]`；`norm <file\|dir> -o <outdir> --prefix X --prefix-sep hyphen\|underscore\|none --number-sep ... [--json]` |
| 3IN1 | `tools::apply_line_and_font` | `3in1 <file...> -o <outdir> --set ... --face ... --size ... --bold` |
| PIC 画板（核心） | `container::{load,loads,dumps,write}`、`edit::EditSession`、`render::{to_svg,to_atlas}`、`embedded::*` | `info` / `render` / `roundtrip` |
| sdfx XML/JSON 导出 | `sdfx::xml_writer::XmlWriter`、`sdfx::json_writer`、`sdfx::container` | `xml <file> [-o out.xml]`、`json <file> [-o out.json]` |
| 换模板型号（skill） | `restore::{list_panels,tpl_metrics,swap_apply}` | `swaptpl list <pic> [-v]`；`swaptpl check A B --lib <dir>`；`swaptpl apply <pic> --dst out --map FROM=TO [--names ...] [--where ...] [--force] [--dry-run]` |
| 调节阀绑定（skill） | `restore::{valves_spec_json,valves_apply}` | `valves spec --pic X --prefix P --out spec.json`；`valves apply --spec spec.json [--dst out.pic] [--dry-run]` |
| 面板批量绑定（skill） | `restore::{bind_panels_spec_json,bind_panels_apply}` | `bindp spec --pic X --prefix P --out spec.json`；`bindp apply --spec spec.json [--dst out.pic] [--dry-run]` |
| AI 显示名修正（skill） | `restore::{norm_ai_name,fix_ai_names_apply}` | `fixai <src.pic> <dst.pic> [prefix] [--dry-run]` |
| DIO 开关阀绑定（skill） | `restore::bind_dio_apply` | `binddio <in.pic> <out.pic> <prefix> [skip=A,B] [label_prefix=XV,HV] [dx=20] [dmin=10] [dmax=50] [dry=1] [nolog=1]` |
| 面板避让（skill） | `restore_extra::avoid_layout` | `avoid <src> <dst> [--limit 12] [--scales 1.0,0.97,0.94] [--no-scale] [--only-bad] [--out-log f]` |
| 静态文字颜色（skill） | `restore_extra::textcolor_apply` | `textcolor <src> <dst> --set Name=#RRGGBB [--set ...] [--spec f] [--dry-run]` |
| 补面板（skill） | `restore_extra::fix_panels_{scan,apply}` | `fixpanel scan <pic> --out spec.json`；`fixpanel apply <spec.json> [--dst out.pic] [--dry-run]` |
| 机泵替换（skill） | `restore_extra::swap_motor` | `motor apply <spec.json> [--dst out.pic] [--dry-run]` |
| 状态块识别/替换（skill） | `restore_extra::swap_block_{scan,apply}` | `block scan <pic> [--out f]`；`block apply <spec.json> [--dst out.pic] [--dry-run]` |
| 液位柱生成（skill） | `restore_extra::gen_vbar_{scan,apply}` | `vbar scan <pic> [--out f]`；`vbar apply <spec.json> [--lib dir] [--dst out.pic] [--dry-run]` |
| 面板缩放统一（skill） | `restore_extra::uniform_panel_scale` | `panelscale <src> <dst> [--scale-w N] [--scale-h N]` |
| 删堆叠乱码（skill） | `restore_extra::del_stacked` | `delstack <src> <dst> [--extra A,B] [--report f]` |
| 布局体检（skill） | `restore_extra::audit_layout` | `audit <pic>` |
| 槽位导出（skill） | `restore_extra::slotdump` | `slotdump <pic> [--stats]` |
| 交付自检（skill） | `restore_extra::deliver_check` | `deliv <pic> [--expect f] [--strict] [--json out]` |
| 原图/成品校验（skill） | `restore_extra::verify_pic` | `verify <orig.pic> <out.pic>` |
| 图元清单/全量导出（skill） | `restore_extra::{pic_inventory,pic_dump}` | `inventory <pic>`；`picdump <pic>` |

所有会改内容的命令都**写入新文件/新目录，绝不覆盖源文件**。

### CLI 速查

```powershell
sdff-cli info 605.pic                       # 摘要：格式/流/图元数/位号数
sdff-cli render 605.pic -o out.svg --no-datalink --ref-dir "UserTemplate目录"
sdff-cli render 605.pic -o out.png --no-datalink --ref-dir "UserTemplate目录"   # 输出 .png 时自动转 PNG（1920x960）
sdff-cli svg2png in.svg out.png [--width W] [--height H]                        # 已有 SVG 转 PNG
sdff-cli xml 605.pic -o 605.xml             # 复刻 SDFF2XMLD.exe
sdff-cli json 605.pic -o 605.json
sdff-cli tags 605.pic [--json]              # 位号绑定台账
sdff-cli roundtrip 605.pic                  # 验证 loads→dumps 字节一致性
```

## 对拍验证结果（Rust ↔ Python）

样本：`产出文件\.work\605\605.pic`（23720 B）、`605\24_roundtrip.template`（8925 B），以及产出目录里体积最大的 4 个 `.pic`（72KB/64KB/58KB/52KB）。

| 项目 | 结果 |
|---|---|
| `roundtrip 605.pic` | **字节一致**（23720 → 23720） |
| `xml` | `.pic`（208442 B）与 `.template`（335853 B）均与 Python `sdfx.xml_writer` **逐字节一致** |
| `json` | `605.pic` 输出 25751 行与 Python `sdfx.json_writer` **逐行一致** |
| `render --no-datalink` | `605.pic`、`.template` 及 4 个大样本 `.pic` 的 SVG 与 Python `render.to_svg(show_embedded=False, debug_datalink=False)` **逐字节一致** |
| `lines` | 修改后解析流（streams）与 Python `apply_to_document + write` **语义一致** |
| `font` | 与原文件相比除 Shape 流外其余流逐字节不变；Shape 解压后与 Python `font_batch.process_file` **逐字节一致** |
| `template color` / `--remove-gradient` | 输出 streams 与 Python `process_template` 一致 |
| `template color --raster recolor` | 缩略图 BMP 像素与 Python `recolor_3d_to_flat` 逐字节一致 |
| `norm`（位号规范） | fixture.pic 扫描 7 面板一致；默认及 `--prefix 2121 --prefix-sep underscore --number-sep underscore` 下统计值一致，解压后各流（Shape/Tag）与 Python `tag_norm.normalize_pic` **逐字节一致** |
| `extract` | 与 Python `extract_oa_nodes` 复制结果目录树逐文件一致 |
| `3in1` | 与「先 lines 再 font」结果 streams 一致 |
| `swaptpl`（换模板） | `list` 与 Python `swap_template.py list` 对 `588.orig.pic` 逐行一致；`apply`（12valve FL→FC 四向）解压后各流与 Python 及夹具 `2.fl2fc.pic` **逐字节一致** |
| `valves`（调节阀） | `spec` 25 行与 Python `bind_valves.py spec` 完全一致；`apply` 用 `588/valve_spec.json` 产物各流与 `588.valves.pic` **逐字节一致** |
| `bindp`（面板绑定） | `spec` 136 条（可绑 83/跳过 53）与 Python `bind_panels.py spec` 完全一致；`apply` 产物各流与 Python **逐字节一致** |
| `fixai`（AI 显示名） | `655.orig.pic` 产物各流与 Python `fix_ai_names.py` **逐字节一致** |
| `binddio`（DIO） | `588.fixed.pic label_prefix=XV,HV` 绑定 3 个，产物各流与 Python `bind_dio.py` **逐字节一致** |
| `avoid` | `588.orig.pic` 调整 28 块，产出解压各流与 Python `avoid_layout.py` **逐字节一致**，移动日志 JSON 完全一致 |
| `textcolor` | `588.orig.pic` 改 `Text590/Text591` 的 `fontColor` 后 verify 仅 2 处目标字段变化，源文件无损 |
| `fixpanel` | `623.orig.pic` scan 7 格与 Python `fix_panels.py scan` JSON 完全一致；单格 apply 产物各流与 Python **逐字节一致**，panellog 语义一致（含 lastID 101→324） |
| `motor apply` | `655/motor_spec.json` 产物解压各流与 Python `swap_motor.py` **逐字节一致**（21 台，lastID 101→324） |
| `vbar apply` | `655/vbar_spec.json` 产物各流与 Python `gen_vbar.py` 及夹具 `655.vbar.pic` **逐字节一致** |
| `panelscale` | `588.orig.pic --scale-w 1.0` 产物各流与 Python `uniform_panel_scale.py` **逐字节一致**（85 面板，改 0 处） |
| `delstack` | `588.orig.pic` 删 1 条（Text595），产物各流与 Python `del_stacked.py` **逐字节一致** |
| `slotdump` | `588.orig.pic` 137 行与 Python `slotdump.py` **逐行一致**；`--stats` 各类型已绑/未绑与 Tag 统计一致 |
| `deliv` | `588.orig.pic --json` 与 Python `deliver_check.py` 的 count/subtype/unbound/detail **语义完全一致** |
| `verify` | 与 Python `verify.py` 的 round-trip、段落比对、节点增删改计数与字段差异一致（本次 173 处，名称前缀 P:/N: 差异为内部标识） |
| `audit` | 与 Python `audit_layout.py` 的面板/文字/线段计数、9 个压字面板、22 个压线面板（32 段）、7 对互叠一致 |
| `picdump` | 897 个节点 JSON 逐节点字段值与 Python `pic_dump.py` **一致** |

> 压缩后端差异：Rust 用 `flate2`，Python 用 `zlib`。凡是**重新压缩**过的流（被修改的流/重写整文件时），字节长度可能与 Python 输出略有不同，但解压后的语义完全一致；未被改动的文件 roundtrip 逐字节一致。

## 未移植 / 已知差异

- **模板光栅 `render`**：Rust 侧无 Chrome/Headless 浏览器，`--raster render` 与 Python 在无浏览器时一致，降级为 `recolor` 像素拍平（阈值 `--threshold`，默认 200）；`recolor` / `remove` / `replace`（.bmp）均可用。`replace` 仅收标准 BMP（不做 PNG/JPG 转换）。
- **渲染内嵌位图面板**：`render.rs` 不画 Image 流内嵌 BMP 的右侧并排面板（Python `show_embedded=True` 行为），其余 SVG 元素与 Python 完全一致（`--no-datalink` 下逐字节一致）。
- **OLE2 模板**：`ole2.rs` 可解析（流、目录项、Shape 记录），但写回未实现——与 Python 版一致（OLE2 只读，拒绝修改）。
- **位号规范**已移植规则引擎与 Tag 流重写（独立重复键保留 TLV 读写，语义对齐 Python `sdf_writer`）；GUI 里的人工映射弹窗未做，CLI 提供 `--prefix/--prefix-sep/--number-sep` 与 `--json` 输出。
- **字体修改**范围与 Python `font_batch.py` 一致：仅 SDFF 格式的 `.pic`，输出文件重名时自动追加 ` (2)`、` (3)`。
- 凡重新压缩过的流（被修改的流/重写整文件时），Rust `flate2` 与 Python `zlib` 的压缩字节长度可能略有不同，解压后语义完全一致；未改动的文件 roundtrip 逐字节一致。
- `ole2.rs` 有一个无害的编译告警（`color_found` 赋值未读）。
- skill 脚本已移植（第一批）：`slotspec` / `swap_template` / `bind_valves` / `bind_panels` / `fix_ai_names` / `bind_dio`（对应 `swaptpl`、`valves`、`bindp`、`fixai`、`binddio`）。
- skill 脚本已移植（第二批）：`swap_motor`、`swap_block`（scan/apply）、`gen_vbar`（scan/apply）、`uniform_panel_scale`、`del_stacked`、`audit_layout`、`deliver_check`、`verify`、`slotdump`、`pic_inventory`、`pic_dump`（对应 `motor`、`block`、`vbar`、`panelscale`、`delstack`、`audit`、`deliv`、`verify`、`slotdump`、`inventory`、`picdump`）。`fix_panels`（补面板）经核对源码并不依赖截图匹配，已按纯坐标逻辑移植并对拍（`fixpanel`）。其中 `swap_block` / `gen_vbar` 因无独立夹具，`apply` 逻辑按 Python 源码对齐并用 `gen_vbar` 夹具对拍，`block scan` 已实跑验证。
`avoid_layout`（`avoid`）与静态文字颜色（`textcolor`）也已移植并对拍，核心还原流程已齐。
- skill 尚未移植：`preview_slots`、`valve_sheet`、`render2`、`rottext`、`calib`、`scan_burnin`、`textsheet`、`ink_color` 等图像/可视化辅助脚本（依赖 PIL/numpy，多为截图取色、看图核对和标定用途）；Rust 侧提供 `render` 输出 SVG/PNG 预览（PNG 经本机 Chrome/Edge 无头模式渲染，`--no-sandbox`；无浏览器时可用 `SDFF_BROWSER` 指定；会在输出目录生成 `.sdff_cache` 浏览器缓存目录）。


