//! 分段劇情摘要的 plan 與 check。
//! plan 只涵蓋已驗收批次覆蓋的正文章節，check 逐段核對章號範圍與漢字數。

use anyhow::Result;
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use crate::schema::{self, BatchStatus, SummaryPlan, SummarySegment};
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

pub fn check_summary(file: &str, plan_path: &str) -> Result<i32> {
    let data = schema::load_typed::<SummaryPlan>(plan_path)?;
    let content = schema::read(file)?;
    let heads: Vec<_> = heading().captures_iter(&content).collect();
    let mut found: Vec<(u64, u64, usize)> = Vec::new();
    for (index, captures) in heads.iter().enumerate() {
        let whole = captures.get(0).expect("標題比對必有整體範圍");
        let body_end = heads
            .get(index + 1)
            .and_then(|next| next.get(0))
            .map_or(content.len(), |next| next.start());
        let body = &content[whole.end()..body_end];
        found.push((
            captures[1].parse().unwrap_or_default(),
            captures[2].parse().unwrap_or_default(),
            text::hanzi_count(body),
        ));
    }
    let segments = &data.segments;
    let mut ok = found.len() == segments.len();
    if !ok {
        println!(
            "段數不符：摘要 {} 段，plan {} 段",
            found.len(),
            segments.len()
        );
    }
    for (segment, got) in segments.iter().zip(found.iter()) {
        let (start, end, words) = *got;
        let min_words = segment.min_words;
        let max_words = segment.max_words;
        let good = start == segment.start
            && end == segment.end
            && (min_words..=max_words).contains(&(words as i64));
        ok = ok && good;
        println!(
            "段 {} Ch. {start}-{end}：{words} 字（目標 {}，範圍 {min_words}-{max_words}）{}",
            segment.segment,
            segment.target_words,
            if good { "" } else { " 不合格" }
        );
    }
    println!(
        "{}",
        if ok {
            "全部合格"
        } else {
            "有不合格段落，依上列範圍壓縮或補細節"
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
            body.trim()
        ));
    }
    let assembled = parts.join("\n\n") + "\n";
    schema::write_document(out, &assembled)?;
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
                normalized[whole.end()..body_end].trim()
            ));
        }
        fixes.push("摘要標題已依 plan 重建，段間空一行".to_string());
        parts.join("\n\n") + "\n"
    } else {
        normalized
    };
    if rebuilt != content {
        schema::write_document(file, &rebuilt)?;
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
    fn rounding_matches_python() {
        assert_eq!(py_round(2.5), 2);
        assert_eq!(py_round(3.5), 4);
        assert_eq!(py_round(450.0), 450);
    }
}
