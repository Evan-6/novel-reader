//! 階段調度。status 與 next 派發、L1.5 分篇視窗、L2 packet 與 finish、
//! L3 merge、recap 重建，以及 bounded 與 search 輔助查詢。
//! 行為逐函數對照 Python 版 stages.py，命令字串改為 novel-reader 執行檔。
//! manifest、progress、index、quotes 一律經 schema 強型別契約讀寫，
//! Value 只保留在 JSON 輸出與 packet 組裝。

use anyhow::{Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use crate::config::ResolvedConfig;
use crate::memory::{MEMORY_PACK, dormant_thread, memory_pack};
use crate::schema::{
    self, ArcRecord, BatchStatus, EntityRecord, IndexRecord, Manifest, Progress, QuoteRecord,
    ThreadRecord,
};
use crate::verify::{ENTITY, QUOTES, THREAD, archive};

pub const MASTER: &str = "accepted/L2_arcs/master_quotes_index.md";
pub const ARCS: &str = "accepted/L1_5/arcs.md";

fn chapter_total(manifest: &Manifest) -> usize {
    manifest.chapters.len()
}

fn window_due(cfg: &ResolvedConfig, manifest: &Manifest, progress: &Progress, end: usize) -> bool {
    let window_end = progress.window_end() as usize;
    end > window_end
        && (end - window_end >= cfg.state.window_chapters as usize
            || end == chapter_total(manifest))
}

pub fn slice_path(i: usize) -> String {
    format!("accepted/L1_slices/L1_batch_{i:03}.md")
}

pub fn arc_path(i: usize) -> String {
    format!("accepted/L2_arcs/arc_{i:02}.md")
}

/// batch 檔分段讀取參數。每段至多 40 行且至多約 24 KiB，
/// 長行書只看行數會被讀取工具的容量上限截斷造成行號跳號。
pub fn read_segments(text: &str) -> Vec<Value> {
    let mut segments = Vec::new();
    let mut offset = 1usize;
    let mut lines = 0usize;
    let mut bytes = 0usize;
    for line in text.lines() {
        let width = line.len() + 1;
        if lines > 0 && (lines >= 40 || bytes + width > 24 * 1024) {
            segments.push(json!({"offset": offset, "limit": lines}));
            offset += lines;
            lines = 0;
            bytes = 0;
        }
        lines += 1;
        bytes += width;
    }
    if lines > 0 {
        segments.push(json!({"offset": offset, "limit": lines}));
    }
    segments
}

/// 連續已驗收批次覆蓋的最後章號，遇未驗收批次即停。
pub fn verified_through(manifest: &Manifest, progress: &Progress) -> usize {
    let mut end = 0;
    for batch in &manifest.batches {
        if progress.l1_status(batch.id) != Some(BatchStatus::Verified) {
            break;
        }
        end = batch.end as usize;
    }
    end
}

pub fn status(cfg: &ResolvedConfig) -> Result<()> {
    let progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    let end = verified_through(&manifest, &progress);
    let pending = manifest.batches.iter().find(|b| b.start as usize > end);
    let next = match pending {
        Some(batch) => {
            let mut next = serde_json::to_value(batch)?;
            next["status"] = match progress.l1_status(batch.id) {
                Some(status) => json!(status.as_str()),
                None => Value::Null,
            };
            next
        }
        None => Value::Null,
    };
    let data = json!({
        "chapters": chapter_total(&manifest),
        "verified_through": end,
        "next": next,
        "window_due": window_due(cfg, &manifest, &progress, end),
        "L2": progress.l2,
        "L3": progress.l3,
    });
    print!("{}", schema::dump(&data));
    Ok(())
}

/// 印出下一批 L1 的派發參數，調度者不必再從文件拼參數。
pub fn dispatch(cfg: &ResolvedConfig, print_output: bool) -> Result<Value> {
    let progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    let end = verified_through(&manifest, &progress);
    let pending = manifest
        .batches
        .iter()
        .find(|b| progress.l1_status(b.id) != Some(BatchStatus::Verified))
        .cloned();
    let Some(pending) = pending else {
        let data = json!({
            "next": Value::Null,
            "verified_through": end,
            "window_due": window_due(cfg, &manifest, &progress, end),
        });
        if print_output {
            print!("{}", schema::dump(&data));
        }
        return Ok(data);
    };
    let i = pending.id as usize;
    let start = pending.start as usize;
    let stop = pending.end as usize;

    // 正文章號對照，story 為 false 者不計入正文序號。
    let mut story_no: HashMap<usize, usize> = HashMap::new();
    let mut count = 0;
    for (offset, chapter) in manifest.chapters.iter().enumerate() {
        if chapter.story {
            count += 1;
            story_no.insert(offset + 1, count);
        }
    }

    let entity_rows: Vec<EntityRecord> = schema::rows_typed(ENTITY)?;
    let thread_rows: Vec<ThreadRecord> = schema::rows_typed(THREAD)?;
    let mut latest: HashMap<String, &EntityRecord> = HashMap::new();
    for row in &entity_rows {
        latest.insert(row.id.clone(), row);
    }

    let active_line = Regex::new(r"^- (E\d{3,}) ").unwrap();
    let mut active_ids: Vec<String> = Vec::new();
    let mut in_active = false;
    for line in schema::read("state/rolling_state.md")?.lines() {
        if line.starts_with("# ") {
            in_active = line == "# Active";
        } else if in_active && let Some(hit) = active_line.captures(line) {
            active_ids.push(hit[1].to_string());
        }
    }
    // 綁定活躍未解或部分回收伏筆的實體強制保留，避免精簡狀態後造新 ID。
    // 休眠伏筆綁定的實體不再強制保留，除非已在 rolling state Active。
    let mut thread_order: Vec<String> = Vec::new();
    let mut thread_latest: HashMap<String, &ThreadRecord> = HashMap::new();
    for row in &thread_rows {
        if !thread_latest.contains_key(&row.id) {
            thread_order.push(row.id.clone());
        }
        thread_latest.insert(row.id.clone(), row);
    }
    for id in &thread_order {
        let thread = thread_latest[id];
        if matches!(thread.status.as_str(), "未解" | "部分回收")
            && !dormant_thread(&cfg.state, thread, Some(start))
        {
            for entity in &thread.related_entities {
                if !active_ids.contains(entity) {
                    active_ids.push(entity.clone());
                }
            }
        }
    }
    let active_entities: Vec<Value> = active_ids
        .iter()
        .filter_map(|id| latest.get(id))
        .map(|row| {
            json!({
                "id": row.id,
                "name": row.name,
                "aliases": row.aliases,
                "category": row.category,
                "status": row.status,
            })
        })
        .collect();

    let source_text = schema::read(&format!("batches/batch_{i:03}.txt"))?;
    let pack = memory_pack(
        &cfg.state,
        &active_ids,
        &entity_rows,
        &thread_rows,
        Some(i),
        Some(start),
        &source_text,
    )?;
    let batch_lines = source_text.lines().count();
    let batch_hanzi = crate::text::hanzi_count(&source_text);
    let skeleton_max = cfg.l1.skeleton_limit(batch_hanzi);
    let segments = read_segments(&source_text);
    let story_span: Vec<usize> = (start..=stop)
        .filter_map(|n| story_no.get(&n).copied())
        .collect();
    let non_story: Vec<usize> = (start..=stop)
        .filter(|n| !story_no.contains_key(n))
        .collect();
    let note = if non_story.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = non_story.iter().map(usize::to_string).collect();
        format!(
            "Ch. {} 為非正文章節，只確認存在，不計入劇情、人物、伏筆或索引。",
            list.join("、")
        )
    };
    let offsets: Vec<String> = segments
        .iter()
        .map(|s| format!("{}:{}", s["offset"], s["limit"]))
        .collect();
    let brief = format!(
        "你是 L1 閱讀子代理，只做 Batch {i:03}，規範章號 Ch. {start} - {stop}。{note}\
         固定三輪。第一輪平行讀入 prompts/L1_subagent_prompt.md、\
         state/rolling_state.md、{MEMORY_PACK} 與 batch 檔共 {batch_lines} 行，\
         分 {} 段，offset:limit 依序 {}。\
         人物與伏筆狀態以記憶包卡片為準，rolling state 只看局勢總覽。\
         實體 ID 優先沿用派發資料 active_entities 的清單，\
         查不到才跑 novel-reader lookup entity 名稱，不要整份 grep index。\
         第二輪只寫一個條目檔 staging/L1_batch_{i:03}.entries.json，不要手寫 MD，程式組裝切片、state 與 delta。本批骨架上限 {skeleton_max} 漢字，批次原文 {batch_hanzi} 漢字，preset {}，引文 {} 到 {} 則，rolling state 目標 {} bytes、硬限 {} bytes，上限由程式依書級快照與批次字數給，不要自己猜。\
         第三輪跑 novel-reader verify {i} --selfcheck 並修正剩餘問題。\
         劇透上限 Ch. {stop}，禁止逐行逐章重讀 batch，不執行 publish。\
         完成後回報已讀章號與 batch 檔最後行號，並附 verify --selfcheck 原始輸出尾段，\
         統計以 verify 輸出為準，不貼正文。",
        segments.len(),
        offsets.join("、"),
        cfg.preset.name(),
        cfg.l1.quotes_min,
        cfg.l1.quotes_max,
        cfg.state.state_target_bytes,
        cfg.state.state_hard_bytes,
    );
    let data = json!({
        "next": {
            "stage": "L1",
            "batch": i,
            "status": progress.l1_status(pending.id).map(|s| s.as_str()),
            "start": start,
            "end": stop,
            "story_start": story_span.first().copied(),
            "story_end": story_span.last().copied(),
            "non_story_chapters": non_story,
            "active_entities": active_entities,
            "memory_pack": pack,
            "spoiler_cap_chapter": stop,
            "prompt": "prompts/L1_subagent_prompt.md",
            "read": [
                "state/rolling_state.md",
                MEMORY_PACK,
                format!("batches/batch_{i:03}.txt"),
            ],
            "read_segments": segments,
            "write": [
                crate::entries::entries_path(i),
            ],
            "verify_command": format!(
                "novel-reader verify {i} --selfcheck && novel-reader verify {i}"
            ),
            "publish_command": format!("novel-reader verify {i} --fix --publish"),
            "brief": brief,
        }
    });
    if print_output {
        print!("{}", schema::dump(&data));
    }
    Ok(data)
}

/// 從既有 accepted slices 重建 state/recap.md，供舊書目錄補建。
pub fn recap() -> Result<usize> {
    let manifest = schema::load_manifest()?;
    let mut parts: Vec<String> = Vec::new();
    for batch in &manifest.batches {
        let path = slice_path(batch.id as usize);
        if !Path::new(&path).exists() {
            continue;
        }
        let content = schema::read(&path)?;
        let mut head = content.lines();
        let title_line = head.next().unwrap_or_default();
        let Some(skeleton_line) = head.next() else {
            bail!("{path} 缺少骨架行");
        };
        parts.push(format!(
            "## Batch {:03} Ch. {} - {}\n{title_line}\n{skeleton_line}\n",
            batch.id, batch.start, batch.end,
        ));
    }
    schema::write_document("state/recap.md", &parts.join("\n"))?;
    println!("{} batches in state/recap.md", parts.len());
    Ok(parts.len())
}

/// 產出分篇視窗素材，取未定篇區間內每批切片前三行。
pub fn window(cfg: &ResolvedConfig) -> Result<()> {
    let progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    let end = verified_through(&manifest, &progress);
    schema::check(window_due(cfg, &manifest, &progress, end), "未達分篇視窗")?;
    let start = 1 + progress
        .arcs()
        .iter()
        .filter(|a| a.status == "final")
        .map(|a| a.end as usize)
        .max()
        .unwrap_or_default();
    let mut parts = vec![format!("Ch. {start} - {end}")];
    for batch in &manifest.batches {
        if batch.start as usize <= end && batch.end as usize >= start {
            let slice = schema::read(&slice_path(batch.id as usize))?;
            parts.push(slice.lines().take(3).collect::<Vec<_>>().join("\n"));
        }
    }
    schema::write_document("staging/window.md", &parts.join("\n\n")).map(|_| ())
}

/// 驗證 staging/arcs.md 分篇表並發布，已定篇章不可改動。
pub fn arcs(cfg: &ResolvedConfig) -> Result<()> {
    let mut progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    let end = verified_through(&manifest, &progress);
    window(cfg)?;
    let table = crate::text::normalize(&schema::read("staging/arcs.md")?);
    let old: Vec<ArcRecord> = progress
        .arcs()
        .iter()
        .filter(|a| a.status == "final")
        .cloned()
        .collect();
    let span_pattern = Regex::new(r"^Ch\.?\s*(\d+)\s*-\s*(\d+)$").unwrap();
    let mut result: Vec<ArcRecord> = Vec::new();
    let mut start = 1usize;
    for row in table.trim().lines().skip(2) {
        let cells: Vec<String> = row
            .trim()
            .trim_matches('|')
            .split('|')
            .map(|cell| cell.trim().to_string())
            .collect();
        schema::check(
            cells.len() == 5 && cells.iter().all(|cell| !cell.is_empty()),
            "分篇表欄位錯誤",
        )?;
        let (name, span, reason, conflict, status) = (
            cells[0].clone(),
            cells[1].clone(),
            cells[2].clone(),
            cells[3].clone(),
            cells[4].clone(),
        );
        let i = result.len() + 1;
        let matched = span_pattern.captures(&span);
        let span_start = matched
            .as_ref()
            .map(|m| m[1].parse::<usize>().unwrap_or_default());
        let stop = matched
            .as_ref()
            .map(|m| m[2].parse::<usize>().unwrap_or_default())
            .unwrap_or_default();
        // 編號寫法與狀態同義詞由程式修，名稱主題保留子代理原意。
        let name = {
            let theme = name
                .trim_start_matches("Arc")
                .trim_start_matches(|c: char| c.is_ascii_digit() || c.is_whitespace())
                .trim_start_matches(['・', '·', '-', '：', ':'])
                .trim();
            format!("Arc {i:02}・{theme}")
        };
        let status = match status.as_str() {
            "final" | "定稿" | "已定" | "完成" => "final".to_string(),
            "provisional" | "暫定" | "未定" => "provisional".to_string(),
            other => other.to_string(),
        };
        schema::check(
            span_start == Some(start) && start <= stop && stop <= end,
            format!("分篇區間不連續，期望 Ch. {start} 起，實際 {span}"),
        )?;
        schema::check(
            status == "final" || (status == "provisional" && stop == end),
            "未定篇只限末段，狀態須為 final 或 provisional",
        )?;
        result.push(ArcRecord {
            id: i as u64,
            name,
            start: start as u64,
            end: stop as u64,
            status: status.clone(),
            reason,
            conflict,
            extra: BTreeMap::new(),
        });
        start = stop + 1;
        if status == "final" && progress.l2_status(i as u64).is_none() {
            progress
                .l2
                .get_or_insert_with(BTreeMap::new)
                .insert(i.to_string(), "pending".to_string());
        }
    }
    schema::check(
        start == end + 1 && result.len() >= old.len() && result[..old.len()] == old[..],
        "視窗不完整或已定篇章被改動",
    )?;
    progress.arcs = Some(result);
    progress.window_end = Some(end as u64);
    progress.l1_5 = Some("verified".to_string());
    let mut changes = BTreeMap::from([(ARCS.to_string(), canonical_arcs_table(progress.arcs()))]);
    schema::publish(&mut changes, &progress)
}

/// 界內素材包。完整覆蓋且已驗收的批次給切片，其餘區間列入 reread。
/// index 只取界內紀錄，引文逐句複驗座標，跨界批次引文去除語意欄位。
pub fn bounded(start: usize, end: usize) -> Result<Value> {
    let manifest = schema::load_manifest()?;
    let progress = schema::current()?;
    schema::check(
        1 <= start && start <= end && end <= chapter_total(&manifest),
        "範圍越界",
    )?;
    let mut pieces: Vec<String> = Vec::new();
    let mut partial: Vec<Value> = Vec::new();
    for batch in &manifest.batches {
        let lo = start.max(batch.start as usize);
        let hi = end.min(batch.end as usize);
        if hi < lo {
            continue;
        }
        if lo == batch.start as usize
            && hi == batch.end as usize
            && progress.l1_status(batch.id) == Some(BatchStatus::Verified)
        {
            pieces.push(schema::read(&slice_path(batch.id as usize))?);
        } else {
            partial.push(json!([lo, hi]));
        }
    }
    let mut index: Vec<IndexRecord> = Vec::new();
    for row in schema::rows_typed::<EntityRecord>(ENTITY)? {
        if row.chapter <= end as u64 {
            index.push(IndexRecord::Entity(row));
        }
    }
    for row in schema::rows_typed::<ThreadRecord>(THREAD)? {
        if row.chapter <= end as u64 {
            index.push(IndexRecord::Thread(row));
        }
    }
    let batches = &manifest.batches;
    let mut quotes: Vec<QuoteRecord> = Vec::new();
    let mut source = None;
    for mut quote in schema::rows_typed::<QuoteRecord>(QUOTES)?
        .into_iter()
        .filter(|q| start as u64 <= q.chapter_id && q.chapter_id <= end as u64)
    {
        let raw = match &source {
            Some(raw) => raw,
            None => source.insert(schema::original(&manifest)?),
        };
        schema::validate_quote(raw, &manifest, &quote)?;
        let batch = quote.batch.unwrap_or_default() as usize;
        schema::check(1 <= batch && batch <= batches.len(), "引文批次越界")?;
        if batches[batch - 1].end > end as u64 {
            quote.speaker = None;
            quote.context = None;
            quote.purpose = None;
        }
        quotes.push(quote);
    }
    Ok(json!({
        "start": start,
        "end": end,
        "index": index,
        "quotes": quotes,
        "slices": pieces,
        "reread": partial,
    }))
}

/// 取下一個待分析的 final 篇章，前篇未驗收或本篇非 pending 即錯誤。
pub fn arc(i: usize, progress: &Progress) -> Result<ArcRecord> {
    let arcs = progress.arcs();
    schema::check(
        1 <= i
            && i <= arcs.len()
            && progress.l2_status(i as u64) == Some("pending")
            && (1..i).all(|j| progress.l2_status(j as u64) == Some("verified")),
        "非下一個 final 篇章",
    )?;
    Ok(arcs[i - 1].clone())
}

pub fn packet(i: usize) -> Result<()> {
    let progress = schema::current()?;
    let arc = arc(i, &progress)?;
    let mut data = bounded(arc.start as usize, arc.end as usize)?;
    data["name"] = json!(arc.name);
    data["previous"] = if i > 1 {
        json!(schema::read(&arc_path(i - 1))?)
    } else {
        json!("")
    };
    data["master"] = json!(schema::read(MASTER)?);
    schema::write_document(&format!("staging/packet_{i:02}.json"), &schema::dump(&data)).map(|_| ())
}

/// 驗證篇章分析格式與錨點，精選引文佔位符以原文複驗後填入並發布。
pub fn finish(cfg: &ResolvedConfig, i: usize) -> Result<()> {
    let mut progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    let arc = arc(i, &progress)?;
    let raw_report = schema::read(&format!("staging/arc_{i:02}.md"))?;
    let report = normalize_arc_report(&raw_report, &arc);
    if report != raw_report {
        schema::write_document(&format!("staging/arc_{i:02}.md"), &report)?;
        println!("FIX L2 篇章已正規化字形、標題與節標題格式");
    }
    let sections = Regex::new(r"(?m)^### (\d+)\.").unwrap();
    let numbers: Vec<&str> = sections
        .captures_iter(&report)
        .map(|hit| hit.get(1).unwrap().as_str())
        .collect();
    schema::check(
        report.starts_with(&format!(
            "## 篇章分析：{}（Ch. {} - {}）\n",
            arc.name, arc.start, arc.end,
        )) && numbers == ["1", "2", "3", "4", "5"],
        "篇章格式錯誤",
    )?;
    let anchor = Regex::new(r"Ch\.\s*(\d+)(?:\s*[-–]\s*(\d+))?").unwrap();
    for hit in anchor.captures_iter(&report) {
        let from: usize = hit[1].parse().unwrap_or_default();
        let to: usize = hit
            .get(2)
            .map(|m| m.as_str().parse().unwrap_or_default())
            .unwrap_or(from);
        schema::check(
            1 <= from && from <= to && to <= arc.end as usize,
            "篇章錨點超界",
        )?;
    }

    let mut quotes: HashMap<String, QuoteRecord> = HashMap::new();
    for quote in schema::rows_typed::<QuoteRecord>(QUOTES)? {
        quotes.insert(quote.id.clone().unwrap_or_default(), quote);
    }
    let Some((body, tail)) = report.split_once("### 5.") else {
        bail!("篇章格式錯誤");
    };
    let Some((title, items_text)) = tail.split_once('\n') else {
        bail!("精選引文格式錯誤");
    };
    let pattern = Regex::new(r"(?m)^- \{\{(Q\d+-\d+)\}\} (.+)$").unwrap();
    schema::check(
        pattern.replace_all(items_text, "").trim().is_empty(),
        "精選引文格式錯誤",
    )?;

    let mut selected: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut filled = String::new();
    let mut cursor = 0;
    let raw = schema::original(&manifest)?;
    for hit in pattern.captures_iter(items_text) {
        let whole = hit.get(0).unwrap();
        let key = hit[1].to_string();
        schema::check(
            quotes.contains_key(&key) && !seen.contains(&key),
            "引文重複或越界",
        )?;
        let quote = &quotes[&key];
        schema::validate_quote(&raw, &manifest, quote)?;
        seen.insert(key.clone());
        selected.push(key.clone());
        filled.push_str(&items_text[cursor..whole.start()]);
        filled.push_str(&format!(
            "- 「{}」（Ch. {}｜L1_batch_{:03}｜{}｜{}）",
            quote.text,
            quote.chapter_id,
            quote.batch.unwrap_or_default(),
            key,
            &hit[2],
        ));
        cursor = whole.end();
    }
    filled.push_str(&items_text[cursor..]);
    schema::check((3..=5).contains(&selected.len()), "精選 3–5 句")?;
    let report = format!("{body}### 5.{title}\n{filled}");

    let mut last: BTreeMap<String, IndexRecord> = BTreeMap::new();
    for row in schema::rows_typed::<EntityRecord>(ENTITY)? {
        last.insert(row.id.clone(), IndexRecord::Entity(row));
    }
    for row in schema::rows_typed::<ThreadRecord>(THREAD)? {
        last.insert(row.id.clone(), IndexRecord::Thread(row));
    }
    let state = archive(
        &cfg.state,
        &schema::read("state/rolling_state.md")?,
        &last,
        &BTreeMap::new(),
        &manifest,
        0,
        true,
    )?;
    progress
        .l2
        .get_or_insert_with(BTreeMap::new)
        .insert(i.to_string(), "verified".to_string());
    let master = format!("{}\n## {}\n{filled}\n", schema::read(MASTER)?, arc.name);
    let mut changes = BTreeMap::from([
        (arc_path(i), report),
        (MASTER.to_string(), master),
        ("state/rolling_state.md".to_string(), state),
    ]);
    schema::publish(&mut changes, &progress)
}

/// L2 篇章格式正規化：字形標點、篇章標題與五節標題由程式重建，
/// 引文佔位符間距統一。內容不增刪，修不了的留給 finish 報錯。
fn normalize_arc_report(report: &str, arc: &ArcRecord) -> String {
    let normalized = crate::text::normalize(report);
    let section_re = Regex::new(r"(?m)^#{2,4}\s*(\d+)\s*[.、．。]\s*(.+)$").unwrap();
    let mut lines: Vec<String> = Vec::new();
    for line in normalized.lines() {
        if line.starts_with("## 篇章分析") {
            continue;
        }
        if let Some(caps) = section_re.captures(line.trim()) {
            lines.push(format!("### {}. {}", &caps[1], caps[2].trim()));
        } else {
            lines.push(line.to_string());
        }
    }
    let placeholder_re = Regex::new(r"^\s*[-*•]\s*\{\{\s*(Q\d+-\d+)\s*\}\}\s*(.+)$").unwrap();
    let lines: Vec<String> = lines
        .iter()
        .map(|line| match placeholder_re.captures(line) {
            Some(caps) => format!("- {{{{{}}}}} {}", &caps[1], caps[2].trim()),
            None => line.clone(),
        })
        .collect();
    format!(
        "## 篇章分析：{}（Ch. {} - {}）\n{}\n",
        arc.name,
        arc.start,
        arc.end,
        lines.join("\n").trim()
    )
}

/// 全篇驗收後合併 L2 篇章與 L3 專題為總檔。
pub fn merge() -> Result<()> {
    let mut progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    // provisional 末篇不入 L2，也不擋 L3。總檔只合併 final 篇，
    // 末端未完在總檔註明，避免連載中或範圍截斷的書永遠無法收尾。
    let final_arcs: Vec<_> = progress
        .arcs()
        .iter()
        .filter(|a| a.status == "final")
        .cloned()
        .collect();
    schema::check(
        progress.arcs.is_some()
            && progress.window_end() as usize == chapter_total(&manifest)
            && !final_arcs.is_empty()
            && final_arcs
                .iter()
                .all(|a| progress.l2_status(a.id) == Some("verified")),
        "仍有未完成篇章",
    )?;
    let mut parts: Vec<String> = Vec::new();
    for arc in &final_arcs {
        parts.push(schema::read(&arc_path(arc.id as usize))?);
    }
    for arc in progress.arcs().iter().filter(|a| a.status != "final") {
        parts.push(format!(
            "## 未完篇章：{}（Ch. {} - {}）\n\n本篇為 provisional，尚未完結，未入 L2 分析。核心衝突：{}",
            arc.name, arc.start, arc.end, arc.conflict
        ));
    }
    let mut topics: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir("accepted/L3_master") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("topic_") && name.ends_with(".md") {
                topics.push(format!("accepted/L3_master/{name}"));
            }
        }
    }
    topics.sort();
    for topic in topics {
        parts.push(schema::read(&topic)?);
    }
    progress.l3 = Some("verified".to_string());
    let mut changes = BTreeMap::from([(
        "accepted/L3_master/master_arc_analysis.md".to_string(),
        parts.join("\n\n"),
    )]);
    schema::publish(&mut changes, &progress)
}

/// 彙總報告統一由程式產生：取 recap 對應批段落組裝，
/// 標題、批號與章號範圍格式由程式保證，不靠調度者手拼。
pub fn report(from: usize, to: usize) -> Result<String> {
    let manifest = schema::load_manifest()?;
    schema::check(
        1 <= from && from <= to && to <= manifest.batches.len(),
        "報告批號範圍越界",
    )?;
    let recap = schema::read("state/recap.md")?;
    let mut parts: Vec<String> = Vec::new();
    for batch in from..=to {
        let marker = format!("## Batch {batch:03} ");
        let Some(start) = recap.find(&marker) else {
            bail!("recap 缺 Batch {batch:03} 段落，先跑 stages recap 重建");
        };
        let rest = &recap[start..];
        let end = rest[marker.len()..]
            .find("\n## Batch ")
            .map(|pos| marker.len() + pos)
            .unwrap_or(rest.len());
        parts.push(rest[..end].trim().to_string());
    }
    let first = &manifest.batches[from - 1];
    let last = &manifest.batches[to - 1];
    let content = format!(
        "# L1 彙總報告 Batch {from:03}-{to:03}（Ch. {} - {}）\n\n{}\n",
        first.start,
        last.end,
        parts.join("\n\n")
    );
    let path = format!("reports/L1_batch_{from:03}-{to:03}.md");
    schema::write_document(&path, &content)?;
    println!("{path}");
    Ok(path)
}

/// 分篇表正規化重建：欄位間距、章號寫法與狀態同義詞統一，
/// 發布的是程式重建的表格，不是子代理手拼原文。
fn canonical_arcs_table(arcs: &[ArcRecord]) -> String {
    let mut out = String::from(
        "| Arc ID 與主題命名 | 章節區間 | 切分依據 | 核心衝突一句話概括 | 狀態 |\n| :--- | :--- | :--- | :--- | :--- |\n",
    );
    for arc in arcs {
        out.push_str(&format!(
            "| {} | Ch. {} - {} | {} | {} | {} |\n",
            arc.name, arc.start, arc.end, arc.reason, arc.conflict, arc.status
        ));
    }
    out
}

/// 界內關鍵字檢索，逐章核對章檔雜湊與批次檔一致後印出命中行。
pub fn search(start: usize, end: usize, word: &str) -> Result<()> {
    let manifest = schema::load_manifest()?;
    schema::check(
        1 <= start && start <= end && end <= chapter_total(&manifest),
        "範圍越界",
    )?;
    for batch in &manifest.batches {
        if (batch.end as usize) < start || batch.start as usize > end {
            continue;
        }
        let batch_content = schema::batch_text(batch)?;
        let lo = start.max(batch.start as usize);
        let hi = end.min(batch.end as usize);
        for n in lo..=hi {
            let chapter_text = schema::read(&format!("chapters/ch_{n:04}.txt"))?;
            schema::check(
                schema::digest(chapter_text.as_bytes())
                    == manifest.chapters[n - 1].sha.as_deref().unwrap_or_default()
                    && batch_content.contains(&chapter_text),
                "章檔已變更",
            )?;
            for line in chapter_text.lines() {
                if line.contains(word) {
                    println!("{n} {line}");
                }
            }
        }
    }
    Ok(())
}

/// stages 子命令分派，packet 與 finish 需要篇號參數。
pub fn run(cfg: &ResolvedConfig, cmd: &str, arg: Option<usize>) -> Result<()> {
    match cmd {
        "status" => status(cfg),
        "next" => dispatch(cfg, true).map(|_| ()),
        "window" => window(cfg),
        "arcs" => arcs(cfg),
        "packet" => packet(arg.ok_or_else(|| anyhow::anyhow!("packet 需要篇號"))?),
        "finish" => finish(cfg, arg.ok_or_else(|| anyhow::anyhow!("finish 需要篇號"))?),
        "merge" => merge(),
        "recap" => recap().map(|_| ()),
        other => bail!("未知 stages 子命令 {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_segments_steps() {
        assert!(read_segments("").is_empty());
        assert_eq!(
            read_segments("甲\n"),
            vec![json!({"offset": 1, "limit": 1})]
        );
        let short = "甲\n".repeat(80);
        assert_eq!(
            read_segments(&short),
            vec![
                json!({"offset": 1, "limit": 40}),
                json!({"offset": 41, "limit": 40}),
            ]
        );
        // 長行依位元組預算切段，不只看行數。
        let long = format!("{}\n", "甲".repeat(500)).repeat(40);
        let segs = read_segments(&long);
        assert!(segs.len() > 1);
        assert_eq!(segs[0]["offset"], 1);
        let total: u64 = segs.iter().map(|s| s["limit"].as_u64().unwrap()).sum();
        assert_eq!(total, 40);
    }

    #[test]
    fn paths_and_verified_through() {
        assert_eq!(slice_path(3), "accepted/L1_slices/L1_batch_003.md");
        assert_eq!(arc_path(12), "accepted/L2_arcs/arc_12.md");
        let manifest: Manifest = serde_json::from_str(
            r#"{"path":"raw/book.txt","sha":"x","encoding":"utf8","chapters":[],"batches":[
                {"id":1,"start":1,"end":20,"size":20,"sha":"a"},
                {"id":2,"start":21,"end":40,"size":20,"sha":"b"},
                {"id":3,"start":41,"end":60,"size":20,"sha":"c"}
            ]}"#,
        )
        .unwrap();
        let progress: Progress =
            serde_json::from_str(r#"{"L1":{"1":"verified","2":"pending","3":"verified"}}"#)
                .unwrap();
        assert_eq!(verified_through(&manifest, &progress), 20);
    }
}
