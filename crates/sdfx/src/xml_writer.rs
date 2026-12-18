//! SDFF → XML 写入器（`sdfx/xml_writer.py` 的 Rust 移植）：复刻 SDFF2XMLD.exe 输出。
//! 规则：gb2312 声明、CRLF 换行、TAB 缩进、Section 的 ture 拼写、仅 4+1 个字符转义、
//! `\n` 按文本模式展开为 `\r\n`、同名字段重复时保留最后一个。

use crate::container as c;

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("\r\n"),
            _ => out.push(ch),
        }
    }
    out
}

/// C printf("%g") 复刻：6 位有效数字，指数 3 位（e+006 / e-005）
pub fn fmt_g(v: f64) -> String {
    if v.is_nan() {
        return "nan".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "inf" } else { "-inf" }.into();
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let abs = v.abs();
    let exp = abs.log10().floor() as i32;
    if exp < -4 || exp >= 6 {
        let neg = v < 0.0;
        let s = format!("{:.5e}", abs); // mantissa e exp
        let (mant, e) = s.split_once('e').unwrap();
        let mant = trim_zeros(mant);
        let e: i32 = e.parse().unwrap();
        return format!("{}{}e{}{:03}", if neg { "-" } else { "" }, mant, if e < 0 { "-" } else { "+" }, e.abs());
    }
    let prec = (5 - exp).max(0) as usize;
    let s = format!("{:.*}", prec, v);
    trim_zeros(&s)
}

fn trim_zeros(s: &str) -> String {
    if s.contains('.') {
        let t = s.trim_end_matches('0').trim_end_matches('.');
        t.to_string()
    } else {
        s.to_string()
    }
}

fn fmt_double(v: f64) -> String {
    fmt_g(v)
}

fn fmt_scalar(tag: u8, value: &c::Value) -> String {
    match (tag, value) {
        (0x02, c::Value::Str(s)) => escape(s),
        (0x10, c::Value::Int(i)) => i.to_string(),
        (0x01, c::Value::Double(d)) => fmt_double(*d),
        (0x08, c::Value::Byte(b)) => (if *b != 0 { "true" } else { "false" }).to_string(),
        _ => String::new(),
    }
}

fn fmt_blob(blob: &c::Blob) -> String {
    let mut s = String::with_capacity(blob.data.len() * 2);
    for b in &blob.data {
        use std::fmt::Write;
        let _ = write!(s, "{b:02X}");
    }
    s
}

fn type_name(tag: u8) -> &'static str {
    match tag {
        0x10 => "16",
        0x01 => "1",
        0x08 => "8",
        0x02 => "2",
        0x05 => "5",
        0x03 => "3",
        0x04 => "4",
        _ => "?",
    }
}

fn dedupe(items: &[c::Item]) -> Vec<&c::Item> {
    // 同名字段：最后出现的胜出，但保留第一次出现的位置顺序（对齐 Python 实现）
    let mut last: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (i, it) in items.iter().enumerate() {
        last.insert(it.name.as_str(), i);
    }
    items
        .iter()
        .enumerate()
        .filter(|(i, it)| last.get(it.name.as_str()) == Some(i))
        .map(|(_, it)| it)
        .collect()
}

fn emit(
    out: &mut Vec<String>,
    node: &c::Container,
    depth: usize,
    section: &str,
    wrapper: &str,
    show_names: bool,
    indent: &str,
    class_orders: &std::collections::HashMap<String, Vec<String>>,
    schema_order: bool,
) {
    let pad = indent.repeat(depth);
    out.push(format!("{pad}<{wrapper}>"));
    let mut items = dedupe(&node.items);
    if schema_order {
        if let Some(cls) = items.iter().find_map(|it| match (&it.value, it.name.as_str()) {
            (c::Value::Blob(b), "clsid") if it.tag == 0x05 => Some(fmt_blob(b)),
            _ => None,
        }) {
            let key = format!("{section}|{cls}");
            if let Some(order) = class_orders.get(&key) {
                let pos_of = |n: &str| order.iter().position(|o| o == n).unwrap_or(order.len());
                items.sort_by_key(|it| pos_of(&it.name));
            }
        }
    }
    for it in items {
        let t = type_name(it.tag);
        let attr = if show_names {
            format!(" name=\"{}\"", escape(&it.name))
        } else {
            String::new()
        };
        match &it.value {
            c::Value::Container(sub) if it.tag == 0x03 || it.tag == 0x04 => {
                let inner = if it.tag == 0x03 { "Object" } else { "Array" };
                out.push(format!("{pad}{indent}<item{attr} type=\"{t}\">"));
                emit(out, sub, depth + 2, section, inner, it.tag == 0x03, indent, class_orders, schema_order);
                out.push(format!("{pad}{indent}</item>"));
            }
            c::Value::Blob(blob) if it.tag == 0x05 => {
                out.push(format!("{pad}{indent}<item{attr} type=\"5\">{}</item>", fmt_blob(blob)));
            }
            other => {
                out.push(format!(
                    "{pad}{indent}<item{attr} type=\"{t}\">{}</item>",
                    fmt_scalar(it.tag, other)
                ));
            }
        }
    }
    out.push(format!("{pad}</{wrapper}>"));
}

pub struct XmlWriter {
    pub schema_order: bool,
    pub class_orders: std::collections::HashMap<String, Vec<String>>,
    pub indent: String,
    pub newline: String,
    pub collapse_duplicates: bool,
}

impl Default for XmlWriter {
    fn default() -> Self {
        Self {
            schema_order: false,
            class_orders: Default::default(),
            indent: "\t".into(),
            newline: "\r\n".into(),
            collapse_duplicates: true,
        }
    }
}

impl XmlWriter {
    pub fn dumps(&self, doc: &c::Document, source_path: Option<&str>) -> String {
        let nl = &self.newline;
        let src = source_path
            .map(|s| s.to_string())
            .unwrap_or_else(|| doc.path.clone().unwrap_or_default());
        let mut out: Vec<String> = vec![
            "<?xml version=\"1.0\" encoding=\"gb2312\" ?>".into(),
            format!("<!-- exported from {src} by Sdff2Xml -->"),
            format!(
                "<SDFF uuid=\"{}\" time=\"{}\">",
                c::guid_text(&doc.guid),
                c::created_text(doc.filetime)
            ),
        ];
        for name in &doc.order {
            let st = doc.stream(name).unwrap();
            out.push(format!(
                "{}<Section name=\"{}\" compressed=\"{}\" protected=\"{}\">",
                self.indent,
                escape(name),
                if st.compressed() { "true" } else { "false" },
                if st.protected() { "ture" } else { "false" }
            ));
            emit(
                &mut out,
                &st.tree,
                2,
                name,
                "Object",
                true,
                &self.indent,
                &self.class_orders,
                self.schema_order,
            );
            out.push(format!("{}</Section>", self.indent));
        }
        out.push("</SDFF>".into());
        let mut text = out.join(nl);
        text.push_str(nl); // newline_at_eof
        text
    }

    /// 以 gb2312 写入字节：严格按 GB2312 双字节区（A1-F7 / A1-FE）编码，
    /// GB2312 之外的字符按 Python `encode("gb2312", "replace")` 语义替换为 `?`。
    pub fn dump_bytes(&self, doc: &c::Document, source_path: Option<&str>) -> Vec<u8> {
        let text = self.dumps(doc, source_path);
        let mut out: Vec<u8> = Vec::with_capacity(text.len());
        let mut buf = [0u8; 4];
        for ch in text.chars() {
            if ch.is_ascii() {
                out.push(ch as u8);
                continue;
            }
            let s = ch.encode_utf8(&mut buf);
            let (cow, _, had_errors) = encoding_rs::GBK.encode(s);
            let b = cow.as_ref();
            if !had_errors && b.len() == 2 && (0xA1..=0xF7).contains(&b[0]) && (0xA1..=0xFE).contains(&b[1]) {
                out.extend_from_slice(b);
            } else {
                out.push(b'?');
            }
        }
        out
    }
}

pub fn dumps(doc: &c::Document, source_path: Option<&str>) -> String {
    XmlWriter::default().dumps(doc, source_path)
}

pub fn write(doc: &c::Document, path: &str, source_path: Option<&str>) -> c::Result<()> {
    let bytes = XmlWriter::default().dump_bytes(doc, source_path);
    std::fs::write(path, bytes).map_err(|e| c::SdffError(format!("{path}: {e}")))
}