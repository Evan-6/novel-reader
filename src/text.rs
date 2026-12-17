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
    fix_conversion(
        &converter()
            .convert(&normalized)
            .replace("離開舞臺", "離開舞台"),
    )
}

/// s2tw 詞組字典的一對多誤判修正。輸入已是繁體時，某些詞組會被
/// 再次轉錯，例如不是只會轉成不是隻會、唯一出路轉成唯一齣路、
/// 不准說轉成不準說。修正表只收通用功能詞組，不收任何作品人名，
/// 保證 clean 冪等，繁體輸入不被轉壞。
const CONVERSION_FIXES: &[(&str, &str)] = &[
    ("不是隻會", "不是只會"),
    ("不是隻有", "不是只有"),
    ("不是隻是", "不是只是"),
    ("不是隻要", "不是只要"),
    ("不是隻能", "不是只能"),
    ("唯一齣路", "唯一出路"),
    ("齣路", "出路"),
    ("齣口", "出口"),
    ("齣現", "出現"),
    ("齣發", "出發"),
    ("齣去", "出去"),
    ("齣來", "出來"),
    ("齣手", "出手"),
    ("齣事", "出事"),
    ("齣生", "出生"),
    ("齣名", "出名"),
    ("齣席", "出席"),
    ("齣版", "出版"),
    ("齣租", "出租"),
    ("齣售", "出售"),
    ("齣門", "出門"),
    ("齣國", "出國"),
    ("齣入", "出入"),
    ("齣走", "出走"),
    ("齣逃", "出逃"),
    ("齣擊", "出擊"),
    ("齣戰", "出戰"),
    ("齣面", "出面"),
    ("齣頭", "出頭"),
    ("齣聲", "出聲"),
    ("齣氣", "出氣"),
    ("齣汗", "出汗"),
    ("齣血", "出血"),
    ("齣錯", "出錯"),
    ("齣嫁", "出嫁"),
    ("齣軌", "出軌"),
    ("齣局", "出局"),
    ("齣線", "出線"),
    ("齣爐", "出爐"),
    ("齣鞘", "出鞘"),
    ("齣竅", "出竅"),
    ("準許", "准許"),
    // 准是許可義，準是準確與標準義。s2tw 會把許可義詞組轉成準，
    // 例如獲准同赴轉成獲準同赴、准許轉成準許。只收許可義通用詞組，
    // 標準、瞄準、準備、準確、準時、準繩、準則、水準不動。
    ("獲準", "獲准"),
    ("批準", "批准"),
    ("核準", "核准"),
    ("準予", "准予"),
    ("準假", "准假"),
    ("準將", "准將"),
    ("準尉", "准尉"),
    ("準考證", "准考證"),
    ("鄰裡", "鄰里"),
    ("萬裡長城", "萬里長城"),
    // 髮是頭髮，發是發生與出發。髮色複合詞常被一對多轉換寫成發，
    // 只收顏色加髮的通用複合詞，不收作品專名。
    ("紫發", "紫髮"),
    ("橘發", "橘髮"),
    ("黑發", "黑髮"),
    ("白發", "白髮"),
    ("紅發", "紅髮"),
    ("金發", "金髮"),
    ("銀發", "銀髮"),
    ("灰發", "灰髮"),
    ("藍發", "藍髮"),
    ("綠發", "綠髮"),
    ("黃發", "黃髮"),
    ("棕發", "棕髮"),
    ("粉發", "粉髮"),
    // 征是遠行征討，徵是徵召徵收。鏈是金屬環相扣，煉是冶煉鍛鍊。
    // 只收語意明確的通用詞組，鐵煉作冶煉義時不靠單詞硬改。
    ("出徵", "出征"),
    ("鐵煉的聲音", "鐵鏈的聲音"),
    ("拖動鐵煉", "拖動鐵鏈"),
    ("鐵煉互相", "鐵鏈互相"),
    ("鐵煉聲", "鐵鏈聲"),
    ("鎖煉", "鎖鏈"),
    // 揹是背負義，違背的背是違反義。摺是折疊義，折磨的折是摧折義。
    // s2tw 詞組字典會把違背轉成違揹、折磨轉成摺磨，只收這兩個
    // 通用詞組，揹包、揹負、摺紙、摺疊等正常用法不動。
    ("違揹", "違背"),
    ("摺磨", "折磨"),
    // 只作量詞時繁體寫隻。像只後接形容詞組是量詞用法，
    // 像只會、像只是等副詞用法不收，避免誤改。
    ("像只丟人", "像隻丟人"),
];

/// 只在數詞或指示詞後作量詞時應寫隻，例如一只貓、這只手。
/// 只有、只是、只要、只能、只會等副詞用法不動。後接字元若是
/// 副詞詞組的第二字，不判量詞。
fn measure_zhi_at(chars: &[char], i: usize) -> bool {
    chars.get(i) == Some(&'只')
        && i > 0
        && "一二兩三四五六七八九十幾這那每某".contains(chars[i - 1])
        && chars.get(i + 1).is_some_and(|next| {
            is_cjk(*next) && !"有是要能會好得怕管顧求想看聽說做".contains(*next)
        })
}

fn fix_conversion(s: &str) -> String {
    let mut out = s.to_string();
    for (wrong, right) in CONVERSION_FIXES {
        if out.contains(wrong) {
            out = out.replace(wrong, right);
        }
    }
    // 不準後接動詞是禁止義，應為不准。不準確、不準時、不準則等
    // 準字本義詞組保留，句末或標點前的他射得不準也保留。
    let chars: Vec<char> = out.chars().collect();
    let mut fixed = String::with_capacity(out.len());
    for (i, &c) in chars.iter().enumerate() {
        // 里長是行政職稱，s2tw 會轉成裡長。只在村鄉鎮之後或
        // 非漢字之後修正，心裡長大這類正常用法不動。
        if c == '裡'
            && chars.get(i + 1) == Some(&'長')
            && (i == 0 || !"心這那哪屋房門手眼".contains(chars[i - 1]))
            && (i == 0 || !is_cjk(chars[i - 1]) || "村鄉鎮".contains(chars[i - 1]))
        {
            fixed.push('里');
        } else if c == '準'
            && i > 0
            && chars[i - 1] == '不'
            && chars
                .get(i + 1)
                .is_some_and(|next| is_cjk(*next) && !"確時則繩備".contains(*next))
        {
            fixed.push('准');
        } else if measure_zhi_at(&chars, i) {
            fixed.push('隻');
        } else {
            fixed.push(c);
        }
    }
    fixed
}

/// 偵測文本中殘留的轉換誤判詞組，回傳命中的錯誤寫法。
/// 供 summary check 報錯，assemble 與 fix 會經 clean 自動修正。
pub fn conversion_residues(s: &str) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = CONVERSION_FIXES
        .iter()
        .map(|(wrong, _)| *wrong)
        .filter(|wrong| s.contains(wrong))
        .collect();
    // 不準加動詞的殘留以固定代表詞回報，避免逐字列舉。
    let chars: Vec<char> = s.chars().collect();
    let bad_zhun = chars
        .windows(3)
        .any(|w| w[0] == '不' && w[1] == '準' && is_cjk(w[2]) && !"確時則繩備".contains(w[2]));
    if bad_zhun {
        found.push("不準（禁止義應為不准）");
    }
    if (0..chars.len()).any(|i| measure_zhi_at(&chars, i)) {
        found.push("只（量詞應為隻）");
    }
    found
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
    fn clean_fixes_one_to_many_overconversion() {
        // 繁體輸入不被 s2tw 詞組字典轉壞，clean 冪等。
        for s in [
            "不是只會待在別人身後",
            "試煉是唯一出路",
            "警告他不准說出口",
            "誰都不准死",
            "准許他離開",
            "最後獲准同赴王都",
            "批准他去",
            "核准通過",
            "准予休假",
            "准假三天",
            "准將與准尉",
            "准考證上",
            "標準瞄準準備準確準時準繩準則水準",
            "鄰里之間",
            "村里長來了",
            "萬里長城",
        ] {
            assert_eq!(clean(s), s, "{s}");
            assert_eq!(clean(&clean(s)), s, "{s}");
        }
        // 簡體輸入轉出正確繁體，不帶誤判殘留。
        assert_eq!(clean("不是只会待在别人身后"), "不是只會待在別人身後");
        assert_eq!(clean("唯一出路"), "唯一出路");
        assert_eq!(clean("不准说出口"), "不准說出口");
        // 正常用法不誤改。
        assert_eq!(clean("一隻貓"), "一隻貓");
        assert_eq!(clean("一齣戲"), "一齣戲");
        assert_eq!(clean("不準確"), "不準確");
        assert_eq!(clean("他射得不準。"), "他射得不準。");
        assert_eq!(clean("心裡長大"), "心裡長大");
        // 殘留偵測抓得到錯誤寫法，正確文本無殘留。
        assert_eq!(clean("紫發青年與橘發少女"), "紫髮青年與橘髮少女");
        assert_eq!(
            clean("討伐隊出徵，聽見鐵煉的聲音"),
            "討伐隊出征，聽見鐵鏈的聲音"
        );
        assert_eq!(clean("出發徵兵，鐵煉成鋼"), "出發徵兵，鐵煉成鋼");
        assert!(conversion_residues("紫發青年").contains(&"紫發"));
        assert!(conversion_residues("不是隻會").contains(&"不是隻會"));
        assert!(conversion_residues("唯一齣路").contains(&"唯一齣路"));
        assert!(!conversion_residues("他不準說").is_empty());
        assert!(conversion_residues("不是只會，唯一出路，不准說").is_empty());
        // 違背與折磨不被 s2tw 轉壞，揹負與摺疊等正常用法不誤改。
        assert_eq!(clean("違背意願，折磨了他"), "違背意願，折磨了他");
        assert_eq!(clean("违背意愿，折磨了他"), "違背意願，折磨了他");
        assert_eq!(clean("揹包與揹負，摺紙與摺疊"), "揹包與揹負，摺紙與摺疊");
        assert!(conversion_residues("違揹意願").contains(&"違揹"));
        assert!(conversion_residues("摺磨他").contains(&"摺磨"));
        // 只作量詞改隻，副詞用法不誤改。
        assert_eq!(
            clean("像只丟人現眼的野狗，一只貓與這只手"),
            "像隻丟人現眼的野狗，一隻貓與這隻手"
        );
        assert_eq!(clean("只有他只是只會等待"), "只有他只是只會等待");
        assert!(conversion_residues("像只丟人現眼的野狗").contains(&"像只丟人"));
        assert!(conversion_residues("一只貓").contains(&"只（量詞應為隻）"));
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
