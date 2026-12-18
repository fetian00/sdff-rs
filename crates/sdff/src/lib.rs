//! # sdff — SUPCON 组态画面 SDFF (.pic / .template) 核心库（Rust 版）
//!
//! 与 Python 版 `工具/_shared/sdff` 同构的分层设计，任一工具都能只依赖本库实现：
//!
//! | 层 | 模块 | 对应 Python | 用途 |
//! |---|---|---|---|
//! | L1 容器 | [`container`] | `container.py` | OLE2 包围的 SDFF 容器 + TLV 属性树解析 / 写回（保留头部、目录项、尾部，未改流逐字节复用） |
//! | L1 容器 | [`ole2`] | `ole2_parser.py` | 老版本 OLE2 CFB 模板只读解析 |
//! | L2 模型 | [`shapes`] | `shapes.py` | 图元树遍历、bbox、位号绑定抽取、静态文字 |
//! | L2 模型 | [`render`] | `render.py` | 文档 → SVG 渲染（模板感知、色阶、网纹、RefTemplate 展开、DataLink 框、图集） |
//! | L2 模型 | [`embedded`] | `embedded.py` | Image 流内嵌 BMP 的提取 / 替换 / 删除 |
//! | L3 编辑 | [`edit`] | `edit.py` | EditSession：语义改写 + 事务 + undo/redo + 校验 + 草稿副本 |
//! | L3 编辑 | [`font`] | 字体修改 `font_batch.py` | 只重写 Shape 流负载的批量改字体（无损） |
//! | L3 编辑 | [`template`] | 模板处理 `template_ops.py` | 颜色字段批量改色 / 去 3D 化 / 删渐变字段 / 写副本校验 |
//! | 工具 API | [`tools`] | 快速解析 / 线段修改 / 3IN1 | 按各工具语义封装的高层 API |
//! | 工具 API | [`tag_norm`] | 位号规范 `tag_norm.py` + `sdf_writer.py` | 位号规则引擎 + 重复键保留 TLV 读写（规范化 / 扫描 / Tag 流重写） |
//!
//! 另有配套 crate：`sdfx`（严格复刻原厂的 SDFF↔XML/JSON 导出）与 `sdff-cli`（命令行工具）。

pub mod container;
pub mod edit;
pub mod embedded;
pub mod font;
pub mod gbk;
pub mod ole2;
pub mod render;
pub mod restore;
pub mod restore_extra;
pub mod shapes;
pub mod tag_norm;
pub mod template;
pub mod tools;

pub use container::{
    deflate, dumps, dumps_with, inflate, load, loads, parse_stream, read_raw_streams, write,
    write_with, ArrayVal, Document, Result, SdffError, Value,
};
pub use edit::EditSession;
pub use render::{to_atlas, to_svg, RenderOptions};
