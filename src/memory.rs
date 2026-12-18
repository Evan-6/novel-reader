//! 派發記憶包組裝。從 index 組裝現役實體與未解伏筆卡片，
//! 休眠者以本批原文關鍵字掃描自動喚醒，原文不寫進記憶包。

use anyhow::Result;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

use crate::config::StateConfig;
use crate::schema::{self, EntityRecord, ThreadRecord};
use crate::text::scannable;

pub const MEMORY_PACK: &str = "staging/memory_pack.md";

/// 依 id 分組並保留首次出現順序，對齊 Python dict 的插入順序。
fn group<T>(rows: &[T], id_of: impl Fn(&T) -> &str) -> Vec<(String, Vec<&T>)> {
    let mut order: Vec<(String, Vec<&T>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let id = id_of(row).to_string();
        match index.get(&id) {
            Some(&i) => order[i].1.push(row),
            None => {
                index.insert(id.clone(), order.len());
                order.push((id, vec![row]));
            }
        }
    }
    order
}

pub fn dormant_thread(cfg: &StateConfig, thread: &ThreadRecord, start: Option<usize>) -> bool {
    match start {
        Some(start) => start as i64 - thread.chapter as i64 > cfg.dormant_chapters as i64,
        None => false,
    }
}

/// 實體全部紀錄的名稱與別名，去重後只留可掃描者。
/// 只排除單字，泛稱靠源頭分流與碰撞忽略處理。
fn entity_names(rows: &[&EntityRecord]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for row in rows {
        let all = std::iter::once(&row.name).chain(row.aliases.iter());
        for name in all {
            if scannable(name) && !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    names
}

/// 以 aho-corasick 單趟掃描原文，命中任一名稱或別名的實體即喚醒。
/// 兩個以上實體共用的別名視為泛稱或繼承稱號，程式無法消歧，一律忽略。
/// 共用判定看全部實體，不只看休眠候選。
fn awakened_by_text(
    candidates: &HashSet<String>,
    entities: &HashMap<String, Vec<&EntityRecord>>,
    source_text: &str,
) -> HashSet<String> {
    let mut patterns: Vec<String> = Vec::new();
    let mut owners: Vec<Vec<String>> = Vec::new();
    let mut pattern_index: HashMap<String, usize> = HashMap::new();
    // 依實體 ID 排序組模式，結果可重現。
    let mut ordered: Vec<&String> = candidates.iter().collect();
    ordered.sort();
    for id in ordered {
        let Some(rows) = entities.get(id) else {
            continue;
        };
        for name in entity_names(rows) {
            match pattern_index.get(&name) {
                Some(&i) => owners[i].push(id.clone()),
                None => {
                    pattern_index.insert(name.clone(), patterns.len());
                    patterns.push(name);
                    owners.push(vec![id.clone()]);
                }
            }
        }
    }
    // 碰撞忽略：以全部實體判定共用別名。
    let mut name_owners: HashMap<String, HashSet<String>> = HashMap::new();
    for (id, rows) in entities {
        for name in entity_names(rows) {
            name_owners.entry(name).or_default().insert(id.clone());
        }
    }
    let kept: Vec<usize> = (0..patterns.len())
        .filter(|&i| name_owners.get(&patterns[i]).is_none_or(|o| o.len() < 2))
        .collect();
    let patterns: Vec<String> = kept.iter().map(|&i| patterns[i].clone()).collect();
    let owners: Vec<Vec<String>> = kept.iter().map(|&i| owners[i].clone()).collect();
    let mut awakened = HashSet::new();
    if patterns.is_empty() || source_text.is_empty() {
        return awakened;
    }
    let Ok(automaton) = aho_corasick::AhoCorasick::new(&patterns) else {
        return awakened;
    };
    for hit in automaton.find_overlapping_iter(source_text) {
        for id in &owners[hit.pattern().as_usize()] {
            awakened.insert(id.clone());
        }
    }
    awakened
}

/// 從 index 組裝派發記憶包，人物與伏筆狀態不靠 rolling state 維護。
///
/// 實體卡取 active_ids 每個實體的最新紀錄，伏筆卡只取未解與
/// 部分回收者。最新紀錄距離派發起始章超過
/// cfg.dormant_chapters 章的伏筆與實體視為休眠，不列清單。
/// 組裝前以本批原文掃描休眠實體名稱與別名，命中者自動喚醒，
/// 其綁定的休眠伏筆連帶喚醒，喚醒者優先序最高但仍受卡片上限約束。
/// 其餘休眠伏筆只留一行統計，靠 lookup 按需查詢。
/// 回傳統計 Value 供派發輸出組裝，非核心契約檔故保留通用型別。
pub fn memory_pack(
    cfg: &StateConfig,
    active_ids: &[String],
    entity_rows: &[EntityRecord],
    thread_rows: &[ThreadRecord],
    batch: Option<usize>,
    start_chapter: Option<usize>,
    source_text: &str,
) -> Result<Value> {
    let entity_groups = group(entity_rows, |r| &r.id);
    let thread_groups = group(thread_rows, |r| &r.id);
    let entities: HashMap<String, Vec<&EntityRecord>> = entity_groups.iter().cloned().collect();
    let threads: HashMap<String, Vec<&ThreadRecord>> = thread_groups.iter().cloned().collect();

    let open_threads: Vec<&ThreadRecord> = thread_groups
        .iter()
        .map(|(_, xs)| *xs.last().unwrap())
        .filter(|t| matches!(t.status.as_str(), "未解" | "部分回收"))
        .collect();
    let active_threads: Vec<&ThreadRecord> = open_threads
        .iter()
        .copied()
        .filter(|t| !dormant_thread(cfg, t, start_chapter))
        .collect();
    let dormant_threads: Vec<&ThreadRecord> = open_threads
        .iter()
        .copied()
        .filter(|t| dormant_thread(cfg, t, start_chapter))
        .collect();

    // 休眠實體包含綁定休眠伏筆者，以及最新紀錄久未更新且不在現役清單者。
    let dormant_bound: HashSet<String> = dormant_threads
        .iter()
        .flat_map(|t| t.related_entities.iter().cloned())
        .collect();
    let stale: HashSet<String> = entity_groups
        .iter()
        .filter(|(id, xs)| {
            !active_ids.contains(id)
                && start_chapter.is_some_and(|start| {
                    start as i64 - xs.last().unwrap().chapter as i64 > cfg.dormant_chapters as i64
                })
        })
        .map(|(id, _)| id.clone())
        .collect();
    let scan_candidates: HashSet<String> = dormant_bound.union(&stale).cloned().collect();
    let awakened_entities = awakened_by_text(&scan_candidates, &entities, source_text);
    let awakened_threads: Vec<&ThreadRecord> = dormant_threads
        .iter()
        .copied()
        .filter(|t| {
            t.related_entities
                .iter()
                .any(|e| awakened_entities.contains(e))
        })
        .collect();
    let awakened_thread_ids: HashSet<String> =
        awakened_threads.iter().map(|t| t.id.clone()).collect();

    let bound: HashSet<String> = active_threads
        .iter()
        .flat_map(|t| t.related_entities.iter().cloned())
        .collect();
    let mut candidates: Vec<String> = active_ids
        .iter()
        .filter(|e| entities.contains_key(*e))
        .cloned()
        .collect();
    // 喚醒者依 index 出現順序加入，排序同分時結果穩定可重現。
    for (id, _) in &entity_groups {
        if awakened_entities.contains(id) && !candidates.contains(id) {
            candidates.push(id.clone());
        }
    }
    let rank = |e: &String| {
        (
            awakened_entities.contains(e),
            bound.contains(e),
            entities[e].last().unwrap().chapter,
        )
    };
    candidates.sort_by_key(|a| std::cmp::Reverse(rank(a)));
    let selected: Vec<String> = candidates
        .iter()
        .take(cfg.memory_entity_limit)
        .cloned()
        .collect();
    let omitted_entities = candidates.len() - selected.len();

    let mut awakened_sorted = awakened_threads.clone();
    awakened_sorted.sort_by_key(|t| std::cmp::Reverse(t.chapter));
    let mut active_sorted = active_threads.clone();
    active_sorted.sort_by_key(|t| std::cmp::Reverse(t.chapter));
    let mut shown_threads: Vec<&ThreadRecord> = awakened_sorted;
    shown_threads.extend(active_sorted);
    let omitted_threads = shown_threads.len().saturating_sub(cfg.memory_thread_limit);
    shown_threads.truncate(cfg.memory_thread_limit);
    let shown_awakened = shown_threads
        .iter()
        .filter(|t| awakened_thread_ids.contains(&t.id))
        .count();
    let remaining_dormant = dormant_threads.len() - shown_awakened;

    let mut lines: Vec<String> = vec![
        match batch {
            Some(batch) if batch > 0 => format!("# 派發記憶包 Batch {batch:03}"),
            _ => "# 派發記憶包".to_string(),
        },
        "由 index 自動組裝。人物與伏筆狀態以本檔卡片為準，rolling state 只看局勢總覽與未解線索。"
            .to_string(),
        String::new(),
        "## 現役實體".to_string(),
    ];
    for id in &selected {
        let xs = &entities[id];
        let last = xs.last().unwrap();
        let mut aliases: Vec<String> = Vec::new();
        for row in xs {
            for alias in &row.aliases {
                if *alias != last.name && !aliases.contains(alias) {
                    aliases.push(alias.clone());
                }
            }
        }
        let alias = if aliases.is_empty() {
            String::new()
        } else {
            format!("，別名 {}", aliases.join("、"))
        };
        lines.push(format!(
            "- {id} {}（{}，{}{alias}）首見 Ch. {}，最新 Ch. {}：{}",
            last.name, last.category, last.status, xs[0].chapter, last.chapter, last.note,
        ));
    }
    lines.push(String::new());
    lines.push("## 未解伏筆".to_string());
    for thread in &shown_threads {
        let xs = &threads[&thread.id];
        let related: Vec<String> = thread
            .related_entities
            .iter()
            .map(|e| match entities.get(e) {
                Some(rows) => format!("{e} {}", rows.last().unwrap().name),
                None => e.clone(),
            })
            .collect();
        lines.push(format!(
            "- {} {} [{}] 埋設 Ch. {}，最新 Ch. {}，關聯 {}：{}",
            thread.id,
            thread.title,
            thread.status,
            xs[0].chapter,
            thread.chapter,
            related.join("、"),
            thread.note,
        ));
    }
    if !dormant_threads.is_empty() {
        lines.push(String::new());
        lines.push(format!(
            "休眠伏筆 {remaining_dormant} 條未列入，本批命中已自動喚醒 {shown_awakened} 條，其餘用 novel-reader lookup entity 名稱 查。"
        ));
    }
    if omitted_entities > 0 || omitted_threads > 0 {
        lines.push(String::new());
        lines.push(format!(
            "省略實體 {omitted_entities} 個、伏筆 {omitted_threads} 條。需要時用 novel-reader lookup entity 名稱 查詢，不要整份 grep index。"
        ));
    }
    schema::write_document(MEMORY_PACK, &(lines.join("\n") + "\n"))?;
    Ok(json!({
        "path": MEMORY_PACK,
        "entities": selected.len(),
        "threads": shown_threads.len(),
        "omitted_entities": omitted_entities,
        "omitted_threads": omitted_threads,
        "dormant_threads": remaining_dormant,
        "awakened_threads": shown_awakened,
        "awakened_entities": selected.iter().filter(|e| awakened_entities.contains(*e)).count(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    // memory_pack 以相對路徑寫檔，測試切換工作目錄時以鎖避免並行衝突。
    static CWD_LOCK: Mutex<()> = Mutex::new(());

    fn entity(id: &str, name: &str, aliases: &[&str], chapter: u64) -> EntityRecord {
        EntityRecord {
            record_type: "entity".to_string(),
            id: id.to_string(),
            name: name.to_string(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
            category: "人物".to_string(),
            status: "active".to_string(),
            chapter,
            note: format!("{name}的狀態"),
            valid_from: None,
            valid_to: None,
            extra: BTreeMap::new(),
        }
    }

    fn thread(id: &str, chapter: u64, related: &[&str]) -> ThreadRecord {
        ThreadRecord {
            record_type: "thread".to_string(),
            id: id.to_string(),
            title: format!("{id}線索"),
            status: "未解".to_string(),
            chapter,
            related_entities: related.iter().map(|e| e.to_string()).collect(),
            note: "尚未回收".to_string(),
            valid_from: None,
            valid_to: None,
            extra: BTreeMap::new(),
        }
    }

    #[test]
    fn dormant_boundary() {
        let old = thread("F001", 100, &["E001"]);
        assert!(!dormant_thread(
            &crate::config::ResolvedConfig::default().state,
            &old,
            None
        ));
        assert!(!dormant_thread(
            &crate::config::ResolvedConfig::default().state,
            &old,
            Some(400)
        ));
        assert!(dormant_thread(
            &crate::config::ResolvedConfig::default().state,
            &old,
            Some(401)
        ));
        assert!(!dormant_thread(
            &crate::config::ResolvedConfig::default().state,
            &old,
            Some(50)
        ));
    }

    #[test]
    fn memory_pack_awakens_dormant_but_not_generic_alias() {
        let _guard = CWD_LOCK.lock().unwrap();
        let original = std::env::current_dir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_current_dir(dir.path()).unwrap();

        let entities = vec![
            entity("E001", "陳長生", &["長生"], 1),
            entity("E002", "王小明", &["師傅"], 1),
            entity("E003", "李青雲", &["師傅"], 490),
        ];
        let threads = vec![thread("F001", 1, &["E001"]), thread("F002", 1, &["E002"])];
        let active = vec!["E003".to_string()];

        // 原文命中休眠實體本名，實體與綁定伏筆一併喚醒。
        let hit = memory_pack(
            &crate::config::ResolvedConfig::default().state,
            &active,
            &entities,
            &threads,
            Some(30),
            Some(500),
            "陳長生歸來，眾人震動。",
        )
        .unwrap();
        let pack = std::fs::read_to_string(MEMORY_PACK).unwrap();

        // 原文只命中共用別名，碰撞忽略，不喚醒休眠實體與伏筆。
        let generic = memory_pack(
            &crate::config::ResolvedConfig::default().state,
            &active,
            &entities,
            &threads,
            Some(30),
            Some(500),
            "師傅來了。",
        )
        .unwrap();
        let generic_pack = std::fs::read_to_string(MEMORY_PACK).unwrap();

        std::env::set_current_dir(original).unwrap();

        assert_eq!(hit["awakened_entities"], 1);
        assert_eq!(hit["awakened_threads"], 1);
        assert_eq!(hit["dormant_threads"], 1);
        assert!(pack.starts_with("# 派發記憶包 Batch 030\n"));
        assert!(pack.contains("E001 陳長生"));
        assert!(pack.contains("F001"));
        assert!(!pack.contains("F002"));
        assert!(pack.contains("novel-reader lookup entity 名稱"));

        assert_eq!(generic["awakened_entities"], 0);
        assert_eq!(generic["awakened_threads"], 0);
        assert_eq!(generic["dormant_threads"], 2);
        assert!(!generic_pack.contains("王小明"));
    }
}
