//! L1 批次驗證與發布，含實體提及交叉檢查與本批退場與去向，見 SPEC 5.4 與 5.5。

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use crate::config::{CheckThresholds, ResolvedConfig, StateConfig};
use crate::schema::{
    self, Appearance, BatchRecord, BatchStatus, EntityRecord, IndexRecord, Manifest, Progress,
    QuoteRecord, ThreadRecord,
};
use crate::text;

pub const ENTITY: &str = "index/entities.jsonl";
pub const THREAD: &str = "index/foreshadowing.jsonl";
pub const QUOTES: &str = "index/quotes.jsonl";

const STATUSES: [&str; 4] = ["未解", "部分回收", "已解", "確認誤導"];
/// 切片固定七欄，順序固定。本批退場與去向另列一節。
pub const FIELDS: [&str; 7] = [
    "表層劇情骨架",
    "篇章斷點訊號",
    "母題變異（Delta）",
    "鏡像與立場碰撞",
    "網文手藝與長線回扣",
    "關鍵原文引證",
    "疑點與反證",
];
const EXIT_FIELD: &str = "本批退場與去向";
/// 孤立片段同退場節，屬固定七欄外的附加節，至多一節。
const UNLINKED_FIELD: &str = "孤立片段";

fn quote_re() -> Regex {
    Regex::new(
        r"^  - 「(.+)」（Ch\. (\d+)｜說話者：([^｜\n]+)｜語境：(正常|反諷|轉述)｜用途：([^｜\n]+)）$",
    )
    .expect("引文正則固定")
}

fn field_re() -> Regex {
    Regex::new(r"(?m)^- \*\*(.+?)\*\*：").expect("欄位正則固定")
}

fn str_field<'a>(x: &'a Value, key: &str) -> &'a str {
    x.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn int_field(x: &Value, key: &str) -> Option<i64> {
    x.get(key).and_then(Value::as_i64)
}

/// index 兩檔以強型別讀入並合併為 hist，實體在前伏筆在後，順序同舊版。
pub(crate) fn load_hist() -> Result<Vec<IndexRecord>> {
    let mut hist: Vec<IndexRecord> = schema::rows_typed::<EntityRecord>(ENTITY)?
        .into_iter()
        .map(IndexRecord::Entity)
        .collect();
    hist.extend(
        schema::rows_typed::<ThreadRecord>(THREAD)?
            .into_iter()
            .map(IndexRecord::Thread),
    );
    Ok(hist)
}

/// 定點修復的驗證脈絡：index 已含本批與下游批次的紀錄，
/// 只保留本批起始章之前的歷史，重現首次發布時的對照基準。
/// 否則 delta 對照最新紀錄會誤報狀態時間倒序，提及交叉檢查
/// 也會拿尚未登場的實體掃本批原文。
fn hist_before(hist: Vec<IndexRecord>, start: i64) -> Vec<IndexRecord> {
    hist.into_iter()
        .filter(|x| (x.chapter() as i64) < start)
        .collect()
}

fn last_of(hist: &[IndexRecord]) -> BTreeMap<String, IndexRecord> {
    hist.iter()
        .map(|x| (x.id().to_string(), x.clone()))
        .collect()
}

/// delta schema 檢查，對照 Python 版 schema。回傳 hist 加 delta 的最新紀錄表。
/// delta 為 staging 候選檔，精確欄位檢查保留 Value，檢查通過後轉 IndexRecord。
pub fn delta_schema(
    delta: &[Value],
    batch: &BatchRecord,
    history: &[IndexRecord],
) -> Result<BTreeMap<String, IndexRecord>> {
    let start = batch.start as i64;
    let end = batch.end as i64;
    let mut last: BTreeMap<String, IndexRecord> = BTreeMap::new();
    let mut first_seen: BTreeMap<String, i64> = BTreeMap::new();
    for x in history {
        let id = x.id().to_string();
        first_seen.entry(id.clone()).or_insert(x.chapter() as i64);
        last.insert(id, x.clone());
    }
    for x in delta {
        schema::check(x.is_object(), "JSONL 必須為物件")?;
        let entity = str_field(x, "record_type") == "entity";
        let (kind, prefix, fields, states): (&str, &str, &[&str], &[&str]) = if entity {
            (
                "entity",
                "E",
                &["name", "aliases", "category"],
                &["active", "inactive", "dead"],
            )
        } else {
            (
                "foreshadowing",
                "F",
                &["title", "related_entities"],
                &STATUSES,
            )
        };
        let arr = if entity {
            "aliases"
        } else {
            "related_entities"
        };
        let mut expected: BTreeSet<&str> = ["record_type", "id", "status", "chapter", "note"]
            .into_iter()
            .collect();
        expected.extend(fields.iter().copied());
        let actual: BTreeSet<&str> = x
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let id_disp = x.get("id").and_then(Value::as_str).unwrap_or("?");
        let actual_core: BTreeSet<&str> = actual
            .iter()
            .copied()
            .filter(|k| !matches!(*k, "valid_from" | "valid_to"))
            .collect();
        schema::check(
            actual_core == expected && str_field(x, "record_type") == kind,
            format!(
                "{id_disp} Schema 欄位不符，期望欄位為 record_type id status chapter note {}",
                fields.join(" ")
            ),
        )?;
        let strings_ok = x.as_object().is_some_and(|o| {
            o.iter()
                .filter(|(k, _)| k.as_str() != "chapter" && k.as_str() != arr)
                .all(|(_, v)| {
                    v.as_str()
                        .is_some_and(|s| !s.trim().is_empty() && !s.contains('\n'))
                })
        });
        schema::check(strings_ok, "字串欄位無效")?;
        let id = str_field(x, "id").to_string();
        let id_re = Regex::new(&format!(r"^{prefix}[0-9]{{3,}}$")).expect("ID 正則固定");
        schema::check(
            id_re.is_match(&id)
                && states.contains(&str_field(x, "status"))
                && str_field(x, "note").chars().count() <= 40,
            format!(
                "{id} ID、狀態或短述錯誤，狀態須為 {} 且 note 限 40 字",
                states.join("、")
            ),
        )?;
        let chapter = int_field(x, "chapter");
        schema::check(
            chapter.is_some_and(|c| start <= c && c <= end),
            format!(
                "{id} 索引章號 {} 超出本批 Ch. {start} - {end}",
                x.get("chapter").map(Value::to_string).unwrap_or_default()
            ),
        )?;
        let chapter = chapter.unwrap_or_default();
        let arr_ok = x.get(arr).and_then(Value::as_array).is_some_and(|a| {
            a.iter()
                .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
        });
        schema::check(arr_ok, "陣列不符")?;
        let prev = last.get(&id);
        let prev_chapter = prev.map(|r| r.chapter() as i64).unwrap_or(chapter);
        schema::check(
            prev_chapter <= chapter,
            format!("{id} 狀態時間倒序，前筆 Ch. {prev_chapter} 本筆 Ch. {chapter}"),
        )?;
        if entity {
            let category = str_field(x, "category");
            let prev_category = match prev {
                Some(IndexRecord::Entity(r)) => r.category.as_str(),
                Some(_) => "",
                None => category,
            };
            schema::check(
                ["character", "org", "item"].contains(&category) && category == prev_category,
                format!(
                    "{id} 類別不符，期望 {prev_category} 實際 {category}，請改回索引類別並還原 name 與 aliases，或先跑 --fix 自動修正"
                ),
            )?;
        }
        first_seen.entry(id.clone()).or_insert(chapter);
        last.insert(id, IndexRecord::from_value(x)?);
    }
    for x in delta {
        let Some(related) = x.get("related_entities").and_then(Value::as_array) else {
            continue;
        };
        for e in related {
            let e = e.as_str().unwrap_or_default();
            let first = first_seen.get(e).copied();
            schema::check(
                last.contains_key(e)
                    && e.starts_with('E')
                    && first.is_some_and(|f| f <= int_field(x, "chapter").unwrap_or_default()),
                format!(
                    "{} 關聯實體 {e} 不存在或首次出現 Ch. {} 晚於伏筆 Ch. {}，請提前該實體首次紀錄或延後伏筆章號",
                    str_field(x, "id"),
                    first
                        .map(|f| f.to_string())
                        .unwrap_or_else(|| "None".into()),
                    int_field(x, "chapter").unwrap_or_default()
                ),
            )?;
        }
    }
    Ok(last)
}

/// rolling state 格式與 ID 檢查，對照 Python 版 state_ids。回傳 state 內全部 ID。
pub fn state_ids(
    cfg: &StateConfig,
    s: &str,
    last: &BTreeMap<String, IndexRecord>,
) -> Result<BTreeSet<String>> {
    let names = ["Meta", "Recap", "Motifs", "Active", "Threads"];
    let letters = ['B', 'R', 'M', 'E', 'F'];
    let line_re =
        Regex::new(r"^- ([BRMEF][0-9]{3,}) (?:\[(未解|部分回收|已解|確認誤導)\] )?(.{1,40})$")
            .expect("狀態正則固定");
    schema::check(
        s.len() <= cfg.state_hard_bytes,
        format!("狀態超過硬限 {} bytes", cfg.state_hard_bytes),
    )?;
    let mut section: Option<&str> = None;
    let mut seen: Vec<&str> = Vec::new();
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for line in s.lines() {
        if line.is_empty() {
            continue;
        }
        if let Some(title) = line.strip_prefix("# ") {
            section = Some(title);
            seen.push(title);
            continue;
        }
        let caps = line_re.captures(line);
        let ok = caps.as_ref().is_some_and(|c| {
            let key = &c[1];
            section.is_some_and(|sec| {
                names
                    .iter()
                    .position(|n| *n == sec)
                    .is_some_and(|idx| key.starts_with(letters[idx]))
            }) && !ids.contains(key)
                && !c[3].trim().is_empty()
        });
        schema::check(ok, "狀態格式或長度錯誤")?;
        let caps = caps.expect("已檢查通過");
        let key = caps[1].to_string();
        ids.insert(key.clone());
        if key.starts_with('E') || key.starts_with('F') {
            schema::check(last.contains_key(&key), "狀態 ID 缺索引")?;
            if key.starts_with('F') {
                let written = caps.get(2).map(|m| m.as_str());
                let latest = last[&key].status();
                schema::check(
                    written == Some(latest),
                    format!(
                        "{key} 伏筆狀態不符，狀態檔寫 [{}] 索引最新為 [{latest}]，請在 index_delta 補狀態更新或先跑 --fix",
                        written.unwrap_or("None")
                    ),
                )?;
            }
        }
    }
    schema::check(seen == names, "狀態標題不符")?;
    Ok(ids)
}

/// 名稱提及次數。長名優先且不重疊計數，對照 Python 版 mentions。
fn mentions(text: &str, names: &BTreeSet<String>) -> usize {
    let mut sorted: Vec<&String> = names.iter().filter(|n| !n.is_empty()).collect();
    sorted.sort_by(|a, b| {
        b.chars()
            .count()
            .cmp(&a.chars().count())
            .then_with(|| a.cmp(b))
    });
    if sorted.is_empty() {
        return 0;
    }
    let pattern = sorted
        .iter()
        .map(|n| regex::escape(n))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&pattern)
        .map(|re| re.find_iter(text).count())
        .unwrap_or_default()
}

/// rolling state 歸檔精簡，對照 Python 版 archive。
/// Rust 版 archive 名稱留給發布交易，stages finish 的精簡需求改用本函數。
pub fn archive_state(
    cfg: &StateConfig,
    s: &str,
    last: &BTreeMap<String, IndexRecord>,
    appearances: &BTreeMap<String, Appearance>,
    manifest: &Manifest,
    batch: usize,
    after_arc: bool,
) -> Result<String> {
    if !after_arc && s.len() <= cfg.state_target_bytes {
        return Ok(s.to_string());
    }
    let secondary: HashSet<&str> = match appearances.get("secondary") {
        Some(Appearance::Secondary(list)) => list.iter().map(String::as_str).collect(),
        _ => HashSet::new(),
    };
    let mut remove: HashSet<String> = HashSet::new();
    for (key, x) in last {
        let status = x.status();
        let chapter = x.chapter() as i64;
        if key.starts_with('F') && status == "已解" {
            let old_enough = after_arc
                || (batch > 2
                    && manifest
                        .batches
                        .get(batch - 3)
                        .is_some_and(|b| chapter <= b.end as i64));
            if old_enough {
                remove.insert(key.clone());
            }
        }
        if key.starts_with('E') {
            let seen_at = match appearances.get(key.as_str()) {
                Some(Appearance::Batch(n)) => *n,
                _ => batch as i64,
            };
            if (after_arc && status != "active")
                || (!after_arc && batch as i64 - seen_at >= 3 && secondary.contains(key.as_str()))
            {
                remove.insert(key.clone());
            }
        }
    }
    let kept: String = s
        .split_inclusive('\n')
        .filter(|line| {
            !(line.starts_with("- ")
                && line
                    .split_whitespace()
                    .nth(1)
                    .is_some_and(|id| remove.contains(id)))
        })
        .collect();
    schema::check(
        after_arc || kept.len() <= cfg.state_target_bytes,
        format!(
            "歸檔後仍超過 state 目標上限 {} bytes，請精簡候選狀態",
            cfg.state_target_bytes
        ),
    )?;
    Ok(kept)
}

/// 判斷一行是否為欄位列或標題列，用於界定引文區塊與退場節範圍。
fn is_section_boundary(line: &str) -> bool {
    field_re().is_match(line) || line.starts_with("# ")
}

/// 回傳引文區塊中格式不符的行號，行號以報告檔第一行為 1。
pub fn quote_format_errors(report: &str) -> Vec<usize> {
    let re = quote_re();
    let mut errors = Vec::new();
    let mut in_quotes = false;
    for (n, line) in report.lines().enumerate() {
        let n = n + 1;
        if line.starts_with("- **關鍵原文引證**：") {
            in_quotes = true;
            continue;
        }
        if in_quotes && is_section_boundary(line) {
            break;
        }
        if in_quotes && !line.trim().is_empty() && !re.is_match(line) {
            errors.push(n);
        }
    }
    errors
}

/// 新實體 ID 與既有實體同名時警告，避免同一事物被拆成兩個 ID。
pub fn same_name_warnings(hist: &[IndexRecord], delta: &[Value]) -> Vec<String> {
    let mut known: HashMap<String, BTreeSet<String>> = HashMap::new();
    for x in hist {
        if let IndexRecord::Entity(r) = x {
            known
                .entry(text::clean(&r.name))
                .or_default()
                .insert(r.id.clone());
        }
    }
    let hist_ids: HashSet<&str> = hist.iter().map(|x| x.id()).collect();
    let mut warnings: Vec<String> = Vec::new();
    for x in delta {
        let id = str_field(x, "id");
        if str_field(x, "record_type") != "entity" || hist_ids.contains(id) {
            continue;
        }
        let name = text::clean(str_field(x, "name"));
        let others: Vec<String> = known
            .get(&name)
            .map(|set| set.iter().filter(|o| o.as_str() != id).cloned().collect())
            .unwrap_or_default();
        if !others.is_empty() && !warnings.iter().any(|w| w == id) {
            warnings.push(id.to_string());
            println!(
                "WARNING {id} 同名新實體 {} 已有 {}",
                str_field(x, "name"),
                others.join(" ")
            );
        }
        known.entry(name).or_default().insert(id.to_string());
    }
    warnings
}

/// delta 欄位正規化：欄位順序、型別、同義詞、aliases 去重排序、
/// note 截斷與字形全由程式修。回傳修正說明。
pub fn normalize_delta(short_field_max: usize, delta: &mut [Value]) -> Vec<String> {
    let mut fixes: Vec<String> = Vec::new();
    let id_re = Regex::new(r"^([EF])\s*0*(\d+)$").expect("ID 正則固定");
    let entity_id_re = Regex::new(r"^E\s*0*(\d+)$").expect("ID 正則固定");
    let digits_re = Regex::new(r"(\d+)").expect("章號正則固定");
    for x in delta.iter_mut() {
        let Some(obj) = x.as_object_mut() else {
            continue;
        };
        // 字形先行，後續比對與去重以正體為準。
        for value in obj.values_mut() {
            normalize_delta_value(value);
        }
        let kind_raw = obj
            .get("record_type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let entity = matches!(kind_raw.as_str(), "entity" | "實體" | "人物" | "角色");
        obj.insert(
            "record_type".to_string(),
            json!(if entity { "entity" } else { "foreshadowing" }),
        );
        if let Some(id) = obj.get("id").and_then(Value::as_str).map(str::to_string)
            && let Some(caps) = id_re.captures(id.trim().to_uppercase().as_str())
        {
            obj.insert(
                "id".to_string(),
                json!(format!(
                    "{}{:03}",
                    &caps[1],
                    caps[2].parse::<usize>().unwrap_or_default()
                )),
            );
        }
        // chapter 型別修復：字串、浮點與 Ch. 前綴都轉整數。
        if let Some(chapter) = obj.get("chapter").cloned() {
            let parsed = match &chapter {
                Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
                Value::String(s) => digits_re.captures(s).and_then(|c| c[1].parse::<i64>().ok()),
                _ => None,
            };
            if let Some(n) = parsed {
                if chapter != json!(n) {
                    fixes.push("delta chapter 型別已轉整數".to_string());
                }
                obj.insert("chapter".to_string(), json!(n));
            }
        }
        for key in ["valid_from", "valid_to"] {
            if let Some(Value::String(s)) = obj.get(key).cloned()
                && let Ok(n) = s.trim().parse::<i64>()
            {
                obj.insert(key.to_string(), json!(n));
            }
        }
        // 狀態與類別同義詞。
        if let Some(status) = obj
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_string)
        {
            let mapped = match status.trim() {
                "活躍" | "現役" | "存活" => "active",
                "退場" | "離場" | "失蹤" => "inactive",
                "死亡" | "陣亡" | "身亡" => "dead",
                "未解" | "未回收" | "待解" => "未解",
                "部分回收" | "部分揭曉" => "部分回收",
                "已解" | "已回收" | "揭曉" => "已解",
                "確認誤導" | "誤導" => "確認誤導",
                other => other,
            };
            obj.insert("status".to_string(), json!(mapped));
        }
        if let Some(category) = obj
            .get("category")
            .and_then(Value::as_str)
            .map(str::to_string)
        {
            let mapped = match category.trim() {
                "人物" | "角色" | "person" => "character",
                "組織" | "勢力" | "門派" | "organization" => "org",
                "物品" | "道具" | "法寶" | "object" => "item",
                other => other,
            };
            obj.insert("category".to_string(), json!(mapped));
        }
        // aliases 與 related_entities：字串轉陣列、去重、排序、去空。
        for key in ["aliases", "related_entities"] {
            let Some(value) = obj.get(key).cloned() else {
                continue;
            };
            let mut items: Vec<String> = match &value {
                Value::Array(list) => list
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .collect(),
                Value::String(s) => s
                    .split(['、', ',', '，', '/', ';', '；'])
                    .map(|part| part.trim().to_string())
                    .collect(),
                _ => Vec::new(),
            };
            items.retain(|s| !s.is_empty());
            if key == "related_entities" {
                for item in &mut items {
                    if let Some(caps) = entity_id_re.captures(item.to_uppercase().as_str()) {
                        *item = format!("E{:03}", caps[1].parse::<usize>().unwrap_or_default());
                    }
                }
            }
            if key == "aliases"
                && let Some(name) = obj.get("name").and_then(Value::as_str)
            {
                items.retain(|s| s != name);
            }
            let before = items.clone();
            items.sort();
            items.dedup();
            if items != before {
                fixes.push(format!("delta {key} 已去重排序"));
            }
            obj.insert(key.to_string(), json!(items));
        }
        // note 超長截斷並提示，子代理不必猜上限。
        if let Some(note) = obj.get("note").and_then(Value::as_str).map(str::to_string)
            && note.chars().count() > short_field_max
        {
            let id = obj.get("id").and_then(Value::as_str).unwrap_or("?");
            fixes.push(format!("{id} note 超 40 字，已截斷，請精簡原意"));
            obj.insert(
                "note".to_string(),
                json!(note.chars().take(short_field_max).collect::<String>()),
            );
        }
        // 欄位順序重建為契約順序，未知欄位保留在尾端供驗證指出。
        let order = [
            "record_type",
            "id",
            "name",
            "title",
            "aliases",
            "category",
            "related_entities",
            "status",
            "chapter",
            "note",
            "valid_from",
            "valid_to",
        ];
        let mut rebuilt = serde_json::Map::new();
        for key in order {
            if let Some(value) = obj.remove(key) {
                rebuilt.insert(key.to_string(), value);
            }
        }
        for (key, value) in obj.iter() {
            rebuilt.insert(key.clone(), value.clone());
        }
        *obj = rebuilt;
    }
    // 依章號升序，同章依 ID。穩定排序保留同 ID 分章追加順序。
    let before: Vec<String> = delta.iter().map(Value::to_string).collect();
    delta.sort_by(|a, b| {
        int_field(a, "chapter")
            .cmp(&int_field(b, "chapter"))
            .then_with(|| str_field(a, "id").cmp(str_field(b, "id")))
    });
    if delta.iter().map(Value::to_string).collect::<Vec<_>>() != before {
        fixes.push("delta 已依章號與 ID 排序".to_string());
    }
    fixes.sort();
    fixes.dedup();
    fixes
}

fn normalize_delta_value(value: &mut Value) {
    match value {
        Value::String(s) => *s = text::normalize(s),
        Value::Array(items) => items.iter_mut().for_each(normalize_delta_value),
        Value::Object(map) => map.values_mut().for_each(normalize_delta_value),
        _ => {}
    }
}

/// 修正條目組裝後 delta 的語意不一致，回傳修正說明清單。
pub fn fix_staging(cfg: &ResolvedConfig, batch: usize, repair: bool) -> Result<Vec<String>> {
    let manifest = schema::load_manifest()?;
    let b = manifest.batches.get(batch.wrapping_sub(1));
    let start = b.map(|b| b.start as i64).unwrap_or_default();
    let end = b.map(|b| b.end as i64).unwrap_or_default();
    let slice_path = format!("staging/L1_batch_{batch:03}.md");
    let mut fixes: Vec<String> = Vec::new();
    // delta 是候選檔且修正涉及任意欄位，保留 Value，hist 改強型別。
    let mut delta = schema::rows("staging/index_delta.jsonl")?;
    fixes.extend(normalize_delta(cfg.l1.short_field_max, &mut delta));
    let hist = load_hist()?;
    // 修復時同 verify_inner，只對照本批之前的 index 歷史，
    // 避免把下游已推進的狀態誤同步回本批 delta。
    let hist = if repair {
        hist_before(hist, start)
    } else {
        hist
    };
    let hist_last = last_of(&hist);
    // 既有實體類別漂移時還原類別、名稱與別名。
    for x in &mut delta {
        let id = str_field(x, "id").to_string();
        let Some(prev) = hist_last.get(&id) else {
            continue;
        };
        let prev_category = match prev {
            IndexRecord::Entity(r) => r.category.as_str(),
            IndexRecord::Thread(_) => "",
        };
        if str_field(x, "record_type") == "entity" && str_field(x, "category") != prev_category {
            fixes.push(format!(
                "{id} 類別 {} 改回 {}，name 與 aliases 還原為索引值",
                str_field(x, "category"),
                prev_category
            ));
            match prev {
                IndexRecord::Entity(r) => {
                    x["category"] = json!(r.category);
                    x["name"] = json!(r.name);
                    x["aliases"] = json!(r.aliases);
                }
                IndexRecord::Thread(_) => {
                    x["category"] = Value::Null;
                    x["name"] = Value::Null;
                    x["aliases"] = Value::Null;
                }
            }
        }
    }
    // 關聯實體首次出現晚於伏筆章號時，提前其首次紀錄。
    let mut first_idx: HashMap<String, usize> = HashMap::new();
    for (idx, x) in delta.iter().enumerate() {
        let id = str_field(x, "id");
        if str_field(x, "record_type") == "entity" && !hist_last.contains_key(id) {
            first_idx.entry(id.to_string()).or_insert(idx);
        }
    }
    let related: Vec<(String, i64, Vec<String>)> = delta
        .iter()
        .map(|x| {
            (
                str_field(x, "id").to_string(),
                int_field(x, "chapter").unwrap_or_default(),
                x.get("related_entities")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
            )
        })
        .collect();
    for (fid, fchapter, entities) in &related {
        for e in entities {
            let Some(&idx) = first_idx.get(e) else {
                continue;
            };
            let rec_chapter = int_field(&delta[idx], "chapter").unwrap_or_default();
            if rec_chapter > *fchapter && start <= *fchapter && *fchapter <= end {
                fixes.push(format!(
                    "{e} 首次紀錄章號 {rec_chapter} 提前至伏筆 {fid} 的 Ch. {fchapter}"
                ));
                delta[idx]["chapter"] = json!(fchapter);
            }
        }
    }
    // exits 死亡與永久退場自動同步 delta，缺紀錄補入，章號不一致對齊。
    // 已知 ID 含切片退場節點名的 ID，缺卡者由同步依點名建卡，
    // 非永久退場的未知 ID 仍由後續 verify 報錯。
    if Path::new(&slice_path).exists() {
        let report = schema::read(&slice_path)?;
        let mut known: HashSet<String> = hist
            .iter()
            .filter(|x| x.is_entity())
            .map(|x| x.id().to_string())
            .collect();
        known.extend(delta.iter().map(|x| str_field(x, "id").to_string()));
        known.extend(
            Regex::new(r"E[0-9]{3,}")
                .expect("實體 ID 正則固定")
                .find_iter(&report)
                .map(|m| m.as_str().to_string()),
        );
        let exits = parse_exit_section(&report, &known, start, end)?;
        fixes.extend(sync_exit_delta(&exits, &mut delta, &hist)?);
    }
    // 狀態檔伏筆狀態未同步到 delta 時自動補紀錄。
    let mut last = hist_last.clone();
    for x in &delta {
        // 候選紀錄可能尚未通過 schema，轉型失敗者略過，delta_ids 仍會擋下自動補紀錄。
        if let Ok(record) = IndexRecord::from_value(x) {
            last.insert(record.id().to_string(), record);
        }
    }
    let delta_ids: HashSet<String> = delta
        .iter()
        .map(|x| str_field(x, "id").to_string())
        .collect();
    let s = schema::read("staging/rolling_state.next.md")?;
    let state_re =
        Regex::new(r"(?m)^- (F[0-9]{3,}) \[(未解|部分回收|已解|確認誤導)\]").expect("狀態正則固定");
    for caps in state_re.captures_iter(&s) {
        let fid = &caps[1];
        let status = &caps[2];
        let Some(prev) = last.get(fid) else {
            continue;
        };
        if prev.status() != status && !delta_ids.contains(fid) {
            let (title, related) = match prev {
                IndexRecord::Thread(r) => (json!(r.title), json!(r.related_entities)),
                IndexRecord::Entity(_) => (Value::Null, Value::Null),
            };
            delta.push(json!({
                "record_type": "foreshadowing",
                "id": fid,
                "title": title,
                "status": status,
                "chapter": end,
                "related_entities": related,
                "note": format!("自動同步狀態至{status}"),
            }));
            fixes.push(format!("{fid} 狀態 [{status}] 已自動補入 index_delta"));
        }
    }
    // delta 正規化結果一律原地寫回，欄位順序與字形保證一致。
    if Path::new("staging/index_delta.jsonl").exists() || !delta.is_empty() {
        schema::write_document("staging/index_delta.jsonl", &schema::lines(&delta))?;
    }
    fixes.sort();
    fixes.dedup();
    for f in &fixes {
        println!("FIX {f}");
    }
    Ok(fixes)
}

/// 退場節單筆紀錄。kind 為死亡、退場、去向決定、重傷其一。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitEntry {
    pub id: String,
    pub name: String,
    pub chapter: i64,
    pub kind: String,
    pub permanent: bool,
    pub stage_leaving: bool,
    pub line: usize,
}

/// 解析本批退場與去向一節。known 為 index 與 delta 已知的實體 ID 集合。
/// 無退場時該節寫無，回傳空清單。格式或 ID 錯誤直接回傳錯誤並附行號。
pub fn parse_exit_section(
    report: &str,
    known: &HashSet<String>,
    start: i64,
    end: i64,
) -> Result<Vec<ExitEntry>> {
    let lines: Vec<&str> = report.lines().collect();
    let mut header: Option<(usize, String)> = None;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix(&format!("- **{EXIT_FIELD}**"))
            .map(|r| {
                r.strip_prefix('：')
                    .or_else(|| r.strip_prefix(':'))
                    .unwrap_or(r)
            })
        {
            header = Some((idx, rest.trim().to_string()));
            break;
        }
        if trimmed.starts_with('#') && trimmed.trim_start_matches('#').trim() == EXIT_FIELD {
            header = Some((idx, String::new()));
            break;
        }
    }
    let Some((header_idx, inline)) = header else {
        bail!("切片缺「{EXIT_FIELD}」一節，無退場也須明寫無");
    };
    let mut raw: Vec<(usize, String)> = Vec::new();
    if !inline.is_empty() {
        raw.push((header_idx + 1, inline));
    }
    for (idx, line) in lines.iter().enumerate().skip(header_idx + 1) {
        if is_section_boundary(line) {
            break;
        }
        if !line.trim().is_empty() {
            raw.push((idx + 1, line.trim().to_string()));
        }
    }
    schema::check(
        !raw.is_empty(),
        format!("「{EXIT_FIELD}」缺內容，無退場明寫無"),
    )?;
    let id_re = Regex::new(r"E[0-9]{3,}").expect("實體 ID 正則固定");
    let chapter_res = [
        Regex::new(r"Ch\.\s*([0-9]+)").expect("章號正則固定"),
        Regex::new(r"第\s*([0-9]+)\s*章").expect("章號正則固定"),
        Regex::new(r"([0-9]+)\s*章").expect("章號正則固定"),
    ];
    let mut entries: Vec<ExitEntry> = Vec::new();
    let mut wrote_none = false;
    for (line_no, text_line) in &raw {
        let body = text_line.trim_start_matches(['-', '*', '•', ' ']).trim();
        if body == "無" || body == "無。" {
            wrote_none = true;
            continue;
        }
        let ids: Vec<String> = id_re
            .find_iter(body)
            .map(|m| m.as_str().to_string())
            .collect();
        schema::check(
            !ids.is_empty(),
            format!("「{EXIT_FIELD}」第 {line_no} 行缺實體 ID，逐人一行含 ID、章號與類型"),
        )?;
        let chapter = chapter_res
            .iter()
            .find_map(|re| re.captures(body))
            .and_then(|c| c[1].parse::<i64>().ok());
        schema::check(
            chapter.is_some_and(|c| start <= c && c <= end),
            format!("「{EXIT_FIELD}」第 {line_no} 行章號缺失或超出本批 Ch. {start} - {end}"),
        )?;
        let chapter = chapter.unwrap_or_default();
        let permanent = body.contains("永久退場");
        let stage_leaving = body.contains("離開舞台") || body.contains("離開舞臺");
        let kind = if ["死亡", "陣亡", "身亡", "喪命"]
            .iter()
            .any(|k| body.contains(k))
        {
            "死亡"
        } else if body.contains("退場") {
            "退場"
        } else if body.contains("去向") {
            "去向決定"
        } else if body.contains("重傷") {
            "重傷"
        } else {
            bail!("「{EXIT_FIELD}」第 {line_no} 行缺類型，須為死亡、退場、去向決定或重傷其一");
        };
        // 名稱取 ID 後第一個詞。程式自動補 delta 時以此建卡，
        // 已知實體則優先沿用 index 或 delta 的名稱與類別。
        let name = body
            .split_whitespace()
            .find(|word| {
                !id_re.is_match(word)
                    && !word.starts_with("Ch")
                    && !word.contains('章')
                    && ![
                        "死亡",
                        "陣亡",
                        "身亡",
                        "喪命",
                        "永久退場",
                        "退場",
                        "去向決定",
                        "重傷",
                    ]
                    .contains(word)
            })
            .unwrap_or_default()
            .trim_matches(['，', ',', '。'])
            .to_string();
        for id in ids {
            schema::check(
                known.contains(&id),
                format!("「{EXIT_FIELD}」第 {line_no} 行實體 {id} 不存在於 index 或本批 delta"),
            )?;
            entries.push(ExitEntry {
                id,
                name: name.clone(),
                chapter,
                kind: kind.to_string(),
                permanent,
                stage_leaving,
                line: *line_no,
            });
        }
    }
    schema::check(
        !(wrote_none && !entries.is_empty()),
        format!("「{EXIT_FIELD}」明寫無又列條目，請二擇一"),
    )?;
    Ok(entries)
}

/// exits 死亡與永久退場自動同步 delta。聯動是確定性工作，收歸程式，
/// 閱讀者只需判斷誰死亡或永久退場，不必再手寫對應狀態紀錄。
/// 缺對應 dead 或 inactive 紀錄時自動補一筆。已有對應紀錄但章號
/// 不一致時以 exits 為準對齊章號，閱讀者寫的 note 與其他欄位保留。
/// 同 ID 同批多次狀態變更依章號排序，死亡後再生寫的後續 active
/// 紀錄照常保留。回傳修正說明，呼叫端逐項印 FIX。
pub fn sync_exit_delta(
    exits: &[ExitEntry],
    delta: &mut Vec<Value>,
    hist: &[IndexRecord],
) -> Result<Vec<String>> {
    struct Need<'a> {
        exit: &'a ExitEntry,
        required: &'static [&'static str],
        create_status: &'static str,
        label: &'static str,
    }
    let needs: Vec<Need<'_>> = exits
        .iter()
        .filter_map(|exit| match exit.kind.as_str() {
            "死亡" => Some(Need {
                exit,
                required: &["dead"],
                create_status: "dead",
                label: "死亡",
            }),
            "退場" if exit.permanent => Some(Need {
                exit,
                required: &["inactive", "dead"],
                create_status: "inactive",
                label: "永久退場",
            }),
            _ => None,
        })
        .collect();
    if needs.is_empty() {
        return Ok(Vec::new());
    }
    // 狀態同義詞一併認得，plain verify 未跑正規化時也能對應。
    let status_matches = |record: &Value, required: &[&str]| {
        let status = match str_field(record, "status").trim() {
            "死亡" | "陣亡" | "身亡" => "dead",
            "退場" | "離場" | "失蹤" => "inactive",
            other => other,
        };
        required.contains(&status)
    };
    let is_candidate = |record: &Value, need: &Need<'_>| {
        matches!(
            str_field(record, "record_type"),
            "entity" | "實體" | "人物" | "角色"
        ) && str_field(record, "id") == need.exit.id
            && status_matches(record, need.required)
    };
    let mut consumed: HashSet<usize> = HashSet::new();
    let mut pending: Vec<usize> = Vec::new();
    // 先做同章精確配對，避免後面事件的紀錄被前面缺漏的事件挪用。
    // 死亡、再生、再死亡時，每個 exits 事件各配一筆。
    for (need_idx, need) in needs.iter().enumerate() {
        let exact = delta.iter().enumerate().find(|(idx, record)| {
            !consumed.contains(idx)
                && is_candidate(record, need)
                && int_field(record, "chapter") == Some(need.exit.chapter)
        });
        match exact {
            Some((idx, _)) => {
                consumed.insert(idx);
            }
            None => pending.push(need_idx),
        }
    }
    let mut fixes: Vec<String> = Vec::new();
    for need_idx in pending {
        let need = &needs[need_idx];
        let exit = need.exit;
        // 有對應狀態紀錄但章號不一致，選章號最接近者對齊。
        // note、name、aliases、category 全保留，只改 chapter。
        let candidate = delta
            .iter()
            .enumerate()
            .filter(|(idx, record)| !consumed.contains(idx) && is_candidate(record, need))
            .min_by_key(|(idx, record)| {
                let chapter = int_field(record, "chapter").unwrap_or(i64::MAX);
                ((chapter - exit.chapter).abs(), chapter, *idx)
            })
            .map(|(idx, _)| idx);
        if let Some(idx) = candidate {
            consumed.insert(idx);
            let old = int_field(&delta[idx], "chapter");
            delta[idx]["chapter"] = json!(exit.chapter);
            fixes.push(match old {
                Some(old) => format!(
                    "{} exits {} Ch. {} 與 delta {} 紀錄章號 Ch. {old} 不一致，已以 exits 為準對齊章號，note 保留",
                    exit.id, need.label, exit.chapter, need.required.join(" 或 ")
                ),
                None => format!(
                    "{} exits {} Ch. {} 的 delta {} 紀錄缺章號，已以 exits 為準補齊，note 保留",
                    exit.id, need.label, exit.chapter, need.required.join(" 或 ")
                ),
            });
            continue;
        }
        // 缺紀錄時自動補。名稱、別名與類別優先沿用本批 delta 同 ID
        // 紀錄，其次 index 最新紀錄，最後用 exits 點名的名稱建卡。
        let template = delta
            .iter()
            .filter(|record| {
                matches!(
                    str_field(record, "record_type"),
                    "entity" | "實體" | "人物" | "角色"
                ) && str_field(record, "id") == exit.id
            })
            .max_by_key(|record| {
                let chapter = int_field(record, "chapter").unwrap_or_default();
                (chapter <= exit.chapter, chapter)
            });
        let hist_template = hist.iter().rev().find_map(|record| match record {
            IndexRecord::Entity(entity) if entity.id == exit.id => Some(entity),
            _ => None,
        });
        let name = template
            .map(|record| str_field(record, "name").to_string())
            .filter(|name| !name.trim().is_empty())
            .or_else(|| hist_template.map(|entity| entity.name.clone()))
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| exit.name.clone());
        schema::check(
            !name.trim().is_empty(),
            format!(
                "{} exits {} Ch. {} 缺 delta {} 紀錄且無名稱可建卡，請在 exits 點名或在 delta 補一筆該實體紀錄",
                exit.id, need.label, exit.chapter, need.create_status
            ),
        )?;
        let aliases = template
            .and_then(|record| record.get("aliases").cloned())
            .filter(|aliases| aliases.is_array())
            .or_else(|| hist_template.map(|entity| json!(entity.aliases)))
            .unwrap_or_else(|| json!([]));
        let category = template
            .map(|record| str_field(record, "category").to_string())
            .filter(|category| ["character", "org", "item"].contains(&category.as_str()))
            .or_else(|| hist_template.map(|entity| entity.category.clone()))
            .unwrap_or_else(|| "character".to_string());
        // 同章死亡後再生活動紀錄已在 delta 時，補入的死亡紀錄須排在
        // 該同章同 ID 的非死亡紀錄之前，否則穩定排序會讓最終狀態
        // 看似死亡。同章事件先後以 exits 死亡在再生之前為準。
        let insert_at = delta
            .iter()
            .position(|record| {
                str_field(record, "id") == exit.id
                    && int_field(record, "chapter") == Some(exit.chapter)
                    && !status_matches(record, need.required)
            })
            .unwrap_or(delta.len());
        delta.insert(
            insert_at,
            json!({
                "record_type": "entity",
                "id": exit.id,
                "name": name,
                "aliases": aliases,
                "category": category,
                "status": need.create_status,
                "chapter": exit.chapter,
                "note": format!("自動同步{}狀態", need.label),
            }),
        );
        // 插入使後方索引位移，已配對索引同步調整。
        consumed = consumed
            .into_iter()
            .map(|idx| if idx >= insert_at { idx + 1 } else { idx })
            .collect();
        // 新補紀錄已配對本事件，後續同 ID 事件不得再挪用對齊。
        consumed.insert(insert_at);
        fixes.push(format!(
            "{} exits {} Ch. {} 缺 delta {} 紀錄，已自動補入",
            exit.id, need.label, exit.chapter, need.create_status
        ));
    }
    if !fixes.is_empty() {
        // 依章號升序，同章同 ID 保持既有先後。補入的死亡紀錄排在
        // 較晚章號的再生 active 之前，順序依事件章號。
        delta.sort_by(|a, b| {
            int_field(a, "chapter")
                .unwrap_or_default()
                .cmp(&int_field(b, "chapter").unwrap_or_default())
                .then_with(|| str_field(a, "id").cmp(str_field(b, "id")))
        });
    }
    Ok(fixes)
}

/// 交叉檢查單一命中實體。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionHit {
    pub id: String,
    pub name: String,
    pub count: usize,
    pub chapters: Vec<i64>,
    pub in_title: bool,
}

/// 實體提及交叉檢查。aho-corasick 掃本批原文，比對 index 已知實體名稱與別名，
/// 過濾走 text::scannable，兩個以上實體共用的別名視為泛稱或繼承稱號，
/// 程式無法消歧，一律忽略不計。出現 3 次以上或出現在章節標題即觸發，
/// 切片與 delta 均未提及 ID 或名稱才回傳命中。titles 為本批章號與標題清單。
pub fn mention_cross_check(
    cfg: &CheckThresholds,
    batch_text: &str,
    titles: &[(i64, String)],
    entities: &[(String, String, BTreeSet<String>)],
    report: &str,
    delta: &[Value],
) -> Vec<MentionHit> {
    let mut patterns: Vec<String> = Vec::new();
    let mut pattern_entities: Vec<Vec<usize>> = Vec::new();
    let mut pattern_index: HashMap<String, usize> = HashMap::new();
    for (idx, (_, _, names)) in entities.iter().enumerate() {
        for name in names {
            if !text::scannable(name) {
                continue;
            }
            match pattern_index.get(name) {
                Some(&p) => pattern_entities[p].push(idx),
                None => {
                    pattern_index.insert(name.clone(), patterns.len());
                    patterns.push(name.clone());
                    pattern_entities.push(vec![idx]);
                }
            }
        }
    }
    // 碰撞忽略：共用別名不進模式表，計數與標題觸發都不算。
    let shared: std::collections::HashSet<String> = patterns
        .iter()
        .zip(&pattern_entities)
        .filter(|(_, owners)| owners.len() >= 2)
        .map(|(name, _)| name.clone())
        .collect();
    let kept: Vec<usize> = (0..patterns.len())
        .filter(|&i| pattern_entities[i].len() < 2)
        .collect();
    let patterns: Vec<String> = kept.iter().map(|&i| patterns[i].clone()).collect();
    let pattern_entities: Vec<Vec<usize>> =
        kept.iter().map(|&i| pattern_entities[i].clone()).collect();
    if patterns.is_empty() {
        return Vec::new();
    }
    let Ok(ac) = aho_corasick::AhoCorasick::builder()
        .match_kind(aho_corasick::MatchKind::LeftmostLongest)
        .build(&patterns)
    else {
        return Vec::new();
    };
    let header_re = Regex::new(r"(?m)^### 第([0-9]+)章").expect("章標題正則固定");
    let headers: Vec<(usize, i64)> = header_re
        .captures_iter(batch_text)
        .filter_map(|c| c.get(0).map(|m| m.start()).zip(c[1].parse::<i64>().ok()))
        .collect();
    let chapter_at = |offset: usize| -> Option<i64> {
        headers
            .iter()
            .rev()
            .find(|(pos, _)| *pos <= offset)
            .map(|(_, chapter)| *chapter)
    };
    let mut counts = vec![0usize; entities.len()];
    let mut chapters: Vec<BTreeSet<i64>> = vec![BTreeSet::new(); entities.len()];
    for m in ac.find_iter(batch_text) {
        for &idx in &pattern_entities[m.pattern().as_usize()] {
            counts[idx] += 1;
            if let Some(chapter) = chapter_at(m.start()) {
                chapters[idx].insert(chapter);
            }
        }
    }
    let clean_report = text::clean(report);
    let delta_text = serde_json::to_string(delta).unwrap_or_default();
    let mut hits: Vec<MentionHit> = Vec::new();
    for (idx, (id, name, names)) in entities.iter().enumerate() {
        let title_chapters: Vec<i64> = titles
            .iter()
            .filter(|(_, title)| {
                names
                    .iter()
                    .filter(|n| text::scannable(n) && !shared.contains(*n))
                    .any(|n| title.contains(n.as_str()))
            })
            .map(|(chapter, _)| *chapter)
            .collect();
        let in_title = !title_chapters.is_empty();
        if counts[idx] < cfg.mention_cross_min_count && !in_title {
            continue;
        }
        let mentioned = clean_report.contains(id.as_str())
            || delta_text.contains(id.as_str())
            || names
                .iter()
                .filter(|n| !n.is_empty())
                .any(|n| clean_report.contains(n.as_str()) || delta_text.contains(n.as_str()));
        if mentioned {
            continue;
        }
        let mut chapter_set = chapters[idx].clone();
        chapter_set.extend(title_chapters);
        hits.push(MentionHit {
            id: id.clone(),
            name: name.clone(),
            count: counts[idx],
            chapters: chapter_set.into_iter().collect(),
            in_title,
        });
    }
    hits.sort_by(|a, b| a.id.cmp(&b.id));
    hits
}

fn read_or_empty(path: &str) -> Result<String> {
    if Path::new(path).exists() {
        schema::read(path)
    } else {
        Ok(String::new())
    }
}

/// rolling state 歸檔精簡，對照 Python 版 verify_batch.archive。
/// 超過 state 目標上限或篇章結束後，移除已解伏筆與非現役實體行。
pub fn archive(
    cfg: &StateConfig,
    state: &str,
    last: &BTreeMap<String, IndexRecord>,
    appearances: &BTreeMap<String, Appearance>,
    manifest: &Manifest,
    batch: usize,
    after_arc: bool,
) -> Result<String> {
    if !after_arc && state.len() <= cfg.state_target_bytes {
        return Ok(state.to_string());
    }
    let mut remove: HashSet<String> = HashSet::new();
    for (key, x) in last {
        if key.starts_with('F')
            && x.status() == "已解"
            && (after_arc
                || (batch > 2
                    && x.chapter() as i64
                        <= manifest
                            .batches
                            .get(batch - 3)
                            .map(|b| b.end as i64)
                            .unwrap_or_default()))
        {
            remove.insert(key.clone());
        }
        if key.starts_with('E') {
            let secondary = match appearances.get("secondary") {
                Some(Appearance::Secondary(list)) => list.iter().any(|v| v == key),
                _ => false,
            };
            let seen = match appearances.get(key.as_str()) {
                Some(Appearance::Batch(n)) if *n >= 0 => *n as usize,
                _ => batch,
            };
            if (after_arc && x.status() != "active")
                || (!after_arc && batch >= seen + 3 && secondary)
            {
                remove.insert(key.clone());
            }
        }
    }
    let kept: String = state
        .split_inclusive('\n')
        .filter(|line| {
            !(line.starts_with("- ")
                && line
                    .split_whitespace()
                    .nth(1)
                    .map(|id| remove.contains(id))
                    .unwrap_or(false))
        })
        .collect();
    schema::check(
        after_arc || kept.len() <= cfg.state_target_bytes,
        format!(
            "歸檔後仍超過 state 目標上限 {} bytes，請精簡候選狀態",
            cfg.state_target_bytes
        ),
    )?;
    Ok(kept)
}

/// publish 時補時序起點，缺 valid_from 者填 chapter，已填者不覆寫。
fn fill_valid_from_entities(records: &mut [EntityRecord]) {
    for record in records {
        if record.valid_from.is_none() {
            record.valid_from = Some(record.chapter);
        }
    }
}

/// publish 時補時序起點，缺 valid_from 者填 chapter，已填者不覆寫。
fn fill_valid_from_threads(records: &mut [ThreadRecord]) {
    for record in records {
        if record.valid_from.is_none() {
            record.valid_from = Some(record.chapter);
        }
    }
}

/// 發布交易。寫入切片、rolling state、index 追加與 recap 追加，
/// 更新 progress 後經 schema::publish 一次套用。
/// progress 的 appearances 與 warnings 由 verify 先寫入，本函數負責
/// L1 驗收標記、L1_5 重置與 L3 失效標記。
pub fn publish_batch(
    manifest: &Manifest,
    progress: &Progress,
    batch: usize,
    report: &str,
    state: &str,
    delta: &[Value],
    quotes: &[QuoteRecord],
) -> Result<()> {
    let b = &manifest.batches[batch - 1];
    let (start, end) = (b.start, b.end);
    let key = format!("L1_batch_{batch:03}.md");
    let recap = read_or_empty("state/recap.md")?;
    let mut report_lines = report.lines();
    let title_line = report_lines.next().unwrap_or_default();
    let skeleton_line = report_lines.next().unwrap_or_default();
    let mut changes: BTreeMap<String, String> = BTreeMap::new();
    changes.insert(format!("accepted/L1_slices/{key}"), report.to_string());
    changes.insert("state/rolling_state.md".to_string(), state.to_string());
    changes.insert(
        "state/recap.md".to_string(),
        format!(
            "{recap}## Batch {batch:03} Ch. {start} - {end}\n{title_line}\n{skeleton_line}\n\n"
        ),
    );
    changes.insert(
        QUOTES.to_string(),
        read_or_empty(QUOTES)? + &schema::lines_typed(quotes),
    );
    // delta 發布寫入 index 前轉強型別，欄位漂移在此報錯而非寫入。
    // valid_from 缺值自動填 chapter，valid_to 不填，下一筆紀錄尚未出現。
    let mut entities: Vec<EntityRecord> = delta
        .iter()
        .filter(|x| str_field(x, "record_type") == "entity")
        .map(|x| Ok(serde_json::from_value(x.clone())?))
        .collect::<Result<_>>()?;
    fill_valid_from_entities(&mut entities);
    changes.insert(
        ENTITY.to_string(),
        read_or_empty(ENTITY)? + &schema::lines_typed(&entities),
    );
    let mut threads: Vec<ThreadRecord> = delta
        .iter()
        .filter(|x| str_field(x, "record_type") == "foreshadowing")
        .map(|x| Ok(serde_json::from_value(x.clone())?))
        .collect::<Result<_>>()?;
    fill_valid_from_threads(&mut threads);
    changes.insert(
        THREAD.to_string(),
        read_or_empty(THREAD)? + &schema::lines_typed(&threads),
    );
    let mut progress = progress.clone();
    progress.l1.insert(batch.to_string(), BatchStatus::Verified);
    progress.l1_5 = Some("pending".to_string());
    progress.l3 = Some(
        if progress.l3.as_deref() == Some("verified") {
            "stale"
        } else {
            "pending"
        }
        .to_string(),
    );
    schema::publish(&mut changes, &progress)
}

/// 切片骨架事件數。骨架每句只寫一個事件並標章號，以句末
/// 終止標點切句，計漢字至少兩字的句子，證據標籤不算事件。
fn skeleton_event_count(report: &str) -> usize {
    let prefix = format!("- **{}**：", FIELDS[0]);
    let Some(skeleton) = report.lines().find_map(|line| line.strip_prefix(&prefix)) else {
        return 0;
    };
    skeleton
        .split(['。', '！', '？', '!', '?'])
        .filter(|sentence| text::hanzi_count(sentence) >= 2)
        .count()
}

/// L1 密度低標警告。骨架事件低於 1.0/萬字、實體紀錄低於
/// 1.2/萬字跳 WARNING，提示核對是否漏記。正常批次量測下限
/// 約事件 1.24/萬字、實體 1.43/萬字，低標留緩衝不誤殺
/// 慢節奏批次。此警告不進 --ack 確認集合，不擋發布，
/// 驗證者確認無漏記即可發布，漏記則補條目後重跑。
fn density_warnings(
    cfg: &CheckThresholds,
    report: &str,
    entity_records: usize,
    batch_hanzi: usize,
) -> Vec<String> {
    if batch_hanzi == 0 {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    let events = skeleton_event_count(report);
    let event_density = events as f64 * 10000.0 / batch_hanzi as f64;
    if event_density < cfg.density_skeleton_per_10k {
        warnings.push(format!(
            "WARNING density:skeleton 本批骨架事件 {events} 條，原文 {batch_hanzi} 漢字，密度 {event_density:.2}/萬字低於低標 {:.2}/萬字，請核對是否漏記事件。僅警告不擋發布、不需 --ack",
            cfg.density_skeleton_per_10k
        ));
    }
    let entity_density = entity_records as f64 * 10000.0 / batch_hanzi as f64;
    if entity_density < cfg.density_entities_per_10k {
        warnings.push(format!(
            "WARNING density:entities 本批實體紀錄 {entity_records} 筆，原文 {batch_hanzi} 漢字，密度 {entity_density:.2}/萬字低於低標 {:.2}/萬字，請核對是否漏建實體卡或漏記狀態變更。僅警告不擋發布、不需 --ack",
            cfg.density_entities_per_10k
        ));
    }
    warnings
}

/// 驗證入口。selfcheck 等同先跑 fix 再驗證，對照 Python 版命令列行為。
pub fn verify(
    cfg: &ResolvedConfig,
    batch: usize,
    selfcheck: bool,
    fix: bool,
    publish: bool,
    repair: bool,
    ack: &[String],
) -> Result<()> {
    match verify_inner(cfg, batch, fix || selfcheck, publish, repair, ack) {
        Err(err) => {
            let message = format!("{err:#}");
            if message.contains("引文無法唯一定位") || message.contains("省略號不完整")
            {
                record_quote_failure(batch);
            }
            Err(err)
        }
        ok => ok,
    }
}

/// 引文定位連續失敗三次將該批標記 blocked，對照 Python 版主程式錯誤處理。
fn record_quote_failure(batch: usize) {
    let Ok(mut progress) = schema::current() else {
        return;
    };
    let failures = progress.quote_failures.get_or_insert_with(BTreeMap::new);
    let key = batch.to_string();
    let attempt = failures.get(&key).copied().unwrap_or_default() + 1;
    failures.insert(key.clone(), attempt);
    if attempt >= 3 {
        progress.l1.insert(key, BatchStatus::Blocked);
    }
    let _ = schema::write("progress.json", &schema::dump_typed(&progress));
}

fn verify_inner(
    cfg: &ResolvedConfig,
    batch: usize,
    fix: bool,
    publish: bool,
    repair: bool,
    ack: &[String],
) -> Result<()> {
    let mut progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    let next_ok = batch >= 1
        && batch <= manifest.batches.len()
        && (1..batch).all(|j| progress.l1_status(j as u64) == Some(BatchStatus::Verified))
        // 缺狀態視為 pending，與 orchestrate 派發判定一致，避免派了卻驗不了。
        && if repair {
            // 定點修復只適用已驗收批次，pending 批次走一般發布。
            progress.l1_status(batch as u64) == Some(BatchStatus::Verified)
        } else {
            matches!(
                progress.l1_status(batch as u64),
                None | Some(BatchStatus::Pending)
            )
        };
    schema::check(next_ok, "非下一批")?;
    let b = manifest.batches[batch - 1].clone();
    let start = b.start as i64;
    let end = b.end as i64;
    let text_batch = schema::batch_text(&b)?;
    // 條目是唯一提交來源：先驗證組裝三個候選檔，再進驗證。
    // 引文逐字比對在組裝正規化之後做，簡體引文先轉正體與原文對齊。
    let story = crate::entries::story_chapters(&manifest, start, end);
    crate::entries::assemble_required(&cfg.l1, batch, start, end, &text_batch, &story)?;
    if fix || publish {
        fix_staging(cfg, batch, repair)?;
    }
    let raw = schema::original(&manifest)?;
    let key = format!("L1_batch_{batch:03}.md");
    let report = schema::read(&format!("staging/{key}"))?;
    let mut state = schema::read("staging/rolling_state.next.md")?;
    let mut delta = schema::rows("staging/index_delta.jsonl")?;
    let hist = load_hist()?;
    let hist = if repair {
        hist_before(hist, start)
    } else {
        hist
    };
    // exits 死亡與永久退場在 schema 檢查前自動同步 delta。
    // plain verify 與 selfcheck、fix、publish 走同一條聯動路徑，
    // 缺紀錄補入，章號不一致以 exits 為準對齊，逐項印 FIX。
    let mut known_for_exits: HashSet<String> = hist
        .iter()
        .filter(|x| x.is_entity())
        .map(|x| x.id().to_string())
        .collect();
    known_for_exits.extend(delta.iter().map(|x| str_field(x, "id").to_string()));
    known_for_exits.extend(
        Regex::new(r"E[0-9]{3,}")
            .expect("實體 ID 正則固定")
            .find_iter(&report)
            .map(|m| m.as_str().to_string()),
    );
    let exits = parse_exit_section(&report, &known_for_exits, start, end)?;
    let mut sync_fixes = normalize_delta(cfg.l1.short_field_max, &mut delta);
    sync_fixes.extend(sync_exit_delta(&exits, &mut delta, &hist)?);
    if !sync_fixes.is_empty() {
        sync_fixes.sort();
        sync_fixes.dedup();
        for fix in &sync_fixes {
            println!("FIX {fix}");
        }
        schema::write_document("staging/index_delta.jsonl", &schema::lines(&delta))?;
    }
    // 同步後仍不存在於 index 或 delta 的退場 ID 無法自動修復。
    // 死亡與永久退場已依點名建卡，其餘類型多半是 ID 筆誤，直接指出。
    let known_after_sync: HashSet<String> = hist
        .iter()
        .filter(|x| x.is_entity())
        .map(|x| x.id().to_string())
        .chain(
            delta
                .iter()
                .filter(|x| str_field(x, "record_type") == "entity")
                .map(|x| str_field(x, "id").to_string()),
        )
        .collect();
    for entry in &exits {
        schema::check(
            known_after_sync.contains(&entry.id),
            format!(
                "「{EXIT_FIELD}」第 {} 行實體 {} 不存在於 index 或本批 delta，請修正 ID 或先在 delta 建卡",
                entry.line, entry.id
            ),
        )?;
    }
    let last = delta_schema(&delta, &b, &hist)?;
    let hist_last = last_of(&hist);
    let next_ids = state_ids(&cfg.state, &state, &last)?;
    // 修復時現行 rolling state 已是下游批次的狀態，不能拿來當
    // 本批的舊狀態對照，改以本批 state.next 的 ID 集為候選基準。
    let old = if repair {
        next_ids
    } else {
        state_ids(
            &cfg.state,
            &schema::read("state/rolling_state.md")?,
            &hist_last,
        )?
    };
    let report_lines: Vec<&str> = report.lines().collect();
    let title_prefix = format!("### [Batch {batch:03} | Ch. {start} - {end} | ");
    let title_ok = report_lines.first().is_some_and(|line| {
        line.starts_with(&title_prefix)
            && line.ends_with(']')
            && line.len() > title_prefix.len() + 1
    });
    schema::check(title_ok, "標題或章號不符")?;
    let field_names: Vec<String> = field_re()
        .captures_iter(&report)
        .map(|c| c[1].to_string())
        .collect();
    let extra_field_count = |name: &str| field_names.iter().filter(|f| f.as_str() == name).count();
    let base_fields: Vec<&str> = field_names
        .iter()
        .map(String::as_str)
        .filter(|f| *f != EXIT_FIELD && *f != UNLINKED_FIELD)
        .collect();
    schema::check(base_fields == FIELDS, "報告欄位不符")?;
    schema::check(
        extra_field_count(EXIT_FIELD) <= 1 && extra_field_count(UNLINKED_FIELD) <= 1,
        "報告欄位不符",
    )?;
    let head_ok = report_lines.len() >= 3
        && report_lines[1].starts_with(&format!("- **{}**：", FIELDS[0]))
        && report_lines[2].starts_with(&format!("- **{}**：", FIELDS[1]));
    schema::check(head_ok, "首三行必須連續")?;
    for field in FIELDS {
        if field == FIELDS[5] {
            continue;
        }
        let prefix = format!("- **{field}**：");
        let content_ok = report_lines
            .iter()
            .find_map(|line| line.strip_prefix(&prefix))
            .is_some_and(|rest| {
                rest == "無"
                    || (rest.chars().count() >= 2
                        && rest.chars().next().is_some_and(|c| !c.is_whitespace()))
            });
        schema::check(content_ok, "欄位缺內容")?;
    }
    schema::check(
        ["[FACT]", "[INFERENCE]", "[HYPOTHESIS]"]
            .iter()
            .any(|tag| report.contains(tag)),
        "缺證據標籤",
    )?;
    // L1 密度低標只警告，不進 warnings 的 --ack 確認集合，
    // 不擋發布。delta 此時已含 exits 自動同步的實體紀錄。
    for warning in density_warnings(
        &cfg.check,
        &report,
        delta
            .iter()
            .filter(|x| str_field(x, "record_type") == "entity")
            .count(),
        text::hanzi_count(&text_batch),
    ) {
        println!("{warning}");
    }
    // 死亡與永久退場已由程式同步 delta，不再產出漏更新警告。
    // 去向決定離開舞台仍需閱讀者判斷去向，缺狀態更新時保留警告。
    let mut warnings = same_name_warnings(&hist, &delta);
    for entry in &exits {
        let required: &[&str] = match entry.kind.as_str() {
            "去向決定" if entry.stage_leaving => &["inactive", "active"],
            _ => continue,
        };
        let updated = delta.iter().any(|x| {
            str_field(x, "record_type") == "entity"
                && str_field(x, "id") == entry.id
                && required.contains(&str_field(x, "status"))
        });
        if !updated {
            let warning_id = format!("exit:{}", entry.id);
            if !warnings.contains(&warning_id) {
                warnings.push(warning_id.clone());
            }
            println!(
                "WARNING {warning_id} {} Ch. {} {} 但 index_delta 缺狀態更新，期望 status 為 {}",
                entry.id,
                entry.chapter,
                entry.kind.as_str(),
                required.join(" 或 ")
            );
        }
    }
    // 實體別名表與提及警告，對照 Python 版 verify 中段。
    let mut aliases: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for x in &hist {
        if let IndexRecord::Entity(r) = x {
            let entry = aliases.entry(r.id.clone()).or_default();
            entry.insert(text::clean(&r.name));
            for alias in &r.aliases {
                entry.insert(text::clean(alias));
            }
        }
    }
    for x in &delta {
        if str_field(x, "record_type") != "entity" {
            continue;
        }
        let entry = aliases.entry(str_field(x, "id").to_string()).or_default();
        entry.insert(text::clean(str_field(x, "name")));
        if let Some(list) = x.get("aliases").and_then(Value::as_array) {
            for alias in list.iter().filter_map(Value::as_str) {
                entry.insert(text::clean(alias));
            }
        }
    }
    let mut appearances: BTreeMap<String, Appearance> =
        progress.appearances.clone().unwrap_or_default();
    let titles_text: String = text_batch
        .lines()
        .filter(|line| line.starts_with("### "))
        .collect::<Vec<_>>()
        .join("\n");
    let clean_report_state = text::clean(&format!("{report}\n{state}"));
    let mut candidates: BTreeSet<String> = old.clone();
    candidates.extend(delta.iter().map(|x| str_field(x, "id").to_string()));
    for e in &candidates {
        let Some(names) = aliases.get(e) else {
            continue;
        };
        let count = mentions(&text_batch, names);
        if count > 0 {
            appearances.insert(e.clone(), Appearance::Batch(batch as i64));
        }
        if old.contains(e)
            && (count >= cfg.check.mention_min_count || mentions(&titles_text, names) > 0)
            && mentions(&clean_report_state, names) == 0
        {
            if !warnings.contains(e) {
                warnings.push(e.clone());
            }
            let name = names
                .iter()
                .max_by_key(|n| n.chars().count())
                .cloned()
                .unwrap_or_default();
            println!(
                "WARNING {e} {name} 本批提及 {count} 次但報告與狀態未點名，請在骨架或鏡像補記其退場、死亡、決裂、話別或託付，僅路過或轉述則回覆理由後以 --ack 確認"
            );
        }
    }
    // 新增交叉檢查。index 已知實體為對象，門檻 3 次或章節標題命中。
    let mut entity_names: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
    for x in &hist {
        let IndexRecord::Entity(r) = x else {
            continue;
        };
        let entry = entity_names
            .entry(r.id.clone())
            .or_insert_with(|| (r.name.clone(), BTreeSet::new()));
        entry.0 = r.name.clone();
        entry.1.insert(text::clean(&r.name));
        for alias in &r.aliases {
            entry.1.insert(text::clean(alias));
        }
    }
    let entities: Vec<(String, String, BTreeSet<String>)> = entity_names
        .into_iter()
        .map(|(id, (name, names))| (id, name, names))
        .collect();
    let chapter_titles: Vec<(i64, String)> = (start..=end)
        .filter_map(|chapter| {
            manifest
                .chapters
                .get((chapter - 1) as usize)
                .map(|c| (chapter, text::clean(&c.title)))
        })
        .collect();
    for hit in mention_cross_check(
        &cfg.check,
        &text_batch,
        &chapter_titles,
        &entities,
        &format!("{report}\n{state}"),
        &delta,
    ) {
        let warning_id = format!("mention:{}", hit.id);
        if !warnings.contains(&warning_id) {
            warnings.push(warning_id.clone());
        }
        let chapters = if hit.chapters.is_empty() {
            format!("Ch. {start} - {end}")
        } else {
            hit.chapters
                .iter()
                .map(|c| format!("Ch. {c}"))
                .collect::<Vec<_>>()
                .join("、")
        };
        println!(
            "WARNING {warning_id} {} {} 本批出現 {} 次於 {chapters}{}，但切片、狀態與 delta 均未提及，請補記或以 --ack 確認",
            hit.id,
            hit.name,
            hit.count,
            if hit.in_title {
                "，且見於章節標題"
            } else {
                ""
            }
        );
    }
    // 引文格式、唯一定位與 checked 切片重組。
    let bad_lines = quote_format_errors(&report);
    schema::check(
        bad_lines.is_empty(),
        format!(
            "引文格式錯誤：第 {} 行，格式須為兩格縮排的「- 「引文」（Ch. X｜說話者：...｜語境：正常/反諷/轉述｜用途：...）」",
            bad_lines
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join("、")
        ),
    )?;
    let re = quote_re();
    let mut found: Vec<QuoteRecord> = Vec::new();
    let mut checked = String::new();
    let mut in_quotes = false;
    for piece in report.split_inclusive('\n') {
        let ending = if piece.ends_with("\r\n") {
            "\r\n"
        } else if piece.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        let line = &piece[..piece.len() - ending.len()];
        if line.starts_with("- **關鍵原文引證**：") {
            in_quotes = true;
            checked.push_str(piece);
            continue;
        }
        if in_quotes && is_section_boundary(line) {
            in_quotes = false;
        }
        if in_quotes && !line.trim().is_empty() {
            let caps = re.captures(line).context("引文格式錯誤")?;
            let quote_text = caps[1].to_string();
            let chapter: usize = caps[2].parse().context("引文章號錯誤")?;
            schema::check(
                start <= chapter as i64 && chapter as i64 <= end,
                "引文章號越界",
            )?;
            let mut q = schema::locate(&raw, &manifest, chapter, &quote_text)?;
            schema::validate_quote(&raw, &manifest, &q)?;
            let qid = format!("Q{batch:03}-{}", found.len() + 1);
            q.id = Some(qid.clone());
            q.batch = Some(batch as u64);
            q.speaker = Some(caps[3].to_string());
            q.context = Some(caps[4].to_string());
            q.purpose = Some(caps[5].to_string());
            let replaced =
                line.replacen(&format!("「{quote_text}」"), &format!("「{}」", q.text), 1);
            checked.push_str(&format!("{replaced} {qid}{ending}"));
            found.push(q);
        } else {
            checked.push_str(piece);
        }
    }
    let distinct_starts: HashSet<u64> = found.iter().map(|q| q.start).collect();
    schema::check(
        (cfg.l1.quotes_min..=cfg.l1.quotes_max).contains(&found.len())
            && distinct_starts.len() == found.len(),
        format!(
            "須有 {}–{} 則相異引文",
            cfg.l1.quotes_min, cfg.l1.quotes_max
        ),
    )?;
    state = archive_state(
        &cfg.state,
        &state,
        &last,
        &appearances,
        &manifest,
        batch,
        false,
    )?;
    if publish {
        let ack_set: BTreeSet<&str> = ack.iter().map(String::as_str).collect();
        let warning_set: BTreeSet<&str> = warnings.iter().map(String::as_str).collect();
        schema::check(
            ack_set == warning_set,
            format!("需確認 WARNING ID：{}", warnings.join(" ")),
        )?;
        if repair {
            // 定點修復只替換切片。delta、引文、recap 與 rolling state
            // 已在首次發布寫入且下游批次已在其上推進，重複追加會造成
            // index 重複與 state 倒退。progress 保持 verified 不變。
            let mut changes: BTreeMap<String, String> = BTreeMap::new();
            changes.insert(format!("accepted/L1_slices/{key}"), checked.clone());
            schema::publish(&mut changes, &progress)?;
        } else {
            progress.appearances = Some(appearances);
            progress
                .warnings
                .get_or_insert_with(BTreeMap::new)
                .insert(batch.to_string(), warnings.clone());
            publish_batch(
                &manifest, &progress, batch, &checked, &state, &delta, &found,
            )?;
        }
    }
    println!(
        "{} {batch} {} quotes delta {} entities {} threads {}",
        if publish { "published" } else { "checked" },
        found.len(),
        delta.len(),
        delta
            .iter()
            .filter(|x| str_field(x, "record_type") == "entity")
            .count(),
        delta
            .iter()
            .filter(|x| str_field(x, "record_type") == "foreshadowing")
            .count()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report_with_quotes(bad: bool) -> String {
        let second = if bad {
            "  - 「燈亮了。😀（Ch. 1｜說話者：旁白｜語境：正常｜用途：映照）"
        } else {
            "  - 「燈亮了。😀」（Ch. 1｜說話者：旁白｜語境：正常｜用途：映照）"
        };
        format!(
            "### [Batch 001 | Ch. 1 - 16 | 測試]\n- **表層劇情骨架**：[FACT] 事件\n- **關鍵原文引證**：\n  - 「風起了……」（Ch. 1｜說話者：旁白｜語境：正常｜用途：映照）\n{second}\n- **疑點與反證**：無\n"
        )
    }

    #[test]
    fn density_low_marks_warn_without_blocking() {
        let report = |events: usize| {
            let skeleton = "旅人入城遇見守衛（Ch. 1）。".repeat(events);
            format!("### [Batch 001 | Ch. 1 - 16 | 測試]\n- **表層劇情骨架**：[FACT] {skeleton}\n")
        };
        assert_eq!(skeleton_event_count(&report(7)), 7);
        // 10 萬字 7 事件、7 實體，兩項都低於低標，各跳一則警告。
        let warnings = density_warnings(&ResolvedConfig::default().check, &report(7), 7, 100_000);
        assert_eq!(warnings.len(), 2);
        assert!(warnings.iter().all(|w| w.contains("不需 --ack")));
        // 恰達低標不警告，正常密度不警告。
        assert!(
            density_warnings(&ResolvedConfig::default().check, &report(10), 12, 100_000).is_empty()
        );
        assert!(
            density_warnings(&ResolvedConfig::default().check, &report(13), 15, 100_000).is_empty()
        );
        // 只低一項只跳一則。
        assert_eq!(
            density_warnings(&ResolvedConfig::default().check, &report(13), 7, 100_000).len(),
            1
        );
        assert!(density_warnings(&ResolvedConfig::default().check, &report(0), 0, 0).is_empty());
    }

    #[test]
    fn hist_before_keeps_only_records_before_batch_start() {
        let record = |chapter: u64| {
            IndexRecord::Entity(EntityRecord {
                record_type: "entity".to_string(),
                id: "E001".to_string(),
                name: "方明".to_string(),
                aliases: vec![],
                category: "character".to_string(),
                status: "active".to_string(),
                chapter,
                note: "登場".to_string(),
                valid_from: None,
                valid_to: None,
                extra: BTreeMap::new(),
            })
        };
        let kept = hist_before(vec![record(4), record(5), record(64)], 5);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].chapter(), 4);
    }

    #[test]
    fn archive_state_error_prints_actual_limit() {
        // detailed state 目標 12288 bytes，錯誤訊息印實際上限，
        // 不寫死 default 的 7 KiB。
        let cfg = ResolvedConfig::from_preset(crate::config::Preset::Detailed);
        let manifest = Manifest {
            path: String::new(),
            sha: String::new(),
            encoding: String::new(),
            script: None,
            chapters: Vec::new(),
            batches: Vec::new(),
            ad: None,
            limit: None,
            exclude_title: Vec::new(),
            story_limit: None,
            extra: BTreeMap::new(),
        };
        let err = archive_state(
            &cfg.state,
            &"字".repeat(5_000),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &manifest,
            1,
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("12288"), "{err}");
        assert!(!err.contains("7 KiB"), "{err}");
    }

    #[test]
    fn quote_format_error_reports_line_number() {
        assert!(quote_format_errors(&report_with_quotes(false)).is_empty());
        assert_eq!(quote_format_errors(&report_with_quotes(true)), vec![5]);
    }

    #[test]
    fn exit_section_parses_none_and_entries() {
        let known: HashSet<String> = ["E001".to_string(), "E002".to_string()]
            .into_iter()
            .collect();
        let none =
            "- **表層劇情骨架**：[FACT] 事件\n- **本批退場與去向**：無\n- **疑點與反證**：無\n";
        assert_eq!(parse_exit_section(none, &known, 1, 16).unwrap(), vec![]);
        let some = "- **本批退場與去向**：\n  - E001 方明 Ch. 5 死亡\n  - E002 阿乙 第9章 永久退場，遠走他鄉\n- **疑點與反證**：無\n";
        let entries = parse_exit_section(some, &known, 1, 16).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].kind, "死亡");
        assert_eq!(entries[0].name, "方明");
        assert_eq!(entries[0].chapter, 5);
        assert!(entries[1].permanent);
        assert_eq!(entries[1].chapter, 9);
    }

    #[test]
    fn exit_section_rejects_unknown_id_and_missing_section() {
        let known: HashSet<String> = ["E001".to_string()].into_iter().collect();
        let unknown = "- **本批退場與去向**：\n  - E999 某人 Ch. 5 重傷\n";
        let err = parse_exit_section(unknown, &known, 1, 16).unwrap_err();
        assert!(format!("{err:#}").contains("E999"));
        let missing = "- **表層劇情骨架**：[FACT] 事件\n";
        assert!(parse_exit_section(missing, &known, 1, 16).is_err());
        let no_chapter = "- **本批退場與去向**：\n  - E001 方明 死亡\n";
        assert!(parse_exit_section(no_chapter, &known, 1, 16).is_err());
    }

    fn exit_entry(id: &str, chapter: i64, kind: &str, permanent: bool) -> ExitEntry {
        ExitEntry {
            id: id.to_string(),
            name: "方明".to_string(),
            chapter,
            kind: kind.to_string(),
            permanent,
            stage_leaving: false,
            line: 1,
        }
    }

    fn entity_record(id: &str, status: &str, chapter: i64, note: &str) -> Value {
        json!({
            "record_type": "entity",
            "id": id,
            "name": "方明",
            "aliases": ["小方"],
            "category": "character",
            "status": status,
            "chapter": chapter,
            "note": note
        })
    }

    #[test]
    fn sync_exit_delta_adds_missing_death_and_keeps_revival() {
        // 死亡缺 dead 紀錄時自動補入，後續再生 active 照常保留。
        // 順序依章號，死亡在再生之前。
        let exits = vec![exit_entry("E001", 5, "死亡", false)];
        let mut delta = vec![
            entity_record("E001", "active", 3, "入城"),
            entity_record("E001", "active", 8, "死而再生"),
        ];
        let fixes = sync_exit_delta(&exits, &mut delta, &[]).unwrap();
        assert_eq!(fixes.len(), 1);
        assert!(
            fixes[0].contains("缺 delta dead 紀錄，已自動補入"),
            "{fixes:?}"
        );
        let statuses: Vec<(&str, i64)> = delta
            .iter()
            .map(|x| (str_field(x, "status"), int_field(x, "chapter").unwrap()))
            .collect();
        assert_eq!(statuses, vec![("active", 3), ("dead", 5), ("active", 8)]);
        assert_eq!(delta[1]["name"], "方明");
        assert_eq!(delta[1]["aliases"], json!(["小方"]));
        assert_eq!(delta[2]["note"], "死而再生");
        // 冪等，再同步不重複補。
        assert!(sync_exit_delta(&exits, &mut delta, &[]).unwrap().is_empty());
        assert_eq!(delta.len(), 3);
    }

    #[test]
    fn sync_exit_delta_same_chapter_death_before_revival() {
        // 同章死亡後再生，補入的 dead 須排在同章 active 之前，
        // 最終狀態才是再生後的 active。
        let exits = vec![exit_entry("E001", 5, "死亡", false)];
        let mut delta = vec![entity_record("E001", "active", 5, "同章再生")];
        let fixes = sync_exit_delta(&exits, &mut delta, &[]).unwrap();
        assert_eq!(fixes.len(), 1);
        let statuses: Vec<&str> = delta.iter().map(|x| str_field(x, "status")).collect();
        assert_eq!(statuses, vec!["dead", "active"]);
    }

    #[test]
    fn sync_exit_delta_aligns_chapter_and_keeps_note() {
        // 章號不一致以 exits 為準對齊，閱讀者寫的 note 保留。
        let exits = vec![exit_entry("E001", 5, "死亡", false)];
        let mut delta = vec![
            entity_record("E001", "active", 3, "入城"),
            entity_record("E001", "dead", 4, "戰死城外"),
        ];
        let fixes = sync_exit_delta(&exits, &mut delta, &[]).unwrap();
        assert_eq!(fixes.len(), 1);
        assert!(fixes[0].contains("紀錄章號 Ch. 4 不一致"), "{fixes:?}");
        assert!(
            fixes[0].contains("已以 exits 為準對齊章號，note 保留"),
            "{fixes:?}"
        );
        assert_eq!(delta[1]["chapter"], 5);
        assert_eq!(delta[1]["note"], "戰死城外");
    }

    #[test]
    fn sync_exit_delta_permanent_and_multiple_deaths() {
        // 永久退場缺紀錄補 inactive。已有同章 dead 視為已同步，不重複補。
        let exits = vec![
            exit_entry("E001", 5, "死亡", false),
            exit_entry("E001", 9, "死亡", false),
            exit_entry("E002", 9, "退場", true),
            exit_entry("E003", 9, "退場", true),
        ];
        let mut delta = vec![
            entity_record("E001", "active", 7, "再生"),
            entity_record("E001", "dead", 9, "再死"),
            entity_record("E003", "dead", 9, "退場即死"),
        ];
        let fixes = sync_exit_delta(&exits, &mut delta, &[]).unwrap();
        assert_eq!(fixes.len(), 2, "{fixes:?}");
        let e001: Vec<(&str, i64)> = delta
            .iter()
            .filter(|x| str_field(x, "id") == "E001")
            .map(|x| (str_field(x, "status"), int_field(x, "chapter").unwrap()))
            .collect();
        assert_eq!(e001, vec![("dead", 5), ("active", 7), ("dead", 9)]);
        let e002 = delta
            .iter()
            .find(|x| str_field(x, "id") == "E002")
            .expect("永久退場應自動補 inactive");
        assert_eq!(e002["status"], "inactive");
        assert_eq!(e002["chapter"], 9);
        assert_eq!(e002["name"], "方明");
        // 非永久退場與重傷不自動同步。
        let exits = vec![
            exit_entry("E001", 5, "退場", false),
            exit_entry("E002", 6, "重傷", false),
        ];
        let mut delta = Vec::new();
        assert!(sync_exit_delta(&exits, &mut delta, &[]).unwrap().is_empty());
        assert!(delta.is_empty());
    }

    #[test]
    fn sync_exit_delta_multiple_missing_deaths_same_id() {
        // 同 ID 多次死亡且 delta 全缺 dead 時，每個事件各補一筆，
        // 不得把前一事件新補的紀錄挪去對齊後一事件。
        let exits = vec![
            exit_entry("E001", 1, "死亡", false),
            exit_entry("E001", 2, "死亡", false),
            exit_entry("E001", 4, "死亡", false),
        ];
        let mut delta = vec![
            entity_record("E001", "active", 1, "登場"),
            entity_record("E001", "active", 2, "再生"),
            entity_record("E001", "active", 4, "再再生"),
        ];
        let fixes = sync_exit_delta(&exits, &mut delta, &[]).unwrap();
        assert_eq!(fixes.len(), 3, "{fixes:?}");
        let dead: Vec<i64> = delta
            .iter()
            .filter(|x| str_field(x, "status") == "dead")
            .map(|x| int_field(x, "chapter").unwrap())
            .collect();
        assert_eq!(dead, vec![1, 2, 4]);
        assert!(sync_exit_delta(&exits, &mut delta, &[]).unwrap().is_empty());
    }

    fn entity(id: &str, name: &str, aliases: &[&str]) -> (String, String, BTreeSet<String>) {
        let mut names: BTreeSet<String> = aliases.iter().map(|a| a.to_string()).collect();
        names.insert(name.to_string());
        (id.to_string(), name.to_string(), names)
    }

    #[test]
    fn cross_check_threshold_and_title_trigger() {
        let entities = vec![
            entity("E001", "方明", &["小方", "師傅"]),
            entity("E002", "陳長生", &["師傅"]),
        ];
        let titles = vec![(1, "初入城".to_string()), (2, "陳長生夜訪".to_string())];
        // 方明出現兩次未達門檻，陳長生只在標題與正文各一次仍觸發。
        let text = "### 第1章 初入城\n方明走來，方明又走。師傅師傅師傅。\n### 第2章 陳長生夜訪\n陳長生推門。\n";
        let hits = mention_cross_check(
            &ResolvedConfig::default().check,
            text,
            &titles,
            &entities,
            "骨架未點名",
            &[],
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "E002");
        assert!(hits[0].in_title);
        assert_eq!(hits[0].chapters, vec![2]);
        // 方明第三次出現即達門檻，共用別名師傅碰撞忽略不計入。
        let text3 = "### 第1章 初入城\n方明、方明、方明。\n";
        let hits = mention_cross_check(
            &ResolvedConfig::default().check,
            text3,
            &titles[..1],
            &entities,
            "骨架未點名",
            &[],
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "E001");
        assert_eq!(hits[0].count, 3);
        assert_eq!(hits[0].chapters, vec![1]);
    }

    #[test]
    fn cross_check_skips_mentioned_in_report_or_delta() {
        let entities = vec![entity("E001", "方明", &["小方"])];
        let text = "### 第1章 初入城\n方明方明方明。\n";
        let titles = vec![(1, "初入城".to_string())];
        assert!(
            mention_cross_check(
                &ResolvedConfig::default().check,
                text,
                &titles,
                &entities,
                "方明入城",
                &[]
            )
            .is_empty()
        );
        assert!(
            mention_cross_check(
                &ResolvedConfig::default().check,
                text,
                &titles,
                &entities,
                "E001 入城",
                &[]
            )
            .is_empty()
        );
        let delta = vec![json!({"record_type": "entity", "id": "E001"})];
        assert!(
            mention_cross_check(
                &ResolvedConfig::default().check,
                text,
                &titles,
                &entities,
                "未點名",
                &delta
            )
            .is_empty()
        );
    }

    #[test]
    fn publish_fills_valid_from_from_chapter() {
        let mut entities: Vec<EntityRecord> = serde_json::from_value(json!([
            {"record_type":"entity","id":"E001","name":"甲","aliases":[],"category":"character","status":"active","chapter":10,"note":"x"},
            {"record_type":"entity","id":"E002","name":"乙","aliases":[],"category":"character","status":"active","chapter":20,"note":"y","valid_from":15}
        ]))
        .unwrap();
        fill_valid_from_entities(&mut entities);
        assert_eq!(entities[0].valid_from, Some(10));
        assert_eq!(entities[0].valid_to, None);
        // 已填 valid_from 者不覆寫。
        assert_eq!(entities[1].valid_from, Some(15));
        let mut threads: Vec<ThreadRecord> = serde_json::from_value(json!([
            {"record_type":"foreshadowing","id":"F001","title":"線","status":"未解","chapter":30,"related_entities":[],"note":"z"}
        ]))
        .unwrap();
        fill_valid_from_threads(&mut threads);
        assert_eq!(threads[0].valid_from, Some(30));
        assert_eq!(threads[0].valid_to, None);
    }
    #[test]
    fn normalize_delta_repairs_types_and_order() {
        let mut delta = vec![
            json!({"note":"风起了,这是一个超过四十個字的備註內容用來測試截斷功能是否正常運作啊啊啊","chapter":"Ch. 5","status":"死亡","category":"人物","aliases":"小方、阿明、小方","name":"方明","id":"e1","record_type":"實體"}),
            json!({"record_type":"foreshadowing","id":"F1","title":"灯","status":"未回收","chapter":3.0,"related_entities":"E1","note":"來歷"}),
        ];
        let fixes = normalize_delta(ResolvedConfig::default().l1.short_field_max, &mut delta);
        // 依章號排序，伏筆在前。
        assert_eq!(delta[0]["id"], "F001");
        assert_eq!(delta[0]["status"], "未解");
        assert_eq!(delta[0]["related_entities"], json!(["E001"]));
        assert_eq!(delta[1]["id"], "E001");
        assert_eq!(delta[1]["record_type"], "entity");
        assert_eq!(delta[1]["status"], "dead");
        assert_eq!(delta[1]["category"], "character");
        assert_eq!(delta[1]["chapter"], 5);
        assert_eq!(delta[1]["aliases"], json!(["小方", "阿明"]));
        assert!(delta[1]["note"].as_str().unwrap().chars().count() <= 40);
        assert!(delta[1]["note"].as_str().unwrap().starts_with("風起了，"));
        // 欄位順序為契約順序。
        let keys: Vec<&String> = delta[1].as_object().unwrap().keys().collect();
        assert_eq!(keys[0], "record_type");
        assert_eq!(keys[1], "id");
        assert!(!fixes.is_empty());
    }
}
