//! GBK 编解码（组态软件是简体中文 Windows 程序，属性名/字符串/字体名都是 GBK）。

use encoding_rs::GBK;

pub fn gbk_decode(bytes: &[u8]) -> String {
    let (cow, _enc, _had_errors) = GBK.decode(bytes);
    cow.into_owned()
}

pub fn gbk_encode(text: &str) -> Vec<u8> {
    let (cow, _enc, _had_errors) = GBK.encode(text);
    cow.into_owned()
}