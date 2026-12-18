//! SDFF → JSON 导出（`sdfx/json_writer.py` 的 Rust 移植）：UTF-8、缩进 2、
//! 保留类型信息与字段原始顺序，字节块给出 hex + int32/坐标点/LOGFONT 解读。

use crate::container as c;

#[derive(Debug, Clone)]
pub enum J {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

fn s(v: impl Into<String>) -> J {
    J::Str(v.into())
}

const TYPE_NAMES: fn(u8) -> &'static str = |tag| match tag {
    0x01 => "double",
    0x02 => "string",
    0x03 => "object",
    0x04 => "array",
    0x05 => "bytes",
    0x08 => "byte",
    0x10 => "int32",
    _ => "unknown",
};

fn blob_dict(blob: &c::Blob, field_name: &str) -> Vec<(String, J)> {
    let data = &blob.data;
    let mut out: Vec<(String, J)> = vec![
        ("type".into(), s("bytes")),
        ("flag".into(), J::Int(blob.flag as i64)),
        ("len".into(), J::Int(data.len() as i64)),
        (
            "hex".into(),
            s(data.iter().map(|b| format!("{b:02X}")).collect::<String>()),
        ),
    ];
    if !data.is_empty() && data.len() % 4 == 0 {
        let n = data.len() / 4;
        let ints: Vec<i32> = (0..n)
            .map(|i| i32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap()))
            .collect();
        out.push((
            "as_int32".into(),
            J::Arr(ints.iter().map(|&v| J::Int(v as i64)).collect()),
        ));
        if matches!(
            field_name,
            "arPoint" | "arPointRotate" | "pPoint" | "pRotatedPtn"
        ) && data.len() % 8 == 0
        {
            let pts = (0..n)
                .step_by(2)
                .map(|i| {
                    J::Obj(vec![
                        ("x".into(), J::Int(ints[i] as i64)),
                        ("y".into(), J::Int(ints[i + 1] as i64)),
                    ])
                })
                .collect();
            out.push(("as_points".into(), J::Arr(pts)));
        }
        if field_name == "logFont" && data.len() >= 0x3C {
            // Python 切片会按长度截断
            let raw = &data[0x28..(0x28 + 32).min(data.len())];
            let units: Vec<u16> = raw
                .chunks_exact(2)
                .map(|x| u16::from_le_bytes([x[0], x[1]]))
                .collect();
            let face = String::from_utf16_lossy(&units)
                .trim_end_matches('\0')
                .to_string();
            out.push((
                "logfont".into(),
                J::Obj(vec![
                    ("height".into(), J::Int(ints[0] as i64)),
                    ("width".into(), J::Int(ints[1] as i64)),
                    (
                        "weight".into(),
                        if n > 4 { J::Int(ints[4] as i64) } else { J::Null },
                    ),
                    ("face".into(), s(face)),
                ]),
            ));
        }
    }
    out
}

fn field_dict(it: &c::Item) -> J {
    let mut d: Vec<(String, J)> = vec![
        ("name".into(), s(it.name.clone())),
        ("type".into(), s(TYPE_NAMES(it.tag))),
    ];
    match &it.value {
        c::Value::Double(v) => d.push(("value".into(), J::Float(*v))),
        c::Value::Str(v) => d.push(("value".into(), s(v.clone()))),
        c::Value::Int(v) => d.push(("value".into(), J::Int(*v as i64))),
        c::Value::Byte(v) => {
            d.push(("value".into(), J::Bool(*v != 0)));
            d.push(("raw".into(), J::Int(*v as i64)));
        }
        c::Value::Blob(b) => {
            // 复刻 Python：d 初始有 "type": <tname>；update(blob_dict) 覆盖同键 "type" 位置不变，
            // 随后 pop("type") 再从末尾追加 "type": "bytes" —— 所以 type 落在 name 之后……不，
            // 实测 Python 输出顺序为 name, flag, len, hex, ..., type（type 在末尾）。
            d.retain(|(k, _)| k != "type");
            let mut bd: Vec<(String, J)> = blob_dict(b, &it.name)
                .into_iter()
                .filter(|(k, _)| k != "type")
                .collect();
            // Python dict.update 保持原位置：blob_dict 的其它键依次追加；最后 d["type"]="bytes"
            d.append(&mut bd);
            d.push(("type".into(), s("bytes")));
        }
        c::Value::Container(sub) => {
            d.push(("tag".into(), J::Int(it.tag as i64)));
            d.push(("fields".into(), node_to_list(sub)));
        }
    }
    J::Obj(d)
}

fn node_to_list(node: &c::Container) -> J {
    J::Arr(node.items.iter().map(field_dict).collect())
}

pub fn document_to_dict(doc: &c::Document) -> J {
    let meta = J::Obj(vec![
        (
            "source".into(),
            doc.path.clone().map(s).unwrap_or(J::Null),
        ),
        ("format".into(), s("SDFF")),
        ("uuid".into(), s(c::guid_text(&doc.guid))),
        (
            "uuid_raw_hex".into(),
            s(doc.guid.iter().map(|b| format!("{b:02X}")).collect::<String>()),
        ),
        ("created".into(), s(c::created_iso(doc.filetime))),
        ("created_text".into(), s(c::created_text(doc.filetime))),
        ("filetime".into(), J::Int(doc.filetime as i64)),
        ("file_size".into(), J::Null),
        ("stream_count".into(), J::Int(doc.order.len() as i64)),
    ]);
    let mut streams = Vec::new();
    for name in &doc.order {
        let st = doc.stream(name).unwrap();
        streams.push(J::Obj(vec![
            ("name".into(), s(name.clone())),
            ("offset".into(), J::Int(st.offset as i64)),
            ("flag".into(), J::Int(st.flag as i64)),
            ("compressed".into(), J::Bool(st.compressed())),
            ("protected".into(), J::Bool(st.protected())),
            ("usize".into(), J::Int(st.usize_ as i64)),
            ("stored_len".into(), J::Int(st.stored_len as i64)),
            ("fields".into(), node_to_list(&st.tree)),
        ]));
    }
    J::Obj(vec![("_meta".into(), meta), ("streams".into(), J::Arr(streams))])
}

fn escape_json_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn py_float(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    // Python repr(float)：最短可往返表示，整数也带 .0
    let s = format!("{:?}", v);
    s
}

fn write_json(v: &J, indent: usize, out: &mut String) {
    match v {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Int(i) => out.push_str(&i.to_string()),
        J::Float(f) => out.push_str(&py_float(*f)),
        J::Str(s) => escape_json_str(s, out),
        J::Arr(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            let pad = " ".repeat(indent + 2);
            for (i, it) in items.iter().enumerate() {
                out.push_str(&pad);
                write_json(it, indent + 2, out);
                if i + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&" ".repeat(indent));
            out.push(']');
        }
        J::Obj(pairs) => {
            if pairs.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            let pad = " ".repeat(indent + 2);
            for (i, (k, val)) in pairs.iter().enumerate() {
                out.push_str(&pad);
                escape_json_str(k, out);
                out.push_str(": ");
                write_json(val, indent + 2, out);
                if i + 1 < pairs.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&" ".repeat(indent));
            out.push('}');
        }
    }
}

pub fn dumps(doc: &c::Document) -> String {
    let mut out = String::new();
    write_json(&document_to_dict(doc), 0, &mut out);
    out
}

pub fn write(doc: &c::Document, path: &str) -> c::Result<()> {
    let mut text = dumps(doc);
    text.push('\n');
    std::fs::write(path, text).map_err(|e| c::SdffError(format!("{path}: {e}")))
}