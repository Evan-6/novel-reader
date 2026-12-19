//! L1 條目組裝。子代理只交結構化條目 JSON，程式組裝切片、rolling state
//! 與 index delta 三個候選檔，欄位順序、標點、換行與字形全由程式保證。
//! 格式錯誤在源頭擋下，不靠事後修復猜測。

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

use crate::config::L1BudgetConfig;
use crate::schema;
use crate::text;
use crate::verify;

pub fn entries_path(batch: usize) -> String {
    format!("staging/L1_batch_{batch:03}.entries.json")
}

pub fn entries_exist(batch: usize) -> bool {
    Path::new(&entries_path(batch)).exists()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteEntry {
    pub text: String,
    pub chapter: i64,
    pub speaker: String,
    pub context: String,
    pub purpose: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExitEntry {
    pub id: String,
    pub name: String,
    pub chapter: i64,
    pub kind: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub permanent: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub leave_stage: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// 與本批主線無直接因果連結的孤立片段，序章、間章、換視角斷章等。
/// 章節覆蓋門檻下，每章不是進骨架就是在此留一筆事件描述，
/// 不得靜默蒸發。描述由下游素材包組裝器讀入，見 summary evidence。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnlinkedFragment {
    pub chapter: i64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateEntry {
    pub id: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadStateEntry {
    pub id: String,
    pub status: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateEntries {
    #[serde(default)]
    pub meta: Vec<StateEntry>,
    #[serde(default)]
    pub recap: Vec<StateEntry>,
    #[serde(default)]
    pub motifs: Vec<StateEntry>,
    #[serde(default)]
    pub active: Vec<StateEntry>,
    #[serde(default)]
    pub threads: Vec<ThreadStateEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct L1Entries {
    pub batch: usize,
    pub title: String,
    pub skeleton: String,
    pub breakpoint: String,
    pub motif: String,
    pub mirror: String,
    pub callback: String,
    pub quotes: Vec<QuoteEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unlinked_fragments: Vec<UnlinkedFragment>,
    #[serde(default)]
    pub exits: Vec<ExitEntry>,
    pub doubts: String,
    #[serde(default)]
    pub state: StateEntries,
    #[serde(default)]
    pub delta: Vec<Value>,
}

/// 單行欄位正規化：四分法閘門、標點統一、空白壓成一格。換行由程式模板保證，
/// 條目內容不帶版面。
fn line(value: &str) -> String {
    text::normalize(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// 英文詞條偵測。分析文字應為中文，混入的英文詞多半是子代理失控產物。
/// 例外只有三類：證據標籤與模板詞、本批原文實際出現的專名、全大寫縮寫。
/// 不硬編碼任何題材詞彙，專名以原文為準。
fn foreign_tokens(value: &str, batch_text: &str) -> Vec<String> {
    const ALLOWED: [&str; 5] = ["FACT", "INFERENCE", "HYPOTHESIS", "Delta", "Ch"];
    let mut found: Vec<String> = Vec::new();
    let mut token = String::new();
    let flush = |token: &mut String, found: &mut Vec<String>| {
        if token.chars().count() >= 2 {
            let word = token.clone();
            let acronym = word.chars().all(|c| c.is_ascii_uppercase()) && word.len() <= 5;
            if !ALLOWED.contains(&word.as_str())
                && !acronym
                && !batch_text.contains(&word)
                && !found.contains(&word)
            {
                found.push(word);
            }
        }
        token.clear();
    };
    for c in value.chars() {
        if c.is_ascii_alphabetic() {
            token.push(c);
        } else {
            flush(&mut token, &mut found);
        }
    }
    flush(&mut token, &mut found);
    // 其他文字系統同理，原文明確出現者除外。引文原句不經此檢查。
    for c in value.chars() {
        let foreign_script = matches!(c as u32,
0x3040..=0x30FF | 0xAC00..=0xD7AF | 0x0400..=0x04FF);
        if foreign_script && !batch_text.contains(c) {
            let word = c.to_string();
            if !found.contains(&word) {
                found.push(word);
            }
        }
    }
    found
}

fn check_foreign(field: &str, value: &str, batch_text: &str, errors: &mut Vec<String>) {
    // 一對多簡體字嚴禁盲轉，標位置退回依語意改繁體。
    for (at, c) in text::ambiguous_positions(value) {
        errors.push(format!(
            "{field} 第 {at} 字「{c}」為一對多簡體字，程式不盲轉，請依語意改寫為繁體後重交"
        ));
    }
    for token in foreign_tokens(value, batch_text) {
        errors.push(format!(
            "{field} 混入非中文詞條「{token}」，請改寫為中文。本批原文實際出現的專名可保留原拼寫"
        ));
    }
}

fn check_field(
    field: &str,
    value: &str,
    max_hanzi: usize,
    batch_text: &str,
    errors: &mut Vec<String>,
) {
    if value.trim().is_empty() {
        errors.push(format!("{field} 不可為空，無內容明寫無"));
    }
    let hanzi = text::hanzi_count(value);
    if hanzi > max_hanzi {
        errors.push(format!(
            "{field} {hanzi} 漢字，超過上限 {max_hanzi}，請刪次要支線與修飾後重交，程式不會截斷內容"
        ));
    }
    check_foreign(field, value, batch_text, errors);
}

fn valid_id(id: &str, prefix: char) -> bool {
    id.starts_with(prefix) && id.len() > 3 && id[1..].chars().all(|c| c.is_ascii_digit())
}

/// 骨架句末章號引註涵蓋的章號範圍。只認（Ch. N）與（Ch. N-M）
/// 兩種標記，與摘要引註格式一致，不猜其他寫法。
fn skeleton_chapter_ranges(skeleton: &str) -> Vec<(i64, i64)> {
    let mut ranges = Vec::new();
    let mut rest = skeleton;
    while let Some(pos) = rest.find("Ch.") {
        rest = &rest[pos + 3..];
        let rest_trimmed = rest.trim_start();
        let digits: String = rest_trimmed
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let Ok(first) = digits.parse::<i64>() else {
            continue;
        };
        let after = rest_trimmed[digits.len()..].trim_start();
        let mut last = first;
        if let Some(tail) = after.strip_prefix(['-', '–', '—']) {
            let tail = tail.trim_start();
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(value) = digits.parse::<i64>() {
                last = value;
            }
        }
        if first >= 1 && last >= first {
            ranges.push((first, last));
        }
    }
    ranges
}

/// 本批正文章號清單，覆蓋門檻只算正文，非正文章不要求骨架。
pub fn story_chapters(manifest: &schema::Manifest, start: i64, end: i64) -> Vec<i64> {
    manifest
        .chapters
        .iter()
        .enumerate()
        .filter(|(index, chapter)| chapter.story && (start..=end).contains(&(*index as i64 + 1)))
        .map(|(index, _)| index as i64 + 1)
        .collect()
}

/// 條目正規化與源頭驗證。字形先轉正體再檢查，簡繁混雜在此收斂。
/// 所有問題一次列齊，子代理一輪改完，不逐項往返。
pub fn validate_and_normalize(
    cfg: &L1BudgetConfig,
    entries: &mut L1Entries,
    batch: usize,
    start: i64,
    end: i64,
    batch_text: &str,
    story_chapters: &[i64],
) -> Result<()> {
    let mut errors: Vec<String> = Vec::new();
    if entries.batch != batch {
        errors.push(format!(
            "條目 batch 為 {}，與驗證批號 {batch} 不符",
            entries.batch
        ));
    }
    entries.title = line(&entries.title)
        .trim_matches(['[', ']'])
        .trim()
        .to_string();
    entries.skeleton = line(&entries.skeleton);
    if !["[FACT]", "[INFERENCE]", "[HYPOTHESIS]"]
        .iter()
        .any(|tag| entries.skeleton.starts_with(tag))
    {
        entries.skeleton = format!("[FACT] {}", entries.skeleton);
    }
    entries.breakpoint = line(&entries.breakpoint);
    entries.motif = line(&entries.motif);
    if entries.motif != "無"
        && !["[FACT]", "[INFERENCE]", "[HYPOTHESIS]"]
            .iter()
            .any(|tag| entries.motif.starts_with(tag))
    {
        entries.motif = format!("[INFERENCE] {}", entries.motif);
    }
    entries.mirror = line(&entries.mirror);
    entries.callback = line(&entries.callback);
    entries.doubts = line(&entries.doubts);

    if entries.title.chars().count() > cfg.short_field_max {
        errors.push(format!(
            "title {} 字，超過上限 {}，請精簡為核心事件簡稱",
            entries.title.chars().count(),
            cfg.short_field_max
        ));
    }
    check_field(
        "title",
        &entries.title,
        cfg.short_field_max,
        batch_text,
        &mut errors,
    );
    let batch_hanzi = text::hanzi_count(batch_text);
    let skeleton_max = cfg.skeleton_limit(batch_hanzi);
    let field_max = cfg.field_limit(batch_hanzi);
    let skeleton_hanzi = text::hanzi_count(&entries.skeleton);
    if skeleton_hanzi > skeleton_max {
        errors.push(format!(
            "skeleton 骨架 {skeleton_hanzi} 漢字，超過本批上限 {skeleton_max}（批次原文 {batch_hanzi} 漢字，上限依 preset 骨架係數與批次字數比例浮動），請刪次要支線與修飾後重交，程式不會截斷內容"
        ));
    }
    check_foreign("skeleton 骨架", &entries.skeleton, batch_text, &mut errors);
    check_field(
        "breakpoint 篇章斷點",
        &entries.breakpoint,
        field_max,
        batch_text,
        &mut errors,
    );
    check_field(
        "motif 母題",
        &entries.motif,
        field_max,
        batch_text,
        &mut errors,
    );
    check_field(
        "mirror 鏡像",
        &entries.mirror,
        field_max,
        batch_text,
        &mut errors,
    );
    check_field(
        "callback 回扣",
        &entries.callback,
        field_max,
        batch_text,
        &mut errors,
    );
    check_field(
        "doubts 疑點",
        &entries.doubts,
        field_max,
        batch_text,
        &mut errors,
    );

    // 章節級覆蓋門檻：本批每個正文章節至少對應一條骨架事件，
    // 或一筆 unlinked_fragment。孤立序章、間章、換視角斷章與主線
    // 無因果連結，最容易被抽取靜默吞掉，下游摘要又禁止憑先驗補寫，
    // 缺口必須在 L1 源頭擋下。只做章節級，不掃場景分隔符。
    let mut covered: BTreeSet<i64> = BTreeSet::new();
    for (a, b) in skeleton_chapter_ranges(&entries.skeleton) {
        covered.extend(a..=b);
    }
    let mut fragment_chapters: BTreeSet<i64> = BTreeSet::new();
    for (idx, fragment) in entries.unlinked_fragments.iter_mut().enumerate() {
        let field = format!("unlinked_fragments[{}]", idx + 1);
        fragment.text = line(&fragment.text);
        if !(start..=end).contains(&fragment.chapter) {
            errors.push(format!(
                "{field} chapter {} 超出本批 Ch. {start} - {end}",
                fragment.chapter
            ));
        }
        if !fragment_chapters.insert(fragment.chapter) {
            errors.push(format!(
                "{field} chapter {} 重複，同章孤立片段合併為一筆",
                fragment.chapter
            ));
        }
        let hanzi = text::hanzi_count(&fragment.text);
        if hanzi < cfg.fragment_min_hanzi {
            errors.push(format!(
                "{field} text 僅 {hanzi} 漢字，須寫一到兩句事件描述，空殼佔位不通過"
            ));
        }
        if hanzi > cfg.fragment_max_hanzi {
            errors.push(format!(
                "{field} text {hanzi} 漢字，超過上限 {}，孤立片段只記事件本身",
                cfg.fragment_max_hanzi
            ));
        }
        check_foreign(
            &format!("{field}.text"),
            &fragment.text,
            batch_text,
            &mut errors,
        );
        covered.insert(fragment.chapter);
    }
    let expected: Vec<i64> = if story_chapters.is_empty() {
        (start..=end).collect()
    } else {
        story_chapters.to_vec()
    };
    let uncovered: Vec<String> = expected
        .iter()
        .filter(|chapter| !covered.contains(chapter))
        .map(|chapter| format!("Ch. {chapter}"))
        .collect();
    if !uncovered.is_empty() {
        errors.push(format!(
            "章節覆蓋缺口，{} 無骨架事件也無 unlinked_fragment。逐章補骨架事件並標章號，或在 unlinked_fragments 留一到兩句事件描述，不得靜默漏章",
            uncovered.join("、")
        ));
    }

    if !(cfg.quotes_min..=cfg.quotes_max).contains(&entries.quotes.len()) {
        errors.push(format!(
            "quotes 共 {} 則，須為 {} 到 {} 則",
            entries.quotes.len(),
            cfg.quotes_min,
            cfg.quotes_max
        ));
    }
    let mut quote_texts: BTreeSet<String> = BTreeSet::new();
    for (idx, quote) in entries.quotes.iter_mut().enumerate() {
        let field = format!("quotes[{}]", idx + 1);
        // 引文照抄原文用詞不改寫不轉字形。外層引號由模板加。
        quote.text = quote
            .text
            .trim()
            .trim_start_matches('「')
            .trim_end_matches('」')
            .trim()
            .to_string();
        quote.speaker = line(&quote.speaker);
        quote.context = line(&quote.context);
        quote.purpose = line(&quote.purpose);
        if quote.text.is_empty() || quote.speaker.is_empty() || quote.purpose.is_empty() {
            errors.push(format!("{field} text、speaker、purpose 不可為空"));
        }
        if !(start..=end).contains(&quote.chapter) {
            errors.push(format!(
                "{field} chapter {} 超出本批 Ch. {start} - {end}",
                quote.chapter
            ));
        }
        if !["正常", "反諷", "轉述"].contains(&quote.context.as_str()) {
            errors.push(format!(
                "{field} context 為「{}」，須為正常、反諷或轉述",
                quote.context
            ));
        }
        if !quote_texts.insert(quote.text.clone()) {
            errors.push(format!("{field} 引文與前則重複，須相異"));
        }
        check_foreign(
            &format!("{field}.speaker"),
            &quote.speaker,
            batch_text,
            &mut errors,
        );
        check_foreign(
            &format!("{field}.purpose"),
            &quote.purpose,
            batch_text,
            &mut errors,
        );
    }

    for (idx, exit) in entries.exits.iter_mut().enumerate() {
        let field = format!("exits[{}]", idx + 1);
        exit.id = exit.id.trim().to_uppercase();
        exit.name = line(&exit.name);
        exit.kind = line(&exit.kind);
        if !valid_id(&exit.id, 'E') {
            errors.push(format!("{field} id「{}」須為 E 加至少三位數", exit.id));
        }
        if exit.name.is_empty() {
            errors.push(format!("{field} name 不可為空，退場逐人點名"));
        }
        if !(start..=end).contains(&exit.chapter) {
            errors.push(format!(
                "{field} chapter {} 超出本批 Ch. {start} - {end}",
                exit.chapter
            ));
        }
        if !["死亡", "退場", "去向決定", "重傷"].contains(&exit.kind.as_str()) {
            errors.push(format!(
                "{field} kind 為「{}」，須為死亡、退場、去向決定或重傷",
                exit.kind
            ));
        }
        check_foreign(
            &format!("{field}.name"),
            &exit.name,
            batch_text,
            &mut errors,
        );
    }

    let state_sections: [(&str, char, &mut Vec<StateEntry>); 4] = [
        ("state.meta", 'B', &mut entries.state.meta),
        ("state.recap", 'R', &mut entries.state.recap),
        ("state.motifs", 'M', &mut entries.state.motifs),
        ("state.active", 'E', &mut entries.state.active),
    ];
    let mut state_ids: BTreeSet<String> = BTreeSet::new();
    for (field, prefix, items) in state_sections {
        for (idx, item) in items.iter_mut().enumerate() {
            item.id = item.id.trim().to_uppercase();
            item.text = line(&item.text);
            if !valid_id(&item.id, prefix) {
                errors.push(format!(
                    "{field}[{}] id「{}」須為 {prefix} 加至少三位數",
                    idx + 1,
                    item.id
                ));
            }
            if !state_ids.insert(item.id.clone()) {
                errors.push(format!("{field}[{}] id {} 重複", idx + 1, item.id));
            }
            if item.text.is_empty() || item.text.chars().count() > cfg.short_field_max {
                errors.push(format!(
                    "{field}[{}] text {} 字，須為 1 到 {} 字，程式不會截斷",
                    idx + 1,
                    item.text.chars().count(),
                    cfg.short_field_max
                ));
            }
            check_foreign(
                &format!("{field}[{}].text", idx + 1),
                &item.text,
                batch_text,
                &mut errors,
            );
        }
    }
    for (idx, item) in entries.state.threads.iter_mut().enumerate() {
        item.id = item.id.trim().to_uppercase();
        item.status = line(&item.status);
        item.text = line(&item.text);
        if !valid_id(&item.id, 'F') {
            errors.push(format!(
                "state.threads[{}] id「{}」須為 F 加至少三位數",
                idx + 1,
                item.id
            ));
        }
        if !state_ids.insert(item.id.clone()) {
            errors.push(format!("state.threads[{}] id {} 重複", idx + 1, item.id));
        }
        if !["未解", "部分回收", "已解", "確認誤導"].contains(&item.status.as_str()) {
            errors.push(format!(
                "state.threads[{}] status 為「{}」，須為未解、部分回收、已解或確認誤導",
                idx + 1,
                item.status
            ));
        }
        if item.text.is_empty() || item.text.chars().count() > cfg.short_field_max {
            errors.push(format!(
                "state.threads[{}] text {} 字，須為 1 到 {} 字，程式不會截斷",
                idx + 1,
                item.text.chars().count(),
                cfg.short_field_max
            ));
        }
        check_foreign(
            &format!("state.threads[{}].text", idx + 1),
            &item.text,
            batch_text,
            &mut errors,
        );
    }

    // delta 沿用既有紀錄結構，條目化後由程式組裝 jsonl。
    // note 超限在此報錯，不進事後截斷。英文枚舉欄位不做詞條檢查。
    for (idx, record) in entries.delta.iter().enumerate() {
        let field = format!("delta[{}]", idx + 1);
        let Some(obj) = record.as_object() else {
            errors.push(format!("{field} 須為 JSON 物件"));
            continue;
        };
        if let Some(note) = obj.get("note").and_then(Value::as_str) {
            let note = line(note);
            if note.chars().count() > cfg.short_field_max {
                errors.push(format!(
                    "{field} note {} 字，超過上限 {}，請精簡，程式不會截斷",
                    note.chars().count(),
                    cfg.short_field_max
                ));
            }
        }
        for key in ["name", "title", "note"] {
            if let Some(value) = obj.get(key).and_then(Value::as_str) {
                check_foreign(
                    &format!("{field}.{key}"),
                    &line(value),
                    batch_text,
                    &mut errors,
                );
            }
        }
        if let Some(aliases) = obj.get("aliases").and_then(Value::as_array) {
            for alias in aliases.iter().filter_map(Value::as_str) {
                check_foreign(
                    &format!("{field}.aliases"),
                    &line(alias),
                    batch_text,
                    &mut errors,
                );
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        bail!(
            "條目驗證失敗，共 {} 項。只改 {} 後重跑 selfcheck，不要手寫 MD。\n{}",
            errors.len(),
            entries_path(batch),
            errors.join("\n")
        )
    }
}

/// 由條目組裝切片 MD。模板固定，節順序、標點與換行全由程式保證。
pub fn render_slice(entries: &L1Entries, batch: usize, start: i64, end: i64) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "### [Batch {batch:03} | Ch. {start} - {end} | {}]\n",
        entries.title
    ));
    out.push_str(&format!("- **表層劇情骨架**：{}\n", entries.skeleton));
    out.push_str(&format!("- **篇章斷點訊號**：{}\n", entries.breakpoint));
    out.push_str(&format!("- **母題變異（Delta）**：{}\n", entries.motif));
    out.push_str(&format!("- **鏡像與立場碰撞**：{}\n", entries.mirror));
    out.push_str(&format!("- **網文手藝與長線回扣**：{}\n", entries.callback));
    out.push_str("- **關鍵原文引證**：\n");
    for quote in &entries.quotes {
        out.push_str(&format!(
            "  - 「{}」（Ch. {}｜說話者：{}｜語境：{}｜用途：{}）\n",
            quote.text, quote.chapter, quote.speaker, quote.context, quote.purpose
        ));
    }
    if entries.exits.is_empty() {
        out.push_str("- **本批退場與去向**：無\n");
    } else {
        out.push_str("- **本批退場與去向**：\n");
        for exit in &entries.exits {
            let kind = if exit.kind == "退場" && exit.permanent {
                "永久退場"
            } else {
                exit.kind.as_str()
            };
            let stage = if exit.leave_stage {
                " 離開舞台"
            } else {
                ""
            };
            out.push_str(&format!(
                "  - {} {} Ch. {} {}{}\n",
                exit.id, exit.name, exit.chapter, kind, stage
            ));
        }
    }
    if entries.unlinked_fragments.is_empty() {
        out.push_str("- **孤立片段**：無\n");
    } else {
        out.push_str("- **孤立片段**：\n");
        for fragment in &entries.unlinked_fragments {
            out.push_str(&format!("  - Ch. {} {}\n", fragment.chapter, fragment.text));
        }
    }
    out.push_str(&format!("- **疑點與反證**：{}\n", entries.doubts));
    out
}

/// 由條目組裝 rolling state MD，五節標題與順序固定。
pub fn render_state(state: &StateEntries) -> String {
    let mut out = String::new();
    for (title, items) in [
        ("Meta", &state.meta),
        ("Recap", &state.recap),
        ("Motifs", &state.motifs),
        ("Active", &state.active),
    ] {
        out.push_str(&format!("# {title}\n"));
        for item in items {
            out.push_str(&format!("- {} {}\n", item.id, item.text));
        }
    }
    out.push_str("# Threads\n");
    for item in &state.threads {
        out.push_str(&format!("- {} [{}] {}\n", item.id, item.status, item.text));
    }
    out
}

/// 讀條目、驗證正規化、組裝三個候選檔並回寫正規化後條目。
/// 條目檔是唯一真相來源，組裝產物被手改也會在下次 verify 被覆寫。
pub fn assemble(
    cfg: &L1BudgetConfig,
    batch: usize,
    start: i64,
    end: i64,
    batch_text: &str,
    story_chapters: &[i64],
) -> Result<Vec<String>> {
    let path = entries_path(batch);
    let raw = schema::read(&path)?;
    let mut entries: L1Entries = serde_json::from_str(&raw).with_context(|| {
format!(
"{path} 不是合法條目 JSON，請依 prompts/L1_subagent_prompt.md 的條目結構修正欄位名與型別"
)
})?;
    validate_and_normalize(
        cfg,
        &mut entries,
        batch,
        start,
        end,
        batch_text,
        story_chapters,
    )?;
    let mut delta = entries.delta.clone();
    let mut delta_fixes = verify::normalize_delta(cfg.short_field_max, &mut delta);
    // exits 死亡與永久退場自動同步 delta，缺紀錄補入，章號不一致對齊。
    // 同步結果回寫條目檔，條目仍是唯一真相來源，組裝冪等不重複補。
    let exits: Vec<verify::ExitEntry> = entries
        .exits
        .iter()
        .map(|exit| verify::ExitEntry {
            id: exit.id.clone(),
            name: exit.name.clone(),
            chapter: exit.chapter,
            kind: exit.kind.clone(),
            permanent: exit.permanent,
            stage_leaving: exit.leave_stage,
            line: 0,
        })
        .collect();
    let hist = verify::load_hist()?;
    delta_fixes.extend(verify::sync_exit_delta(&exits, &mut delta, &hist)?);
    entries.delta = delta.clone();
    schema::write_document(&path, &schema::dump_typed(&entries))?;
    // 組裝產物已正規化，直接原子寫入。經文件正規化會壓掉引文行縮排。
    schema::write(
        &format!("staging/L1_batch_{batch:03}.md"),
        &render_slice(&entries, batch, start, end),
    )?;
    schema::write(
        "staging/rolling_state.next.md",
        &render_state(&entries.state),
    )?;
    schema::write_document("staging/index_delta.jsonl", &schema::lines(&delta))?;
    let mut fixes = vec![format!(
        "條目已組裝 staging/L1_batch_{batch:03}.md、rolling_state.next.md、index_delta.jsonl"
    )];
    fixes.extend(delta_fixes);
    Ok(fixes)
}

/// verify 入口整合：條目是唯一提交來源，缺條目直接報錯。
pub fn assemble_required(
    cfg: &L1BudgetConfig,
    batch: usize,
    start: i64,
    end: i64,
    batch_text: &str,
    story_chapters: &[i64],
) -> Result<()> {
    if !entries_exist(batch) {
        bail!(
            "缺條目檔 {}。staging MD 候選不支援，請改交條目後重跑",
            entries_path(batch)
        );
    }
    for fix in assemble(cfg, batch, start, end, batch_text, story_chapters)? {
        println!("FIX {fix}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> L1Entries {
        serde_json::from_value(json!({
"batch": 1,
"title": "风起离別",
"skeleton": "陈长生下山远行（Ch. 1-2）。多年后回故地见空坟离去（Ch. 3）。",
"breakpoint": "是（Ch. 3：时间跳跃）",
"motif": "相伴由同行转为独行，靠时间流逝转。",
"mirror": "陈长生独行对李念生追随。",
"callback": "回扣 Ch. 1 风起，證明离別早有预兆。",
"quotes": [
{"text": "风起了，我们走吧。", "chapter": 1, "speaker": "陈长生", "context": "正常", "purpose": "启程"},
{"text": "长生哥哥，等等我！", "chapter": 2, "speaker": "李念生", "context": "正常", "purpose": "追随"},
{"text": "只剩一座空坟", "chapter": 3, "speaker": "旁白", "context": "正常", "purpose": "別离"}
],
"exits": [
{"id": "E002", "name": "李念生", "chapter": 3, "kind": "去向决定", "leave_stage": true}
],
"doubts": "无",
"state": {
"meta": [{"id": "B001", "text": "测试书"}],
"active": [{"id": "E001", "text": "陈长生独行"}],
"threads": [{"id": "F001", "status": "未解", "text": "空坟来歷"}]
},
"delta": [
{"record_type": "entity", "id": "E001", "name": "陈长生", "aliases": [], "category": "character", "status": "active", "chapter": 1, "note": "独行"}
]
}))
.unwrap()
    }

    const BATCH_TEXT: &str = "陳長生說風起了。李念生追上來。多年後只剩一座空墳。";

    #[test]
    fn assemble_renders_fixed_template_and_traditional() {
        let mut entries = sample();
        validate_and_normalize(
            &crate::config::ResolvedConfig::default().l1,
            &mut entries,
            1,
            1,
            3,
            BATCH_TEXT,
            &[],
        )
        .unwrap();
        let slice = render_slice(&entries, 1, 1, 3);
        let lines: Vec<&str> = slice.lines().collect();
        assert_eq!(lines[0], "### [Batch 001 | Ch. 1 - 3 | 風起離別]");
        assert!(
            lines[1].starts_with("- **表層劇情骨架**：[FACT] 陳長生下山遠行"),
            "{slice}"
        );
        assert!(lines[2].starts_with("- **篇章斷點訊號**：是"), "{slice}");
        assert!(
            slice.contains(
                "  - 「风起了，我们走吧。」（Ch. 1｜說話者：陳長生｜語境：正常｜用途：啟程）"
            ),
            "{slice}"
        );
        assert!(
            slice.contains("  - E002 李念生 Ch. 3 去向決定 離開舞台"),
            "{slice}"
        );
        assert!(slice.ends_with("- **疑點與反證**：無\n"), "{slice}");
        // 分析欄位一對一簡體收斂，引文照抄原文不轉。
        assert!(
            lines[1].contains("陳長生") && !lines[1].contains('长'),
            "{slice}"
        );
        let state = render_state(&entries.state);
        assert!(state.starts_with("# Meta\n- B001 測試書\n# Recap\n# Motifs\n# Active\n- E001 陳長生獨行\n# Threads\n- F001 [未解] 空墳來歷\n"), "{state}");
    }

    #[test]
    fn skeleton_over_limit_errors_without_truncation() {
        let mut entries = sample();
        entries.skeleton = "字".repeat(301);
        let err = validate_and_normalize(
            &crate::config::ResolvedConfig::default().l1,
            &mut entries,
            1,
            1,
            3,
            BATCH_TEXT,
            &[],
        )
        .unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("超過本批上限 100"), "{message}");
        assert!(message.contains("不會截斷"), "{message}");
        // 原文不被程式截斷。
        assert_eq!(text::hanzi_count(&entries.skeleton), 301);
    }

    #[test]
    fn skeleton_limit_scales_with_batch_size() {
        let cfg = crate::config::ResolvedConfig::default();
        assert_eq!(cfg.l1.skeleton_limit(43_833), 463);
        assert!(cfg.l1.skeleton_limit(200_000) > 550);
        assert_eq!(cfg.l1.skeleton_limit(1_000), 100);
    }

    #[test]
    fn foreign_tokens_rejected_but_original_proper_name_allowed() {
        let mut entries = sample();
        entries.skeleton = "瘟疫 plague 蔓延，Paths 分岔，Upper清觀失守（Ch. 1）。".to_string();
        let err = validate_and_normalize(
            &crate::config::ResolvedConfig::default().l1,
            &mut entries,
            1,
            1,
            3,
            BATCH_TEXT,
            &[],
        )
        .unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("plague"), "{message}");
        assert!(message.contains("Paths"), "{message}");
        assert!(message.contains("Upper"), "{message}");
        // 原文實際出現的專名與證據標籤放行。
        let mut entries = sample();
        entries.skeleton = "[FACT] Alice 入城（Ch. 1）。".to_string();
        validate_and_normalize(
            &crate::config::ResolvedConfig::default().l1,
            &mut entries,
            1,
            1,
            3,
            "Alice 入城。",
            &[1],
        )
        .unwrap();
    }

    #[test]
    fn chapter_coverage_gate_requires_skeleton_or_fragment() {
        // 骨架只涵蓋 Ch. 1-2，Ch. 3 靜默漏章被擋。
        let mut entries = sample();
        entries.skeleton = "旅人啟程遠行（Ch. 1-2）。".to_string();
        let err = validate_and_normalize(
            &crate::config::ResolvedConfig::default().l1,
            &mut entries,
            1,
            1,
            3,
            BATCH_TEXT,
            &[],
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("Ch. 3"), "{err:#}");
        // unlinked_fragment 補上孤立章，通過且進切片孤立片段節。
        entries.unlinked_fragments = vec![UnlinkedFragment {
            chapter: 3,
            text: "遠方山村夜裡燃起烽火，守夜人敲鐘示警".to_string(),
        }];
        validate_and_normalize(
            &crate::config::ResolvedConfig::default().l1,
            &mut entries,
            1,
            1,
            3,
            BATCH_TEXT,
            &[],
        )
        .unwrap();
        let slice = render_slice(&entries, 1, 1, 3);
        assert!(
            slice.contains("- **孤立片段**：\n  - Ch. 3 遠方山村夜裡燃起烽火"),
            "{slice}"
        );
        // 空殼佔位不通過。
        entries.unlinked_fragments[0].text = "有事".to_string();
        let err = validate_and_normalize(
            &crate::config::ResolvedConfig::default().l1,
            &mut entries,
            1,
            1,
            3,
            BATCH_TEXT,
            &[],
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("空殼"), "{err:#}");
        // 非正文章不在覆蓋清單內，不要求骨架。
        let mut entries = sample();
        entries.skeleton = "旅人啟程遠行（Ch. 1-2）。".to_string();
        validate_and_normalize(
            &crate::config::ResolvedConfig::default().l1,
            &mut entries,
            1,
            1,
            3,
            BATCH_TEXT,
            &[1, 2],
        )
        .unwrap();
    }

    #[test]
    fn entry_schema_rejects_unknown_field_and_bad_enums() {
        let bad = json!({"batch": 1, "title": "x", "skeleton": "y", "breakpoint": "無",
"motif": "無", "mirror": "無", "callback": "無", "quotes": [], "doubts": "無",
"extra": true});
        assert!(serde_json::from_value::<L1Entries>(bad).is_err());
        let mut entries = sample();
        entries.quotes[0].context = "一般".to_string();
        entries.exits[0].kind = "消失".to_string();
        let err = validate_and_normalize(
            &crate::config::ResolvedConfig::default().l1,
            &mut entries,
            1,
            1,
            3,
            BATCH_TEXT,
            &[],
        )
        .unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("context"), "{message}");
        assert!(message.contains("kind"), "{message}");
    }
}
