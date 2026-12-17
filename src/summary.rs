//! 分段劇情摘要的 plan 與 check。
//! plan 只涵蓋已驗收批次覆蓋的正文章節，check 逐段核對章號範圍與漢字數。

use anyhow::Result;
use regex::Regex;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use crate::schema::{self, BatchStatus, EntityRecord, SummaryPlan, SummarySegment};
use crate::text;

pub const PLAN: &str = "staging/summary_plan.json";
pub const SUMMARY: &str = "accepted/summary.md";

fn heading() -> &'static Regex {
    static HEADING: OnceLock<Regex> = OnceLock::new();
    HEADING.get_or_init(|| {
        Regex::new(r"(?m)^## Ch\. (\d+)\s*[-–]\s*(\d+)\s*$").expect("摘要標題 regex 錯誤")
    })
}

/// 對齊 Python round 的銀行家捨入。
fn py_round(value: f64) -> i64 {
    value.round_ties_even() as i64
}

/// 舊 plan 尾段未滿預算時，回傳尾段章號範圍供新 plan 標記重寫。
/// 舊 plan 不存在、無段落或尾段已滿預算時回傳 None。
fn old_tail(old: Option<&SummaryPlan>, hanzi_per_segment: usize) -> Option<(u64, u64)> {
    let last = old?.segments.last()?;
    if last.source_hanzi >= hanzi_per_segment as u64 {
        return None;
    }
    Some((last.start, last.end))
}

/// 依原文漢字預算切段，累積正文章節，下一章會超預算且本段已達半預算就切。
/// 本段未達半預算時併入下一章，避免序章等短章自成一段。章節邊界對齊，
/// 單章超過預算時自成一段。回傳每段的章號與原文漢字數清單。
fn segment_story(story: &[(u64, u64)], hanzi_per_segment: u64) -> Vec<Vec<(u64, u64)>> {
    let mut segments: Vec<Vec<(u64, u64)>> = Vec::new();
    let mut current: Vec<(u64, u64)> = Vec::new();
    let mut current_hanzi: u64 = 0;
    for &(chapter, hanzi) in story {
        if current_hanzi * 2 >= hanzi_per_segment && current_hanzi + hanzi > hanzi_per_segment {
            segments.push(std::mem::take(&mut current));
            current_hanzi = 0;
        }
        current.push((chapter, hanzi));
        current_hanzi += hanzi;
    }
    if !current.is_empty() {
        segments.push(current);
    }
    segments
}

/// 判斷新段落是否涵蓋舊尾段範圍，涵蓋者需要重寫。
fn needs_rewrite(start: u64, end: u64, tail: Option<(u64, u64)>) -> bool {
    match tail {
        Some((tail_start, tail_end)) => start <= tail_end && end >= tail_start,
        None => false,
    }
}

pub fn plan(
    hanzi_per_segment: usize,
    words_per_segment: usize,
    tolerance: f64,
) -> Result<SummaryPlan> {
    schema::check(hanzi_per_segment >= 1, "每段原文漢字預算至少 1")?;
    schema::check(words_per_segment >= 1, "每段字數至少 1")?;
    schema::check((0.0..1.0).contains(&tolerance), "容差須在 0 與 1 之間")?;

    // 重跑 plan 前先讀舊 plan，尾段未滿段時新段落需標記重寫。
    let old = if Path::new(PLAN).exists() {
        Some(schema::load_typed::<SummaryPlan>(PLAN)?)
    } else {
        None
    };
    let tail = old_tail(old.as_ref(), hanzi_per_segment);

    let manifest = schema::load_manifest()?;
    let progress = schema::current()?;
    let verified: Vec<_> = manifest
        .batches
        .iter()
        .filter(|batch| progress.l1_status(batch.id) == Some(BatchStatus::Verified))
        .collect();
    let mut covered: HashSet<u64> = HashSet::new();
    for batch in &verified {
        covered.extend(batch.start..=batch.end);
    }
    // 原文漢字數以正文 span 計，不含章標題與非正文。
    let raw = schema::original(&manifest)?;
    let story: Vec<(u64, u64)> = manifest
        .chapters
        .iter()
        .enumerate()
        .filter(|(index, chapter)| chapter.story && covered.contains(&(*index as u64 + 1)))
        .map(|(index, chapter)| {
            let hanzi: usize = chapter
                .spans
                .iter()
                .map(|[a, b]| text::hanzi_count_chars(&raw[*a as usize..*b as usize]))
                .sum();
            (index as u64 + 1, hanzi as u64)
        })
        .collect();
    schema::check(!story.is_empty(), "尚無已驗收正文章節，先完成至少一批 L1")?;

    let mut segments: Vec<SummarySegment> = Vec::new();
    for part in segment_story(&story, hanzi_per_segment as u64) {
        let source_hanzi: u64 = part.iter().map(|(_, hanzi)| hanzi).sum();
        // 目標字數按段內原文漢字比例，尾段不足預算時比例縮小，
        // 長章段超過預算時比例放大，壓縮密度一致。
        let target =
            py_round(words_per_segment as f64 * source_hanzi as f64 / hanzi_per_segment as f64);
        let start = part[0].0;
        let end = part[part.len() - 1].0;
        let segment_batches: Vec<u64> = verified
            .iter()
            .filter(|batch| batch.start <= end && batch.end >= start)
            .map(|batch| batch.id)
            .collect();
        segments.push(SummarySegment {
            segment: segments.len() as u64 + 1,
            start,
            end,
            story_chapters: part.len() as u64,
            source_hanzi,
            target_words: target,
            // 非對稱容差：下限放寬到目標 65%，慢節奏段落不逼複讀灌水，
            // 上限仍嚴卡防膨脹。
            min_words: py_round(target as f64 * (1.0 - tolerance).min(0.65)),
            max_words: py_round(target as f64 * (1.0 + tolerance)),
            batches: segment_batches,
            rewrite: needs_rewrite(start, end, tail),
            extra: Default::default(),
        });
    }

    let total_story = manifest
        .chapters
        .iter()
        .filter(|chapter| chapter.story)
        .count();
    let total_target: i64 = segments.iter().map(|segment| segment.target_words).sum();
    let unverified = total_story - story.len();
    let data = SummaryPlan {
        hanzi_per_segment: hanzi_per_segment as u64,
        words_per_segment: words_per_segment as u64,
        tolerance,
        segments,
        total_target_words: total_target,
        covered_story_chapters: story.len() as u64,
        unverified_story_chapters: unverified as u64,
        extra: Default::default(),
    };
    schema::write_document(PLAN, &schema::dump_typed(&data))?;
    println!(
        "{} 段，總目標 {} 字，覆蓋 Ch. {} - {}（正文 {} 章）",
        data.segments.len(),
        total_target,
        data.segments[0].start,
        data.segments[data.segments.len() - 1].end,
        story.len()
    );
    if unverified > 0 {
        println!("未驗收正文 {unverified} 章不納入，L1 推進後重跑 plan 擴充");
    }
    Ok(data)
}

/// 摘要段落解析結果，章號起訖與正文。
struct ParsedSegment {
    start: u64,
    end: u64,
    body: String,
}

fn parse_segments(content: &str) -> Vec<ParsedSegment> {
    let heads: Vec<_> = heading().captures_iter(content).collect();
    heads
        .iter()
        .enumerate()
        .map(|(index, captures)| {
            let whole = captures.get(0).expect("標題比對必有整體範圍");
            let body_end = heads
                .get(index + 1)
                .and_then(|next| next.get(0))
                .map_or(content.len(), |next| next.start());
            ParsedSegment {
                start: captures[1].parse().unwrap_or_default(),
                end: captures[2].parse().unwrap_or_default(),
                body: content[whole.end()..body_end].trim().to_string(),
            }
        })
        .collect()
}

/// 去重比對單位，子句去除標點後至少 12 字。
/// 門檻經實例校準，短子句與人名重複不誤殺，長子句高度重疊才報。
fn clauses(body: &str) -> Vec<String> {
    body.split(['。', '！', '？', '；', '，', '、', '：', '\n'])
        .map(|part| {
            part.chars()
                .filter(|c| c.is_alphanumeric() || text::hanzi_count(&c.to_string()) > 0)
                .collect::<String>()
        })
        .filter(|part| {
            // 低熵填充字串不算敘述子句，避免誤報。
            let chars: Vec<char> = part.chars().collect();
            let distinct: HashSet<(char, char)> = chars.windows(2).map(|w| (w[0], w[1])).collect();
            part.chars().count() >= 12 && distinct.len() >= 6
        })
        .collect()
}

fn bigram_dice(a: &str, b: &str) -> f64 {
    let grams = |s: &str| -> HashSet<(char, char)> {
        let chars: Vec<char> = s
            .chars()
            .filter(|c| c.is_alphanumeric() || text::hanzi_count(&c.to_string()) > 0)
            .collect();
        chars.windows(2).map(|w| (w[0], w[1])).collect()
    };
    let (ga, gb) = (grams(a), grams(b));
    if ga.is_empty() || gb.is_empty() {
        return 0.0;
    }
    2.0 * ga.intersection(&gb).count() as f64 / (ga.len() + gb.len()) as f64
}

/// 一組重複子句，相似度與兩處位置說明。
struct Duplicate {
    score: f64,
    where_: String,
    first: String,
    second: String,
}

/// 段內與相鄰跨段重複偵測。相似度 0.55 以上警告，0.75 以上錯誤。
/// 正常回扣敘述子句短或措辭不同，不會命中長子句高重疊門檻。
fn find_duplicates(segments: &[ParsedSegment]) -> Vec<Duplicate> {
    let mut found = Vec::new();
    let units: Vec<Vec<String>> = segments.iter().map(|s| clauses(&s.body)).collect();
    for (index, segment) in segments.iter().enumerate() {
        for (i, a) in units[index].iter().enumerate() {
            for b in units[index].iter().skip(i + 1) {
                let score = bigram_dice(a, b);
                if score >= 0.55 {
                    found.push(Duplicate {
                        score,
                        where_: format!(
                            "段 {} Ch. {}-{} 段內",
                            index + 1,
                            segment.start,
                            segment.end
                        ),
                        first: a.clone(),
                        second: b.clone(),
                    });
                }
            }
        }
        if index + 1 < segments.len() {
            let next = &segments[index + 1];
            for a in &units[index] {
                for b in &units[index + 1] {
                    let score = bigram_dice(a, b);
                    if score >= 0.55 {
                        found.push(Duplicate {
                            score,
                            where_: format!(
                                "段 {} Ch. {}-{} 與段 {} Ch. {}-{} 跨段",
                                index + 1,
                                segment.start,
                                segment.end,
                                index + 2,
                                next.start,
                                next.end
                            ),
                            first: a.clone(),
                            second: b.clone(),
                        });
                    }
                }
            }
        }
    }
    found
}

/// 相鄰句墊話警告。前句講完事實下句換說法複述結論，字面重疊
/// 低，子句高相似度門檻抓不到。相鄰兩句另套較嚴格的組合門檻，
/// bigram Dice 0.18 以上且共享 bigram 至少五個才警告。
/// 實測正常敘述也有命中，只警告不判不合格，逐組人工確認，
/// 正常推進新事件可保留，複述結論要刪。門檻再低誤報暴增，
/// 再高墊話全漏，這是校準後的平衡點。
fn adjacent_warnings(segments: &[ParsedSegment]) -> Vec<Duplicate> {
    let mut found = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let sentences: Vec<&str> = segment
            .body
            .split(['。', '！', '？', '\n'])
            .map(str::trim)
            .filter(|s| text::hanzi_count(s) >= 8)
            .collect();
        for pair in sentences.windows(2) {
            let grams = |s: &str| -> HashSet<(char, char)> {
                let chars: Vec<char> = s
                    .chars()
                    .filter(|c| c.is_alphanumeric() || text::hanzi_count(&c.to_string()) > 0)
                    .collect();
                chars.windows(2).map(|w| (w[0], w[1])).collect()
            };
            let (ga, gb) = (grams(pair[0]), grams(pair[1]));
            let shared = ga.intersection(&gb).count();
            let score = bigram_dice(pair[0], pair[1]);
            if score >= 0.18 && shared >= 5 {
                found.push(Duplicate {
                    score,
                    where_: format!(
                        "段 {} Ch. {}-{} 相鄰句",
                        index + 1,
                        segment.start,
                        segment.end
                    ),
                    first: pair[0].to_string(),
                    second: pair[1].to_string(),
                });
            }
        }
    }
    found
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push(
                (prev[j] + usize::from(ca != cb))
                    .min(prev[j + 1] + 1)
                    .min(cur[j] + 1),
            );
        }
        prev = cur;
    }
    prev[b.len()]
}

/// 兩種寫法是否為同一譯名的字形變體。只認長度接近且編輯距離小的
/// 寫法，描述性別名與全名簡稱不算變體，不會被統一掉。
fn name_variant(a: &str, b: &str) -> bool {
    let (la, lb) = (a.chars().count(), b.chars().count());
    la >= 3
        && lb >= 3
        && la.abs_diff(lb) <= 1
        && !a.contains('·')
        && !b.contains('·')
        && a.chars().next() == b.chars().next()
        && edit_distance(a, b) <= 2
}

/// 實體譯名變體組，同一實體多種相近寫法與選定寫法。
struct NameGroup {
    id: String,
    chosen: String,
    variants: Vec<String>,
}

/// 切片全文，選定寫法與術語變體都以素材出現次數計。
fn load_slices() -> String {
    let mut slices = String::new();
    if let Ok(entries) = std::fs::read_dir("accepted/L1_slices") {
        let mut paths: Vec<_> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for path in paths {
            if let Ok(text) = std::fs::read_to_string(&path) {
                slices.push_str(&text);
            }
        }
    }
    slices
}

/// 從 index 最新紀錄收集實體名稱與別名，依字形相近分組。
/// 選定寫法以 L1 切片出現次數最高者為準，切片是摘要素材，
/// 寫法以素材多數為準，不硬編碼任何人名。
fn name_groups() -> Vec<NameGroup> {
    let Ok(content) = schema::read("index/entities.jsonl") else {
        return Vec::new();
    };
    let mut latest: BTreeMap<String, EntityRecord> = BTreeMap::new();
    for line in content.lines().filter(|line| !line.trim().is_empty()) {
        if let Ok(record) = serde_json::from_str::<EntityRecord>(line) {
            latest.insert(record.id.clone(), record);
        }
    }
    let slices = load_slices();
    let mut groups = Vec::new();
    for record in latest.values() {
        let mut forms: Vec<String> = Vec::new();
        // 全名間隔號前段也是常見簡稱寫法，一併納入變體對照。
        let short_name = record
            .name
            .split('·')
            .next()
            .unwrap_or(&record.name)
            .to_string();
        let candidates: Vec<&String> = std::iter::once(&record.name)
            .chain(std::iter::once(&short_name))
            .chain(record.aliases.iter())
            .collect();
        for form in candidates {
            let form = form.trim();
            if form.chars().count() >= 3 && !forms.iter().any(|f| f == form) {
                forms.push(form.to_string());
            }
        }
        // 相近寫法以 union 方式分組，鏈式相近也歸同一組。
        let mut assigned = vec![false; forms.len()];
        for i in 0..forms.len() {
            if assigned[i] {
                continue;
            }
            let mut group = vec![forms[i].clone()];
            assigned[i] = true;
            let mut grew = true;
            while grew {
                grew = false;
                for j in 0..forms.len() {
                    if !assigned[j] && group.iter().any(|g| name_variant(g, &forms[j])) {
                        assigned[j] = true;
                        group.push(forms[j].clone());
                        grew = true;
                    }
                }
            }
            if group.len() > 1 {
                let chosen = group
                    .iter()
                    .max_by(|a, b| {
                        slices
                            .matches(a.as_str())
                            .count()
                            .cmp(&slices.matches(b.as_str()).count())
                            .then(b.chars().count().cmp(&a.chars().count()))
                    })
                    .expect("變體組非空")
                    .clone();
                groups.push(NameGroup {
                    id: record.id.clone(),
                    chosen,
                    variants: group,
                });
            }
        }
        // 音譯專名的裡是 s2tw 過度轉換，里才是音譯字形，例如
        // 里昂、里卡德這類寫法轉換後變裡昂、裡卡德。index 的
        // name 與 aliases 依契約都是專名與馬甲，不是描述性稱謂，
        // 專名裡的裡一律生成里形變體並選定里形，不硬編碼人名。
        // 一般內文的裡面、心裡、森林裡不在專名表內，不受影響。
        let mut proper_forms: Vec<String> = Vec::new();
        let proper_candidates: Vec<&String> = std::iter::once(&record.name)
            .chain(std::iter::once(&short_name))
            .chain(record.aliases.iter())
            .collect();
        for form in proper_candidates {
            let form = form.trim();
            let len = form.chars().count();
            if (2..=10).contains(&len)
                && form.contains('裡')
                && !form.contains('的')
                && !proper_forms.iter().any(|f| f == form)
            {
                proper_forms.push(form.to_string());
            }
        }
        // 全名間隔號遺失時生成無間隔號變體，選定寫法固定為 index
        // canonical 全名。只處理 index 已登記的全名，不猜測專名切分，
        // 簡稱照常可用，不會被擴寫成全名。
        if record.name.contains('·') {
            let joined = record.name.replace('·', "");
            if joined.chars().count() >= 4
                && !groups
                    .iter()
                    .any(|g| g.id == record.id && g.chosen == record.name)
            {
                groups.push(NameGroup {
                    id: record.id.clone(),
                    chosen: record.name.clone(),
                    variants: vec![joined, record.name.clone()],
                });
            }
        }
        for form in proper_forms {
            let chosen = form.replace('裡', "里");
            // 已在相近寫法組內的專名併入該組，選定寫法同步改里形。
            if let Some(group) = groups
                .iter_mut()
                .find(|g| g.id == record.id && g.variants.iter().any(|v| v == &form))
            {
                if !group.variants.iter().any(|v| v == &chosen) {
                    group.variants.push(chosen);
                }
                if group.chosen.contains('裡') {
                    group.chosen = group.chosen.replace('裡', "里");
                }
            } else if !groups
                .iter()
                .any(|g| g.id == record.id && g.chosen == chosen)
            {
                groups.push(NameGroup {
                    id: record.id.clone(),
                    chosen: chosen.clone(),
                    variants: vec![form, chosen],
                });
            }
        }
    }
    groups
}

/// 術語異體變體組。回與迴是常見異體混用，同一術語在切片與
/// 摘要出現兩種寫法時，以切片多數寫法為準統一。裡與里語意
/// 不同且專名已由音譯機制處理，不納入術語統一，避免方位詞彙
/// 被誤改或把專名里形轉回去。
/// 候選術語取摘要中含混用字的三到五字片段，變體在切片出現至少
/// 五次且為原寫法兩倍以上才成立，避免把正常詞彙誤統一。
/// 不硬編碼任何作品術語，選定寫法完全由素材次數決定。
fn term_groups(content: &str, slices: &str) -> Vec<NameGroup> {
    const CONFUSABLE: &[(char, char)] = &[
        ('回', '迴'),
        ('迴', '回'),
        ('臺', '台'),
        ('台', '臺'),
        ('麼', '麽'),
        ('麽', '麼'),
    ];
    let chars: Vec<char> = content.chars().collect();
    let mut candidates: Vec<(String, String)> = Vec::new();
    for len in (3..=5).rev() {
        for window in chars.windows(len) {
            if !window.iter().all(|c| text::hanzi_count(&c.to_string()) > 0) {
                continue;
            }
            for (i, c) in window.iter().enumerate() {
                let Some((_, alt)) = CONFUSABLE.iter().find(|(from, _)| from == c) else {
                    continue;
                };
                let term: String = window.iter().collect();
                let mut variant_chars = window.to_vec();
                variant_chars[i] = *alt;
                let variant: String = variant_chars.iter().collect();
                if candidates.iter().any(|(t, v)| t == &term && v == &variant) {
                    continue;
                }
                let term_count = slices.matches(term.as_str()).count();
                let variant_count = slices.matches(variant.as_str()).count();
                if variant_count >= 5 && variant_count > term_count * 2 {
                    candidates.push((term, variant));
                }
            }
        }
    }
    // 長術語優先，子片段與包含已選術語的片段不重複建組。
    candidates.sort_by_key(|(term, _)| std::cmp::Reverse(term.chars().count()));
    let mut groups: Vec<NameGroup> = Vec::new();
    for (term, variant) in candidates {
        if groups
            .iter()
            .any(|g| g.chosen.contains(&variant) || variant.contains(&g.chosen))
        {
            continue;
        }
        groups.push(NameGroup {
            id: "術語".to_string(),
            chosen: variant.clone(),
            variants: vec![term, variant],
        });
    }
    groups
}

/// 摘要專名統一的全部變體組，實體譯名加術語異體。
fn groups_for(content: &str) -> Vec<NameGroup> {
    let mut groups = name_groups();
    groups.extend(term_groups(content, &load_slices()));
    groups
}

/// 譯名變體命中，實體 ID、選定寫法與各寫法次數。
type NameHit = (String, String, Vec<(String, usize)>);

/// 某寫法在文本中可統一替換的出現次數。後接間隔號是全名
/// 一部分不計。二字簡稱只在之字結構或句讀前計，避免理由裡、
/// 由裡面這類一般詞彙被誤認成專名簡稱。
fn count_form(content: &str, form: &str) -> usize {
    let mut count = 0usize;
    let mut rest = content;
    let mut prev: Option<char> = None;
    while let Some(pos) = rest.find(form) {
        let before = &rest[..pos];
        let after = &rest[pos + form.len()..];
        let prev_char = before.chars().last().or(prev);
        if replaceable(prev_char, after, form) {
            count += 1;
        }
        prev = form.chars().last();
        rest = after;
    }
    count
}

fn replaceable(prev: Option<char>, after: &str, form: &str) -> bool {
    if after.starts_with('·') {
        return false;
    }
    if form.chars().count() == 2 {
        let next = after.chars().next();
        let boundary =
            next.is_none() || next.is_some_and(|c| "之的，。、；：！？」』）\n ".contains(c));
        // 理由裡的由裡是一般詞彙的一部分，不是專名簡稱。
        return boundary && prev != Some('理');
    }
    true
}

/// 摘要中出現非選定寫法的變體組與各寫法次數。
/// 只出現錯誤寫法、選定寫法未出現也算不統一，check 必須擋下，
/// 否則專名裡形與術語異體在選定寫法缺席時會漏檢。
fn name_variant_hits(content: &str, groups: &[NameGroup]) -> Vec<NameHit> {
    groups
        .iter()
        .filter_map(|group| {
            let hits: Vec<(String, usize)> = group
                .variants
                .iter()
                .map(|form| (form.clone(), count_form(content, form)))
                .filter(|(_, count)| *count > 0)
                .collect();
            let has_wrong = hits.iter().any(|(form, _)| form != &group.chosen);
            has_wrong.then(|| (group.id.clone(), group.chosen.clone(), hits))
        })
        .collect()
}

/// 把譯名變體統一為選定寫法。全名含間隔號時不動，
/// 變體後接間隔號代表全名的一部分，也不替換。
fn unify_names(content: &str, groups: &[NameGroup]) -> (String, Vec<String>) {
    let mut replacements: Vec<(&str, &str)> = Vec::new();
    for group in groups {
        for form in &group.variants {
            if form != &group.chosen {
                replacements.push((form.as_str(), group.chosen.as_str()));
            }
        }
    }
    replacements.sort_by_key(|(form, _)| std::cmp::Reverse(form.chars().count()));
    let mut notes = Vec::new();
    let mut out = content.to_string();
    for (form, chosen) in replacements {
        let mut rebuilt = String::with_capacity(out.len());
        let mut rest = out.as_str();
        let mut count = 0usize;
        let mut prev: Option<char> = None;
        while let Some(pos) = rest.find(form) {
            let before = &rest[..pos];
            let after = &rest[pos + form.len()..];
            let prev_char = before.chars().last().or(prev);
            rebuilt.push_str(before);
            if replaceable(prev_char, after, form) {
                rebuilt.push_str(chosen);
                count += 1;
                prev = chosen.chars().last();
            } else {
                rebuilt.push_str(form);
                prev = form.chars().last();
            }
            rest = after;
        }
        rebuilt.push_str(rest);
        if count > 0 {
            notes.push(format!("專名 {form} 統一為 {chosen}，共 {count} 處"));
            out = rebuilt;
        }
    }
    (out, notes)
}

/// 長段落依句界分行，避免文字牆。每段超過 260 漢字且至少四句時，
/// 在最接近一半的句界切成兩段，遞迴處理更長段落。字數不變。
fn split_long_paragraphs(body: &str) -> String {
    body.split("\n\n")
        .flat_map(|paragraph| split_paragraph(paragraph.trim()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn split_paragraph(paragraph: &str) -> Vec<String> {
    if text::hanzi_count(paragraph) <= 260 || paragraph.starts_with('#') {
        return vec![paragraph.to_string()];
    }
    // 句界位置，句號等標點之後。
    let chars: Vec<char> = paragraph.chars().collect();
    let bounds: Vec<usize> = chars
        .iter()
        .enumerate()
        .filter(|(_, c)| "。！？".contains(**c))
        .map(|(i, _)| i + 1)
        .filter(|&i| i < chars.len())
        .collect();
    if bounds.len() < 3 {
        return vec![paragraph.to_string()];
    }
    let total = text::hanzi_count(paragraph);
    let mut hanzi_so_far = 0usize;
    let mut best = bounds[0];
    let mut best_diff = usize::MAX;
    let mut bound_iter = bounds.iter().peekable();
    for (i, c) in chars.iter().enumerate() {
        if text::hanzi_count(&c.to_string()) > 0 {
            hanzi_so_far += 1;
        }
        if bound_iter.peek() == Some(&&(i + 1)) {
            bound_iter.next();
            let diff = (total / 2).abs_diff(hanzi_so_far);
            if diff < best_diff {
                best_diff = diff;
                best = i + 1;
            }
        }
    }
    let first: String = chars[..best].iter().collect();
    let second: String = chars[best..].iter().collect();
    let mut parts = split_paragraph(first.trim());
    parts.extend(split_paragraph(second.trim()));
    parts
}

/// 語句完整性錯誤，段落序號與結尾片段。
struct IncompleteSentence {
    paragraph: usize,
    tail: String,
}

/// 每段落必須以終止標點結束。允許終止標點後接右引號或右括號，
/// 省略號也算完整結尾。斷在逗號、頓號、冒號、分號或連接詞
/// 代表修訂時句子被截斷或補丁未接完，check 必須擋下。
fn incomplete_sentences(body: &str) -> Vec<IncompleteSentence> {
    body.split("\n\n")
        .map(str::trim)
        .filter(|paragraph| !paragraph.is_empty() && !paragraph.starts_with('#'))
        .enumerate()
        .filter_map(|(index, paragraph)| {
            let trimmed = paragraph.trim_end_matches(['」', '』', '）', ')', '】', '》']);
            let complete = trimmed
                .chars()
                .last()
                .is_some_and(|c| "。！？…".contains(c));
            (!complete).then(|| IncompleteSentence {
                paragraph: index + 1,
                tail: paragraph
                    .chars()
                    .rev()
                    .take(24)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect(),
            })
        })
        .collect()
}

pub fn check_summary(file: &str, plan_path: &str) -> Result<i32> {
    let data = schema::load_typed::<SummaryPlan>(plan_path)?;
    let content = schema::read(file)?;
    let parsed = parse_segments(&content);
    let segments = &data.segments;
    let mut ok = parsed.len() == segments.len();
    if !ok {
        println!(
            "段數不符：摘要 {} 段，plan {} 段",
            parsed.len(),
            segments.len()
        );
    }
    for (segment, got) in segments.iter().zip(parsed.iter()) {
        let words = text::hanzi_count(&got.body);
        let min_words = segment.min_words;
        let max_words = segment.max_words;
        let good = got.start == segment.start
            && got.end == segment.end
            && (min_words..=max_words).contains(&(words as i64));
        ok = ok && good;
        println!(
            "段 {} Ch. {}-{}：{words} 字（目標 {}，範圍 {min_words}-{max_words}）{}",
            segment.segment,
            got.start,
            got.end,
            segment.target_words,
            if good { "" } else { " 不合格" }
        );
    }
    // 品質檢查，段內與跨段重複、譯名變體、轉換殘留。
    // 重複相似度 0.75 以上與譯名變體、轉換殘留為不合格，
    // 0.55 到 0.75 為警告，提示人工確認是否為正常回扣。
    let duplicates = find_duplicates(&parsed);
    let (mut dup_errors, mut dup_warnings) = (0usize, 0usize);
    for dup in &duplicates {
        if dup.score >= 0.75 {
            dup_errors += 1;
            println!(
                "重複不合格 {} 相似度 {:.2}「{}」與「{}」",
                dup.where_, dup.score, dup.first, dup.second
            );
        } else {
            dup_warnings += 1;
            println!(
                "重複警告 {} 相似度 {:.2}「{}」與「{}」",
                dup.where_, dup.score, dup.first, dup.second
            );
        }
    }
    if dup_errors > 0 {
        ok = false;
    }
    // 相鄰句墊話只警告不判不合格，逐組確認是否複述結論。
    let adjacent = adjacent_warnings(&parsed);
    for dup in &adjacent {
        println!(
            "相鄰句墊話警告 {} 相似度 {:.2}「{}」與「{}」",
            dup.where_, dup.score, dup.first, dup.second
        );
    }
    // 語句完整性是辯論修訂後的確定性 gate，斷句直接不合格。
    for (index, segment) in parsed.iter().enumerate() {
        for incomplete in incomplete_sentences(&segment.body) {
            ok = false;
            println!(
                "語句不完整 段 {} Ch. {}-{} 第 {} 段落結尾「{}」，段落必須以句號、問號或驚嘆號結束，整段重排後重跑 check",
                index + 1,
                segment.start,
                segment.end,
                incomplete.paragraph,
                incomplete.tail
            );
        }
    }
    let groups = groups_for(&content);
    let hits = name_variant_hits(&content, &groups);
    for (id, chosen, forms) in &hits {
        ok = false;
        let listed: Vec<String> = forms
            .iter()
            .map(|(form, count)| format!("{form} {count} 次"))
            .collect();
        println!(
            "專名不統一 {id} {}，應統一為 {chosen}，跑 summary assemble 或 check --fix 自動統一",
            listed.join("、")
        );
    }
    let residues = text::conversion_residues(&content);
    if !residues.is_empty() {
        ok = false;
        println!(
            "轉換殘留 {}，跑 summary assemble 或 check --fix 自動修正",
            residues.join("、")
        );
    }
    if dup_warnings > 0 || dup_errors > 0 || !adjacent.is_empty() {
        println!(
            "重複檢查，警告 {dup_warnings} 組，不合格 {dup_errors} 組，相鄰句墊話警告 {} 組",
            adjacent.len()
        );
    }
    println!(
        "{}",
        if ok {
            "全部合格"
        } else {
            "有不合格項目，依上列指示整段重排、刪重複、統一專名或修正字形"
        }
    );
    Ok(if ok { 0 } else { 1 })
}

/// 摘要組裝統一走程式：讀 staging/summary_segments/segment_*.md 分段檔，
/// 依 plan 段序組裝、正規化標題與字形、段間空一行，寫入 accepted/summary.md。
/// 子代理只寫分段內容，不手拼整份摘要。分段檔可含或不含標題行。
pub fn assemble(plan_path: &str, segments_dir: &str, out: &str) -> Result<i32> {
    let data = schema::load_typed::<SummaryPlan>(plan_path)?;
    let mut parts: Vec<String> = Vec::new();
    for segment in &data.segments {
        let path = format!("{segments_dir}/segment_{:03}.md", segment.segment);
        let raw = schema::read(&path)?;
        let body = strip_segment_heading(&raw);
        parts.push(format!(
            "## Ch. {}-{}\n{}",
            segment.start,
            segment.end,
            split_long_paragraphs(body.trim())
        ));
    }
    let assembled = parts.join("\n\n") + "\n";
    // 先 s2tw 正規化再專名統一，順序不可反。統一選定的音譯里形
    // 若再跑 s2tw 會被轉回裡形，所以統一後直接寫入不重跑正規化。
    let normalized = text::normalize(&assembled);
    let (assembled, notes) = unify_names(&normalized, &groups_for(&normalized));
    for note in &notes {
        println!("FIX {note}");
    }
    schema::write(out, &assembled)?;
    println!(
        "已組裝 {} 段摘要至 {out}，字形與標題格式由程式保證",
        data.segments.len()
    );
    check_summary(out, plan_path)
}

/// 去除分段檔自帶標題行，標題一律由 plan 重建。
fn strip_segment_heading(raw: &str) -> String {
    let mut lines = raw.lines();
    match lines.next() {
        Some(first) if heading().is_match(first.trim()) => lines.collect::<Vec<_>>().join("\n"),
        _ => raw.to_string(),
    }
}

/// 摘要格式修復：正規化字形與標點，標題依 plan 順序重建，段間空一行。
/// 段數與 plan 不符時不重建標題，只正規化並交給 check 報錯。
pub fn fix_summary(file: &str, plan_path: &str) -> Result<Vec<String>> {
    let data = schema::load_typed::<SummaryPlan>(plan_path)?;
    let content = schema::read(file)?;
    let normalized = text::normalize(&content);
    let heads: Vec<_> = heading().captures_iter(&normalized).collect();
    let mut fixes = Vec::new();
    if normalized != content {
        fixes.push("摘要已跑 s2tw 與標點正規化".to_string());
    }
    let rebuilt = if heads.len() == data.segments.len() {
        let mut parts: Vec<String> = Vec::new();
        for (index, captures) in heads.iter().enumerate() {
            let whole = captures.get(0).expect("標題比對必有整體範圍");
            let body_end = heads
                .get(index + 1)
                .and_then(|next| next.get(0))
                .map_or(normalized.len(), |next| next.start());
            let segment = &data.segments[index];
            parts.push(format!(
                "## Ch. {}-{}\n{}",
                segment.start,
                segment.end,
                split_long_paragraphs(normalized[whole.end()..body_end].trim())
            ));
        }
        fixes.push("摘要標題已依 plan 重建，段間空一行，長段落已分行".to_string());
        parts.join("\n\n") + "\n"
    } else {
        normalized
    };
    // rebuilt 已正規化，專名統一後直接寫入，理由同 assemble。
    let (rebuilt, notes) = unify_names(&rebuilt, &groups_for(&rebuilt));
    fixes.extend(notes);
    if rebuilt != content {
        schema::write(file, &rebuilt)?;
    }
    for fix in &fixes {
        println!("FIX {fix}");
    }
    Ok(fixes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(segment: u64, start: u64, end: u64, source_hanzi: u64) -> SummarySegment {
        SummarySegment {
            segment,
            start,
            end,
            story_chapters: end - start + 1,
            source_hanzi,
            target_words: 0,
            min_words: 0,
            max_words: 0,
            batches: Vec::new(),
            rewrite: false,
            extra: Default::default(),
        }
    }

    fn plan_with(segments: Vec<SummarySegment>) -> SummaryPlan {
        SummaryPlan {
            hanzi_per_segment: 20000,
            words_per_segment: 0,
            tolerance: 0.0,
            segments,
            total_target_words: 0,
            covered_story_chapters: 0,
            unverified_story_chapters: 0,
            extra: Default::default(),
        }
    }

    #[test]
    fn rewrite_marks_segment_covering_old_tail() {
        let old = plan_with(vec![segment(1, 1, 10, 21000), segment(2, 11, 13, 6000)]);
        let tail = old_tail(Some(&old), 20000);
        assert_eq!(tail, Some((11, 13)));
        assert!(!needs_rewrite(1, 10, tail));
        assert!(needs_rewrite(11, 20, tail));
        assert!(needs_rewrite(5, 15, tail));
        assert!(!needs_rewrite(21, 30, tail));
    }

    #[test]
    fn full_tail_or_missing_plan_needs_no_rewrite() {
        let old = plan_with(vec![segment(1, 1, 10, 21000)]);
        assert_eq!(old_tail(Some(&old), 20000), None);
        assert_eq!(old_tail(None, 20000), None);
        assert!(!needs_rewrite(1, 10, None));
    }

    #[test]
    fn segment_long_chapters_by_hanzi() {
        // 長章書一章近預算或超預算，逐章成段，不切章中間。
        let story: Vec<(u64, u64)> = vec![(1, 18000), (2, 25000), (3, 11000), (4, 9000)];
        let segments = segment_story(&story, 20000);
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0], vec![(1, 18000)]);
        assert_eq!(segments[1], vec![(2, 25000)]);
        assert_eq!(segments[2], vec![(3, 11000), (4, 9000)]);
        // 單章超預算自成一段。
        let story: Vec<(u64, u64)> = vec![(1, 30000), (2, 30000)];
        assert_eq!(segment_story(&story, 20000).len(), 2);
        // 短章未達半預算時併入下一章，不自成一段。
        let story: Vec<(u64, u64)> = vec![(1, 500), (2, 18000), (3, 18000)];
        let segments = segment_story(&story, 20000);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0], vec![(1, 500), (2, 18000)]);
    }

    #[test]
    fn segment_short_chapters_near_ten_per_segment() {
        // 短章書每章約 2000 漢字，約 10 章一段，近似舊行為。
        let story: Vec<(u64, u64)> = (1..=25).map(|n| (n, 2000)).collect();
        let segments = segment_story(&story, 20000);
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].len(), 10);
        assert_eq!(segments[1].len(), 10);
        // 尾段不足預算，保留為最後一段供比例縮小。
        assert_eq!(segments[2].len(), 5);
        assert_eq!(segments[2].iter().map(|(_, h)| h).sum::<u64>(), 10000);
    }

    #[test]
    fn hanzi_count_boundaries() {
        // 四個 CJK 區段的起訖字元都計入。
        assert_eq!(
            text::hanzi_count("\u{3400}\u{4dbf}\u{4e00}\u{9fff}\u{f900}\u{faff}"),
            6
        );
        assert_eq!(text::hanzi_count("\u{20000}\u{2fa1f}"), 2);
        // 區段外的相鄰字元與 ASCII 不計入。
        assert_eq!(text::hanzi_count("\u{33ff}\u{4dc0}\u{a000}abc123，。"), 0);
    }

    #[test]
    fn duplicates_detected_within_and_across_segments() {
        let segments = parse_segments(
            "## Ch. 1-1\n雷姆靠嗅覺追蹤魔女臭味尋路，鐵球從處刑工具轉為護送武器。兩人救出孩童。雷姆以嗅覺尋回昴，鐵球也從處刑工具轉為護送武器。\n\n## Ch. 2-2\n鐵球也從處刑工具轉為護送武器，眾人回到宅邸休息養傷。\n",
        );
        let found = find_duplicates(&segments);
        assert!(
            found
                .iter()
                .any(|d| d.score >= 0.75 && d.where_.contains("段內"))
        );
        assert!(found.iter().any(|d| d.where_.contains("跨段")));
        // 正常回扣措辭不同且子句短，不誤殺。
        let clean = parse_segments(
            "## Ch. 1-1\n昴在王都醒來，遇見銀髮少女，陪她追查徽章下落。\n\n## Ch. 2-2\n昴再次醒來，這回提前布局，拖住刺客等援軍趕到。\n",
        );
        assert!(find_duplicates(&clean).is_empty());
    }

    #[test]
    fn adjacent_padding_warned_not_normal_narration() {
        // 相鄰句換說法複述結論，字面重疊低，組合門檻警告。
        let padded = parse_segments(
            "## Ch. 1-1\n銀髮少女與同行的帕克出手救治了他，帕克還勸她接受昴的幫忙，認為昴沒有惡意。銀髮少女原本不願牽連陌生人，是帕克說沒有從昴身上感覺到惡意，她才接受他的協助。\n",
        );
        assert_eq!(adjacent_warnings(&padded).len(), 1);
        // 正常推進新事件的相鄰句不警告。
        let normal = parse_segments(
            "## Ch. 1-1\n昴在王都醒來，遇見銀髮少女，陪她追查徽章下落。兩人循線前往貧民窟，入夜後抵達贓物庫門前。\n",
        );
        assert!(adjacent_warnings(&normal).is_empty());
    }

    #[test]
    fn name_variants_unified_not_descriptive_aliases() {
        assert!(name_variant("菲莉絲", "菲利絲"));
        assert!(name_variant("菲利絲", "菲利克斯"));
        assert!(!name_variant("銀髮少女", "愛蜜莉雅"));
        assert!(!name_variant("艾爾莎", "艾爾莎·葛蘭西爾特"));
        let groups = vec![NameGroup {
            id: "E017".to_string(),
            chosen: "菲莉絲".to_string(),
            variants: vec![
                "菲利克斯".to_string(),
                "菲利絲".to_string(),
                "菲莉絲".to_string(),
            ],
        }];
        let (out, notes) = unify_names("菲利絲治療昴，菲利克斯·阿蓋爾在旁，菲莉絲點頭。", &groups);
        assert_eq!(out, "菲莉絲治療昴，菲利克斯·阿蓋爾在旁，菲莉絲點頭。");
        assert_eq!(notes.len(), 1);
        let hits = name_variant_hits("菲利絲與菲莉絲", &groups);
        assert_eq!(hits.len(), 1);
        assert!(name_variant_hits("菲莉絲與菲莉絲", &groups).is_empty());
        // 只出現錯誤寫法、選定寫法缺席也擋下。
        assert_eq!(name_variant_hits("菲利絲治療昴", &groups).len(), 1);
        // 全名間隔號前段不算錯誤寫法，不會永遠擋下。
        assert!(name_variant_hits("菲利克斯·阿蓋爾在旁", &groups).is_empty());
    }

    #[test]
    fn proper_name_li_unified_with_guard() {
        // 音譯專名裡形統一為里形，二字簡稱只在之字結構替換，
        // 理由裡、由裡面等一般詞彙不誤改。
        let groups = vec![
            NameGroup {
                id: "E019".to_string(),
                chosen: "由里烏斯".to_string(),
                variants: vec!["由裡烏斯".to_string(), "由里烏斯".to_string()],
            },
            NameGroup {
                id: "E019".to_string(),
                chosen: "由里".to_string(),
                variants: vec!["由裡".to_string(), "由里".to_string()],
            },
            NameGroup {
                id: "E037".to_string(),
                chosen: "里卡德".to_string(),
                variants: vec!["裡卡德".to_string(), "里卡德".to_string()],
            },
        ];
        let (out, notes) = unify_names(
            "由裡烏斯以由裡之名率援軍，裡卡德在旁。他的理由裡沒有由裡面。",
            &groups,
        );
        assert_eq!(
            out,
            "由里烏斯以由里之名率援軍，里卡德在旁。他的理由裡沒有由裡面。"
        );
        assert_eq!(notes.len(), 3);
        assert_eq!(name_variant_hits("由裡烏斯來了", &groups).len(), 1);
        assert!(name_variant_hits("由里烏斯來了，理由裡沒有", &groups).is_empty());
    }

    #[test]
    fn term_variant_unified_by_slice_majority() {
        // 術語異體以切片多數寫法為準，不硬編碼術語。
        let slices = "死亡迴歸發動。".repeat(9) + "死亡回歸一次。";
        let groups = term_groups("他說出死亡回歸的禁忌，死亡迴歸再次發動。", &slices);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].chosen, "死亡迴歸");
        let (out, _) = unify_names("他說出死亡回歸的禁忌。", &groups);
        assert_eq!(out, "他說出死亡迴歸的禁忌。");
        // 切片次數不足或接近時不建組，避免誤統一正常詞彙。
        assert!(term_groups("回歸自然。", "迴歸自然。迴歸自然。").is_empty());
        assert!(term_groups("死亡回歸。", &"死亡迴歸。死亡回歸。".repeat(4)).is_empty());
    }

    #[test]
    fn long_paragraph_split_at_sentence_boundary() {
        let sentence = "昴拖著傷體走進森林尋找失蹤的同伴，沿途留下記號。";
        let body = sentence.repeat(12);
        let split = split_long_paragraphs(&body);
        assert!(split.contains("\n\n"));
        assert_eq!(text::hanzi_count(&split), text::hanzi_count(&body));
        for part in split.split("\n\n") {
            assert!(text::hanzi_count(part) <= 300);
        }
        // 短段落不動。
        assert_eq!(split_long_paragraphs("短段落。"), "短段落。");
    }

    #[test]
    fn incomplete_sentence_ending_rejected() {
        let parsed = parse_segments(
            "## Ch. 1-1\n眾人以為攻勢奏效，隊長被掃中後消失，只留下血跡，\n\n## Ch. 2-2\n他說「走吧。」\n\n下一段完整結束！\n",
        );
        let found = incomplete_sentences(&parsed[0].body);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].paragraph, 1);
        assert!(found[0].tail.ends_with('，'));
        assert!(incomplete_sentences(&parsed[1].body).is_empty());
    }

    #[test]
    fn full_name_middle_dot_restored_not_short_name() {
        let groups = vec![NameGroup {
            id: "E051".to_string(),
            chosen: "甲乙·丙丁".to_string(),
            variants: vec!["甲乙丙丁".to_string(), "甲乙·丙丁".to_string()],
        }];
        let (out, notes) = unify_names("甲乙丙丁現身，甲乙隨後離開。", &groups);
        assert_eq!(out, "甲乙·丙丁現身，甲乙隨後離開。");
        assert_eq!(notes.len(), 1);
        assert_eq!(name_variant_hits("甲乙丙丁現身", &groups).len(), 1);
        assert!(name_variant_hits("甲乙·丙丁現身，甲乙離開", &groups).is_empty());
    }

    #[test]
    fn rounding_matches_python() {
        assert_eq!(py_round(2.5), 2);
        assert_eq!(py_round(3.5), 4);
        assert_eq!(py_round(450.0), 450);
    }
}
