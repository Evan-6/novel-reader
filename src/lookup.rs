//! 章節檢索、引文定位、實體查詢與補引文。
//! range 只讀指定章節範圍，quote 驗證引文座標，entity 查實體索引。

use anyhow::{Context, Result};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use crate::schema::{
    self, ArcRecord, ChapterRecord, EntityRecord, Manifest, Progress, QuoteRecord,
};
use crate::text;

const ENTITY: &str = "index/entities.jsonl";
const QUOTES: &str = "index/quotes.jsonl";

fn header() -> &'static Regex {
    static HEADER: OnceLock<Regex> = OnceLock::new();
    HEADER.get_or_init(|| {
        Regex::new(
            r"^[ \t\u{3000}\u{feff}]*(?:#{1,6}\s*)?第\s*([0-9０-９零〇一二三四五六七八九十百千萬万兩两]+)\s*[章回節节](.*)$",
        )
        .expect("章節標題 regex 錯誤")
    })
}

fn is_header(line: &str) -> bool {
    header().is_match(line)
}

/// 從來源檔切出指定章節範圍的座標表，供 body 與 locate 使用。
/// chapters 保留第一章到 end 的全部紀錄，範圍外章節 spans 為空。
#[allow(dead_code)]
pub fn segment(file: &str, start: usize, end: usize, encoding: &str) -> Result<Manifest> {
    let encoding = text::encoding_name(encoding)?;
    let bytes = std::fs::read(file).with_context(|| format!("讀取 {file} 失敗"))?;
    let mut manifest = Manifest {
        path: file.to_string(),
        sha: schema::digest(&bytes),
        encoding,
        chapters: Vec::new(),
        batches: Vec::new(),
        ad: None,
        limit: None,
        exclude_title: Vec::new(),
        story_limit: None,
        extra: BTreeMap::new(),
    };
    schema::check(start >= 1 && start <= end, "範圍錯誤")?;
    let raw: String = schema::original(&manifest)?.into_iter().collect();
    let mut chapters: Vec<ChapterRecord> = Vec::new();
    let mut offset = 0usize;
    let mut count = 0usize;
    for line in raw.split_inclusive('\n') {
        let line_chars = line.chars().count();
        let stripped = line.trim().trim_start_matches('\u{feff}').trim();
        if is_header(stripped) {
            count += 1;
            if count > end {
                break;
            }
            chapters.push(ChapterRecord {
                start: offset as u64,
                end: (offset + line_chars) as u64,
                number: count.to_string(),
                title: stripped.to_string(),
                story: true,
                spans: Vec::new(),
                sha: None,
                extra: BTreeMap::new(),
            });
        }
        if (start..=end).contains(&count) && !stripped.is_empty() {
            // stripped 在原行中的字元位置，對齊 Python line.index。
            let byte_index = line.find(stripped).unwrap_or_default();
            let char_index = line[..byte_index].chars().count();
            let a = offset + char_index;
            let b = a + stripped.chars().count();
            if let Some(chapter) = chapters.last_mut() {
                chapter.spans.push([a as u64, b as u64]);
                chapter.end = (offset + line_chars) as u64;
            }
        }
        offset += line_chars;
    }
    schema::check(count >= end, "找不到指定章號")?;
    manifest.chapters = chapters;
    Ok(manifest)
}

pub fn range(file: &str, start: usize, end: usize, encoding: &str) -> Result<()> {
    let manifest = segment(file, start, end, encoding)?;
    for chapter in start..=end {
        println!("Ch. {chapter}");
        for (_, body) in schema::body(&manifest, chapter)? {
            println!("{body}");
        }
    }
    Ok(())
}

pub fn quote(file: &str, chapter: usize, text: &str, encoding: &str) -> Result<()> {
    let manifest = segment(file, chapter, chapter, encoding)?;
    let located = schema::locate(&manifest, chapter, text)?;
    schema::validate_quote(&manifest, &located)?;
    print!("{}", schema::dump_typed(&located));
    Ok(())
}

fn names_of(record: &EntityRecord) -> Vec<String> {
    let mut names = vec![record.name.clone()];
    names.extend(record.aliases.iter().cloned());
    names
}

/// 最長共同子字串長度與位置，位置取最早出現者，對齊 difflib。
fn longest_match(a: &[char], b: &[char]) -> (usize, usize, usize) {
    let max_size = a.len().min(b.len());
    for size in (1..=max_size).rev() {
        for i in 0..=a.len() - size {
            for j in 0..=b.len() - size {
                if a[i..i + size] == b[j..j + size] {
                    return (i, j, size);
                }
            }
        }
    }
    (0, 0, 0)
}

fn match_count(a: &[char], b: &[char]) -> usize {
    let (i, j, size) = longest_match(a, b);
    if size == 0 {
        return 0;
    }
    size + match_count(&a[..i], &b[..j]) + match_count(&a[i + size..], &b[j + size..])
}

/// 對齊 difflib SequenceMatcher.ratio。
fn similarity(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    2.0 * match_count(&a, &b) as f64 / (a.len() + b.len()) as f64
}

/// 對齊 difflib.get_close_matches，門檻 0.6，最多五筆。
/// 同分時名稱大者優先，對齊 Python 以 tuple 取 nlargest 的行為。
fn close_matches(query: &str, names: &[String]) -> Vec<String> {
    let mut scored: Vec<(f64, &String)> = names
        .iter()
        .map(|name| (similarity(query, name), name))
        .filter(|(score, _)| *score >= 0.6)
        .collect();
    scored.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| right.1.cmp(left.1))
    });
    scored
        .into_iter()
        .take(5)
        .map(|(_, name)| name.clone())
        .collect()
}

/// 時間切片，取在該章有效的紀錄。valid_from 缺值退回 chapter，
/// valid_to 為 None 視為尚未結束。回傳順序與 index 一致，
/// 最後一筆即該章當下的有效狀態。
fn valid_at(group: &[EntityRecord], at: u64) -> Vec<&EntityRecord> {
    group
        .iter()
        .filter(|record| record.is_valid_at(at))
        .collect()
}

pub fn entity(name: &str, at: Option<u64>) -> Result<()> {
    let records: Vec<EntityRecord> = schema::rows_typed(ENTITY)?;
    // 依 id 分組並保留首次出現順序，對齊 Python dict 行為。
    let mut by_id: Vec<(String, Vec<EntityRecord>)> = Vec::new();
    for record in &records {
        let id = record.id.clone();
        match by_id.iter_mut().find(|(existing, _)| *existing == id) {
            Some((_, group)) => group.push(record.clone()),
            None => by_id.push((id, vec![record.clone()])),
        }
    }
    let key = text::clean(name);
    let hits: Vec<&(String, Vec<EntityRecord>)> = by_id
        .iter()
        .filter(|(_, group)| {
            group
                .iter()
                .flat_map(names_of)
                .any(|candidate| text::clean(&candidate) == key)
        })
        .collect();
    if hits.is_empty() {
        let mut names: Vec<String> = records.iter().flat_map(names_of).collect();
        names.sort();
        names.dedup();
        let mut candidates: Vec<String> = names
            .iter()
            .filter(|candidate| {
                let cleaned = text::clean(candidate);
                cleaned.contains(&key) || key.contains(&cleaned)
            })
            .cloned()
            .collect();
        for candidate in close_matches(name, &names) {
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        candidates.truncate(8);
        println!("查不到實體「{name}」");
        if !candidates.is_empty() {
            println!("相近名稱候選：{}", candidates.join("、"));
        }
        let data = json!({
            "found": false,
            "query": name,
            "candidates": candidates,
        });
        print!("{}", schema::dump(&data));
        return Ok(());
    }
    let mut out: Vec<Value> = Vec::new();
    for (id, group) in hits {
        // 有 --at 時只取該章有效的紀錄，canonical 為有效紀錄的最後一筆，
        // 別名與歷史一併切片，避免未來資訊洩漏。無 --at 時全量回傳。
        let sliced: Vec<&EntityRecord> = match at {
            Some(at) => valid_at(group, at),
            None => group.iter().collect(),
        };
        if sliced.is_empty() {
            continue;
        }
        let mut aliases: Vec<String> = Vec::new();
        for record in &sliced {
            for candidate in names_of(record) {
                if !aliases.contains(&candidate) {
                    aliases.push(candidate);
                }
            }
        }
        let history: Vec<Value> = sliced
            .iter()
            .map(|record| {
                json!({
                    "chapter": record.chapter,
                    "status": record.status,
                    "name": record.name,
                    "note": record.note,
                })
            })
            .collect();
        out.push(json!({
            "id": id,
            "canonical": serde_json::to_value(sliced[sliced.len() - 1]).unwrap_or_default(),
            "first_chapter": sliced[0].chapter,
            "aliases": aliases,
            "history": history,
        }));
    }
    let mut data = json!({
        "found": !out.is_empty(),
        "query": name,
        "entities": out,
    });
    if let Some(at) = at {
        data["at"] = json!(at);
    }
    print!("{}", schema::dump(&data));
    Ok(())
}

/// 取得下一個 final 篇章並驗證順序，對齊 stages.arc。
fn next_arc(index: usize, progress: &Progress) -> Result<ArcRecord> {
    let arcs = progress.arcs();
    let previous_verified = (1..index).all(|j| progress.l2_status(j as u64) == Some("verified"));
    schema::check(
        index >= 1
            && index <= arcs.len()
            && progress.l2_status(index as u64) == Some("pending")
            && previous_verified,
        "非下一個 final 篇章",
    )?;
    Ok(arcs[index - 1].clone())
}

/// 補引文驗證與發布，限 1 到 5 則且須在本篇範圍內。
/// staging/extra.jsonl 是候選檔，欄位集合須精確檢查且尚未定位，
/// 故保留通用 rows 讀取，定位後轉 QuoteRecord 再以 lines_typed 發布。
#[allow(dead_code)]
pub fn supplement(index: usize) -> Result<()> {
    let progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    let arc = next_arc(index, &progress)?;
    let extra = schema::rows("staging/extra.jsonl")?;
    let quotes: Vec<QuoteRecord> = schema::rows_typed(QUOTES)?;
    schema::check((1..=5).contains(&extra.len()), "補引文限 1–5 則")?;
    let expected: HashSet<&str> = ["chapter_id", "text", "speaker", "context", "purpose"]
        .into_iter()
        .collect();
    let mut out: Vec<QuoteRecord> = Vec::new();
    for record in &extra {
        let object = record.as_object().cloned().unwrap_or_default();
        let keys: HashSet<&str> = object.keys().map(String::as_str).collect();
        let strings_ok = object.iter().all(|(field, value)| {
            field == "chapter_id" || value.as_str().is_some_and(|text| !text.trim().is_empty())
        });
        schema::check(
            keys == expected
                && strings_ok
                && matches!(record["context"].as_str(), Some("正常" | "反諷" | "轉述")),
            "補引文格式不符",
        )?;
        let chapter = record["chapter_id"].as_u64().unwrap_or_default();
        schema::check(
            record["chapter_id"].is_u64() && arc.start <= chapter && chapter <= arc.end,
            "超出本篇",
        )?;
        let mut located = schema::locate(
            &manifest,
            chapter as usize,
            record["text"].as_str().unwrap_or_default(),
        )?;
        schema::validate_quote(&manifest, &located)?;
        let batch = manifest
            .batches
            .iter()
            .find(|batch| batch.start <= chapter && chapter <= batch.end)
            .map(|batch| batch.id)
            .context("找不到涵蓋本章的批次")?;
        let start = located.start;
        schema::check(
            quotes
                .iter()
                .chain(out.iter())
                .all(|quote| quote.start != start),
            "引文已存在",
        )?;
        let seq = 1 + quotes
            .iter()
            .chain(out.iter())
            .filter(|quote| quote.batch == Some(batch))
            .filter_map(|quote| {
                quote
                    .id
                    .as_deref()
                    .and_then(|id| id.split('-').nth(1))
                    .and_then(|seq| seq.parse::<u64>().ok())
            })
            .max()
            .unwrap_or_default();
        located.speaker = record["speaker"].as_str().map(str::to_string);
        located.context = record["context"].as_str().map(str::to_string);
        located.purpose = record["purpose"].as_str().map(str::to_string);
        located.batch = Some(batch);
        located.id = Some(format!("Q{batch:03}-{seq}"));
        located.extra.insert("supplement".to_string(), json!(true));
        out.push(located);
    }
    let mut changes = BTreeMap::new();
    changes.insert(
        QUOTES.to_string(),
        schema::read(QUOTES)? + &schema::lines_typed(&out),
    );
    schema::publish(&mut changes, &progress)?;
    println!("{} verified", out.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_recognition() {
        assert!(is_header("第一章 風起"));
        assert!(is_header("## 第123章"));
        assert!(is_header("第１２回 標題"));
        assert!(!is_header("他走進第一章的房間"));
        assert!(!is_header("序章"));
    }

    fn entity_record(chapter: u64, status: &str, valid_to: Option<u64>) -> EntityRecord {
        EntityRecord {
            record_type: "entity".to_string(),
            id: "E001".to_string(),
            name: "甲".to_string(),
            aliases: Vec::new(),
            category: "character".to_string(),
            status: status.to_string(),
            chapter,
            note: status.to_string(),
            valid_from: Some(chapter),
            valid_to,
            extra: BTreeMap::new(),
        }
    }

    #[test]
    fn valid_at_time_slice() {
        // 舊紀錄缺 valid_from 時退回 chapter 判定。
        let mut legacy = entity_record(10, "active", None);
        legacy.valid_from = None;
        let group = vec![
            legacy,
            entity_record(50, "inactive", Some(80)),
            entity_record(100, "dead", None),
        ];
        // 首次出現前無有效紀錄。
        assert!(valid_at(&group, 9).is_empty());
        // 中段只回傳已生效且未結束者，最後一筆為當下狀態。
        let at60: Vec<&str> = valid_at(&group, 60)
            .iter()
            .map(|record| record.status.as_str())
            .collect();
        assert_eq!(at60, vec!["active", "inactive"]);
        // valid_to 邊界含入，過期後排除。
        assert_eq!(valid_at(&group, 80).len(), 2);
        let at90: Vec<&str> = valid_at(&group, 90)
            .iter()
            .map(|record| record.status.as_str())
            .collect();
        assert_eq!(at90, vec!["active"]);
        // 後段 canonical 為最新有效紀錄。
        let at150 = valid_at(&group, 150);
        assert_eq!(at150[at150.len() - 1].status, "dead");
    }

    #[test]
    fn close_matches_threshold() {
        let names: Vec<String> = ["陳長生", "陳長安", "唐三十六", "徐有容"]
            .iter()
            .map(|name| name.to_string())
            .collect();
        let hits = close_matches("陳長", &names);
        assert!(hits.contains(&"陳長生".to_string()));
        assert!(!hits.contains(&"徐有容".to_string()));
        assert!((similarity("陳長生", "陳長生") - 1.0).abs() < f64::EPSILON);
        assert_eq!(similarity("", ""), 1.0);
    }
}
