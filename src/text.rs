//! 文字層：編碼解碼、OpenCC s2tw、CJK 計數、引文壓縮定位。

use anyhow::{Result, bail};
use std::sync::OnceLock;

/// 名稱是否可用於掃描比對。只排除單字，泛稱靠源頭分流與碰撞忽略處理，
/// 框架不寫死任何題材詞彙。
pub fn scannable(name: &str) -> bool {
    name.chars().count() >= 2
}

fn converter() -> &'static ferrous_opencc::OpenCC {
    static CC: OnceLock<ferrous_opencc::OpenCC> = OnceLock::new();
    CC.get_or_init(|| {
        ferrous_opencc::OpenCC::from_config(ferrous_opencc::config::BuiltinConfig::S2tw)
            .expect("ferrous-opencc s2tw 字典載入失敗")
    })
}

/// 引號正規化後做 OpenCC s2tw。對齊 Python 版 core.clean。
/// s2tw 會把契約詞「離開舞台」轉成異體「離開舞臺」，轉換後統一回舞台，
/// 兩種輸入寫法都收斂為同一輸出。其餘契約詞經 s2tw 不變，不另設對照。
/// 只處理契約短語，一般內文的舞臺不動，引文與批次原文仍逐字對齊。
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
    converter()
        .convert(&normalized)
        .replace("離開舞臺", "離開舞台")
}

/// 文件正規化：OpenCC s2tw 加全半形標點與引號統一。
/// 產出文件一律經此函數，子代理只管內容，字形與標點由程式保證。
/// 引號內文與程式碼區塊只做 s2tw，不動標點，引文才能與批次原文逐字對齊。
pub fn normalize(s: &str) -> String {
    let cleaned = clean(s);
    let mut out = String::with_capacity(cleaned.len());
    let mut in_fence = false;
    for line in cleaned.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            out.push_str(line);
        } else if in_fence {
            out.push_str(line);
        } else {
            out.push_str(&normalize_line(line));
        }
    }
    out
}

/// 單行標點正規化。半形標點在中文語境轉全形，全形英數字轉半形，
/// 直引號轉直角引號。引號內文原樣保留，URL 與英文詞內的標點不動。
fn normalize_line(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut quote_depth = 0usize;
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '「' | '『' => {
                quote_depth += 1;
                out.push(c);
            }
            '」' | '』' => {
                quote_depth = quote_depth.saturating_sub(1);
                out.push(c);
            }
            _ if quote_depth > 0 && c != '"' => out.push(c),
            // 全形英數字與空格轉半形，章號與 ID 格式統一。
            '０'..='９' | 'Ａ'..='Ｚ' | 'ａ'..='ｚ' => {
                out.push(char::from_u32(c as u32 - 0xFEE0).unwrap_or(c));
            }
            '　' => out.push(' '),
            '–' | '—'
                if chars
                    .get(i.wrapping_sub(1))
                    .is_some_and(|p| p.is_ascii_digit())
                    && chars.get(i + 1).is_some_and(|p| p.is_ascii_digit()) =>
            {
                out.push('-')
            }
            '"' => out.push(if quote_depth == 0 {
                quote_depth += 1;
                '「'
            } else {
                quote_depth = quote_depth.saturating_sub(1);
                '」'
            }),
            ',' | '.' | '!' | '?' | ';' | ':' | '(' | ')' => {
                let prev_cjk = chars[..i].iter().rev().find(|p| !p.is_whitespace());
                let next_cjk = chars[i + 1..].iter().find(|p| !p.is_whitespace());
                let cjk_context = prev_cjk.is_some_and(|p| is_cjk(*p) || "」』）".contains(*p))
                    || next_cjk.is_some_and(|p| is_cjk(*p));
                // 小數點、Ch. 縮寫與英文標點不轉。
                let ascii_context = prev_cjk.is_some_and(|p| p.is_ascii_alphanumeric())
                    && next_cjk.is_some_and(|p| p.is_ascii_alphanumeric());
                if cjk_context && !ascii_context {
                    out.push(match c {
                        ',' => '，',
                        '.' => '。',
                        '!' => '！',
                        '?' => '？',
                        ';' => '；',
                        ':' => '：',
                        '(' => '（',
                        _ => '）',
                    });
                } else {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// s2tw 轉換並守衛長度不變。座標以 Unicode scalar 計，
/// 轉換前後 chars().count() 變動即錯誤停止，確保座標 1:1 對齊。
pub fn clean_checked(s: &str) -> Result<String> {
    let out = clean(s);
    if out.chars().count() != s.chars().count() {
        bail!("s2tw 長度變動，無法安全對齊");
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

pub fn hanzi_count_chars(chars: &[char]) -> usize {
    chars.iter().filter(|c| is_cjk(**c)).count()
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
    fn s2tw_length_guard() {
        assert_eq!(clean_checked("风起了").unwrap(), "風起了");
        assert_eq!(clean("“灯”"), "「燈」");
    }

    #[test]
    fn contract_stage_word_unified_to_wutai() {
        // 兩種輸入寫法與簡體寫法都收斂為舞台，冪等。
        assert_eq!(clean("離開舞台"), "離開舞台");
        assert_eq!(clean("離開舞臺"), "離開舞台");
        assert_eq!(clean("离开舞台"), "離開舞台");
        assert_eq!(normalize("他離開舞臺了"), "他離開舞台了");
        assert_eq!(normalize(&normalize("他離開舞臺了")), "他離開舞台了");
        // 非契約短語的舞臺不動，避免改動一般內文與引文。
        assert_eq!(clean("舞臺上燈亮了"), "舞臺上燈亮了");
    }

    #[test]
    fn normalize_simplified_variant_and_punctuation() {
        // 簡體與異體字轉台灣正體，半形標點在中文語境轉全形。
        assert_eq!(normalize("风起了,灯亮了!"), "風起了，燈亮了！");
        assert_eq!(normalize("他说:好;走吧?"), "他說：好；走吧？");
        // 全形英數字轉半形，Ch. 縮寫與小數點不動。
        assert_eq!(normalize("Ｃｈ．１２３"), "Ch．123");
        assert_eq!(normalize("Ch. 5 到了"), "Ch. 5 到了");
        assert_eq!(normalize("比例 1.5 倍"), "比例 1.5 倍");
        // 直引號轉直角引號，引文內半形標點原樣保留。
        assert_eq!(normalize("他说\"走吧,快\"。"), "他說「走吧,快」。");
        assert_eq!(normalize("「走吧,快」他說,"), "「走吧,快」他說，");
        // 程式碼區塊不動標點。
        assert_eq!(normalize("```\na,b\n```\n"), "```\na,b\n```\n");
        // 冪等：正規化兩次結果相同。
        let once = normalize("风起了,灯亮了!他说\"走\"。");
        assert_eq!(normalize(&once), once);
    }

    #[test]
    fn hanzi_and_scannable() {
        assert_eq!(hanzi_count("陳長生abc123"), 3);
        assert!(scannable("師傅"));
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
