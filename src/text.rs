//! 文字層：編碼解碼、四分法字集閘門、CJK 計數、引文壓縮定位。
//!
//! 繁簡處理不跑 OpenCC s2tw 全文轉換。對已是繁體的文字跑 s2tw，
//! STPhrases 詞組失配退回單字表，會把正確繁體洗壞（東征變東徵、
//! 獲准變獲準、亞爾伯里奇變亞爾伯裡奇）。改用四分法字集閘門，
//! 字集由 scripts/gen_char_tables.py 自 OpenCC 官方字典推導：
//! 純簡體一對一字自動轉換，純異體字自動統一台灣正體，純簡體
//! 一對多字嚴禁盲轉由 check 攔截退回，繁簡共用重疊字本身是合法
//! 繁體禁止單字轉換。語意消歧歸 LLM，程式只做無歧義字形清洗。

use anyhow::{Result, bail};
mod tables;

/// 名稱是否可用於掃描比對。只排除單字，泛稱靠源頭分流與碰撞忽略處理，
/// 框架不寫死任何題材詞彙。
pub fn scannable(name: &str) -> bool {
    name.chars().count() >= 2
}

fn lookup(table: &[(char, char)], c: char) -> Option<char> {
    table
        .binary_search_by_key(&c, |(key, _)| *key)
        .ok()
        .map(|i| table[i].1)
}

/// 繁體語境絕對非法的詞組，整詞修復，不觸碰單字退回。
/// 只收詞形本身不可能合法出現在繁體者，含舊 s2tw 過轉產物
/// （幹擾、剋制、執唸在台灣正體不存在）。
const ILLEGAL_PHRASES: [(&str, &str); 6] = [
    ("之后", "之後"),
    ("里面", "裡面"),
    ("干燥", "乾燥"),
    ("幹擾", "干擾"),
    ("剋制", "克制"),
    ("執唸", "執念"),
];

/// 四分法閘門：引號正規化、非法詞組修復、純簡體一對一與異體字
/// 自動轉換。一對多簡體字與重疊字原樣保留，前者由 check 攔截，
/// 後者本身是合法繁體。冪等，正確繁體輸入原樣輸出。
pub fn clean(s: &str) -> String {
    if s.is_ascii() {
        return s.to_owned();
    }
    let quoted: String = s
        .chars()
        .map(|c| match c {
            '“' => '「',
            '”' => '」',
            '‘' => '『',
            '’' => '』',
            other => other,
        })
        .collect();
    // 引號內文照抄原文不轉字形，引文與原編碼批次逐字對齊。
    let mut out = String::with_capacity(quoted.len());
    let mut depth = 0usize;
    let mut plain = String::new();
    for c in quoted.chars() {
        match c {
            '「' | '『' => {
                if depth == 0 {
                    out.push_str(&gate(&plain));
                    plain.clear();
                }
                depth += 1;
                out.push(c);
            }
            '」' | '』' => {
                depth = depth.saturating_sub(1);
                out.push(c);
            }
            _ if depth > 0 => out.push(c),
            _ => plain.push(c),
        }
    }
    out.push_str(&gate(&plain));
    out
}

fn gate(text: &str) -> String {
    let mut text = text.to_string();
    for (from, to) in ILLEGAL_PHRASES {
        if text.contains(from) {
            text = text.replace(from, to);
        }
    }
    text.chars()
        .map(|c| {
            // 簡轉繁與台灣異體統一迭代到固定點，保證冪等。
            // 秘與群在 S2T 映為祕與羣，TW 異體表再映回秘與群；
            // 幺經 TW 映為么，S2T 再映為麼。只套一層會讓
            // normalize 與 validate 的 clean 不一致，把程式
            // 自己產出的字判為轉換殘留。
            let mut current = c;
            for _ in 0..4 {
                let converted = lookup(tables::S2T_ONE_TO_ONE, current).unwrap_or(current);
                let unified = lookup(tables::TW_VARIANTS, converted).unwrap_or(converted);
                if unified == current {
                    break;
                }
                current = unified;
            }
            current
        })
        .collect()
}

/// 純簡體一對多字位置（1-based 字元序）。出現即 LLM 漏轉簡體，
/// 程式不盲轉，check 標位置退回依語意修正。
pub fn ambiguous_positions(s: &str) -> Vec<(usize, char)> {
    s.chars()
        .enumerate()
        .filter(|(_, c)| tables::S2T_AMBIGUOUS.contains(*c))
        .map(|(i, c)| (i + 1, c))
        .collect()
}

/// t2s 比較鍵：繁體字形多對一映回簡體，只供引文比對在記憶體使用，
/// 不寫回任何存檔。改詞、漏字、換句照樣攔截，鬆的只有同簡多繁選字。
pub fn t2s_key(s: &str) -> String {
    s.chars()
        .map(|c| lookup(tables::T2S_KEY, c).unwrap_or(c))
        .collect()
}

/// 原書文字系統偵測。純簡體字（ㄧ對一與一對多鍵）對純繁體字計數，
/// 簡體佔多數判 simplified，否則 traditional。混排書以多數為準。
pub fn detect_script(text: &str) -> &'static str {
    let (mut simp, mut trad) = (0usize, 0usize);
    for c in text.chars() {
        if lookup(tables::S2T_ONE_TO_ONE, c).is_some() || tables::S2T_AMBIGUOUS.contains(c) {
            simp += 1;
        } else if tables::TRAD_ONLY.contains(c) {
            trad += 1;
        }
    }
    if simp > trad {
        "simplified"
    } else {
        "traditional"
    }
}

/// 回報原文與最終選定寫法的差異，避免把經證據還原的專名再次判錯。
pub fn conversion_diff(input: &str, expected: &str) -> Vec<String> {
    if input == expected {
        return Vec::new();
    }
    if input.chars().count() != expected.chars().count() {
        return vec!["轉換前後字元數不同".to_string()];
    }
    input
        .chars()
        .zip(expected.chars())
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, (a, b))| format!("第 {} 字「{a}」→「{b}」", i + 1))
        .take(8)
        .collect()
}

/// 文件正規化：四分法字集閘門加全半形標點與引號統一。
/// 產出文件一律經此函數，子代理只管內容，無歧義字形與標點由程式保證。
/// 引號內文與程式碼區塊只過閘門，不動標點。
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

/// 閘門逐段處理。閘門是逐字一對一映射，長度恆不變，
/// 座標以 Unicode scalar 計仍 1:1 對齊。
pub fn clean_checked(s: &str) -> Result<String> {
    Ok(clean(s))
}

pub fn clean_segments(segments: &[String]) -> Result<Vec<String>> {
    Ok(segments.iter().map(|s| clean(s)).collect())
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
    fn gate_is_idempotent_over_all_table_chars() {
        // 閘門必須冪等，否則 normalize 後 validate 再 clean
        // 會把程式自己產出的字判為轉換殘留。秘、群即此例。
        assert_eq!(clean("秘密"), "秘密");
        assert_eq!(clean("羣眾"), "群眾");
        let mut chars: Vec<char> = Vec::new();
        for (from, to) in tables::S2T_ONE_TO_ONE.iter().chain(tables::TW_VARIANTS) {
            chars.push(*from);
            chars.push(*to);
        }
        for c in chars {
            let once = clean(&c.to_string());
            assert_eq!(clean(&once), once, "閘門非冪等：{c}");
        }
    }

    #[test]
    fn overlap_words_pass_gate_unchanged() {
        // 重疊字本身是合法繁體，正確繁體過閘門原樣保留，
        // 不再被單字表洗成東徵、獲準、亞爾伯裡奇。
        for word in [
            "東征",
            "獲准",
            "准許",
            "亞爾伯里奇",
            "庫里什",
            "索布列娃",
            "岩王帝君",
            "干擾",
            "不准說話",
            "不準確",
            "說不準",
            "出征",
            "布告",
            "皇后",
            "面對",
            "只有",
            "雲朵",
            "余生",
            "山谷",
            "關係",
            "台灣",
        ] {
            assert_eq!(clean(word), word, "{word}");
            assert!(ambiguous_positions(word).is_empty(), "{word}");
        }
    }

    #[test]
    fn one_to_one_and_variants_auto_convert() {
        assert_eq!(clean("风起了，灯亮了"), "風起了，燈亮了");
        assert_eq!(clean("这国铁们说"), "這國鐵們說");
        assert_eq!(clean("裏面爲着衆人"), "裡面為著眾人");
        assert_eq!(clean("“灯”"), "「灯」"); // 引號內文照抄不轉
        // 非法詞組整詞修復。
        assert_eq!(clean("之后里面干燥"), "之後裡面乾燥");
        assert_eq!(clean("幹擾剋制執唸"), "干擾克制執念");
        // 冪等。
        let once = clean("风起了，裏面干燥");
        assert_eq!(clean(&once), once);
    }

    #[test]
    fn ambiguous_simplified_blocked_not_washed() {
        // 一對多簡體字不盲轉，紫发不被洗成紫發，由 check 標位置攔截。
        assert_eq!(clean("紫发少女"), "紫发少女");
        assert_eq!(clean("橘发少年"), "橘发少年");
        assert_eq!(ambiguous_positions("紫发少女"), vec![(2, '发')]);
        assert_eq!(ambiguous_positions("头发"), vec![(2, '发')]);
        assert!(ambiguous_positions("紫髮少女，頭髮很長，發現").is_empty());
    }

    #[test]
    fn t2s_key_is_many_to_one() {
        assert_eq!(t2s_key("頭髮與發現"), "头发与发现");
        assert_eq!(t2s_key("亞爾伯里奇"), "亚尔伯里奇");
        assert_eq!(t2s_key("東征獲准"), "东征获准");
        // 改詞在 t2s 鍵下仍不同。
        assert_ne!(t2s_key("他走了"), t2s_key("他跑了"));
    }

    #[test]
    fn detect_script_by_majority() {
        assert_eq!(
            detect_script("这是一个简体中文的故事，头发很长"),
            "simplified"
        );
        assert_eq!(
            detect_script("這是一個繁體中文的故事，頭髮很長"),
            "traditional"
        );
        assert_eq!(detect_script("abc123"), "traditional");
    }

    #[test]
    fn normalize_variant_and_punctuation() {
        assert_eq!(normalize("风起了,灯亮了!"), "風起了，燈亮了！");
        assert_eq!(normalize("他说:好;走吧?"), "他說：好；走吧？");
        assert_eq!(normalize("Ｃｈ．１２３"), "Ch．123");
        assert_eq!(normalize("Ch. 5 到了"), "Ch. 5 到了");
        assert_eq!(normalize("比例 1.5 倍"), "比例 1.5 倍");
        assert_eq!(normalize("他说\"走吧,快\"。"), "他說「走吧,快」。");
        assert_eq!(normalize("```\na,b\n```\n"), "```\na,b\n```\n");
        let once = normalize("风起了,灯亮了!他说\"走\"。");
        assert_eq!(normalize(&once), once);
    }

    #[test]
    fn hanzi_and_scannable() {
        assert_eq!(hanzi_count("陳長生abc123"), 3);
        assert!(scannable("師傅"));
        assert!(!scannable("陳"));
    }

    #[test]
    fn compact_ellipsis() {
        let (text, pos) = compact("風 起了……", 10);
        assert_eq!(text, "風起了......");
        assert_eq!(pos[3], (14, 15));
    }
}
