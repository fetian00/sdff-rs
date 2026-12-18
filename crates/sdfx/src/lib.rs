//! # sdfx — SDFF → XML / JSON 精确导出（Rust 版）
//!
//! 与 `工具/_shared/sdfx` 同口径：精确按目录项长度切流、flag 位语义、
//! XML 复刻原厂 SDFF2XMLD.exe（gb2312、CRLF、TAB、`ture` 拼写、字段去重取最后），
//! JSON 保留类型与原始顺序。

pub mod container;
pub mod json_writer;
pub mod xml_writer;

pub use container::{load, loads, Document, Result, SdffError, Stream};