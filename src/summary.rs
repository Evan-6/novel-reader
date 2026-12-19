//! 分段劇情摘要的 plan 與 check。
//! plan 只涵蓋已驗收批次覆蓋的正文章節，check 逐段核對章號範圍與漢字數。

use anyhow::{Result, bail};
use regex::Regex;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use crate::config::{CheckThresholds, ResolvedConfig, SummaryBudgetConfig};
use crate::schema::{self, BatchStatus, EntityRecord, SummaryPlan, SummarySegment};
use crate::text;

mod evidence;
use evidence::Evidence;
#[cfg(test)]
use evidence::material_sentences;

pub const PLAN: &str = "staging/summary_plan.json";
pub const SUMMARY: &str = "accepted/summary.md";
/// 獨立審核憑證，assemble 與 check --fix 產交付版前必須存在。
pub const REVIEW_CREDENTIAL: &str = "staging/summary_review.md";

/// 句末章號引註，驗證態專用標記。格式如（Ch. 12）。或（Ch. 12-13）。
fn citation() -> &'static Regex {
    static CITATION: OnceLock<Regex> = OnceLock::new();
    CITATION.get_or_init(|| {
        Regex::new(r"[（(]Ch\.\s*(\d+)(?:\s*[-–—]\s*(\d+))?[）)]").expect("引註 regex 錯誤")
    })
}

/// 剝除章號引註。引註是驗證層的溯源標記，不是敘事內容，
/// 相似度比對前必須先剝，否則 Ch 與章號數字進 bigram 污染分數。
fn strip_citations(text: &str) -> String {
    citation().replace_all(text, "").into_owned()
}

fn heading() -> &'static Regex {
    static HEADING: OnceLock<Regex> = OnceLock::new();
    HEADING.get_or_init(|| {
        // 相容舊版與驗證稿的 Ch. 標題，交付只產生中文章題。
        Regex::new(
            r"(?m)^## (?:Ch\. (\d+)[ \t]*[-–][ \t]*(\d+)|第 (\d+)(?:[-–](\d+))? 章)[ \t\r]*$",
        )
        .expect("摘要標題 regex 錯誤")
    })
}

fn delivery_heading(start: u64, end: u64) -> String {
    if start == end {
        format!("## 第 {start} 章")
    } else {
        format!("## 第 {start}–{end} 章")
    }
}

/// 只掃交付正文。章題已由 parse_segments 分離，引註位置另由 citation_issues 驗證。
fn pipeline_markers(body: &str) -> Vec<String> {
    static META: OnceLock<Regex> = OnceLock::new();
    let re = META.get_or_init(|| {
        Regex::new(
            r"屬素材矛盾|素材|骨架|實體備註|實體卡|L1\s*切片|〔遮蔽〕|〔孤立片段〕|(?i:Ch\.)\s*\d+",
        )
        .unwrap()
    });
    re.find_iter(&strip_citations(body))
        .map(|m| m.as_str().to_owned())
        .collect()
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
/// 單章超過預算時自成一段，但本段原文漢字低於預算一成時不切段，
/// 下一章即使超過預算也併入本段，短序章不被孤立成一段。尾段低於
/// 預算一成時併入前段。回傳每段的章號與原文漢字數清單，切段後才計素材。
fn segment_story(story: &[(u64, u64)], hanzi_per_segment: u64) -> Vec<Vec<(u64, u64)>> {
    // 低於預算一成的段落太小，獨立成段只會產出碎片段落。
    let tiny = |hanzi: u64| hanzi.saturating_mul(10) < hanzi_per_segment;
    let mut segments: Vec<Vec<(u64, u64)>> = Vec::new();
    let mut current: Vec<(u64, u64)> = Vec::new();
    let mut current_hanzi: u64 = 0;
    for &(chapter, hanzi) in story {
        if !current.is_empty()
            && !tiny(current_hanzi)
            && (hanzi > hanzi_per_segment
                || (current_hanzi * 2 >= hanzi_per_segment
                    && current_hanzi + hanzi > hanzi_per_segment))
        {
            segments.push(std::mem::take(&mut current));
            current_hanzi = 0;
        }
        current.push((chapter, hanzi));
        current_hanzi += hanzi;
    }
    if !current.is_empty() {
        segments.push(current);
    }
    // 尾段過小併入前段，全書只有一段時保留原樣。
    while segments.len() >= 2 {
        let tail_hanzi: u64 = segments[segments.len() - 1]
            .iter()
            .map(|(_, hanzi)| hanzi)
            .sum();
        if !tiny(tail_hanzi) {
            break;
        }
        let tail = segments.pop().expect("尾段存在");
        segments.last_mut().expect("前段存在").extend(tail);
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

/// 災難上限，段內實際素材漢字乘倍率取整數下限，
/// 超過視為膨脹灌水。素材為零時回傳 0 表示無法判定。
fn hard_ceiling(cfg: &SummaryBudgetConfig, material_hanzi: u64) -> i64 {
    (material_hanzi as f64 * cfg.hard_ceiling_material_ratio).floor() as i64
}

/// 先按原文估算，再逐段以可用素材封頂，餘額不轉給其他段。
fn set_budget(
    cfg: &SummaryBudgetConfig,
    segment: &mut SummarySegment,
    material: u64,
) -> Result<()> {
    schema::check(
        material > 0,
        format!("段 {} 沒有可用素材漢字，請核對 L1", segment.segment),
    )?;
    let cap = ((material as f64 * cfg.material_ratio_cap).floor() as i64).max(1);
    let target = segment.raw_target_words.min(cap);
    segment.material_hanzi = material;
    segment.target_words = target;
    segment.min_words = py_round(target as f64 * cfg.soft_floor_ratio);
    // 雙層上限與雙層下限對稱。軟上限錨目標，超過只警告，
    // 寫手不為壓字數砍文法黏著劑。災難上限錨實際素材，
    // 超過視為膨脹灌水 Hard Fail。
    segment.max_words = py_round(target as f64 * cfg.soft_ceiling_ratio);
    segment.hard_max_words = hard_ceiling(cfg, material);
    Ok(())
}

pub fn plan(cfg: &ResolvedConfig) -> Result<SummaryPlan> {
    cfg.validate()?;
    let hanzi_per_segment = cfg.summary.hanzi_per_segment;
    let words_per_segment = cfg.summary.words_per_segment;
    let material_ratio = cfg.summary.material_ratio_cap;
    // plan 頂層 tolerance 保留舊欄位相容，值為軟上限容差。
    let tolerance = cfg.summary.soft_ceiling_ratio - 1.0;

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
        .take_while(|batch| progress.l1_status(batch.id) == Some(BatchStatus::Verified))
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
            let mut hanzi = 0;
            for &[a, b] in &chapter.spans {
                let span = raw
                    .get(a as usize..b as usize)
                    .ok_or_else(|| anyhow::anyhow!("Ch. {} 原文座標越界", index + 1))?;
                hanzi += text::hanzi_count_chars(span);
            }
            Ok((index as u64 + 1, hanzi as u64))
        })
        .collect::<Result<_>>()?;
    schema::check(!story.is_empty(), "尚無已驗收正文章節，先完成至少一批 L1")?;

    let mut segments: Vec<SummarySegment> = Vec::new();
    for part in segment_story(&story, hanzi_per_segment as u64) {
        let source_hanzi: u64 = part.iter().map(|(_, hanzi)| hanzi).sum();
        let raw_target_words =
            py_round(words_per_segment as f64 * source_hanzi as f64 / hanzi_per_segment as f64)
                .max(1);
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
            raw_target_words,
            material_hanzi: 0,
            target_words: 0,
            min_words: 0,
            max_words: 0,
            hard_max_words: 0,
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
    let unverified = total_story - story.len();
    let mut data = SummaryPlan {
        hanzi_per_segment: hanzi_per_segment as u64,
        words_per_segment: words_per_segment as u64,
        material_ratio,
        tolerance,
        segments,
        total_target_words: 0,
        covered_story_chapters: story.len() as u64,
        unverified_story_chapters: unverified as u64,
        extra: Default::default(),
    };
    let evidence = Evidence::load(&data)?;
    let mut total_material = 0;
    let mut total_raw = 0;
    let mut total_min = 0;
    let mut total_soft_max = 0;
    for segment in &mut data.segments {
        let material = evidence.material_hanzi(segment);
        set_budget(&cfg.summary, segment, material)?;
        total_material += material;
        total_raw += segment.raw_target_words;
        total_min += segment.min_words;
        total_soft_max += segment.max_words;
        data.total_target_words += segment.target_words;
    }
    data.extra.insert("config".to_string(), cfg.snapshot());
    schema::write_document(PLAN, &schema::dump_typed(&data))?;
    println!(
        "{} 段，素材 {total_material} 漢字，原估 {total_raw} 字，總目標 {} 字，軟下限合計 {total_min} 字，軟上限合計 {total_soft_max} 字，覆蓋 Ch. {} - {}（正文 {} 章）",
        data.segments.len(),
        data.total_target_words,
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
            let first = if captures.get(1).is_some() { 1 } else { 3 };
            let start = captures[first].parse().unwrap_or_default();
            let end = captures
                .get(first + 1)
                .map_or(start, |m| m.as_str().parse().unwrap_or_default());
            ParsedSegment {
                start,
                end,
                body: content[whole.end()..body_end].trim().to_string(),
            }
        })
        .collect()
}

/// 去重比對單位，子句去除標點後至少 12 字。
/// 門檻經實例校準，短子句與人名重複不誤殺，長子句高度重疊才報。
fn clauses(body: &str) -> Vec<String> {
    let body = strip_citations(body);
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

fn bigram_set(s: &str) -> HashSet<(char, char)> {
    let stripped = strip_citations(s);
    let chars: Vec<char> = stripped
        .chars()
        .filter(|c| c.is_alphanumeric() || text::hanzi_count(&c.to_string()) > 0)
        .collect();
    chars.windows(2).map(|w| (w[0], w[1])).collect()
}

/// 兩句的 bigram 統計，Dice、共享 bigram 數與較短句涵蓋率。
/// 引註先剝除，Ch 與章號數字不進計算。
fn bigram_stats(a: &str, b: &str) -> (f64, usize, f64) {
    let (ga, gb) = (bigram_set(a), bigram_set(b));
    if ga.is_empty() || gb.is_empty() {
        return (0.0, 0, 0.0);
    }
    let shared = ga.intersection(&gb).count();
    (
        2.0 * shared as f64 / (ga.len() + gb.len()) as f64,
        shared,
        shared as f64 / ga.len().min(gb.len()) as f64,
    )
}

fn bigram_dice(a: &str, b: &str) -> f64 {
    bigram_stats(a, b).0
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
fn find_duplicates(cfg: &CheckThresholds, segments: &[ParsedSegment]) -> Vec<Duplicate> {
    let mut found = Vec::new();
    let units: Vec<Vec<String>> = segments.iter().map(|s| clauses(&s.body)).collect();
    for (index, segment) in segments.iter().enumerate() {
        for (i, a) in units[index].iter().enumerate() {
            for b in units[index].iter().skip(i + 1) {
                let score = bigram_dice(a, b);
                if score >= cfg.dup_warn_dice {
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
                    if score >= cfg.dup_warn_dice {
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
fn adjacent_warnings(cfg: &CheckThresholds, segments: &[ParsedSegment]) -> Vec<Duplicate> {
    let mut found = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        for pair in sentences(&segment.body).0.windows(2) {
            if pair
                .iter()
                .any(|s| text::hanzi_count(&strip_citations(s)) < 8)
            {
                continue;
            }
            let grams = |s: &str| -> HashSet<(char, char)> {
                let stripped = strip_citations(s);
                let chars: Vec<char> = stripped
                    .chars()
                    .filter(|c| c.is_alphanumeric() || text::hanzi_count(&c.to_string()) > 0)
                    .collect();
                chars.windows(2).map(|w| (w[0], w[1])).collect()
            };
            let (ga, gb) = (grams(pair[0]), grams(pair[1]));
            let shared = ga.intersection(&gb).count();
            let score = bigram_dice(pair[0], pair[1]);
            if score >= cfg.adjacent_dice && shared >= cfg.adjacent_shared_bigrams {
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

/// 同段非相鄰句重複一組。段內複述常隔一兩句換說法重講，
/// 相鄰句門檻與長子句高相似度門檻都抓不到這一層。
struct NonAdjacentDuplicate {
    segment: usize,
    where_: String,
    score: f64,
    coverage: f64,
    first: String,
    second: String,
    strong: bool,
}

/// 同段非相鄰句去重。句距至少兩句（索引差至少 2，相鄰句
/// 另由 adjacent_warnings 處理），引註先剝除。警告門檻為
/// Dice 0.18 以上、共享 bigram 至少五個、較短句涵蓋率
/// 0.25 以上，三者同時成立。同一後句只報 Dice 最高的一組，
/// 避免一處複述與多句前文配對洗版。單組 Dice 0.28 以上
/// 且涵蓋率 0.35 以上為強重複，判不合格。同段累積三組
/// 以上警告同樣判不合格，見 nonadjacent_error_segments。
/// 門檻經封版與壞版摘要校準，封版只有警告無不合格。
fn nonadjacent_duplicates(
    cfg: &CheckThresholds,
    segments: &[ParsedSegment],
) -> Vec<NonAdjacentDuplicate> {
    let mut found = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let units = sentences(&segment.body).0;
        for (j, second) in units.iter().enumerate() {
            if text::hanzi_count(&strip_citations(second)) < 8 {
                continue;
            }
            let mut best: Option<NonAdjacentDuplicate> = None;
            for first in units.iter().take(j.saturating_sub(1)) {
                if text::hanzi_count(&strip_citations(first)) < 8 {
                    continue;
                }
                let (score, shared, coverage) = bigram_stats(first, second);
                if score >= cfg.nonadjacent_dice
                    && shared >= cfg.nonadjacent_shared_bigrams
                    && coverage >= cfg.nonadjacent_coverage
                {
                    let duplicate = NonAdjacentDuplicate {
                        segment: index + 1,
                        where_: format!(
                            "段 {} Ch. {}-{} 非相鄰句",
                            index + 1,
                            segment.start,
                            segment.end
                        ),
                        score,
                        coverage,
                        first: first.to_string(),
                        second: second.to_string(),
                        strong: score >= cfg.nonadjacent_strong_dice
                            && coverage >= cfg.nonadjacent_strong_coverage,
                    };
                    match &best {
                        Some(old) if old.score >= score => {}
                        _ => best = Some(duplicate),
                    }
                }
            }
            if let Some(duplicate) = best {
                found.push(duplicate);
            }
        }
    }
    found
}

/// 同段累積三組以上非相鄰句警告的段落，逐段回傳段號與組數。
/// 單組弱重疊可為正常回扣，同段反覆出現代表段內複述成串，
/// 整段判不合格須重排刪複述。
fn nonadjacent_error_segments(
    cfg: &CheckThresholds,
    found: &[NonAdjacentDuplicate],
) -> Vec<(usize, usize)> {
    let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
    for duplicate in found {
        *counts.entry(duplicate.segment).or_default() += 1;
    }
    counts
        .into_iter()
        .filter(|(_, count)| *count >= cfg.nonadjacent_fail_groups)
        .collect()
}

/// 同句分句頭尾回音警告。長子句去重以 12 字為門檻，抓不到
/// 同一句號內由逗號隔開的短分句重述。只比相隔至少一個分句的
/// 分句，避免正常承接被誤報。分句去標點至少 6 字，共享 bigram
/// 至少三個、Dice 0.25 以上且較短分句被涵蓋三成以上才警告。
/// 語意換說法而字面重疊低的回音仍靠審核，程式只警告不判不合格。
fn intra_sentence_echo_warnings(
    cfg: &CheckThresholds,
    segments: &[ParsedSegment],
) -> Vec<Duplicate> {
    let normalize = |s: &str| -> String {
        strip_citations(s)
            .chars()
            .filter(|c| c.is_alphanumeric() || text::hanzi_count(&c.to_string()) > 0)
            .collect()
    };
    let grams = |s: &str| -> HashSet<(char, char)> {
        let chars: Vec<char> = s.chars().collect();
        chars.windows(2).map(|w| (w[0], w[1])).collect()
    };
    let mut found = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        for sentence in sentences(&segment.body).0 {
            let clauses: Vec<String> = sentence
                .split(['，', '、', '；', '：'])
                .map(normalize)
                .filter(|clause| clause.chars().count() >= 6)
                .collect();
            // 同一後分句只報相似度最高的一組，避免一處回音洗版。
            let mut best: BTreeMap<usize, Duplicate> = BTreeMap::new();
            for (i, first) in clauses.iter().enumerate() {
                let first_grams = grams(first);
                for (j, second) in clauses.iter().enumerate().skip(i + 2) {
                    let second_grams = grams(second);
                    let shared = first_grams.intersection(&second_grams).count();
                    let score = bigram_dice(first, second);
                    let containment =
                        shared as f64 / first_grams.len().min(second_grams.len()).max(1) as f64;
                    if shared >= cfg.clause_echo_shared_bigrams
                        && score >= cfg.clause_echo_dice
                        && containment >= cfg.clause_echo_containment
                    {
                        let duplicate = Duplicate {
                            score,
                            where_: format!(
                                "段 {} Ch. {}-{} 同句分句",
                                index + 1,
                                segment.start,
                                segment.end
                            ),
                            first: first.clone(),
                            second: second.clone(),
                        };
                        match best.get(&j) {
                            Some(old) if old.score >= score => {}
                            _ => {
                                best.insert(j, duplicate);
                            }
                        }
                    }
                }
            }
            found.extend(best.into_values());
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

/// 簡稱判定。短寫法是長寫法去掉中點並統一裡里形後的前綴或
/// 後綴時，短寫法是簡稱，長寫法是全名，兩者是不同稱呼層級，
/// 不是同一寫法的異體。專名統一只統一異體寫法，簡稱保持簡稱，
/// 全名保持全名，不把簡稱升級成全名洗版。無中點全名與有中點
/// 全名正規化後等長，不算簡稱，漏中點仍補回。
fn is_short_form(short: &str, full: &str) -> bool {
    let normalize = |form: &str| form.replace('·', "").replace('裡', "里");
    let (short, full) = (normalize(short), normalize(full));
    short.chars().count() < full.chars().count()
        && (full.starts_with(&short) || full.ends_with(&short))
}

/// 兩種寫法是否為同一譯名的字形變體。只認長度接近且編輯距離小的
/// 寫法，描述性別名與全名簡稱不算變體，不會被統一掉。簡稱與
/// 全名即使字形相近也不分同組，簡稱的異體寫法只與簡稱本身統一。
fn name_variant(a: &str, b: &str) -> bool {
    let (la, lb) = (a.chars().count(), b.chars().count());
    la >= 3
        && lb >= 3
        && la.abs_diff(lb) <= 1
        && !a.contains('·')
        && !b.contains('·')
        && !is_short_form(a, b)
        && !is_short_form(b, a)
        && a.chars().next() == b.chars().next()
        && edit_distance(a, b) <= 2
}

/// 實體譯名變體組，同一實體多種相近寫法與選定寫法。
struct NameGroup {
    id: String,
    chosen: String,
    variants: Vec<String>,
}

/// 日式漢字姓名不加歐美音譯中點。判定只用 index 內部證據，
/// 不硬編碼姓氏。canonical 本來無中點的人物名，摘要若在二字
/// 姓氏後插入中點，統一回 canonical。canonical 帶中點但同二字
/// 姓氏另有無中點人物名，且中點後為一至三字漢字名時，視為
/// 同一家族的日式姓名被誤加中點，統一為無中點寫法。歐美音譯
/// 全名沒有同姓氏無中點證據，不受影響，中點遺失仍照舊補回。
fn dotless_name_groups(records: &[(String, String, String)]) -> Vec<NameGroup> {
    let all_cjk =
        |s: &str| !s.is_empty() && s.chars().all(|c| text::hanzi_count(&c.to_string()) > 0);
    let joined_surnames: HashSet<String> = records
        .iter()
        .filter(|(_, name, category)| {
            category == "character"
                && !name.contains('·')
                && (3..=5).contains(&name.chars().count())
                && all_cjk(name)
        })
        .map(|(_, name, _)| name.chars().take(2).collect())
        .collect();
    let mut groups = Vec::new();
    for (id, name, category) in records {
        if category != "character" {
            continue;
        }
        if let Some((surname, given)) = name.split_once('·') {
            let joined = format!("{surname}{given}");
            if surname.chars().count() == 2
                && (1..=3).contains(&given.chars().count())
                && all_cjk(&joined)
                && joined_surnames.contains(surname)
            {
                groups.push(NameGroup {
                    id: id.clone(),
                    chosen: joined.clone(),
                    variants: vec![name.clone(), joined],
                });
            }
        } else if (3..=5).contains(&name.chars().count()) && all_cjk(name) {
            let surname: String = name.chars().take(2).collect();
            let given: String = name.chars().skip(2).collect();
            groups.push(NameGroup {
                id: id.clone(),
                chosen: name.clone(),
                variants: vec![format!("{surname}·{given}"), name.clone()],
            });
        }
    }
    groups
}

/// 從 index 最新紀錄收集實體名稱與別名，依字形相近分組。
/// 組內含 canonical 名稱或其簡稱時選定 canonical，別名不因
/// 切片出現次數較高而取代正式名。組內無 canonical 時選定
/// 寫法以 L1 切片出現次數最高者為準，不硬編碼任何人名。
/// index alias 中的簡稱與全名是不同稱呼層級，簡稱不與全名
/// 分同組，只與簡稱本身的異體寫法統一，不升級成全名。
fn name_groups(latest: BTreeMap<&str, &EntityRecord>, slices: &str) -> Vec<NameGroup> {
    let dotless_records: Vec<(String, String, String)> = latest
        .values()
        .map(|record| {
            (
                record.id.clone(),
                record.name.clone(),
                record.category.clone(),
            )
        })
        .collect();
    let mut groups = dotless_name_groups(&dotless_records);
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
                // 組內含 canonical 全名或其簡稱時固定選 canonical，
                // 別名只是待統一的變體。暱稱別名與正式簡稱字形相近
                // 時會被分進同組，若以切片次數選定，對白中常見的
                // 暱稱會反過來取代敘述用的正式名。組內無 canonical
                // 時才以切片多數寫法為準。
                let canonical = [short_name.as_str(), record.name.as_str()]
                    .into_iter()
                    .find(|form| group.iter().any(|g| g == form));
                let chosen = match canonical {
                    Some(form) => form.to_string(),
                    None => group
                        .iter()
                        .max_by(|a, b| {
                            slices
                                .matches(a.as_str())
                                .count()
                                .cmp(&slices.matches(b.as_str()).count())
                                .then(b.chars().count().cmp(&a.chars().count()))
                        })
                        .expect("變體組非空")
                        .clone(),
                };
                // 歷時稱號防誤併：aliases 混有字形變體與歷時稱號、
                // 組織舊名，改名前後都正確，只看編輯距離會把舊稱
                // 收斂成新稱改壞事實。變體在段內素材與 index 歷史紀錄出現次數達選定
                // 寫法三成以上且量級相近（不超過選定寫法三倍）時，
                // 視為獨立稱號不統一。選定寫法在證據中缺席而變體有
                // 出現時同樣保護，段內只用舊稱是時序正確的寫法。
                // 少數異體（低於三成）照舊收斂。變體壓倒性高頻
                // （超過三倍）是暱稱通稱，仍收斂到 canonical 正式名，
                // 不讓對白暱稱取代敘述正式名。代價是真異體若兩邊
                // 量級相近會漏統一，摘要留兩種寫法，輕於改壞事實。
                let chosen_count = slices.matches(chosen.as_str()).count();
                let variants: Vec<String> = group
                    .into_iter()
                    .filter(|form| {
                        if form == &chosen {
                            return true;
                        }
                        let count = slices.matches(form.as_str()).count();
                        let independent_title = if chosen_count == 0 {
                            count > 0
                        } else {
                            count * 10 >= chosen_count * 3 && count <= chosen_count * 3
                        };
                        !independent_title
                    })
                    .collect();
                if variants.len() > 1 {
                    groups.push(NameGroup {
                        id: record.id.clone(),
                        chosen,
                        variants,
                    });
                }
            }
        }
        // 音譯專名的裡是異體寫法，里才是音譯字形，例如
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
            // 實體前綴子串對齊，全名三字以上且前二字含裡時，前二字
            // 是常見簡稱子串，即使 index 未登記簡稱別名也生成變體，
            // 簡稱與全名同段出現時統一里形，不硬編碼人名。
            if len >= 3 && !form.contains('·') {
                let prefix: String = form.chars().take(2).collect();
                if prefix.contains('裡') && !proper_forms.iter().any(|f| f == &prefix) {
                    proper_forms.push(prefix);
                }
            }
        }
        // 全名也可能只登記在當時有效的別名中。只修復有明確切分證據的
        // 完整字串，保留簡稱與已判定不用中點的漢字姓名。
        for full in std::iter::once(&record.name).chain(&record.aliases) {
            if !full.contains(['·', '・', '‧']) {
                continue;
            }
            let chosen = full.replace(['・', '‧'], "·");
            let joined = chosen.replace('·', "");
            if joined.chars().count() < 4
                || groups.iter().any(|g| {
                    g.id == record.id
                        && (g.chosen == chosen
                            || (g.chosen == joined && g.variants.contains(&chosen)))
                })
            {
                continue;
            }
            let mut variants = vec![
                joined,
                chosen.clone(),
                chosen.replace('·', "・"),
                chosen.replace('·', "‧"),
            ];
            if chosen.matches('·').count() > 1 {
                for (i, _) in chosen.match_indices('·') {
                    let mut partial = chosen.clone();
                    partial.remove(i);
                    variants.push(partial);
                }
            }
            groups.push(NameGroup {
                id: record.id.clone(),
                chosen,
                variants,
            });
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
fn groups_for(content: &str, evidence: &Evidence, segment: &SummarySegment) -> Vec<NameGroup> {
    let slices = evidence.text(segment);
    // 頻率證據含 index 歷史紀錄，切片骨架簡稱化會讓全稱與
    // 歷時稱號在段內素材次數為零，只看段內會誤併。
    let frequency = format!("{slices}\n{}", evidence.history_text(segment.end));
    let mut groups = name_groups(evidence.visible(segment.end), &frequency);
    groups.extend(term_groups(content, &slices));
    groups
}

/// 譯名變體命中，實體 ID、選定寫法與各寫法次數。
type NameHit = (String, String, Vec<(String, usize)>);

/// 某寫法在文本中可統一替換的出現次數。後接間隔號是全名
/// 一部分不計。二字簡稱只在之字結構或句讀前計，避免理由裡、
/// 由裡面這類一般詞彙被誤認成專名簡稱。
fn count_form(content: &str, form: &str, relaxed: bool, longs: &[String]) -> usize {
    let mut count = 0usize;
    let mut rest = content;
    let mut prev: Option<char> = None;
    while let Some(pos) = rest.find(form) {
        let before = &rest[..pos];
        let after = &rest[pos + form.len()..];
        let prev_char = before.chars().last().or(prev);
        // 簡稱是全名前綴時，全名內部的子串不另計簡稱出現。
        let inside_long = longs
            .iter()
            .any(|long| rest[pos..].starts_with(long.as_str()));
        if !inside_long && replaceable(prev_char, after, form, relaxed) {
            count += 1;
        }
        prev = form.chars().last();
        rest = after;
    }
    count
}

/// 二字簡稱可替換判定。預設只在之字結構或句讀前替換，避免理由裡、
/// 由裡面這類一般詞彙被誤認。relaxed 為簡稱與全名同段出現的前綴
/// 對齊模式，放寬後接字元，但方位詞與理由裡仍不動，例如全名同段
/// 已出現時化名簡稱後接動詞也要統一里形。
fn replaceable(prev: Option<char>, after: &str, form: &str, relaxed: bool) -> bool {
    if after.starts_with('·') {
        return false;
    }
    if form.chars().count() == 2 {
        let next = after.chars().next();
        if prev == Some('理') {
            return false;
        }
        let boundary =
            next.is_none() || next.is_some_and(|c| "之的，。、；：！？」』）\n ".contains(c));
        if boundary {
            return true;
        }
        return relaxed && !next.is_some_and(|c| "面邊頭內外側底上下".contains(c));
    }
    true
}

/// 依摘要標題切段落區塊，標題留在區塊開頭。無標題時整份一塊。
/// 前綴對齊與洩漏檢查都以段為單位，不跨段借全名或素材。
fn segment_chunks(content: &str) -> Vec<String> {
    let heads: Vec<usize> = heading().find_iter(content).map(|m| m.start()).collect();
    if heads.is_empty() {
        return vec![content.to_string()];
    }
    let mut chunks = Vec::new();
    if heads[0] > 0 {
        chunks.push(content[..heads[0]].to_string());
    }
    for (index, start) in heads.iter().enumerate() {
        let end = heads.get(index + 1).copied().unwrap_or(content.len());
        chunks.push(content[*start..end].to_string());
    }
    chunks
}

/// 同實體中以本組選定寫法為前綴的較長寫法，含其全部變體。
/// 簡稱組靠它判斷全名是否同段出現。
fn long_forms(group: &NameGroup, groups: &[NameGroup]) -> Vec<String> {
    groups
        .iter()
        .filter(|other| {
            other.id == group.id
                && other.chosen.chars().count() > group.chosen.chars().count()
                && other.chosen.starts_with(&group.chosen)
        })
        .flat_map(|other| {
            std::iter::once(other.chosen.clone()).chain(other.variants.iter().cloned())
        })
        .collect()
}

/// 摘要中出現非選定寫法的變體組與各寫法次數。
/// 只出現錯誤寫法、選定寫法未出現也算不統一，check 必須擋下，
/// 否則專名裡形與術語異體在選定寫法缺席時會漏檢。
fn name_variant_hits(content: &str, groups: &[NameGroup]) -> Vec<NameHit> {
    let chunks = segment_chunks(content);
    groups
        .iter()
        .filter_map(|group| {
            let longs = long_forms(group, groups);
            let hits: Vec<(String, usize)> = group
                .variants
                .iter()
                .map(|form| {
                    let count = chunks
                        .iter()
                        .map(|chunk| {
                            let relaxed = longs.iter().any(|long| chunk.contains(long.as_str()));
                            count_form(chunk, form, relaxed, &longs)
                        })
                        .sum();
                    (form.clone(), count)
                })
                .filter(|(_, count)| *count > 0)
                .collect();
            // 簡稱出現不算不統一，簡稱保持簡稱，不要求升級全名。
            // 全名出現也不算不統一，不要求降級簡稱。
            let has_wrong = hits.iter().any(|(form, _)| {
                form != &group.chosen
                    && !is_short_form(form, &group.chosen)
                    && !is_short_form(&group.chosen, form)
            });
            has_wrong.then(|| (group.id.clone(), group.chosen.clone(), hits))
        })
        .collect()
}

/// 把譯名變體統一為選定寫法。全名含間隔號時不動，
/// 變體後接間隔號代表全名的一部分，也不替換。簡稱與全名
/// 互為前綴或後綴短寫法時不替換，簡稱保持簡稱、全名保持
/// 全名，只統一異體寫法與全名漏中點。
fn unify_names(content: &str, groups: &[NameGroup]) -> (String, Vec<String>) {
    // 替換表帶組別索引，前綴對齊要查同實體全名是否同段出現。
    let mut replacements: Vec<(usize, &str, &str)> = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        for form in &group.variants {
            if form != &group.chosen
                && !is_short_form(form, &group.chosen)
                && !is_short_form(&group.chosen, form)
            {
                replacements.push((index, form.as_str(), group.chosen.as_str()));
            }
        }
    }
    replacements.sort_by_key(|(_, form, _)| std::cmp::Reverse(form.chars().count()));
    let mut totals: Vec<usize> = vec![0; replacements.len()];
    let mut out_chunks: Vec<String> = Vec::new();
    for chunk in segment_chunks(content) {
        let mut out = chunk;
        for (slot, (index, form, chosen)) in replacements.iter().enumerate() {
            let longs = long_forms(&groups[*index], groups);
            let relaxed = longs.iter().any(|long| out.contains(long.as_str()));
            let mut rebuilt = String::with_capacity(out.len());
            let mut rest = out.as_str();
            let mut count = 0usize;
            let mut prev: Option<char> = None;
            while let Some(pos) = rest.find(form) {
                let before = &rest[..pos];
                let after = &rest[pos + form.len()..];
                let prev_char = before.chars().last().or(prev);
                rebuilt.push_str(before);
                let inside_long = longs
                    .iter()
                    .any(|long| rest[pos..].starts_with(long.as_str()));
                if !inside_long && replaceable(prev_char, after, form, relaxed) {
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
                totals[slot] += count;
                out = rebuilt;
            }
        }
        out_chunks.push(out);
    }
    let notes = replacements
        .iter()
        .zip(totals.iter())
        .filter(|(_, count)| **count > 0)
        .map(|((_, form, chosen), count)| format!("專名 {form} 統一為 {chosen}，共 {count} 處"))
        .collect();
    (out_chunks.concat(), notes)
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
    let (units, error) = sentences(paragraph);
    if units.len() < 4 || error.is_some() {
        return vec![paragraph.to_string()];
    }
    let mut count = 0;
    let half = text::hanzi_count(paragraph) / 2;
    let best = (1..units.len())
        .min_by_key(|&i| {
            count += text::hanzi_count(units[i - 1]);
            count.abs_diff(half)
        })
        .unwrap();
    let first = units[..best].concat();
    let second = units[best..].concat();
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
            let trimmed = paragraph.trim_end_matches(['」', '』', '）', ')', '】', '》', '”', '’']);
            let complete = trimmed
                .chars()
                .last()
                .is_some_and(|c| "。！？!?…".contains(c));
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

/// 替換字元代表上游文字已遺失，組裝與 check 都不得放行。
fn replacement_char_count(body: &str) -> usize {
    body.matches('\u{fffd}').count()
}

/// U+FFFD 替換字元 gate。全文任一處出現即不合格，逐段給位置，
/// 段外內容出現也報，不讓標題或段外文字繞過檢查。
fn replacement_char_issues(content: &str, parsed: &[ParsedSegment]) -> Vec<String> {
    let mut issues = Vec::new();
    let mut in_segments = 0usize;
    for (index, segment) in parsed.iter().enumerate() {
        let count = replacement_char_count(&segment.body);
        in_segments += count;
        if count > 0 {
            issues.push(format!(
                "文字遺失不合格 段 {} Ch. {}-{} 含 {count} 個 U+FFFD 替換字元，整段重排並補回原字後重跑 check",
                index + 1,
                segment.start,
                segment.end
            ));
        }
    }
    let outside = replacement_char_count(content).saturating_sub(in_segments);
    if outside > 0 {
        issues.push(format!(
            "文字遺失不合格 段外內容含 {outside} 個 U+FFFD 替換字元，補回原字後重跑 check"
        ));
    }
    issues
}

struct SyntaxIssue {
    where_: String,
    sentence: String,
    reason: &'static str,
    error: bool,
}

/// 段落分行、相鄰句與回音檢查共用句界。引號內部不切開。
fn sentences(body: &str) -> (Vec<&str>, Option<&'static str>) {
    let mut result = Vec::new();
    let mut stack = Vec::new();
    let mut start = 0;
    let mut terminal = false;
    let mut error = None;
    let mut prev = None;
    for (i, c) in body.char_indices() {
        if c.is_whitespace() {
            continue;
        }
        let stop = "。！？!?…".contains(c);
        let closing = "」』）)】》”’".contains(c);
        if terminal && stack.is_empty() && !stop && !closing {
            result.push(&body[start..i]);
            start = i;
        }
        if closing {
            if stack.pop() != Some(c) {
                error = Some("引號或括號未配對");
            }
        } else {
            if let Some(pos) = "「『（(【《“‘".chars().position(|x| x == c) {
                stack.push("」』）)】》”’".chars().nth(pos).unwrap());
            }
            if prev.is_some_and(|p| "，、；：".contains(p)) && (stop || "，、；：".contains(c))
            {
                error = Some("分隔標點之間缺少內容");
            }
            terminal = stop;
        }
        prev = Some(c);
    }
    if !stack.is_empty() {
        error = Some("引號或括號未閉合");
    }
    if !body[start..].trim().is_empty() {
        result.push(&body[start..]);
    }
    (result, error)
}

fn syntax_issues(cfg: &CheckThresholds, segments: &[ParsedSegment]) -> Vec<SyntaxIssue> {
    let mut issues = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        for (p, paragraph) in segment.body.split("\n\n").enumerate() {
            let where_ = format!(
                "段 {} Ch. {}-{} 段落 {}",
                index + 1,
                segment.start,
                segment.end,
                p + 1
            );
            let (units, error) = sentences(paragraph);
            if let Some(reason) = error {
                issues.push(SyntaxIssue {
                    where_: where_.clone(),
                    sentence: paragraph.to_string(),
                    reason,
                    error: true,
                });
            }
            // 前後句有共同事件詞，中間句完全脫離時提示審核，不推斷主語。
            for w in units.windows(3) {
                if bigram_dice(w[0], w[2]) >= cfg.adjacent_dice
                    && bigram_dice(w[0], w[1]) == 0.0
                    && bigram_dice(w[1], w[2]) == 0.0
                {
                    issues.push(SyntaxIssue {
                        where_: where_.clone(),
                        sentence: w[1].to_string(),
                        reason: "前後句有共同用語，中句缺乏銜接，請核對事件順序",
                        error: false,
                    });
                }
            }
        }
    }
    issues
}

/// 實體備註中的未來實體名稱遮蔽。備註寫於當章卻提及尚未有效
/// 的實體名稱時，該名稱不進素材包，用遮蔽標記避免暗示懸念。骨架與引證已
/// 提名者是當段提名，保留不遮。
fn redact_future_names(note: &str, future_names: &[String], material_text: &str) -> String {
    let mut out = note.to_string();
    for name in future_names {
        if !material_text.contains(name.as_str()) {
            out = out.replace(name.as_str(), "〔遮蔽〕");
        }
    }
    out
}

/// 素材包標頭字數說明。軟下限到軟上限是密度錨點不是配額，
/// 兩端超過都只警告，事件因果完整與現代漢語自然通順優先於
/// 貼近建議字數。災難上限只擋膨脹灌水。
fn material_header(
    cfg: &SummaryBudgetConfig,
    segment: &SummarySegment,
    evidence_material_hanzi: u64,
) -> String {
    let (soft_max, hard_max) = effective_ceilings(cfg, segment, evidence_material_hanzi);
    let material = if segment.material_hanzi > 0 {
        segment.material_hanzi
    } else {
        evidence_material_hanzi
    };
    format!(
        "段內素材 {material} 漢字，參考區間 {}-{soft_max} 字，目標 {} 字僅供參考，災難上限 {hard_max} 字。事件覆蓋與句子通順優先，寫完即停筆。低於軟下限或超過軟上限都只警告不擋交付，禁止回填湊字，也不為壓字數省略並列人名連接詞、主語或必要謂語。單段事件過密允許超出軟上限把句子寫順，遠超篇幅時略去無關主線推進的瑣碎明細，絕不靠刪文法字元硬塞。只有超過災難上限才不合格。",
        segment.min_words, segment.target_words
    )
}

/// 產出分段素材包，每段一檔。寫手與審核者只讀該段素材包，
/// 不讀切片、recap 與 index 全量。素材只含段章號範圍骨架、
/// 引證、退場與該時點有效且與素材相關的實體。
pub fn material(cfg: &ResolvedConfig, plan_path: &str, out_dir: &str) -> Result<i32> {
    let data = schema::load_typed::<SummaryPlan>(plan_path)?;
    // 字數門檻依 plan 快照，舊 plan 無快照退回書級快照，
    // 與 check、assemble 同一優先序。
    let cfg = plan_config(cfg, &data);
    let evidence = Evidence::load(&data)?;
    if data.material_ratio == 0.0 {
        println!("舊版計畫未依素材量封頂，請重跑 summary plan 和 summary material 更新字數");
    }
    let mut uncovered_total = 0usize;
    for segment in &data.segments {
        let text = evidence.text(segment);
        // 段內章號若無任何骨架或引證覆蓋，素材包明示缺口，
        // 避免寫手無聲漏章，調度者據此回查 L1 切片補素材。
        let uncovered: Vec<String> = (segment.start..=segment.end)
            .filter(|chapter| !evidence.covers(segment, *chapter))
            .map(|chapter| format!("Ch. {chapter}"))
            .collect();
        uncovered_total += uncovered.len();
        let coverage = if uncovered.is_empty() {
            String::new()
        } else {
            format!(
                "\n素材缺口警告，本段 {} 無骨架或引證覆蓋，寫手不得憑先驗知識補寫，回報調度者做 L1 定點修復補抽該章進切片，原文不得直進素材包。\n",
                uncovered.join("、")
            )
        };
        // 標頭給軟下限到軟上限的參考區間作密度錨點，事件覆蓋
        // 與句子通順優先於字數，未寫完不得早停，寫完不得湊字，
        // 也不為壓進軟上限刪連接詞、主語或謂語。目標降為參考，
        // 避免寫手為貼近目標補解釋回音句或砍成電報腔。
        let mut pack = format!(
            "# 段 {} Ch. {}-{} 素材包\n\n{}\n\n只用本包事實，按事件當章已揭露的稱呼敘述。缺載細節直接省略，只有劇情明設的懸念才寫「未明」。正文只留可確認的事件，衝突交審核者記入審核憑證。\n\n## 骨架與引證\n\n{}\n{}\n## 該時點有效實體（僅供查核，首見指索引紀錄，遮蔽處省略）\n\n",
            segment.segment,
            segment.start,
            segment.end,
            material_header(&cfg.summary, segment, evidence.material_hanzi(segment)),
            text,
            coverage
        );
        let mut future_names: Vec<String> = evidence
            .future(segment.end)
            .map(|(name, _)| name.clone())
            .collect();
        future_names.sort_by_key(|name| std::cmp::Reverse(name.chars().count()));
        for (id, record) in evidence.visible(segment.end) {
            let relevant = std::iter::once(&record.name)
                .chain(record.aliases.iter())
                .any(|name| name.chars().count() >= 2 && text.contains(name.as_str()))
                || (segment.start..=segment.end).contains(&record.chapter);
            if relevant {
                let aliases = if record.aliases.is_empty() {
                    String::new()
                } else {
                    let names = record
                        .aliases
                        .iter()
                        .map(|name| evidence.dated_name(name))
                        .collect::<Vec<_>>();
                    format!("（{}）", names.join("、"))
                };
                pack.push_str(&format!(
                    "- {id} {}{aliases} {} {} Ch. {} {}\n",
                    evidence.dated_name(&record.name),
                    record.category,
                    record.status,
                    record.chapter,
                    redact_future_names(&record.note, &future_names, &text)
                ));
            }
        }
        let path = format!("{out_dir}/segment_{:03}.md", segment.segment);
        schema::write(&path, &pack)?;
    }
    println!(
        "已產出 {} 段素材包至 {out_dir}，每段只含該段章號範圍素材與該時點有效實體",
        data.segments.len()
    );
    if uncovered_total > 0 {
        println!("素材缺口警告，共 {uncovered_total} 章無骨架或引證覆蓋，詳見各段素材包");
    }
    Ok(0)
}

pub fn check_summary(cfg: &ResolvedConfig, file: &str, plan_path: &str) -> Result<i32> {
    let data = schema::load_typed::<SummaryPlan>(plan_path)?;
    let content = schema::read(file)?;
    let evidence = Evidence::load(&data)?;
    validate(&plan_config(cfg, &data), &data, &content, &evidence)
}

/// 引註驗證。帶引註的文件是驗證態，每句必須以句末章號引註結尾，
/// 引註章號須落在本段範圍內。完全無引註的是交付態，assemble 已把
/// 引註剝離成 sidecar，跳過引註檢查。兩態混雜時缺引註的句子報錯。
/// 回傳是否合格與是否為驗證態。
fn citation_issues(parsed: &[ParsedSegment]) -> (Vec<String>, bool) {
    let annotated = parsed
        .iter()
        .any(|segment| citation().is_match(&segment.body));
    if !annotated {
        return (Vec::new(), false);
    }
    let mut issues = Vec::new();
    for (index, segment) in parsed.iter().enumerate() {
        for paragraph in segment.body.split("\n\n") {
            let (units, _) = sentences(paragraph);
            for unit in units {
                let unit = unit.trim();
                if unit.is_empty() {
                    continue;
                }
                let caps: Vec<(u64, u64)> = citation()
                    .captures_iter(unit)
                    .filter_map(|cap| {
                        let first: u64 = cap[1].parse().ok()?;
                        let last: u64 = match cap.get(2) {
                            Some(value) => value.as_str().parse().ok()?,
                            None => first,
                        };
                        Some((first, last))
                    })
                    .collect();
                if caps.is_empty() {
                    issues.push(format!(
                        "引註缺失 段 {} Ch. {}-{}「{}」驗證態每句須以（Ch. N）。結尾",
                        index + 1,
                        segment.start,
                        segment.end,
                        unit.chars().take(40).collect::<String>()
                    ));
                    continue;
                }
                // 引註須在句末，終止標點與右引號之前，句中引註不算溯源標記。
                let tail = unit.trim_end_matches(['。', '！', '？', '!', '?', '」', '』']);
                if citation().find_iter(unit).any(|m| m.end() != tail.len()) {
                    issues.push(format!(
                        "引註位置錯誤 段 {} Ch. {}-{}「{}」引註須在句末終止標點之前",
                        index + 1,
                        segment.start,
                        segment.end,
                        unit.chars().take(40).collect::<String>()
                    ));
                }
                for (first, last) in caps {
                    if first > last || first < segment.start || last > segment.end {
                        issues.push(format!(
                            "引註章號越界 段 {} Ch. {}-{} 引註 Ch. {first}-{last} 不在本段範圍內",
                            index + 1,
                            segment.start,
                            segment.end
                        ));
                    }
                }
            }
        }
    }
    (issues, true)
}

/// citations sidecar 路徑，與摘要同目錄同主名。
fn citations_path(summary_path: &str) -> String {
    match summary_path.strip_suffix(".md") {
        Some(stem) => format!("{stem}.citations.json"),
        None => format!("{summary_path}.citations.json"),
    }
}

/// 由驗證態摘要抽引註對照表，段號、句序與章號對映，
/// 句文為剝離引註後的交付態原句。
fn citations_sidecar(parsed: &[ParsedSegment]) -> String {
    let segments: Vec<serde_json::Value> = parsed
        .iter()
        .enumerate()
        .map(|(index, segment)| {
            let mut sentences_json = Vec::new();
            for paragraph in segment.body.split("\n\n") {
                let (units, _) = sentences(paragraph);
                for unit in units {
                    let unit = unit.trim();
                    if unit.is_empty() {
                        continue;
                    }
                    let cites: Vec<serde_json::Value> = citation()
                        .captures_iter(unit)
                        .filter_map(|cap| {
                            let first: u64 = cap[1].parse().ok()?;
                            let last: u64 = match cap.get(2) {
                                Some(value) => value.as_str().parse().ok()?,
                                None => first,
                            };
                            Some(serde_json::json!({"start": first, "end": last}))
                        })
                        .collect();
                    sentences_json.push(serde_json::json!({
                        "index": sentences_json.len() + 1,
                        "citations": cites,
                        "text": strip_citations(unit),
                    }));
                }
            }
            serde_json::json!({
                "segment": index + 1,
                "start": segment.start,
                "end": segment.end,
                "sentences": sentences_json,
            })
        })
        .collect();
    schema::dump(&serde_json::json!({"segments": segments}))
}

/// 四段對稱門檻。軟下限為 plan min_words（目標 65%），低於只
/// 警告不擋交付，避免逼寫手回填湊字。災難下限為目標 30% 與
/// 50 漢字取較嚴者，但絕對值不超過軟下限，目標本身很小的尾段
/// 不被絕對值反噬，低於判不合格，防標題式偷懶與輸出截斷。
/// 軟上限為目標 1.15 倍，超過只警告，事件因果完整與句子通順
/// 優先，不逼寫手砍文法黏著劑成電報腔。災難上限為實際素材
/// 1.45 倍，超過判不合格，擋膨脹灌水。倍率以 config 為準。
fn hard_floor(cfg: &SummaryBudgetConfig, target_words: i64, soft_min: i64) -> i64 {
    let proportional = py_round(target_words as f64 * cfg.hard_floor_ratio);
    proportional
        .max(cfg.hard_floor_min_hanzi.min(soft_min))
        .max(1)
}

#[derive(Debug, PartialEq)]
enum LengthVerdict {
    Ok,
    SoftFloorWarning,
    SoftCeilingWarning,
    BelowFloor,
    AboveHardCeiling,
}

fn length_verdict(
    cfg: &SummaryBudgetConfig,
    words: i64,
    target_words: i64,
    soft_min: i64,
    soft_max: i64,
    hard_max: i64,
) -> LengthVerdict {
    if words > hard_max {
        LengthVerdict::AboveHardCeiling
    } else if words > soft_max {
        LengthVerdict::SoftCeilingWarning
    } else if words < hard_floor(cfg, target_words, soft_min) {
        LengthVerdict::BelowFloor
    } else if words < soft_min {
        LengthVerdict::SoftFloorWarning
    } else {
        LengthVerdict::Ok
    }
}

/// 本段生效的軟上限與災難上限。新 plan 直接讀欄位。舊 plan 無
/// hard_max_words，max_words 是舊硬上限不沿用，軟上限改以目標
/// 乘 config 倍率推導，災難上限以 plan material_hanzi 乘 config
/// 倍率推導，plan 無素材量時退回證據實測素材量。兩者皆無素材
/// 量時災難上限無法判定，不硬擋，只剩軟上限警告。
fn effective_ceilings(
    cfg: &SummaryBudgetConfig,
    segment: &SummarySegment,
    evidence_material_hanzi: u64,
) -> (i64, i64) {
    if segment.hard_max_words > 0 {
        return (segment.max_words, segment.hard_max_words);
    }
    let soft_max = py_round(segment.target_words as f64 * cfg.soft_ceiling_ratio).max(1);
    let material = if segment.material_hanzi > 0 {
        segment.material_hanzi
    } else {
        evidence_material_hanzi
    };
    let hard_max = if material > 0 {
        hard_ceiling(cfg, material).max(1)
    } else {
        i64::MAX
    };
    (soft_max, hard_max)
}

/// plan 內有設定快照時以快照為準，鎖住產 plan 當時參數。
/// 舊 plan 無快照，退回本次 CLI 解算設定，相容讀取不破壞。
fn plan_config(fallback: &ResolvedConfig, data: &SummaryPlan) -> ResolvedConfig {
    data.extra
        .get("config")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(|| fallback.clone())
}

fn validate(
    cfg: &ResolvedConfig,
    data: &SummaryPlan,
    content: &str,
    evidence: &Evidence,
) -> Result<i32> {
    let content = content.replace("\r\n", "\n");
    let parsed = parse_segments(&content);
    // U+FFFD gate 先跑，結構錯誤擋下之前也給明確文字遺失訊息。
    let replacement_issues = replacement_char_issues(&content, &parsed);
    for issue in &replacement_issues {
        println!("{issue}");
    }
    schema::check(
        heading()
            .find(&content)
            .is_some_and(|h| content[..h.start()].trim().is_empty()),
        "首段標題之前有未歸屬內容或缺少標題",
    )?;
    let segments = &data.segments;
    let mut ok = parsed.len() == segments.len() && replacement_issues.is_empty();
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
        let (soft_max, hard_max) =
            effective_ceilings(&cfg.summary, segment, evidence.material_hanzi(segment));
        let verdict = length_verdict(
            &cfg.summary,
            words as i64,
            segment.target_words,
            min_words,
            soft_max,
            hard_max,
        );
        // 軟下限與軟上限警告都放行不擋交付，只有災難下限與
        // 災難上限硬擋。
        let good = !got.body.is_empty()
            && !got.body.lines().any(|l| l.trim_start().starts_with('#'))
            && got.start == segment.start
            && got.end == segment.end
            && matches!(
                verdict,
                LengthVerdict::Ok
                    | LengthVerdict::SoftFloorWarning
                    | LengthVerdict::SoftCeilingWarning
            );
        ok = ok && good;
        println!(
            "段 {} Ch. {}-{}：{words} 字（目標 {}，災難下限 {}，軟下限 {min_words}，軟上限 {soft_max}，災難上限 {hard_max}）{}",
            segment.segment,
            got.start,
            got.end,
            segment.target_words,
            hard_floor(&cfg.summary, segment.target_words, min_words),
            if good { "" } else { " 不合格" }
        );
        if verdict == LengthVerdict::SoftFloorWarning {
            println!(
                "軟下限警告 段 {} Ch. {}-{}：實際 {words} 字，軟下限 {min_words} 字，精簡放行不擋交付，禁止為湊字回填",
                segment.segment, got.start, got.end
            );
        }
        if verdict == LengthVerdict::SoftCeilingWarning {
            println!(
                "軟上限警告 段 {} Ch. {}-{}：實際 {words} 字，軟上限 {soft_max} 字，事件完整與句子通順優先，放行不擋交付，禁止為壓字數省略連接詞、主語或必要謂語",
                segment.segment, got.start, got.end
            );
        }
        if verdict == LengthVerdict::AboveHardCeiling {
            println!(
                "災難上限不合格 段 {} Ch. {}-{}：實際 {words} 字，災難上限 {hard_max} 字（素材 {} 漢字乘 {}），略去無關主線推進的瑣碎明細後整段重排，絕不靠刪文法字元硬塞",
                segment.segment,
                got.start,
                got.end,
                if segment.material_hanzi > 0 {
                    segment.material_hanzi
                } else {
                    evidence.material_hanzi(segment)
                },
                cfg.summary.hard_ceiling_material_ratio
            );
        }
    }
    // 引註先驗存在與章號範圍，相似度檢查在剝離引註後進行，
    // 見 bigram_dice 與 adjacent_warnings 內部遮罩。
    let (citation_errors, annotated) = citation_issues(&parsed);
    if !citation_errors.is_empty() {
        ok = false;
        for issue in &citation_errors {
            println!("{issue}");
        }
    } else if !annotated {
        println!("交付態摘要無句末引註，跳過引註檢查，引註對照見 citations sidecar");
    }
    for (index, segment) in parsed.iter().enumerate() {
        let markers = pipeline_markers(&segment.body);
        if !markers.is_empty() {
            ok = false;
            println!(
                "管線後設詞不合格 段 {} Ch. {}-{}「{}」，正文只留可確認的劇情，請審核者將衝突與雙方證據記入 {REVIEW_CREDENTIAL} 的 L1 衝突段落",
                index + 1,
                segment.start,
                segment.end,
                markers.join("、")
            );
        }
    }
    // 品質檢查，段內與跨段重複、譯名變體、轉換殘留。
    // 重複相似度 0.75 以上與譯名變體、轉換殘留為不合格，
    // 0.55 到 0.75 為警告，提示人工確認是否為正常回扣。
    let duplicates = find_duplicates(&cfg.check, &parsed);
    let (mut dup_errors, mut dup_warnings) = (0usize, 0usize);
    for dup in &duplicates {
        if dup.score >= cfg.check.dup_fail_dice {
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
    let adjacent = adjacent_warnings(&cfg.check, &parsed);
    for dup in &adjacent {
        println!(
            "相鄰句墊話警告 {} 相似度 {:.2}「{}」與「{}」",
            dup.where_, dup.score, dup.first, dup.second
        );
    }
    // 同句分句頭尾回音只警告，逐組確認後分句是否只是重述前分句。
    let intra_echo = intra_sentence_echo_warnings(&cfg.check, &parsed);
    for dup in &intra_echo {
        println!(
            "同句分句回音警告 {} 相似度 {:.2}「{}」與「{}」",
            dup.where_, dup.score, dup.first, dup.second
        );
    }
    // 同段非相鄰句複述分級，單組強重複或同段累積三組以上
    // 警告判不合格，其餘逐組警告確認是否為正常回扣。
    let nonadjacent = nonadjacent_duplicates(&cfg.check, &parsed);
    let nonadjacent_errors = nonadjacent_error_segments(&cfg.check, &nonadjacent);
    let strong_nonadjacent = nonadjacent.iter().filter(|dup| dup.strong).count();
    for dup in &nonadjacent {
        println!(
            "同段非相鄰句重複{} {} 相似度 {:.2} 涵蓋率 {:.2}「{}」與「{}」",
            if dup.strong { "不合格" } else { "警告" },
            dup.where_,
            dup.score,
            dup.coverage,
            dup.first,
            dup.second
        );
    }
    for (segment, count) in &nonadjacent_errors {
        println!(
            "同段非相鄰句重複不合格 段 {segment} 累積 {count} 組警告，門檻 3 組，整段重排刪複述後重跑 check"
        );
    }
    if strong_nonadjacent > 0 || !nonadjacent_errors.is_empty() {
        ok = false;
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
    // 結構錯誤阻擋發布，語意連貫性只提示審核。
    let mut syntax_warnings = 0usize;
    for issue in syntax_issues(&cfg.check, &parsed) {
        if issue.error {
            ok = false;
            println!(
                "句法異常不合格 {}「{}」{}，整段重排後重跑 check",
                issue.where_, issue.sentence, issue.reason
            );
        } else {
            syntax_warnings += 1;
            println!(
                "句法異常警告 {}「{}」{}，逐組確認",
                issue.where_, issue.sentence, issue.reason
            );
        }
    }
    let mut leakage = Vec::new();
    let mut hits = Vec::new();
    for (got, segment) in parsed.iter().zip(segments) {
        // 段末已揭露的別名也可能被倒灌到段首。驗證稿逐句以引註末章
        // 為界，交付稿無引註時仍以段末為界。
        let units = sentences(&got.body)
            .0
            .into_iter()
            .map(|unit| {
                let at = citation()
                    .captures(unit)
                    .and_then(|c| c.get(2).or_else(|| c.get(1)))
                    .and_then(|m| m.as_str().parse::<u64>().ok())
                    .unwrap_or(segment.end);
                (unit, at)
            })
            .collect::<Vec<_>>();
        for (name, first) in evidence.future(segment.start.saturating_sub(1)) {
            if got.body.contains(name)
                && let Some((_, at)) = units.iter().find(|(unit, at)| {
                    *at < first && unit.contains(name) && !evidence.mentioned_by(segment, name, *at)
                })
            {
                leakage.push(format!(
                    "跨章洩漏警告 段 {} Ch. {at}「{name}」首次可見於 Ch. {first}，請核對當章證據",
                    segment.segment
                ));
            }
        }
        // 一對多簡體字嚴禁盲轉，標位置退回依語意修正。
        for (at, c) in text::ambiguous_positions(&got.body) {
            ok = false;
            println!(
                "段 {} 第 {at} 字「{c}」為一對多簡體字，程式不盲轉，請依語意改寫為繁體",
                segment.segment
            );
        }
        let converted = text::clean(&got.body);
        let groups = groups_for(&converted, evidence, segment);
        hits.extend(name_variant_hits(&got.body, &groups));
        if converted != got.body {
            let (expected, _) = unify_names(&converted, &groups);
            let diff = text::conversion_diff(&got.body, &expected);
            if !diff.is_empty() {
                ok = false;
                println!(
                    "段 {} 轉換殘留 {}，跑 summary check --fix 自動修正",
                    segment.segment,
                    diff.join("、")
                );
            }
        }
    }
    for warning in &leakage {
        println!("{warning}");
    }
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
    if dup_warnings > 0
        || dup_errors > 0
        || !adjacent.is_empty()
        || !intra_echo.is_empty()
        || !nonadjacent.is_empty()
    {
        println!(
            "重複檢查，警告 {dup_warnings} 組，不合格 {dup_errors} 組，相鄰句墊話警告 {} 組，同句分句回音警告 {} 組，同段非相鄰句重複 {} 組（強重複不合格 {strong_nonadjacent} 組，同段累積不合格 {} 段）",
            adjacent.len(),
            intra_echo.len(),
            nonadjacent.len(),
            nonadjacent_errors.len()
        );
    }
    if syntax_warnings > 0 || !leakage.is_empty() {
        println!(
            "句法與洩漏檢查，句法警告 {syntax_warnings} 組，跨章洩漏警告 {} 組",
            leakage.len()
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

/// 審核憑證格式檢查。憑證是獨立審核實際發生過的落檔證據，
/// 不是寫手自填的放行單，須同時有審核者獨立聲明、獨立
/// 審核意見段落與定案狀態標記。回傳缺漏清單，空清單合格。
pub(crate) fn review_credential_issues(content: &str) -> Vec<String> {
    let mut issues = Vec::new();
    let reviewer_declared = content.lines().any(|line| {
        let line = line.trim().trim_start_matches(['-', '*']).trim();
        line.starts_with("審核者") && line.contains("獨立") && line.contains("非寫手")
    });
    if !reviewer_declared {
        issues.push("缺審核者獨立聲明，須有「- 審核者：獨立審核子代理（非寫手）」一行".to_string());
    }
    // 獨立審核意見段落須有實質內容，空標題不算審核發生過。
    let opinion_hanzi = content
        .split_once("## 獨立審核意見")
        .map(|(_, rest)| {
            let section = rest.split("\n## ").next().unwrap_or(rest);
            text::hanzi_count(section)
        })
        .unwrap_or_default();
    if opinion_hanzi < 8 {
        issues.push(
            "缺獨立審核意見，須有「## 獨立審核意見」段落並寫修訂點與處置，或明寫無修訂點"
                .to_string(),
        );
    }
    let settled = content.lines().any(|line| {
        let line = line.trim().trim_start_matches(['-', '*']).trim();
        line.strip_prefix("定案狀態")
            .and_then(|rest| rest.trim_start().strip_prefix([':', '：']))
            .is_some_and(|rest| rest.trim() == "定案")
    });
    if !settled {
        issues.push(
            "缺定案狀態標記，須有「- 定案狀態：定案」一行，辯論未定案不得組裝交付版".to_string(),
        );
    }
    issues
}

/// 產交付版前的審核憑證 gate。assemble 與 check --fix 共用
/// publish_summary，兩條寫入路徑都擋，缺憑證不產交付版，
/// 既有 accepted/summary.md 不動。純 check 驗證不擋。
fn require_review_credential() -> Result<()> {
    let issues = if Path::new(REVIEW_CREDENTIAL).exists() {
        review_credential_issues(&schema::read(REVIEW_CREDENTIAL)?)
    } else {
        vec![format!("缺審核憑證檔 {REVIEW_CREDENTIAL}")]
    };
    if issues.is_empty() {
        return Ok(());
    }
    bail!(
        "摘要審核憑證不合格，未產交付版。{}\n\
         憑證格式，寫入 {REVIEW_CREDENTIAL}：\n\
         # 摘要獨立審核憑證\n\
         - 審核者：獨立審核子代理（非寫手）\n\
         - 定案狀態：定案\n\
         ## 獨立審核意見\n\
         - 修訂點與處置逐點記錄，或明寫無修訂點\n\
         ## L1 衝突\n\
         - 段號與章號｜來源甲及原句｜來源乙及原句｜正文取捨與待查項目，無則寫無\n\
         ## 定案說明\n\
         - 辯論共識或調度者裁決，check 結果\n\
         舊目錄補憑證方式，已有交付版或分段檔的書目錄不需重跑 L1 與摘要，\
         由一名非寫手的獨立審核子代理依現行 staging/summary_segments/ 分段檔\
         與 staging/summary_material/ 素材包複核，意見與定案寫入 {REVIEW_CREDENTIAL} \
         後重跑 summary assemble。無獨立審核紀錄可憑時須重新派審核，不得由寫手自填憑證放行。",
        issues.join("；")
    )
}

/// 摘要組裝統一走程式：讀 staging/summary_segments/segment_*.md 分段檔，
/// 依 plan 段序組裝、正規化標題與字形、段間空一行，寫入 accepted/summary.md。
/// 子代理只寫分段內容，不手拼整份摘要。分段檔可含或不含標題行。
pub fn assemble(
    cfg: &ResolvedConfig,
    plan_path: &str,
    segments_dir: &str,
    out: &str,
) -> Result<i32> {
    let data = schema::load_typed::<SummaryPlan>(plan_path)?;
    let mut bodies = Vec::new();
    for segment in &data.segments {
        let path = format!("{segments_dir}/segment_{:03}.md", segment.segment);
        bodies.push(strip_segment_heading(&schema::read(&path)?));
    }
    publish_summary(cfg, &data, bodies, out)
}

/// 組裝和修復走相同的分段正規化、證據檢查與寫入流程。
fn publish_summary(
    cfg: &ResolvedConfig,
    data: &SummaryPlan,
    bodies: Vec<String>,
    path: &str,
) -> Result<i32> {
    require_review_credential()?;
    let evidence = Evidence::load(data)?;
    let mut parts = Vec::new();
    for (segment, body) in data.segments.iter().zip(bodies) {
        let normalized = text::normalize(&body.replace("\r\n", "\n"));
        let (body, notes) = unify_names(&normalized, &groups_for(&normalized, &evidence, segment));
        for note in notes {
            println!("段 {} 候選修正 {note}", segment.segment);
        }
        parts.push(format!(
            "{}\n{}",
            delivery_heading(segment.start, segment.end),
            split_long_paragraphs(body.trim())
        ));
    }
    let candidate = parts.join("\n\n") + "\n";
    let status = validate(&plan_config(cfg, data), data, &candidate, &evidence)?;
    if status == 0 {
        // 驗證態與交付態分離：staging 分段檔保留帶引註版供審核，
        // 交付摘要剝除句末引註，引註對映另存 sidecar。
        let parsed = parse_segments(&candidate);
        let annotated = parsed
            .iter()
            .any(|segment| citation().is_match(&segment.body));
        schema::write(path, &strip_citations(&candidate))?;
        println!("已寫入 {} 段摘要至 {path}", parts.len());
        if annotated {
            let sidecar = citations_path(path);
            schema::write_document(&sidecar, &citations_sidecar(&parsed))?;
            println!("引註對照表已寫入 {sidecar}，交付摘要不帶句末引註");
        } else {
            println!("輸入無引註，未更動既有 citations sidecar");
        }
    } else {
        println!("摘要驗證失敗，未覆寫 {path}");
    }
    Ok(status)
}

/// 去除分段檔自帶標題行，標題一律由 plan 重建。
fn strip_segment_heading(raw: &str) -> String {
    let mut lines = raw.lines();
    match lines.next() {
        Some(first) if heading().is_match(first.trim()) => lines.collect::<Vec<_>>().join("\n"),
        _ => raw.to_string(),
    }
}

/// 章號不對時無法判定內容歸屬，禁止按位置重新貼標。
pub fn fix_summary(cfg: &ResolvedConfig, file: &str, plan_path: &str) -> Result<i32> {
    let data = schema::load_typed::<SummaryPlan>(plan_path)?;
    let content = schema::read(file)?.replace("\r\n", "\n");
    let parsed = parse_segments(&content);
    schema::check(
        heading()
            .find(&content)
            .is_some_and(|h| content[..h.start()].trim().is_empty())
            && parsed.len() == data.segments.len()
            && parsed
                .iter()
                .zip(&data.segments)
                .all(|(p, s)| (p.start, p.end) == (s.start, s.end)),
        "段數、章號或首段標題異常，請先確認段落歸屬，未覆寫摘要",
    )?;
    publish_summary(
        cfg,
        &data,
        parsed.into_iter().map(|s| s.body).collect(),
        file,
    )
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
            material_hanzi: 0,
            raw_target_words: 0,
            target_words: 0,
            min_words: 0,
            max_words: 0,
            hard_max_words: 0,
            batches: Vec::new(),
            rewrite: false,
            extra: Default::default(),
        }
    }

    fn plan_with(segments: Vec<SummarySegment>) -> SummaryPlan {
        SummaryPlan {
            hanzi_per_segment: 20000,
            words_per_segment: 0,
            material_ratio: 1.2,
            tolerance: 0.0,
            segments,
            total_target_words: 0,
            covered_story_chapters: 0,
            unverified_story_chapters: 0,
            extra: Default::default(),
        }
    }

    #[test]
    fn material_caps_target_and_four_thresholds_per_segment() {
        let mut s = segment(1, 1, 1, 20_000);
        s.raw_target_words = 500;
        set_budget(&ResolvedConfig::default().summary, &mut s, 100).unwrap();
        // 目標 120，軟下限 65%，軟上限目標 1.15 倍，
        // 災難上限素材 100 乘 1.45。
        assert_eq!(
            (s.target_words, s.min_words, s.max_words, s.hard_max_words),
            (120, 78, 138, 145)
        );
        assert_eq!(
            hard_floor(
                &ResolvedConfig::default().summary,
                s.target_words,
                s.min_words
            ),
            50
        );
        set_budget(&ResolvedConfig::default().summary, &mut s, 1_000).unwrap();
        assert_eq!(
            (s.target_words, s.min_words, s.max_words, s.hard_max_words),
            (500, 325, 575, 1450)
        );
        set_budget(
            &{
                let mut c = ResolvedConfig::default().summary;
                c.material_ratio_cap = 0.9;
                c
            },
            &mut s,
            1,
        )
        .unwrap();
        assert_eq!(
            (s.target_words, s.min_words, s.max_words, s.hard_max_words),
            (1, 1, 1, 1)
        );
        assert!(set_budget(&ResolvedConfig::default().summary, &mut s, 0).is_err());
        // r10 的合計值作單段上界示例，實際分段會分別取整與封頂。
        s.raw_target_words = 23_735;
        set_budget(&ResolvedConfig::default().summary, &mut s, 7_694).unwrap();
        assert_eq!(
            (s.target_words, s.min_words, s.max_words, s.hard_max_words),
            (9232, 6001, 10617, 11156)
        );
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
        // 規格變更，短序章低於預算一成時併入超長下一章，不再孤立成段，
        // 舊期望兩段改為一段，見 segment_tiny_segments_merged。
        assert_eq!(segment_story(&[(1, 100), (2, 30000)], 20000).len(), 1);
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
    fn segment_tiny_segments_merged() {
        // 短序章遠低於預算一成，下一章超過預算也合併成一段，
        // 合併段原文漢字為兩章總和，plan 目標字數按此比例放大。
        let segments = segment_story(&[(1, 100), (2, 30000)], 20000);
        assert_eq!(segments, vec![vec![(1, 100), (2, 30000)]]);
        assert_eq!(
            segments[0].iter().map(|(_, hanzi)| hanzi).sum::<u64>(),
            30100
        );
        // 恰達預算一成不算過小，超預算下一章照常切段自成一段。
        let segments = segment_story(&[(1, 2000), (2, 30000)], 20000);
        assert_eq!(segments.len(), 2);
        // 本段已達三成預算時，超預算下一章切段，不被短段合併拖長。
        let segments = segment_story(&[(1, 6000), (2, 30000)], 20000);
        assert_eq!(segments.len(), 2);
        // 尾段低於預算一成併入前段，不留碎片尾段。
        let segments = segment_story(&[(1, 20000), (2, 20000), (3, 1000)], 20000);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[1], vec![(2, 20000), (3, 1000)]);
        // 全書只有過小一段時保留原樣，無前段可併。
        assert_eq!(segment_story(&[(1, 100)], 20000), vec![vec![(1, 100)]]);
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
        let found = find_duplicates(&ResolvedConfig::default().check, &segments);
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
        assert!(find_duplicates(&ResolvedConfig::default().check, &clean).is_empty());
    }

    #[test]
    fn adjacent_padding_warned_not_normal_narration() {
        // 相鄰句換說法複述結論，字面重疊低，組合門檻警告。
        let padded = parse_segments(
            "## Ch. 1-1\n銀髮少女與同行的帕克出手救治了他，帕克還勸她接受昴的幫忙，認為昴沒有惡意。銀髮少女原本不願牽連陌生人，是帕克說沒有從昴身上感覺到惡意，她才接受他的協助。\n",
        );
        assert_eq!(
            adjacent_warnings(&ResolvedConfig::default().check, &padded).len(),
            1
        );
        // 正常推進新事件的相鄰句不警告。
        let normal = parse_segments(
            "## Ch. 1-1\n昴在王都醒來，遇見銀髮少女，陪她追查徽章下落。兩人循線前往貧民窟，入夜後抵達贓物庫門前。\n",
        );
        assert!(adjacent_warnings(&ResolvedConfig::default().check, &normal).is_empty());
    }

    #[test]
    fn nonadjacent_repetition_warned_strong_and_accumulated_fail() {
        // 隔一句換說法複述結論，弱重疊只警告不判強重複。
        let weak = parse_segments(
            "## Ch. 1-1\n隊長勸旅人接受同行者幫忙，認為對方沒有惡意，旅人仍猶豫不決。城門外商隊排隊等候盤查，雨勢漸大。旅人原本不願牽連陌生人，是隊長說對方沒有惡意，他才接受協助（Ch. 1）。\n",
        );
        let found = nonadjacent_duplicates(&ResolvedConfig::default().check, &weak);
        assert_eq!(
            found.len(),
            1,
            "{:?}",
            found.iter().map(|d| d.score).collect::<Vec<_>>()
        );
        assert!(!found[0].strong);
        assert!(nonadjacent_error_segments(&ResolvedConfig::default().check, &found).is_empty());
        // 隔一句近乎原句重講，Dice 與涵蓋率都高，判強重複。
        let strong = parse_segments(
            "## Ch. 1-1\n守衛封鎖城門，商隊被擋在城外等候盤查，城主下令開倉放糧。夜裡雨勢漸大，街道積水漫過石階。守衛封鎖城門，商隊被擋在城外等候盤查，民心暫時安定。\n",
        );
        let found = nonadjacent_duplicates(&ResolvedConfig::default().check, &strong);
        assert_eq!(found.len(), 1);
        assert!(found[0].strong);
        // 正常推進的非相鄰句不警告，相鄰複述不進本檢查。
        let normal = parse_segments(
            "## Ch. 1-1\n旅人在城外醒來，遇見銀髮少女，陪她追查徽章下落。兩人循線前往貧民窟，入夜後抵達倉庫門前。倉庫裡堆滿木箱，守夜人提燈巡視，遠處傳來鐘聲。\n",
        );
        assert!(nonadjacent_duplicates(&ResolvedConfig::default().check, &normal).is_empty());
        // 同段累積三組警告判不合格段，兩組不判。
        let item = |segment: usize| NonAdjacentDuplicate {
            segment,
            where_: String::new(),
            score: 0.2,
            coverage: 0.3,
            first: String::new(),
            second: String::new(),
            strong: false,
        };
        assert_eq!(
            nonadjacent_error_segments(
                &ResolvedConfig::default().check,
                &[item(2), item(2), item(2), item(3), item(3)]
            ),
            vec![(2, 3)]
        );
    }

    #[test]
    fn review_credential_requires_opinion_and_settled_marker() {
        let valid = "# 摘要獨立審核憑證\n- 審核者：獨立審核子代理（非寫手）\n- 定案狀態：定案\n## 獨立審核意見\n- 段 1 重複修訂點已刪複述，無其他修訂點。\n## 定案說明\n- 辯論共識，check 合格。\n";
        assert!(review_credential_issues(valid).is_empty());
        // 缺定案標記、未定案冒充、空意見段落、寫手自填都擋。
        assert_eq!(
            review_credential_issues(&valid.replace("定案狀態：定案", "定案狀態：未定案")).len(),
            1
        );
        assert!(!review_credential_issues("# 摘要獨立審核憑證\n- 定案狀態：定案\n").is_empty());
        assert!(
            !review_credential_issues(&valid.replace("獨立審核子代理（非寫手）", "寫手本人"))
                .is_empty()
        );
        assert!(review_credential_issues("").len() >= 3);
    }

    #[test]
    fn intra_sentence_clause_echo_warned_not_normal_progression() {
        // 同一句號內頭尾分句重述，長子句門檻抓不到，分句層級警告。
        let echo = parse_segments(
            "## Ch. 1-1\n隊長下令全軍撤退，傷員先上車，後衛守住橋口，隊長下令全軍全面撤退。\n",
        );
        let found = intra_sentence_echo_warnings(&ResolvedConfig::default().check, &echo);
        assert_eq!(found.len(), 1);
        assert!(found[0].where_.contains("同句分句"));
        // 正常推進且分句只共享人名，不警告。
        let normal = parse_segments(
            "## Ch. 1-1\n隊長下令全軍撤退，傷員先上車，後衛守住橋口，斥候回報敵軍尚未追來。\n",
        );
        assert!(intra_sentence_echo_warnings(&ResolvedConfig::default().check, &normal).is_empty());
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
    fn nickname_alias_never_replaces_canonical_short_name() {
        // 暱稱別名與正式簡稱字形相近而同組時，即使暱稱在切片
        // 對白中出現次數遠高於正式名，選定寫法仍為 canonical
        // 簡稱，敘述中的正式名不被暱稱取代。
        let record: EntityRecord = serde_json::from_value(serde_json::json!({
            "id": "E01", "record_type": "entity", "name": "甲乙丙丁·戊己",
            "aliases": ["甲乙丙丁", "甲乙親"], "chapter": 1, "note": "",
            "status": "active", "category": "character"
        }))
        .unwrap();
        let latest: BTreeMap<&str, &EntityRecord> =
            [(record.id.as_str(), &record)].into_iter().collect();
        let slices = "甲乙親來了。".repeat(20) + "甲乙丙丁現身。";
        let groups = name_groups(latest, &slices);
        let group = groups
            .iter()
            .find(|group| group.variants.iter().any(|v| v == "甲乙親"))
            .expect("暱稱應與正式簡稱同組");
        assert_eq!(group.chosen, "甲乙丙丁");
        let (out, _) = unify_names("甲乙親逼問他，甲乙丙丁隨後離開。", &groups);
        assert_eq!(out, "甲乙丙丁逼問他，甲乙丙丁隨後離開。");
    }

    #[test]
    fn temporal_titles_not_merged_minority_variants_still_merged() {
        // 合成案例，不綁任何作品詞彙。實體別名混有歷時稱號與
        // 少數異體：舊稱與新稱在素材量級相近時各自保留，少數
        // 異體照舊收斂到選定寫法。
        let record: EntityRecord = serde_json::from_value(serde_json::json!({
            "id": "E01", "record_type": "entity", "name": "甲乙丙主",
            "aliases": ["甲乙丙子", "甲乙丙王"], "chapter": 1, "note": "",
            "status": "active", "category": "character"
        }))
        .unwrap();
        let latest: BTreeMap<&str, &EntityRecord> =
            [(record.id.as_str(), &record)].into_iter().collect();
        // 新稱 2 次、舊稱 1 次（達三成且量級相近），異體 0 次。
        let slices = "甲乙丙主繼位。甲乙丙主下令。舊稱甲乙丙子曾護送他。";
        let groups = name_groups(latest.clone(), slices);
        let (out, _) = unify_names("甲乙丙子護送他，甲乙丙主繼位，甲乙丙王退場。", &groups);
        assert_eq!(out, "甲乙丙子護送他，甲乙丙主繼位，甲乙丙主退場。");
        assert!(name_variant_hits(&out, &groups).is_empty());
        // 選定寫法段內缺席、舊稱有出現時保護舊稱不被改成新稱。
        let org: EntityRecord = serde_json::from_value(serde_json::json!({
            "id": "E02", "record_type": "entity", "name": "丁戊己庚辛",
            "aliases": ["丁戊己壬"], "chapter": 1, "note": "",
            "status": "organization", "category": "organization"
        }))
        .unwrap();
        let latest: BTreeMap<&str, &EntityRecord> = [(org.id.as_str(), &org)].into_iter().collect();
        let groups = name_groups(latest, "他暫掌丁戊己壬。");
        let (out, notes) = unify_names("他暫掌丁戊己壬。", &groups);
        assert_eq!(out, "他暫掌丁戊己壬。");
        assert!(notes.is_empty());
        // 少數異體低於三成照舊收斂。
        let slices = "甲乙丙主繼位。".repeat(10) + "甲乙丙子出現一次。";
        let groups = name_groups(latest_or(&record), &slices);
        let (out, _) = unify_names("甲乙丙子護送他。", &groups);
        assert_eq!(out, "甲乙丙主護送他。");
    }

    fn latest_or(record: &EntityRecord) -> BTreeMap<&str, &EntityRecord> {
        [(record.id.as_str(), record)].into_iter().collect()
    }

    #[test]
    fn short_alias_not_upgraded_to_full_name() {
        // 簡稱是全名前綴短寫法，與全名不是異體寫法，不分同組。
        assert!(!name_variant("甲里丙", "甲里丙丁"));
        assert!(name_variant("甲裡丙", "甲里丙"));
        let record = |id: &str, name: &str, aliases: Vec<&str>| -> EntityRecord {
            serde_json::from_value(serde_json::json!({
                "id": id, "record_type": "entity", "name": name,
                "aliases": aliases, "chapter": 1, "note": "",
                "status": "active", "category": "character"
            }))
            .unwrap()
        };
        // 歐美音譯全名帶中點，alias 登記簡稱與簡稱的裡形異體。
        // 無中點全名 alias 登記前綴簡稱。
        let records = [
            record("E01", "甲里丙丁·戊己", vec!["甲里丙", "甲裡丙"]),
            record("E02", "甲乙丙丁", vec!["甲乙丙"]),
        ];
        let latest: BTreeMap<&str, &EntityRecord> =
            records.iter().map(|r| (r.id.as_str(), r)).collect();
        let slices = "甲里丙現身。".repeat(3);
        let groups = name_groups(latest, &slices);
        let (out, _) = unify_names(
            "甲裡丙現身，甲里丙離開，甲里丙丁戊己在旁，甲里丙丁·戊己也在。甲乙丙現身，甲乙丙丁離開。",
            &groups,
        );
        // 簡稱異體統一為簡稱里形，簡稱不升級全名，無中點全名
        // 漏中點補回，有中點全名保持全名。
        assert_eq!(
            out,
            "甲里丙現身，甲里丙離開，甲里丙丁·戊己在旁，甲里丙丁·戊己也在。甲乙丙現身，甲乙丙丁離開。"
        );
        assert!(name_variant_hits(&out, &groups).is_empty());
        // 選定寫法是簡稱時，全名也不被降級成簡稱。
        let groups = vec![NameGroup {
            id: "E03".to_string(),
            chosen: "甲乙丙".to_string(),
            variants: vec!["甲乙丙丁".to_string(), "甲乙丙".to_string()],
        }];
        let (out, notes) = unify_names("甲乙丙丁現身，甲乙丙離開。", &groups);
        assert_eq!(out, "甲乙丙丁現身，甲乙丙離開。");
        assert!(notes.is_empty());
        assert!(name_variant_hits(&out, &groups).is_empty());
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
    fn length_verdict_four_thresholds() {
        let cfg = ResolvedConfig::default().summary;
        // 目標 500，素材 500：災難下限 150，軟下限 325，
        // 軟上限 575，災難上限 725。
        assert_eq!(hard_floor(&cfg, 500, 325), 150);
        let verdict = |words| length_verdict(&cfg, words, 500, 325, 575, 725);
        assert_eq!(verdict(400), LengthVerdict::Ok);
        assert_eq!(verdict(575), LengthVerdict::Ok);
        // 軟下限以下、災難下限以上，警告通過不擋交付。
        assert_eq!(verdict(300), LengthVerdict::SoftFloorWarning);
        assert_eq!(verdict(150), LengthVerdict::SoftFloorWarning);
        // 災難下限以下不合格，標題式偷懶與截斷擋下。
        assert_eq!(verdict(149), LengthVerdict::BelowFloor);
        assert_eq!(verdict(12), LengthVerdict::BelowFloor);
        // 軟上限以上、災難上限以內只警告，事件過密把句子
        // 寫順不擋交付。
        assert_eq!(verdict(576), LengthVerdict::SoftCeilingWarning);
        assert_eq!(verdict(725), LengthVerdict::SoftCeilingWarning);
        // 災難上限以上不合格，擋膨脹灌水。
        assert_eq!(verdict(726), LengthVerdict::AboveHardCeiling);
        // 目標 100，軟下限 65，災難下限取 50 漢字絕對值，
        // 較 30% 嚴。軟上限 115，災難上限素材 100 乘 1.45。
        assert_eq!(hard_floor(&cfg, 100, 65), 50);
        assert_eq!(
            length_verdict(&cfg, 49, 100, 65, 115, 145),
            LengthVerdict::BelowFloor
        );
        assert_eq!(
            length_verdict(&cfg, 60, 100, 65, 115, 145),
            LengthVerdict::SoftFloorWarning
        );
        assert_eq!(
            length_verdict(&cfg, 130, 100, 65, 115, 145),
            LengthVerdict::SoftCeilingWarning
        );
        assert_eq!(
            length_verdict(&cfg, 146, 100, 65, 115, 145),
            LengthVerdict::AboveHardCeiling
        );
        // 目標很小的尾段，災難下限絕對值不超過軟下限，不反噬。
        assert_eq!(hard_floor(&cfg, 60, 39), 39);
        assert_eq!(length_verdict(&cfg, 39, 60, 39, 69, 87), LengthVerdict::Ok);
    }

    #[test]
    fn soft_warnings_pass_validation_hard_thresholds_fail() {
        // 新 plan：目標 500，軟下限 325，軟上限 575，
        // 素材 500，災難上限 725。
        let mut seg = segment(1, 1, 1, 20000);
        seg.material_hanzi = 500;
        seg.target_words = 500;
        seg.min_words = 325;
        seg.max_words = 575;
        seg.hard_max_words = 725;
        let plan = plan_with(vec![seg]);
        let evidence = Evidence::from_records(Vec::new());
        let body = |n: usize| format!("## Ch. 1-1\n{}。\n", "甲".repeat(n));
        let check =
            |n: usize| validate(&ResolvedConfig::default(), &plan, &body(n), &evidence).unwrap();
        // 300 字低於軟下限但高於災難下限，警告放行。
        assert_eq!(check(300), 0);
        // 600 字超過軟上限但低於災難上限，警告放行不擋交付。
        assert_eq!(check(600), 0);
        // 100 字低於災難下限，不合格。
        assert_eq!(check(100), 1);
        // 726 字超過災難上限，硬擋不合格。
        assert_eq!(check(726), 1);
    }

    #[test]
    fn old_plan_without_hard_max_derives_ceilings_from_config() {
        // 舊 plan 無 hard_max_words，max_words 是舊硬上限 550。
        // 軟上限改以目標 500 乘 1.15 推導 575，災難上限以
        // plan 素材 500 乘 1.45 推導 725，舊上限不再硬擋。
        let old: SummaryPlan = serde_json::from_str(
            r#"{"hanzi_per_segment":20000,"words_per_segment":222,"material_ratio":1.2,"tolerance":0.1,"segments":[{"segment":1,"start":1,"end":1,"story_chapters":1,"source_hanzi":20000,"material_hanzi":500,"raw_target_words":500,"target_words":500,"min_words":325,"max_words":550,"batches":[1]}],"total_target_words":500}"#,
        )
        .unwrap();
        let seg = &old.segments[0];
        assert_eq!(seg.hard_max_words, 0);
        assert_eq!(
            effective_ceilings(&ResolvedConfig::default().summary, seg, 0),
            (575, 725)
        );
        let evidence = Evidence::from_records(Vec::new());
        let body = |n: usize| format!("## Ch. 1-1\n{}。\n", "甲".repeat(n));
        // 600 字超過舊硬上限 550 與新軟上限 575，只警告放行。
        assert_eq!(
            validate(&ResolvedConfig::default(), &old, &body(600), &evidence).unwrap(),
            0
        );
        // 726 字超過推導災難上限，硬擋。
        assert_eq!(
            validate(&ResolvedConfig::default(), &old, &body(726), &evidence).unwrap(),
            1
        );
        // 素材包標頭同步軟上限語意，不再寫超過上限不合格。
        let header = material_header(&ResolvedConfig::default().summary, seg, 500);
        assert!(header.contains("參考區間 325-575 字"), "{header}");
        assert!(header.contains("災難上限 725 字"), "{header}");
        assert!(header.contains("超過軟上限都只警告不擋交付"), "{header}");
        assert!(!header.contains("超過上限不合格"), "{header}");
    }

    #[test]
    fn old_plan_config_snapshot_gets_ceiling_defaults() {
        // plan 快照是舊版 config，無雙層上限欄位，plan_config
        // 補預設值，不退回 fallback 也不要求手改舊檔。
        let mut snap = ResolvedConfig::from_preset(crate::config::Preset::Detailed).snapshot();
        let summary = snap["summary"].as_object_mut().unwrap();
        summary.remove("soft_ceiling_ratio");
        summary.remove("hard_ceiling_material_ratio");
        summary.insert("tolerance".to_string(), serde_json::json!(0.1));
        let mut plan = plan_with(vec![segment(1, 1, 1, 20000)]);
        plan.extra.insert("config".to_string(), snap);
        let cfg = plan_config(&ResolvedConfig::default(), &plan);
        assert_eq!(cfg.preset, crate::config::Preset::Detailed);
        assert_eq!(cfg.summary.soft_ceiling_ratio, 1.15);
        assert_eq!(cfg.summary.hard_ceiling_material_ratio, 1.45);
    }

    #[test]
    fn replacement_chars_counted() {
        assert_eq!(replacement_char_count("甲\u{fffd}\u{fffd}乙。"), 2);
        assert_eq!(replacement_char_count("完整文字。"), 0);
    }

    #[test]
    fn replacement_char_gate_fails_validation() {
        // U+FFFD 出現即不合格，validate 回非零，段外出現也擋。
        let mut seg = segment(1, 1, 1, 100);
        seg.target_words = 3;
        seg.max_words = 10;
        let plan = plan_with(vec![seg]);
        let evidence = Evidence::from_records(Vec::new());
        assert_eq!(
            validate(
                &ResolvedConfig::default(),
                &plan,
                "## Ch. 1-1\n甲乙丙。\n",
                &evidence
            )
            .unwrap(),
            0
        );
        assert_eq!(
            validate(
                &ResolvedConfig::default(),
                &plan,
                "## Ch. 1-1\n甲\u{fffd}丙。\n",
                &evidence
            )
            .unwrap(),
            1
        );
        let parsed = parse_segments("## Ch. 1-1\n甲乙丙。\n");
        let issues = replacement_char_issues("\u{fffd}\n## Ch. 1-1\n甲乙丙。\n", &parsed);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].contains("U+FFFD"));
        assert!(replacement_char_issues("## Ch. 1-1\n甲乙丙。\n", &parsed).is_empty());
    }

    #[test]
    fn restore_attested_dots_in_full_names_and_aliases_only() {
        let row = |id: &str, name: &str, aliases: Vec<&str>| -> EntityRecord {
            serde_json::from_value(serde_json::json!({
                "id": id, "record_type": "entity", "name": name, "aliases": aliases,
                "chapter": 6, "note": "", "status": "active", "category": "character"
            }))
            .unwrap()
        };
        let evidence = Evidence::from_records(vec![
            row("E01", "萊因哈魯特·範·阿斯特雷亞", vec!["萊因哈魯特"]),
            row("E02", "艾爾莎", vec!["艾爾莎·葛蘭西爾特"]),
            row("E03", "羅茲瓦爾・梅札斯", vec![]),
        ]);
        let groups = name_groups(evidence.visible(10), "");
        let raw = "萊因哈魯特範阿斯特雷亞與艾爾莎葛蘭西爾特交手。羅茲瓦爾梅札斯出現。艾爾莎離開。";
        assert_eq!(name_variant_hits(raw, &groups).len(), 3);
        let (out, _) = unify_names(raw, &groups);
        assert_eq!(
            out,
            "萊因哈魯特·範·阿斯特雷亞與艾爾莎·葛蘭西爾特交手。羅茲瓦爾·梅札斯出現。艾爾莎離開。"
        );
        assert!(name_variant_hits(&out, &groups).is_empty());
        assert_eq!(
            unify_names("萊因哈魯特·範阿斯特雷亞", &groups).0,
            "萊因哈魯特·範·阿斯特雷亞"
        );
        assert!(name_groups(evidence.visible(5), "").is_empty());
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
    fn japanese_kanji_names_drop_middle_dot_european_names_keep_it() {
        // 同姓氏已有無中點人物名時，家族成員誤加的中點統一移除。
        // 無此證據的歐美音譯全名不建無中點組，仍由舊機制補中點。
        let records = vec![
            (
                "E001".to_string(),
                "甲乙丙".to_string(),
                "character".to_string(),
            ),
            (
                "E002".to_string(),
                "甲乙·丁戊".to_string(),
                "character".to_string(),
            ),
            (
                "E003".to_string(),
                "己庚辛·壬癸子".to_string(),
                "character".to_string(),
            ),
        ];
        let groups = dotless_name_groups(&records);
        let (out, _) = unify_names("甲乙·丙與甲乙·丁戊同行，己庚辛·壬癸子在旁。", &groups);
        assert_eq!(out, "甲乙丙與甲乙丁戊同行，己庚辛·壬癸子在旁。");
        assert!(groups.iter().all(|group| group.id != "E003"));
    }

    #[test]
    fn syntax_checks_structure_without_verb_lists() {
        let clean = parse_segments(
            "## Ch. 1-1\n希望就在前方。決定已經公布。將軍把信交給她。她說：「別動！等我。」",
        );
        assert!(
            !syntax_issues(&ResolvedConfig::default().check, &clean)
                .iter()
                .any(|i| i.error)
        );
        for bad in ["他說：「快走。", "風起，。", "她回頭）望向城門。"] {
            assert!(
                syntax_issues(
                    &ResolvedConfig::default().check,
                    &parse_segments(&format!("## Ch. 1-1\n{bad}"))
                )
                .iter()
                .any(|i| i.error)
            );
        }
        assert_eq!(
            sentences("她說：「快走！別回頭。」他離開。").0,
            ["她說：「快走！別回頭。」", "他離開。"]
        );
        let inserted = parse_segments("## Ch. 1-1\n守衛封鎖城門。遠方下起大雪。守衛重新打開城門。");
        assert!(
            syntax_issues(&ResolvedConfig::default().check, &inserted)
                .iter()
                .any(|i| !i.error)
        );
    }

    #[test]
    fn prefix_short_name_aligned_when_full_name_in_segment() {
        // 簡稱與全名同段出現時統一里形，後接動詞也替換。
        // 一般詞彙理由裡與由裡面不誤改，無全名同段時不放寬。
        let groups = vec![
            NameGroup {
                id: "E022".to_string(),
                chosen: "由里烏斯".to_string(),
                variants: vec!["由裡烏斯".to_string(), "由里烏斯".to_string()],
            },
            NameGroup {
                id: "E022".to_string(),
                chosen: "由里".to_string(),
                variants: vec!["由裡".to_string(), "由里".to_string()],
            },
        ];
        let (out, _) = unify_names(
            "## Ch. 45-46\n他率援軍轉往領地，由裡烏斯化名由裡率隊，理由裡沒有由裡面。\n\n## Ch. 47-47\n化名由裡率隊，理由裡沒有。\n",
            &groups,
        );
        assert!(out.contains("由里烏斯化名由里率隊，理由裡沒有由裡面"));
        assert!(out.contains("化名由裡率隊，理由裡沒有"));
        assert_eq!(
            name_variant_hits("## Ch. 45-46\n由裡烏斯化名由裡率隊。\n", &groups).len(),
            2
        );
        assert!(name_variant_hits("## Ch. 45-46\n由里烏斯化名由里率隊。\n", &groups).is_empty());
    }

    #[test]
    fn material_sentences_isolate_chapter_range() {
        // 骨架尾標與句首章號兩格式都逐句切，母題與疑點不進素材，
        // 後續章節句子不混入本段素材。
        let slice = "### [Batch 005 | Ch. 14 - 16 | 標題]\n- **表層劇情骨架**：[FACT] 羅茲瓦爾夜間外出，村童失蹤（Ch.16）。[FACT] 後文才揭露的機制在此出現（Ch.44）。\n- **母題變異（Delta）**：[INFERENCE] 推論不進素材。\n- **關鍵原文引證**：\n  - 「不要死啊。」（Ch. 16｜說話者：雷姆｜語境：正常｜用途：哭喊） Q005-7\n  - 「後文引文。」（Ch. 44｜說話者：某人｜語境：正常｜用途：後文） Q005-8\n- **疑點與反證**：某人身分未明，後文名字在此出現。\n";
        let sentences = material_sentences(slice);
        let in_range: Vec<&str> = sentences
            .iter()
            .filter(|sentence| sentence.start <= 16 && sentence.end >= 16)
            .map(|sentence| sentence.text.as_str())
            .collect();
        assert_eq!(in_range.len(), 2);
        assert!(in_range.iter().all(|text| !text.contains("後文")));
        let headed = "- **表層劇情骨架**：[FACT] Ch. 12他離宅監視。Ch. 12她疑他為魔女教。Ch. 13他跳崖重置。\n";
        let sentences = material_sentences(headed);
        assert_eq!(sentences.len(), 3);
        assert_eq!(sentences[1].start, 12);
        assert!(sentences[1].text.contains("魔女教"));
        assert_eq!(sentences[2].start, 13);
    }

    #[test]
    fn future_entity_name_in_note_redacted_not_material_mention() {
        let future = vec!["嘉飛爾".to_string(), "聖域".to_string()];
        assert_eq!(
            redact_future_names("飛往嘉飛爾處，今晚不歸", &future, "羅茲瓦爾夜間外出。"),
            "飛往〔遮蔽〕處，今晚不歸"
        );
        // 骨架已提名者是當段提名，備註保留。
        assert_eq!(
            redact_future_names("前往聖域", &future, "眾人前往聖域。"),
            "前往聖域"
        );
    }

    #[test]
    fn evidence_requires_complete_coverage_and_explicit_attribution() {
        let slice = "- **表層劇情骨架**：[FACT] 故事開始（Ch. 2）。無章號內容。[FACT] 跨界內容（Ch. 2 – 4）。[INFERENCE] 其他推論（Ch. 2）。[FACT] 反向（Ch. 5-2）。\n- **疑點與反證**：[FACT] 不能採用（Ch. 2）。\n- E01 其他內容 Ch. 2";
        let items = material_sentences(slice);
        assert_eq!(items.len(), 2);
        let plan = segment(1, 1, 3, 100);
        assert!(items[0].within(&plan));
        assert!(!items[1].within(&plan));
    }

    #[test]
    fn names_have_independent_visibility_and_expiry() {
        let row = |chapter: u64, name: &str, to: Option<u64>| -> EntityRecord {
            serde_json::from_value(serde_json::json!({"id":"E01","record_type":"entity","name":name,"aliases":[],"chapter":chapter,"note":"","status":"active","category":"character","valid_to":to})).unwrap()
        };
        let evidence = Evidence::from_records(vec![row(8, "真名", None), row(1, "旅人", Some(5))]);
        assert_eq!(evidence.visible(3)["E01"].name, "旅人");
        assert_eq!(evidence.future(3).next().unwrap().0, "真名");
        assert!(evidence.visible(6).is_empty());
        assert_eq!(evidence.visible(8)["E01"].name, "真名");
    }

    #[test]
    fn seven_diagnostics_belong_in_review_only() {
        let diagnostics = [
            "Ch. 20 確認詛咒全消，與 Ch. 21 的密談矛盾。",
            "骨架作心靈崩潰，實體備註作裝瘋。",
            "素材對爬行時的生死狀態記載矛盾。",
            "素材記兩次脫困，對象是否相同素材未分寫。",
            "男手指與凱地是否同一人，屬素材矛盾。",
            "兩次取得是否同一組，素材兩處未對齊。",
            "實體備註所記的舊傷主體與前句未對齊。",
        ];
        for diagnostic in diagnostics {
            assert!(!pipeline_markers(diagnostic).is_empty(), "{diagnostic}");
        }
        for marker in [
            "骨架",
            "素材",
            "實體備註",
            "屬素材矛盾",
            "Ch.20",
            "ch. 21",
            "〔遮蔽〕",
        ] {
            assert!(!pipeline_markers(marker).is_empty(), "{marker}");
        }
        let review = format!(
            "- 審核者：獨立審核子代理（非寫手）\n- 定案狀態：定案\n## 獨立審核意見\n- 正文只保留可確認的事件。\n## L1 衝突\n{}",
            diagnostics.join("\n")
        );
        assert!(review_credential_issues(&review).is_empty());
        assert!(
            pipeline_markers("兩人的說法互相矛盾，幕後委託人的身分仍未明（Ch. 20-21）。")
                .is_empty()
        );
        let misplaced = parse_segments("## 第 20–21 章\n他在城中（Ch. 20）與她相遇（Ch. 21）。");
        assert!(!citation_issues(&misplaced).0.is_empty());
    }

    #[test]
    fn citations_validated_stripped_and_sidecar_mapped() {
        let annotated = parse_segments(
            "## Ch. 1-2\n守衛封城，商隊被擋在城外（Ch. 1）。城主下令開倉放糧，民心暫穩（Ch. 2）。\n",
        );
        let (issues, is_annotated) = citation_issues(&annotated);
        assert!(is_annotated && issues.is_empty(), "{issues:?}");
        assert_eq!(
            strip_citations(&annotated[0].body),
            "守衛封城，商隊被擋在城外。城主下令開倉放糧，民心暫穩。"
        );
        let sidecar: serde_json::Value =
            serde_json::from_str(&citations_sidecar(&annotated)).unwrap();
        assert_eq!(sidecar["segments"][0]["sentences"][1]["index"], 2);
        assert_eq!(
            sidecar["segments"][0]["sentences"][1]["citations"][0]["start"],
            2
        );
        assert_eq!(
            sidecar["segments"][0]["sentences"][1]["text"],
            "城主下令開倉放糧，民心暫穩。"
        );
        assert_eq!(
            citations_path("accepted/summary.md"),
            "accepted/summary.citations.json"
        );
        // 混雜態缺引註與章號越界都報錯，交付態全無引註跳過。
        let mixed =
            parse_segments("## Ch. 1-2\n守衛封城，商隊被擋在城外（Ch. 1）。城主下令開倉放糧。\n");
        assert_eq!(citation_issues(&mixed).0.len(), 1);
        let out_of_range = parse_segments("## Ch. 1-2\n守衛封城（Ch. 9）。\n");
        assert!(citation_issues(&out_of_range).0[0].contains("越界"));
        let clean = parse_segments("## Ch. 1-2\n守衛封城，商隊被擋在城外。\n");
        assert_eq!(citation_issues(&clean), (Vec::new(), false));
    }

    #[test]
    fn citation_noise_does_not_inflate_adjacent_warnings() {
        // 正常推進的相鄰句只共享引註標記，剝離後不警告。
        let normal = parse_segments(
            "## Ch. 1-1\n守衛封城，商隊被擋在城外等候盤查（Ch. 1）。城主下令開倉放糧，民心暫時安定下來（Ch. 1）。\n",
        );
        assert!(adjacent_warnings(&ResolvedConfig::default().check, &normal).is_empty());
        // 真墊話帶引註仍抓得到，遮罩不放過複述。
        let padded = parse_segments(
            "## Ch. 1-1\n隊長勸她接受同行者幫忙，認為對方沒有惡意（Ch. 1）。她原本不願牽連陌生人，是隊長說對方沒有惡意，她才接受協助（Ch. 1）。\n",
        );
        assert_eq!(
            adjacent_warnings(&ResolvedConfig::default().check, &padded).len(),
            1
        );
    }

    #[test]
    fn unlinked_fragment_enters_material() {
        let slice = "- **表層劇情骨架**：[FACT] 守衛封城（Ch. 1）。\n- **孤立片段**：\n  - Ch. 2 遠方山村夜裡燃起烽火，守夜人敲鐘示警\n- **疑點與反證**：無\n";
        let items = material_sentences(slice);
        assert_eq!(items.len(), 2);
        assert_eq!((items[1].start, items[1].end), (2, 2));
        assert!(items[1].text.starts_with("〔孤立片段〕遠方山村"));
        assert_eq!(items[1].hanzi, 17);
    }

    #[test]
    fn rounding_matches_python() {
        assert_eq!(py_round(2.5), 2);
        assert_eq!(py_round(3.5), 4);
        assert_eq!(py_round(450.0), 450);
    }
}
