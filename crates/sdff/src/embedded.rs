//! 内嵌位图（Image 流）的提取与替换（`embedded.py` 的 Rust 移植）。
//!
//! SDFF 的 Image 流里存的是容器 `Array`：**前 4 字节是 BMP 字节数**（u32 LE），
//! 后面紧跟标准 BMP 文件字节。它只是模板预览缩略图，不影响矢量绘制。

use crate::container::{ArrayVal, Document, Result, SdffError, Value};

pub const SIZE_PREFIX: usize = 4;

#[derive(Debug, Clone)]
pub struct BitmapRef {
    pub stream: String,
    pub path: String,
    pub array: ArrayVal,
}

fn walk_arrays(node: &Value, path: &str, out: &mut Vec<(String, ArrayVal)>) {
    match node {
        Value::Array(arr) => out.push((path.to_string(), arr.clone())),
        Value::Container { items, .. } => {
            for (k, v) in items {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}/{k}")
                };
                walk_arrays(v, &p, out);
            }
        }
        _ => {}
    }
}

/// 遍历文档里所有内嵌位图
pub fn iter_bitmaps(doc: &Document) -> Vec<BitmapRef> {
    let mut out = Vec::new();
    for (name, value) in &doc.streams {
        let mut found = Vec::new();
        walk_arrays(value, "", &mut found);
        for (path, arr) in found {
            let d = &arr.data;
            if d.len() > SIZE_PREFIX && &d[SIZE_PREFIX..SIZE_PREFIX + 2] == b"BM" {
                out.push(BitmapRef {
                    stream: name.clone(),
                    path,
                    array: arr,
                });
            }
        }
    }
    out
}

/// Array → 标准 BMP 字节（去掉 4 字节长度前缀）
pub fn bitmap_bytes(arr: &ArrayVal) -> &[u8] {
    &arr.data[SIZE_PREFIX.min(arr.data.len())..]
}

/// BMP 头里的声明文件大小
pub fn bmp_size(bmp: &[u8]) -> i32 {
    if bmp.len() >= 6 {
        u32::from_le_bytes(bmp[2..6].try_into().unwrap()) as i32
    } else {
        -1
    }
}

/// 解析 BMP 头里的 (宽, 高绝对值)
pub fn bmp_dims(bmp: &[u8]) -> (i32, i32) {
    if bmp.len() >= 26 {
        let w = i32::from_le_bytes(bmp[18..22].try_into().unwrap());
        let h = i32::from_le_bytes(bmp[22..26].try_into().unwrap()).abs();
        (w, h)
    } else {
        (0, 0)
    }
}

fn set_at<'a>(node: &'a mut Value, keys: &[&str], new: Value) -> Result<()> {
    if keys.is_empty() {
        return Err(SdffError("set_bitmap: 空路径".into()));
    }
    if keys.len() == 1 {
        let Some(items) = node.items_mut() else {
            return Err(SdffError(format!("set_bitmap: {node:?} 不是容器")));
        };
        let key = keys[0];
        if let Some(slot) = items.iter_mut().find(|(k, _)| k == key) {
            slot.1 = new;
            return Ok(());
        }
        return Err(SdffError(format!("set_bitmap: 找不到 {key:?}")));
    }
    let Some(child) = node.get_mut(keys[0]) else {
        return Err(SdffError(format!("set_bitmap: 找不到 {:?}", keys[0])));
    };
    set_at(child, &keys[1..], new)
}

/// 把 stream_name 流里 path 处的位图替换为标准 BMP 字节（自动写入长度前缀）
pub fn set_bitmap(doc: &mut Document, stream_name: &str, path: &str, new_bmp: &[u8]) -> Result<()> {
    let keys: Vec<&str> = if path.is_empty() { vec![] } else { path.split('/').collect() };
    let stream = doc
        .get_stream_mut(stream_name)
        .ok_or_else(|| SdffError(format!("set_bitmap: 找不到流 {stream_name}")))?;
    // 找到旧数组的 flag
    let mut node: &Value = stream;
    for k in &keys {
        node = node
            .get(k)
            .ok_or_else(|| SdffError(format!("set_bitmap: 找不到路径 {path}")))?;
    }
    let flag = node.as_array().map(|a| a.flag).unwrap_or(0);
    let mut data = Vec::with_capacity(SIZE_PREFIX + new_bmp.len());
    data.extend_from_slice(&(new_bmp.len() as u32).to_le_bytes());
    data.extend_from_slice(new_bmp);
    set_at(stream, &keys, Value::Array(ArrayVal::new(flag, data)))
}

/// 删除 Image 流，返回删除的流数（0 或 1）
pub fn remove_bitmaps(doc: &mut Document) -> usize {
    usize::from(doc.remove_stream("Image"))
}

/// 解析 BMP 关键几何参数 → (数据偏移, 宽, 高, 位深, 行字节数, 每像素字节)
pub fn bmp_geometry(bmp: &[u8]) -> Option<(usize, usize, usize, u16, usize, usize)> {
    if bmp.len() < 30 || &bmp[..2] != b"BM" {
        return None;
    }
    let off = u32::from_le_bytes(bmp[10..14].try_into().unwrap()) as usize;
    let w = i32::from_le_bytes(bmp[18..22].try_into().unwrap());
    let h = i32::from_le_bytes(bmp[22..26].try_into().unwrap()).unsigned_abs() as usize;
    let bpp = u16::from_le_bytes(bmp[28..30].try_into().unwrap());
    if w <= 0 {
        return None;
    }
    let w = w as usize;
    let row_bytes = ((w * bpp as usize + 31) / 32) * 4;
    Some((off, w, h, bpp, row_bytes, bpp as usize / 8))
}

/// BT.601 亮度（0~255）
pub fn luma(r: u8, g: u8, b: u8) -> f64 {
    0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64
}

/// 按 RGB 精确/近似匹配替换 BMP 像素颜色：
/// map = [((r,g,b), (r,g,b))...]；tolerance 为通道最大偏差。返回 (新 BMP, 改动像素数)
pub fn recolor_bitmap(
    bmp: &[u8],
    map: &[([u8; 3], [u8; 3])],
    tolerance: i32,
) -> (Vec<u8>, usize) {
    let Some((off, w, h, _bpp, row_bytes, px_bytes)) = bmp_geometry(bmp) else {
        return (bmp.to_vec(), 0);
    };
    if px_bytes < 3 {
        return (bmp.to_vec(), 0);
    }
    let mut buf = bmp.to_vec();
    let mut changed = 0usize;
    for y in 0..h {
        for x in 0..w {
            let base = off + y * row_bytes + x * px_bytes;
            if base + 3 > buf.len() {
                continue;
            }
            let (b, g, r) = (buf[base], buf[base + 1], buf[base + 2]);
            for (old, new) in map {
                if (r as i32 - old[0] as i32).abs() <= tolerance
                    && (g as i32 - old[1] as i32).abs() <= tolerance
                    && (b as i32 - old[2] as i32).abs() <= tolerance
                {
                    buf[base] = new[2];
                    buf[base + 1] = new[1];
                    buf[base + 2] = new[0];
                    changed += 1;
                    break;
                }
            }
        }
    }
    (buf, changed)
}

/// 把亮度 ≥ threshold 的像素统一刷成 target 色（默认白），用于消除 3D 渐变。
/// 返回 (新 BMP 字节, 改动像素数)。BMP 尺寸/格式不变。
pub fn flatten_bitmap(bmp: &[u8], threshold: f64, target: [u8; 3]) -> (Vec<u8>, usize) {
    let Some((off, w, h, _bpp, row_bytes, px_bytes)) = bmp_geometry(bmp) else {
        return (bmp.to_vec(), 0);
    };
    if px_bytes < 3 {
        return (bmp.to_vec(), 0);
    }
    let mut buf = bmp.to_vec();
    let mut changed = 0usize;
    let [tr, tg, tb] = target;
    for y in 0..h {
        for x in 0..w {
            let base = off + y * row_bytes + x * px_bytes;
            if base + 3 > buf.len() {
                continue;
            }
            let (b, g, r) = (buf[base], buf[base + 1], buf[base + 2]);
            if luma(r, g, b) >= threshold {
                buf[base] = tb;
                buf[base + 1] = tg;
                buf[base + 2] = tr;
                changed += 1;
            }
        }
    }
    (buf, changed)
}

/// 去 3D 化缩略图拍平（recolor_3d_to_flat 的等价实现，阈值默认 200）
pub fn recolor_3d_to_flat(bmp: &[u8], threshold: f64) -> (Vec<u8>, usize) {
    flatten_bitmap(bmp, threshold, [255, 255, 255])
}