//! 強型別契約與共用 IO：manifest、progress、index 紀錄、原子寫入、交易發布。
//! 核心狀態檔一律經強型別 struct 讀寫，未知擴充欄位以 extra 保留。
//! 所有路徑皆相對書目錄，main 啟動時切換工作目錄到書目錄。

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

use crate::config::ResolvedConfig;
use crate::text;

/// 書級設定快照。preprocess 落盤，之後所有指令讀快照為準，
/// preset 跟著書走，不依賴每條指令帶 --preset。
pub const CONFIG_SNAPSHOT: &str = "state/config.json";

/// 讀書級設定快照。無快照回 None（舊書目錄相容路徑）。
pub fn load_book_config() -> Result<Option<ResolvedConfig>> {
    if !Path::new(CONFIG_SNAPSHOT).exists() {
        return Ok(None);
    }
    let cfg: ResolvedConfig = load_typed(CONFIG_SNAPSHOT)?;
    cfg.validate()?;
    Ok(Some(cfg))
}

/// 落盤書級設定快照，原子寫入。
pub fn save_book_config(cfg: &ResolvedConfig) -> Result<()> {
    write(CONFIG_SNAPSHOT, &dump_typed(cfg))
}

pub fn check(ok: bool, msg: impl Into<String>) -> Result<()> {
    if ok { Ok(()) } else { bail!("{}", msg.into()) }
}

pub fn read(path: &str) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("讀取 {path} 失敗"))
}

pub fn load_typed<T: for<'de> Deserialize<'de>>(path: &str) -> Result<T> {
    serde_json::from_str(&read(path)?)
        .with_context(|| format!("{path} 不符合強型別契約，欄位缺漏或型別漂移"))
}

pub fn dump(data: &Value) -> String {
    dump_typed(data)
}

pub fn dump_typed<T: Serialize>(data: &T) -> String {
    let mut out = serde_json::to_string_pretty(data).unwrap_or_default();
    out.push('\n');
    out
}

pub fn lines(data: &[Value]) -> String {
    lines_typed(data)
}

pub fn lines_typed<T: Serialize>(data: &[T]) -> String {
    data.iter()
        .map(|x| serde_json::to_string(x).unwrap_or_default() + "\n")
        .collect()
}

/// 通用 JSONL 讀取。只供非核心契約檔使用，例如 staging/extra.jsonl 與
/// staging/index_delta.jsonl 候選檔，delta 另有 delta_schema 精確欄位檢查。
pub fn rows(path: &str) -> Result<Vec<Value>> {
    if !Path::new(path).exists() {
        return Ok(Vec::new());
    }
    read(path)?
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| Ok(serde_json::from_str(line)?))
        .collect()
}

pub fn rows_typed<T: for<'de> Deserialize<'de>>(path: &str) -> Result<Vec<T>> {
    if !Path::new(path).exists() {
        return Ok(Vec::new());
    }
    read(path)?
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .with_context(|| format!("{path} 紀錄不符合強型別契約，欄位缺漏或型別漂移"))
        })
        .collect()
}

pub fn digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 原子寫入：先寫暫存檔再 rename，避免中斷造成檔案損毀。
pub fn write(path: &str, data: &str) -> Result<()> {
    let target = Path::new(path);
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = format!("{path}.tmp");
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// 文件種類，決定統一寫入時的正規化方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentKind {
    /// Markdown 產出：四分法閘門加標點正規化，引號內文照抄不轉。
    Markdown,
    /// JSON 文件：字串值過閘門，結構與鍵名不動，重新排版。
    Json,
    /// JSONL 索引：逐行 JSON 字串值過閘門，欄位順序照原紀錄。
    Jsonl,
    /// 不正規化：進度與交易等程式狀態檔。
    Raw,
}

impl DocumentKind {
    /// 依路徑判斷文件種類。raw/ 原始檔永遠不正規化。
    pub fn for_path(path: &str) -> Self {
        // 閱讀本已逐段轉換並計算雜湊，清單中的來源路徑也必須原樣保留。
        if path.starts_with("raw/")
            || path == "state/manifest.json"
            || path == CONFIG_SNAPSHOT
            || path == "progress.json"
            || path == ".transaction"
        {
            Self::Raw
        } else if path.ends_with(".md") {
            Self::Markdown
        } else if path.ends_with(".jsonl") {
            Self::Jsonl
        } else if path.ends_with(".json") {
            Self::Json
        } else {
            Self::Raw
        }
    }
}

/// 依文件種類正規化內容。JSON 解析失敗時退回原文，
/// 格式錯誤留給後續驗證報錯，不在此掩蓋。
pub fn normalize_document(kind: DocumentKind, data: &str) -> String {
    match kind {
        DocumentKind::Markdown => text::normalize(data),
        DocumentKind::Raw => data.to_string(),
        DocumentKind::Json => serde_json::from_str::<Value>(data)
            .map(|mut value| {
                normalize_value(&mut value);
                dump(&value)
            })
            .unwrap_or_else(|_| data.to_string()),
        DocumentKind::Jsonl => {
            data.lines()
                .map(|line| {
                    if line.trim().is_empty() {
                        return line.to_string();
                    }
                    serde_json::from_str::<Value>(line)
                        .map(|mut value| {
                            normalize_value(&mut value);
                            serde_json::to_string(&value).unwrap_or_else(|_| line.to_string())
                        })
                        .unwrap_or_else(|_| line.to_string())
                })
                .collect::<Vec<_>>()
                .join("\n")
                + if data.ends_with('\n') || data.is_empty() {
                    if data.is_empty() { "" } else { "\n" }
                } else {
                    ""
                }
        }
    }
}

/// JSON 字串值遞迴過閘門。鍵名是程式契約，不轉換。
fn normalize_value(value: &mut Value) {
    match value {
        Value::String(s) => *s = text::clean(s),
        Value::Array(items) => items.iter_mut().for_each(normalize_value),
        Value::Object(map) => {
            // 引文照抄原文不轉字形。帶座標的索引引文與條目引文
            // （text 加 chapter 加 speaker）都保留逐字內容。
            let anchored = ["chapter_id", "start", "end"]
                .iter()
                .all(|key| map.get(*key).is_some_and(Value::is_u64))
                || (map.contains_key("chapter") && map.contains_key("speaker"));
            for (key, field) in map {
                if !anchored || key != "text" {
                    normalize_value(field);
                }
            }
        }
        _ => {}
    }
}

/// 統一文件寫入：所有產出文件經此寫入，正規化與原子寫入一次保證。
/// 回傳實際寫入內容，供呼叫端比對是否被正規化改動。
pub fn write_document(path: &str, data: &str) -> Result<String> {
    let normalized = normalize_document(DocumentKind::for_path(path), data);
    write(path, &normalized)?;
    Ok(normalized)
}

/// 交易發布：先寫 .transaction 再逐檔套用。
/// 發布內容先依路徑正規化，保證 accepted 與 index 產出字形統一。
pub fn publish(changes: &mut BTreeMap<String, String>, progress: &Progress) -> Result<()> {
    for (path, content) in changes.iter_mut() {
        *content = normalize_document(DocumentKind::for_path(path), content);
    }
    check(
        !Path::new(".transaction").exists(),
        "先執行 novel-reader recover",
    )?;
    changes.insert("progress.json".to_string(), dump_typed(progress));
    let data: BTreeMap<String, String> = changes.clone();
    write(".transaction", &dump_typed(&data))?;
    recover()
}

pub fn recover() -> Result<()> {
    let data: BTreeMap<String, String> = load_typed(".transaction")?;
    for (path, content) in &data {
        let ok = path == "progress.json"
            || ((path.starts_with("accepted/")
                || path.starts_with("state/")
                || path.starts_with("index/"))
                && !Path::new(path).components().any(|c| c.as_os_str() == ".."));
        check(ok, "invalid transaction")?;
        write(path, content)?;
    }
    std::fs::remove_file(".transaction")?;
    Ok(())
}

pub fn load_manifest() -> Result<Manifest> {
    load_typed("state/manifest.json")
}

pub fn current() -> Result<Progress> {
    check(
        !Path::new(".transaction").exists(),
        "先執行 novel-reader recover",
    )?;
    load_typed("progress.json")
}

/// 雜湊與解碼使用同一份位元組。既有書目錄先驗證版本再解碼。
pub fn read_source(
    path: &str,
    encoding: &str,
    expected: Option<&str>,
) -> Result<(String, Vec<char>)> {
    let bytes = std::fs::read(path).with_context(|| format!("讀取來源 {path} 失敗"))?;
    let sha = digest(&bytes);
    if let Some(expected) = expected {
        check(sha == expected, "來源已變更，請核對版本")?;
    }
    let decoded = text::decode(&bytes, encoding)?;
    drop(bytes);
    Ok((sha, decoded.chars().collect()))
}

pub fn original(manifest: &Manifest) -> Result<Vec<char>> {
    Ok(read_source(&manifest.path, &manifest.encoding, Some(&manifest.sha))?.1)
}

/// 章節正文段落：逐 span 取原文、s2t 轉換並守衛長度。
/// 回傳 (段落起始座標, 轉換後文字)。
pub fn body_from(
    raw: &[char],
    manifest: &Manifest,
    chapter: usize,
) -> Result<Vec<(usize, String)>> {
    let record = chapter
        .checked_sub(1)
        .and_then(|i| manifest.chapters.get(i))
        .context("章號越界")?;
    let mut segments = Vec::with_capacity(record.spans.len());
    let mut prev = record.start;
    for &[a, b] in &record.spans {
        check(
            prev <= a && a < b && b <= record.end && b <= raw.len() as u64,
            "章節座標錯誤",
        )?;
        prev = b;
        let a = a as usize;
        let segment = text::char_slice(raw, a, b as usize);
        segments.push(segment);
    }
    // L0 原編碼：有 script 記錄的書保留原文，閱讀者讀原文以語意
    // 輸出繁體。舊書無記錄相容退回閘門轉換並提示一次。
    let bodies = match manifest.script.as_deref() {
        Some(_) => segments,
        None => {
            static HINT: std::sync::Once = std::sync::Once::new();
            HINT.call_once(|| {
                eprintln!("提示：manifest 無原書編碼記錄，退回舊行為。重新 preprocess 可記錄編碼並改用原編碼閱讀本")
            });
            text::clean_segments(&segments)?
        }
    };
    Ok(record
        .spans
        .iter()
        .zip(bodies)
        .map(|(span, body)| (span[0] as usize, body))
        .collect())
}

/// 依原文座標截取引文。有 script 記錄時存原文用詞不改寫，
/// 舊書退回閘門轉換後的閱讀版文字。
fn quote_span(
    raw: &[char],
    manifest: &Manifest,
    record: &ChapterRecord,
    a: usize,
    b: usize,
) -> Result<String> {
    check(
        record.start as usize <= a && a < b && b <= record.end as usize && b <= raw.len(),
        "引文座標錯誤",
    )?;
    let mut result = String::new();
    let mut cursor = a;
    for &[start, end] in &record.spans {
        let (start, end) = (start as usize, end as usize);
        if end <= a || start >= b {
            continue;
        }
        check(
            start < end && end <= raw.len() && start.max(a) >= cursor,
            "章節座標錯誤",
        )?;
        if start > cursor {
            check(
                cursor != a && raw[cursor..start].iter().all(|c| c.is_whitespace()),
                "引文跨越排除內容",
            )?;
            result.extend(&raw[cursor..start]);
        }
        let segment = text::char_slice(raw, start, end);
        let segment = if manifest.script.is_some() {
            segment
        } else {
            text::clean_checked(&segment)?
        };
        let from = a.max(start);
        cursor = end.min(b);
        result.extend(segment.chars().skip(from - start).take(cursor - from));
        if cursor == b {
            break;
        }
    }
    check(cursor == b, "引文座標錯誤")?;
    Ok(result)
}

/// 在章內唯一定位引文，回傳座標與原文片段。
pub fn locate(
    raw: &[char],
    manifest: &Manifest,
    chapter: usize,
    quote: &str,
) -> Result<QuoteRecord> {
    let mut hay: Vec<char> = Vec::new();
    let mut loc: Vec<Option<(usize, usize)>> = Vec::new();
    let mut prev: Option<usize> = None;
    for (a, segment) in body_from(raw, manifest, chapter)? {
        if let Some(p) = prev
            && !text::char_slice(raw, p, a).trim().is_empty()
        {
            hay.push('\0');
            loc.push(None);
        }
        let (compacted, positions) = text::compact(&segment, a);
        hay.extend(compacted.chars());
        loc.extend(positions.into_iter().map(Some));
        prev = Some(a + segment.chars().count());
    }
    // 比對分流：繁體書逐字嚴格比對。簡體書雙邊 t2s 比較鍵比對，
    // 引文繁體書寫可過，改詞漏字換句照樣攔截，轉換只在記憶體。
    // 舊書無編碼記錄退回 t2s 鍵相容比對。
    // 彎引號與直角引號視為同一引號字形，不屬改詞。
    let unquote = |chars: Vec<char>| -> Vec<char> {
        chars
            .into_iter()
            .map(|c| match c {
                '“' => '「',
                '”' => '」',
                '‘' => '『',
                '’' => '』',
                other => other,
            })
            .collect()
    };
    let hay = unquote(hay);
    let (hay, key): (Vec<char>, Vec<char>) = match manifest.script.as_deref() {
        Some("traditional") => (hay, unquote(text::compact(quote, 0).0.chars().collect())),
        _ => (
            text::t2s_key(&hay.iter().collect::<String>())
                .chars()
                .collect(),
            unquote(text::t2s_key(&text::compact(quote, 0).0).chars().collect()),
        ),
    };
    let find = |from: usize| -> Option<usize> {
        if key.is_empty() || hay.len() < key.len() {
            return None;
        }
        (from..=hay.len() - key.len()).find(|&i| hay[i..i + key.len()] == key[..])
    };
    let found = find(0);
    check(
        !key.is_empty()
            && !key.contains(&'\0')
            && found.is_some()
            && find(found.unwrap() + 1).is_none(),
        format!("Ch.{chapter} 引文無法唯一定位，請重抽或延長"),
    )?;
    let i = found.unwrap();
    let j = i + key.len() - 1;
    let (a, _) = loc[i].context("引文座標錯誤")?;
    let (_, b) = loc[j].context("引文座標錯誤")?;
    check(
        (i == 0 || loc[i - 1] != loc[i]) && (j + 1 == loc.len() || loc[j + 1] != loc[j]),
        "省略號不完整",
    )?;
    Ok(QuoteRecord {
        chapter_id: chapter as u64,
        start: a as u64,
        end: b as u64,
        text: quote_span(raw, manifest, &manifest.chapters[chapter - 1], a, b)?,
        id: None,
        batch: None,
        speaker: None,
        context: None,
        purpose: None,
        extra: BTreeMap::new(),
    })
}

pub fn validate_quote(raw: &[char], manifest: &Manifest, quote: &QuoteRecord) -> Result<()> {
    let chapter = quote.chapter_id as usize;
    let record = chapter
        .checked_sub(1)
        .and_then(|i| manifest.chapters.get(i))
        .context("引文座標錯誤")?;
    let (a, b) = (quote.start as usize, quote.end as usize);
    check(
        quote_span(raw, manifest, record, a, b)? == quote.text,
        "引文座標或引文文字錯誤",
    )
}

pub fn batch_text(batch: &BatchRecord) -> Result<String> {
    let content = read(&format!("batches/batch_{:03}.txt", batch.id))?;
    check(digest(content.as_bytes()) == batch.sha, "批次檔已變更")?;
    Ok(content)
}

/// index 紀錄強型別契約。欄位集合與既有書目錄 index 檔一致，
/// 未知擴充欄位以 extra 保留，欄位拼錯或型別漂移在反序列化時報錯。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityRecord {
    pub record_type: String,
    pub id: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub category: String,
    pub status: String,
    pub chapter: u64,
    pub note: String,
    /// 時序有效起點。publish 時缺值自動填 chapter，舊紀錄缺欄位視為 chapter。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<u64>,
    /// 時序有效終點。publish 時不填，留待查詢推導或回填腳本處理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_to: Option<u64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl EntityRecord {
    /// 有效起點，缺 valid_from 時退回 chapter，向後相容舊 index。
    pub fn effective_valid_from(&self) -> u64 {
        self.valid_from.unwrap_or(self.chapter)
    }

    /// 該章是否落在有效區間內，valid_to 為 None 視為尚未結束。
    pub fn is_valid_at(&self, at: u64) -> bool {
        self.effective_valid_from() <= at && self.valid_to.is_none_or(|to| to >= at)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadRecord {
    pub record_type: String,
    pub id: String,
    pub title: String,
    pub status: String,
    pub chapter: u64,
    pub related_entities: Vec<String>,
    pub note: String,
    /// 時序有效起點。publish 時缺值自動填 chapter，舊紀錄缺欄位視為 chapter。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<u64>,
    /// 時序有效終點。publish 時不填，留待查詢推導或回填腳本處理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_to: Option<u64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

// 伏筆尚無時間切片查詢入口，時序判定與 EntityRecord 對稱保留。
#[allow(dead_code)]
impl ThreadRecord {
    /// 有效起點，缺 valid_from 時退回 chapter，向後相容舊 index。
    pub fn effective_valid_from(&self) -> u64 {
        self.valid_from.unwrap_or(self.chapter)
    }

    /// 該章是否落在有效區間內，valid_to 為 None 視為尚未結束。
    pub fn is_valid_at(&self, at: u64) -> bool {
        self.effective_valid_from() <= at && self.valid_to.is_none_or(|to| to >= at)
    }
}

/// 實體與伏筆的合併檢視，供 hist 與 last 表使用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IndexRecord {
    Entity(EntityRecord),
    Thread(ThreadRecord),
}

impl IndexRecord {
    pub fn id(&self) -> &str {
        match self {
            Self::Entity(r) => &r.id,
            Self::Thread(r) => &r.id,
        }
    }
    pub fn record_type(&self) -> &str {
        match self {
            Self::Entity(r) => &r.record_type,
            Self::Thread(r) => &r.record_type,
        }
    }
    pub fn status(&self) -> &str {
        match self {
            Self::Entity(r) => &r.status,
            Self::Thread(r) => &r.status,
        }
    }
    pub fn chapter(&self) -> u64 {
        match self {
            Self::Entity(r) => r.chapter,
            Self::Thread(r) => r.chapter,
        }
    }
    pub fn is_entity(&self) -> bool {
        matches!(self, Self::Entity(_))
    }
    pub fn from_value(value: &Value) -> Result<Self> {
        Ok(serde_json::from_value(value.clone())?)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChapterRecord {
    pub start: u64,
    pub end: u64,
    pub number: String,
    pub title: String,
    #[serde(default = "default_true")]
    pub story: bool,
    pub spans: Vec<[u64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchRecord {
    pub id: u64,
    pub start: u64,
    pub end: u64,
    pub size: u64,
    pub sha: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub path: String,
    pub sha: String,
    pub encoding: String,
    /// 原書文字系統，preprocess 偵測記錄：traditional 或 simplified。
    /// 舊書目錄無此欄位，None 時相容退回舊行為並印提示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    pub chapters: Vec<ChapterRecord>,
    #[serde(default)]
    pub batches: Vec<BatchRecord>,
    #[serde(default)]
    pub ad: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub exclude_title: Vec<String>,
    #[serde(default)]
    pub story_limit: Option<u64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BatchStatus {
    Pending,
    Verified,
    Blocked,
}

impl BatchStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Verified => "verified",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArcRecord {
    pub id: u64,
    pub name: String,
    pub start: u64,
    pub end: u64,
    pub status: String,
    pub reason: String,
    pub conflict: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// appearances 值：實體 ID 對應最近出現批號，另有 secondary 鍵存次要實體清單。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Appearance {
    Batch(i64),
    Secondary(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Progress {
    #[serde(rename = "L1", default)]
    pub l1: BTreeMap<String, BatchStatus>,
    #[serde(rename = "L1_5", default, skip_serializing_if = "Option::is_none")]
    pub l1_5: Option<String>,
    #[serde(rename = "L2", default, skip_serializing_if = "Option::is_none")]
    pub l2: Option<BTreeMap<String, String>>,
    #[serde(rename = "L3", default, skip_serializing_if = "Option::is_none")]
    pub l3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_end: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arcs: Option<Vec<ArcRecord>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearances: Option<BTreeMap<String, Appearance>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warnings: Option<BTreeMap<String, Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_failures: Option<BTreeMap<String, i64>>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Progress {
    pub fn l1_status(&self, batch: u64) -> Option<BatchStatus> {
        self.l1.get(&batch.to_string()).copied()
    }
    pub fn l2_status(&self, arc: u64) -> Option<&str> {
        self.l2
            .as_ref()
            .and_then(|m| m.get(&arc.to_string()))
            .map(String::as_str)
    }
    pub fn window_end(&self) -> u64 {
        self.window_end.unwrap_or_default()
    }
    pub fn arcs(&self) -> &[ArcRecord] {
        self.arcs.as_deref().unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuoteRecord {
    pub chapter_id: u64,
    pub start: u64,
    pub end: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SummarySegment {
    pub segment: u64,
    pub start: u64,
    pub end: u64,
    pub story_chapters: u64,
    #[serde(default)]
    pub source_hanzi: u64,
    #[serde(default)]
    pub material_hanzi: u64,
    #[serde(default)]
    pub raw_target_words: i64,
    #[serde(default)]
    pub target_words: i64,
    /// 軟下限，低於只警告不擋交付。
    #[serde(default)]
    pub min_words: i64,
    /// 軟上限，超過只警告不擋交付。舊 plan 此欄為舊硬上限，
    /// 以 hard_max_words 缺失辨識舊檔，改由 config 推導新門檻。
    #[serde(default)]
    pub max_words: i64,
    /// 災難上限，素材漢字乘災難上限倍率，超過 Hard Fail。
    /// 舊 plan 無此欄位，預設 0 表示缺失，讀取時推導。
    #[serde(default)]
    pub hard_max_words: i64,
    #[serde(default)]
    pub batches: Vec<u64>,
    #[serde(default)]
    pub rewrite: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SummaryPlan {
    #[serde(default)]
    pub hanzi_per_segment: u64,
    #[serde(default)]
    pub words_per_segment: u64,
    #[serde(default)]
    pub material_ratio: f64,
    #[serde(default)]
    pub tolerance: f64,
    pub segments: Vec<SummarySegment>,
    #[serde(default)]
    pub total_target_words: i64,
    #[serde(default)]
    pub covered_story_chapters: u64,
    #[serde(default)]
    pub unverified_story_chapters: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_preserves_anchored_quotes() {
        let mut value = serde_json::json!({"quotes":[{"chapter_id":2,"start":8,"end":11,"text":"后回宮","purpose":"说明"}]});
        normalize_value(&mut value);
        assert_eq!(value["quotes"][0]["text"], "后回宮");
        assert_eq!(value["quotes"][0]["purpose"], "說明");
    }

    #[test]
    fn typed_contract_rejects_type_drift() {
        // chapter 型別漂移為字串，強型別反序列化應報錯。
        let bad = r#"{"record_type":"entity","id":"E001","name":"甲","aliases":[],"category":"character","status":"active","chapter":"1","note":"x"}"#;
        assert!(serde_json::from_str::<EntityRecord>(bad).is_err());
        // 必填欄位拼錯等同缺欄位，應報錯。
        let typo = r#"{"record_type":"entity","id":"E001","naem":"甲","aliases":[],"category":"character","status":"active","chapter":1,"note":"x"}"#;
        assert!(serde_json::from_str::<EntityRecord>(typo).is_err());
        // manifest chapters 型別漂移應報錯。
        let bad_manifest =
            r#"{"path":"raw/book.txt","sha":"x","encoding":"utf8","chapters":{},"batches":[]}"#;
        assert!(serde_json::from_str::<Manifest>(bad_manifest).is_err());
        // progress L1 狀態值不在 enum 內應報錯。
        assert!(serde_json::from_str::<Progress>(r#"{"L1":{"1":"done"}}"#).is_err());
        // summary plan segment 章號型別漂移應報錯。
        let bad_plan = r#"{"hanzi_per_segment":20000,"segments":[{"segment":1,"start":"1","end":10,"story_chapters":10}]}"#;
        assert!(serde_json::from_str::<SummaryPlan>(bad_plan).is_err());
    }

    #[test]
    fn typed_contract_preserves_unknown_fields() {
        let row = r#"{"record_type":"entity","id":"E001","name":"甲","aliases":[],"category":"character","status":"active","chapter":1,"note":"x","future_field":42}"#;
        let record: EntityRecord = serde_json::from_str(row).unwrap();
        assert_eq!(record.extra["future_field"], json_value(42));
        let round = serde_json::to_string(&record).unwrap();
        assert!(round.contains("\"future_field\":42"));
        let progress: Progress =
            serde_json::from_str(r#"{"L1":{"1":"blocked"},"custom_stage":"x"}"#).unwrap();
        assert_eq!(progress.l1_status(1), Some(BatchStatus::Blocked));
        assert!(
            serde_json::to_string(&progress)
                .unwrap()
                .contains("custom_stage")
        );
    }

    #[test]
    fn temporal_fields_backward_compatible() {
        // 舊 index 紀錄無 valid_from 與 valid_to，應可反序列化且不寫出欄位。
        let old_entity = r#"{"record_type":"entity","id":"E001","name":"甲","aliases":[],"category":"character","status":"active","chapter":10,"note":"x"}"#;
        let entity: EntityRecord = serde_json::from_str(old_entity).unwrap();
        assert_eq!(entity.valid_from, None);
        assert_eq!(entity.valid_to, None);
        assert_eq!(entity.effective_valid_from(), 10);
        assert!(entity.is_valid_at(10));
        assert!(!entity.is_valid_at(9));
        let round = serde_json::to_string(&entity).unwrap();
        assert!(!round.contains("valid_from"));
        assert!(!round.contains("valid_to"));
        let old_thread = r#"{"record_type":"foreshadowing","id":"F001","title":"線","status":"未解","chapter":20,"related_entities":["E001"],"note":"x"}"#;
        let thread: ThreadRecord = serde_json::from_str(old_thread).unwrap();
        assert_eq!(thread.effective_valid_from(), 20);
        assert!(thread.is_valid_at(100));
        // 明確區間以 valid_from 與 valid_to 判定，邊界含入。
        let bounded = r#"{"record_type":"entity","id":"E001","name":"甲","aliases":[],"category":"character","status":"active","chapter":10,"note":"x","valid_from":12,"valid_to":30}"#;
        let bounded: EntityRecord = serde_json::from_str(bounded).unwrap();
        assert!(!bounded.is_valid_at(11));
        assert!(bounded.is_valid_at(12));
        assert!(bounded.is_valid_at(30));
        assert!(!bounded.is_valid_at(31));
        let round = serde_json::to_string(&bounded).unwrap();
        assert!(round.contains("\"valid_from\":12"));
        assert!(round.contains("\"valid_to\":30"));
        assert!(!bounded.extra.contains_key("valid_from"));
    }

    fn json_value(n: i64) -> Value {
        Value::from(n)
    }
}
