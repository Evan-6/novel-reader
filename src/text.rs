//! 文字層：編碼解碼、OpenCC s2tw、CJK 計數、引文壓縮定位。

use anyhow::{Result, bail};
pub(crate) mod converter;

/// 名稱是否可用於掃描比對。只排除單字，泛稱靠源頭分流與碰撞忽略處理，
/// 框架不寫死任何題材詞彙。
pub fn scannable(name: &str) -> bool {
    name.chars().count() >= 2
}

/// 引號正規化後交由官方 s2tw_jieba 處理。
fn normalize_quotes(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '“' => '「',
            '”' => '」',
            '‘' => '『',
            '’' => '』',
            other => other,
        })
        .collect()
}

/// s2tw 過度轉換還原。克制與執念在臺灣正體本來就寫克與念，
/// OpenCC 卻轉成剋制與執唸，干擾也會被轉成幹擾，轉換後還原
/// 這類通用詞彙，不涉及任何作品專名。相剋與唸書等正確用法
/// 不受影響，因為還原只認完整的錯誤詞形。禁止義不准被轉成
/// 不準另由 restore_prohibition 依語境還原。
fn restore_overconverted(s: String) -> String {
    let s = s
        .replace("剋制", "克制")
        .replace("執唸", "執念")
        .replace("幹擾", "干擾");
    restore_prohibition(&s)
}

/// 禁止義不准還原。簡體准同時對應准許的准與準確的準，s2tw
/// 把禁止義不准說話轉成不準說話，轉換後依通用語文規則還原
/// 為不准。準確義不準不動，後接確、時、備者是不準確、不準時、
/// 不準備，程度副詞後與句末謂語是不準的形容詞用法，感知與
/// 判斷動詞後是不準的結果補語，例如說不準、瞄不準、猜不準。
/// 其餘不準後接動詞或受詞者為禁止義，統一為不准。
fn restore_prohibition(s: &str) -> String {
    // 結果補語前的感知、判斷與動作動詞，V 不準是準確義。
    // 校、調等字也是學校、強調等名詞或動詞複合詞的尾字，
    // 不列入，避免學校不准學生這類禁止義被誤留不準。
    const COMPLEMENT_VERBS: &str = "說瞄猜看聽打射算測估認讀寫拿摸搞弄唱踢投丟抓找對握斷料";
    // 程度副詞後的不準是形容詞謂語，例如很不準、太不準。
    const DEGREE: &str = "很太最更極真好麼頗甚愈越";
    let mut chars: Vec<char> = s.chars().collect();
    for i in 0..chars.len().saturating_sub(1) {
        if chars[i] != '不' || chars[i + 1] != '準' {
            continue;
        }
        let prev = i.checked_sub(1).map(|p| chars[p]);
        let next = chars.get(i + 2).copied();
        let accurate = match next {
            // 不準確、不準時、不準備的準不是禁止義。
            Some('確' | '時' | '備') => true,
            // 句末或語氣詞、的之前是不準作謂語或定語的準確義，
            // 例如這表不準、時間不準了、不準的預測。
            None => true,
            Some(c) if "。！？；：，、」』）…了的嗎呢吧啊呀喔哦".contains(c) => {
                true
            }
            _ => prev.is_some_and(|p| DEGREE.contains(p) || COMPLEMENT_VERBS.contains(p)),
        };
        if !accurate {
            chars[i + 1] = '准';
        }
    }
    chars.into_iter().collect()
}

pub fn clean(s: &str) -> String {
    if s.is_ascii() {
        return s.to_owned();
    }
    restore_overconverted(
        converter::convert(&[normalize_quotes(s)])
            .unwrap_or_else(|err| {
                eprintln!("繁簡轉換失敗：{err:#}");
                std::process::exit(1);
            })
            .pop()
            .unwrap(),
    )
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
    Ok(clean_segments(&[s.to_owned()])?.pop().unwrap())
}

/// 每章一次傳輸，各段獨立分詞，逐段核對 Unicode 座標。
pub fn clean_segments(segments: &[String]) -> Result<Vec<String>> {
    let input: Vec<_> = segments.iter().map(|s| normalize_quotes(s)).collect();
    let out: Vec<String> = converter::convert(&input)?
        .into_iter()
        .map(restore_overconverted)
        .collect();
    if out
        .iter()
        .zip(segments)
        .any(|(a, b)| a.chars().count() != b.chars().count())
    {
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
        assert_eq!(clean("克制冲动，执念很深"), "克制衝動，執念很深");
        assert_eq!(clean("相克与念书"), "相剋與唸書");
    }

    #[test]
    fn taiwan_orthography_and_line_boundaries() {
        assert_eq!(clean("离开舞台"), "離開舞臺");
        assert_eq!(
            clean("白发苍苍，头发很长，发现。"),
            "白髮蒼蒼，頭髮很長，發現。"
        );
        assert_eq!(clean("干净，干部，干杯，干活"), "乾淨，幹部，乾杯，幹活");
        assert_eq!(clean("铁链，违背，折磨，出征"), "鐵鏈，違背，折磨，出征");
        assert_eq!(clean("一只猫与这只手"), "一隻貓與這隻手");
        assert_eq!(clean("风\r\n灯\n😀"), "風\r\n燈\n😀");
        assert_eq!(clean(""), "");
    }

    #[test]
    fn conversion_uses_context_and_is_stable() {
        for (source, expected) in [
            (
                "资金发放，奖金发给他，现金发生短缺。",
                "資金發放，獎金發給他，現金發生短缺。",
            ),
            (
                "一齣現代劇，一齣名劇，唯一出路。",
                "一齣現代劇，一齣名劇，唯一出路。",
            ),
            (
                "这只代表，那只说明，这只手。",
                "這只代表，那只說明，這隻手。",
            ),
            (
                "说不准明天，瞄不准目标，谁都不准说。",
                "說不準明天，瞄不準目標，誰都不准說。",
            ),
            (
                "😀白发少年与白髮老人\r\n头发很长",
                "😀白髮少年與白髮老人\r\n頭髮很長",
            ),
        ] {
            let out = clean_checked(source).unwrap();
            assert_eq!(out, expected);
            assert_eq!(clean(&out), out);
            assert!(conversion_diff(&out, &clean(&out)).is_empty());
        }
    }

    #[test]
    fn generic_phrase_fixes_do_not_overreach() {
        // 干擾被 s2tw 過度轉成幹擾，簡繁輸入都還原為干擾。
        assert_eq!(clean("干扰信号"), "干擾信號");
        assert_eq!(clean("干擾訊號，幹擾訊號"), "干擾訊號，干擾訊號");
        // 禁止義不准被轉成不準，依語境還原為不准。
        assert_eq!(
            clean("不准说话，他不准离开，学校不准学生迟到，不准许，不准喧哗"),
            "不准說話，他不准離開，學校不准學生遲到，不准許，不准喧譁"
        );
        assert_eq!(clean("不準說話，誰都不準說"), "不准說話，誰都不准說");
        // 準確義與準備義不準不誤改，正常用法保持原樣。
        assert_eq!(
            clean("不准确，不准时，不准备，说不准明天，瞄不准目标，猜不准，这表不准，很不准"),
            "不準確，不準時，不準備，說不準明天，瞄不準目標，猜不準，這表不準，很不準"
        );
        assert_eq!(
            clean("不準確，不準時，不準備，說不準明天"),
            "不準確，不準時，不準備，說不準明天"
        );
        // 還原後冪等，再轉一次不變。
        for source in ["干扰信号", "不准说话", "说不准明天", "不准确"] {
            let once = clean(source);
            assert_eq!(clean(&once), once);
        }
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
