//! 文字層：編碼解碼、OpenCC s2t、CJK 計數、共用泛稱黑名單、引文壓縮定位。

use anyhow::{Result, bail};
use std::sync::OnceLock;

/// 泛稱黑名單。記憶包關鍵字喚醒與實體提及交叉檢查共用同一份，
/// 避免稱謂詞誤喚醒或誤報排擠配額。
pub const GENERIC_NAMES: &[&str] = &[
    "大哥", "師傅", "師父", "前輩", "老師", "長老", "宗主", "掌門", "師兄", "師弟", "師姐", "師妹",
    "先生", "小姐", "公子", "大人", "陛下", "殿下", "將軍", "元帥", "國師", "聖主", "聖子", "聖女",
    "族長", "家主", "門主", "閣主", "樓主", "城主", "父親", "母親", "爺爺", "奶奶", "哥哥", "弟弟",
    "姐姐", "妹妹", "朋友", "道友", "小子", "丫頭", "老頭", "老者", "少年", "少女", "青年", "女子",
    "男子", "眾人", "弟子", "護衛", "侍女", "管家", "皇帝", "皇后", "太子", "公主", "王爺", "侯爺",
];

/// 名稱是否可用於掃描比對。單字與泛稱一律排除。
pub fn scannable(name: &str) -> bool {
    name.chars().count() >= 2 && !GENERIC_NAMES.contains(&name)
}

fn converter() -> &'static ferrous_opencc::OpenCC {
    static CC: OnceLock<ferrous_opencc::OpenCC> = OnceLock::new();
    CC.get_or_init(|| {
        ferrous_opencc::OpenCC::from_config(ferrous_opencc::config::BuiltinConfig::S2t)
            .expect("ferrous-opencc s2t 字典載入失敗")
    })
}

/// 引號正規化後做 OpenCC s2t。對齊 Python 版 core.clean。
pub fn clean(s: &str) -> String {
    let normalized: String = s
        .chars()
        .map(|c| match c {
            '“' => '「',
            '”' => '」',
            '‘' => '『',
            '’' => '』',
            other => other,
        })
        .collect();
    converter().convert(&normalized)
}

/// s2t 轉換並守衛長度不變。座標以 Unicode scalar 計，
/// 轉換前後 chars().count() 變動即錯誤停止，確保座標 1:1 對齊。
pub fn clean_checked(s: &str) -> Result<String> {
    let out = clean(s);
    if out.chars().count() != s.chars().count() {
        bail!("s2t 長度變動，無法安全對齊");
    }
    Ok(out)
}

/// 依編碼名稱解碼 bytes。支援 utf8、utf-8-sig 與 encoding_rs 全部標籤，
/// 含 gb18030。未知編碼回傳錯誤。
pub fn decode(bytes: &[u8], encoding: &str) -> Result<String> {
    let label = match encoding.to_ascii_lowercase().as_str() {
        "utf8" | "utf-8" | "utf-8-sig" => "utf-8",
        _ => encoding,
    };
    // 未指定編碼時自動偵測：UTF-8 嚴格解碼失敗改以 GB18030 解碼。
    if label == "utf-8" && std::str::from_utf8(bytes).is_err() {
        let (text, _, _) = encoding_rs::GB18030.decode(bytes);
        return Ok(text.into_owned());
    }
    let Some(enc) = encoding_rs::Encoding::for_label(label.as_bytes()) else {
        bail!("未知編碼 {encoding}");
    };
    let (text, _, _) = enc.decode(bytes);
    // encoding_rs 會剝除 BOM，Python utf8 解碼保留。補回以對齊座標。
    if label == "utf-8" && bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Ok(format!("\u{feff}{text}"));
    }
    Ok(text.into_owned())
}

/// 正規化編碼名稱，對齊 Python codecs.lookup().name 的常用結果。
pub fn encoding_name(encoding: &str) -> Result<String> {
    let lower = encoding.to_ascii_lowercase();
    let name = match lower.as_str() {
        "utf8" | "utf-8" | "utf-8-sig" => "utf-8".to_string(),
        "gb18030" => "gb18030".to_string(),
        "gbk" => "gbk".to_string(),
        "big5" => "big5".to_string(),
        _ => {
            let Some(enc) = encoding_rs::Encoding::for_label(encoding.as_bytes()) else {
                bail!("未知編碼 {encoding}");
            };
            enc.name().to_ascii_lowercase()
        }
    };
    Ok(name)
}

/// CJK 漢字計數，只計統一表意文字區段，對齊 Python 版 summary.CJK。
pub fn hanzi_count(text: &str) -> usize {
    text.chars().filter(|c| is_cjk(*c)).count()
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F)
}

/// 引文壓縮：去除空白，省略號正規化，回傳壓縮字串與每字元的原文座標。
/// 座標以 Unicode scalar 計，offset 為段落起始座標。
/// 對齊 Python 版 core.compact。
pub fn compact(s: &str, offset: usize) -> (String, Vec<(usize, usize)>) {
    let normalized: Vec<char> = s
        .chars()
        .map(|c| match c {
            '“' => '「',
            '”' => '」',
            '‘' => '『',
            '’' => '』',
            other => other,
        })
        .collect();
    let mut out = String::new();
    let mut pos = Vec::new();
    let mut i = 0;
    while i < normalized.len() {
        if normalized[i] == '.' && normalized[i..].starts_with(&['.', '.', '.']) {
            for _ in 0..3 {
                out.push('.');
                pos.push((offset + i, offset + i + 3));
            }
            i += 3;
        } else if normalized[i] == '…' {
            for _ in 0..3 {
                out.push('.');
                pos.push((offset + i, offset + i + 1));
            }
            i += 1;
        } else if normalized[i].is_whitespace() {
            i += 1;
        } else {
            out.push(normalized[i]);
            pos.push((offset + i, offset + i + 1));
            i += 1;
        }
    }
    (out, pos)
}

/// 取字元座標區間的子字串。
pub fn char_slice(chars: &[char], start: usize, end: usize) -> String {
    chars[start.min(chars.len())..end.min(chars.len())]
        .iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s2t_length_guard() {
        assert_eq!(clean_checked("风起了").unwrap(), "風起了");
        assert_eq!(clean("“灯”"), "「燈」");
    }

    #[test]
    fn hanzi_and_scannable() {
        assert_eq!(hanzi_count("陳長生abc123"), 3);
        assert!(!scannable("師傅"));
        assert!(!scannable("陳"));
        assert!(scannable("陳長生"));
    }

    #[test]
    fn compact_ellipsis() {
        let (text, pos) = compact("風 起了……", 10);
        assert_eq!(text, "風起了......");
        assert_eq!(pos[3], (14, 15));
    }
}
