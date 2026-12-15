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
#[allow(dead_code)]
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

/// 舊 plan 尾段未滿段時，回傳尾段章號範圍供新 plan 標記重寫。
/// 舊 plan 不存在、無段落或尾段已滿段時回傳 None。
fn old_tail(old: Option<&SummaryPlan>, chapters_per_segment: usize) -> Option<(u64, u64)> {
    let last = old?.segments.last()?;
    if last.story_chapters >= chapters_per_segment as u64 {
        return None;
    }
    Some((last.start, last.end))
}

/// 判斷新段落是否涵蓋舊尾段範圍，涵蓋者需要重寫。
fn needs_rewrite(start: u64, end: u64, tail: Option<(u64, u64)>) -> bool {
    match tail {
        Some((tail_start, tail_end)) => start <= tail_end && end >= tail_start,
        None => false,
    }
}

pub fn plan(
    chapters_per_segment: usize,
    words_per_segment: usize,
    tolerance: f64,
) -> Result<SummaryPlan> {
    schema::check(chapters_per_segment >= 1, "每段章數至少 1")?;
    schema::check(words_per_segment >= 1, "每段字數至少 1")?;
    schema::check((0.0..1.0).contains(&tolerance), "容差須在 0 與 1 之間")?;

    // 重跑 plan 前先讀舊 plan，尾段未滿段時新段落需標記重寫。
    let old = if Path::new(PLAN).exists() {
        Some(schema::load_typed::<SummaryPlan>(PLAN)?)
    } else {
        None
    };
    let tail = old_tail(old.as_ref(), chapters_per_segment);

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
    let story: Vec<u64> = manifest
        .chapters
        .iter()
        .enumerate()
        .filter(|(index, chapter)| chapter.story && covered.contains(&(*index as u64 + 1)))
        .map(|(index, _)| index as u64 + 1)
        .collect();
    schema::check(!story.is_empty(), "尚無已驗收正文章節，先完成至少一批 L1")?;

    let mut segments: Vec<SummarySegment> = Vec::new();
    for part in story.chunks(chapters_per_segment) {
        let target =
            py_round(words_per_segment as f64 * part.len() as f64 / chapters_per_segment as f64);
        let start = part[0];
        let end = part[part.len() - 1];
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
        chapters_per_segment: chapters_per_segment as u64,
        words_per_segment: words_per_segment as u64,
        tolerance,
        segments,
        total_target_words: total_target,
        covered_story_chapters: story.len() as u64,
        unverified_story_chapters: unverified as u64,
        extra: Default::default(),
    };
    schema::write(PLAN, &schema::dump_typed(&data))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(segment: u64, start: u64, end: u64, story_chapters: u64) -> SummarySegment {
        SummarySegment {
            segment,
            start,
            end,
            story_chapters,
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
            chapters_per_segment: 10,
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
        let old = plan_with(vec![segment(1, 1, 10, 10), segment(2, 11, 13, 3)]);
        let tail = old_tail(Some(&old), 10);
        assert_eq!(tail, Some((11, 13)));
        assert!(!needs_rewrite(1, 10, tail));
        assert!(needs_rewrite(11, 20, tail));
        assert!(needs_rewrite(5, 15, tail));
        assert!(!needs_rewrite(21, 30, tail));
    }

    #[test]
    fn full_tail_or_missing_plan_needs_no_rewrite() {
        let old = plan_with(vec![segment(1, 1, 10, 10)]);
        assert_eq!(old_tail(Some(&old), 10), None);
        assert_eq!(old_tail(None, 10), None);
        assert!(!needs_rewrite(1, 10, None));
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
