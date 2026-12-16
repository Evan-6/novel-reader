//! 語意抽查工具。
//! 以固定種子從已驗收批次 deterministic 抽樣，產出複核 packet。
//! 複核子代理逐項核對切片骨架與章節內容是否相符。
//! manifest、progress、index 經 schema 強型別契約讀取，Value 只保留在 packet 組裝。

use anyhow::{Context, Result};
use rand::SeedableRng;
use rand::rngs::StdRng;
use serde_json::{Value, json};

use crate::schema::{self, BatchRecord, BatchStatus, EntityRecord, IndexRecord, ThreadRecord};
use crate::{stages, verify};

/// 固定種子抽樣索引，結果依索引排序保證輸出穩定。
fn pick_indices(total: usize, count: usize, seed: u64) -> Vec<usize> {
    let amount = count.min(total);
    let mut rng = StdRng::seed_from_u64(seed);
    let mut picked = rand::seq::index::sample(&mut rng, total, amount).into_vec();
    picked.sort_unstable();
    picked
}

pub fn spotcheck(seed: u64, count: usize) -> Result<Value> {
    let progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    let done: Vec<&BatchRecord> = manifest
        .batches
        .iter()
        .filter(|batch| progress.l1_status(batch.id) == Some(BatchStatus::Verified))
        .collect();
    let mut picked: Vec<&BatchRecord> = pick_indices(done.len(), count, seed)
        .into_iter()
        .map(|index| done[index])
        .collect();
    picked.sort_by_key(|batch| batch.id);

    // 實體與伏筆各取首次出現紀錄，保留檔案順序。
    let mut first: Vec<IndexRecord> = Vec::new();
    for record in schema::rows_typed::<EntityRecord>(verify::ENTITY)? {
        if !first.iter().any(|existing| existing.id() == record.id) {
            first.push(IndexRecord::Entity(record));
        }
    }
    for record in schema::rows_typed::<ThreadRecord>(verify::THREAD)? {
        if !first.iter().any(|existing| existing.id() == record.id) {
            first.push(IndexRecord::Thread(record));
        }
    }

    let mut items: Vec<Value> = Vec::new();
    for batch in &picked {
        let id = batch.id;
        let start = batch.start;
        let end = batch.end;
        let slice = schema::read(&stages::slice_path(id as usize))?;
        let skeleton = slice
            .lines()
            .nth(1)
            .with_context(|| format!("Batch {id:03} 切片缺少骨架行"))?
            .to_string();
        let mut chapters: Vec<Value> = Vec::new();
        for chapter in start..=end {
            let content = schema::read(&format!("chapters/ch_{chapter:04}.txt"))?;
            let lines: Vec<&str> = content.lines().collect();
            let first_line: String = lines
                .get(1)
                .map(|line| line.chars().take(80).collect())
                .unwrap_or_default();
            chapters.push(json!({
                "chapter": chapter,
                "title": manifest
                    .chapters
                    .get((chapter - 1) as usize)
                    .map(|record| record.title.clone()),
                "first_line": first_line,
            }));
        }
        let new_records: Vec<&IndexRecord> = first
            .iter()
            .filter(|record| (start..=end).contains(&record.chapter()))
            .collect();
        let by_type = |record_type: &str| -> Vec<&IndexRecord> {
            new_records
                .iter()
                .filter(|record| record.record_type() == record_type)
                .copied()
                .collect()
        };
        items.push(json!({
            "batch": id,
            "start": start,
            "end": end,
            "skeleton": skeleton,
            "chapters": chapters,
            "new_entities": by_type("entity"),
            "new_foreshadowing": by_type("foreshadowing"),
        }));
    }

    let packet = json!({
        "seed": seed,
        "count": items.len(),
        "items": items,
        "brief": "你是語意複核子代理。逐批核對切片骨架是否與章節標題、首行摘要及新增實體與伏筆相符。骨架提到的事件、人物去向與因果若與章節內容不符，逐項回報批號、章號與不符之處。相符就回報相符，不要重寫切片，不要讀本批以外的正文。",
    });
    schema::write_document("staging/spotcheck_packet.json", &schema::dump(&packet))?;
    println!(
        "{} batches sampled with seed {seed} to staging/spotcheck_packet.json",
        packet["count"]
    );
    Ok(packet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_sampling_is_reproducible() {
        let first = pick_indices(130, 3, 42);
        let second = pick_indices(130, 3, 42);
        assert_eq!(first, second);
        assert_eq!(first.len(), 3);
        let mut sorted = first.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(first, sorted);
        assert!(first.iter().all(|index| *index < 130));
    }

    #[test]
    fn sampling_caps_at_total() {
        assert_eq!(pick_indices(2, 5, 0), vec![0, 1]);
        assert!(pick_indices(0, 3, 0).is_empty());
        assert!(pick_indices(10, 0, 0).is_empty());
    }
}
