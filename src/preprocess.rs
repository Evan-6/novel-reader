//! preprocess 匯入：切章、分批、產生閱讀本與 manifest。
//! 行為逐函數對照 Python 版 scripts/preprocess.py。
//! 所有路徑相對書目錄，座標以 Unicode scalar（char）計。

use anyhow::Result;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use crate::schema::{
    BatchRecord, BatchStatus, ChapterRecord, Manifest, Progress, body_from, check, current, digest,
    dump, dump_typed, load_manifest, load_typed, original, read, write_document,
};
use crate::text::{char_slice, clean, encoding_name};

/// 匯入寫入統一走程式正規化，閱讀本只做 s2tw 不動標點與座標。
fn write(path: &str, data: &str) -> Result<()> {
    write_document(path, data).map(|_| ())
}

/// 章標正則。regex crate 不支援 lookahead，此處本來就不需要。
/// Python 版 \s 含 \x1c 至 \x1f，Rust 版 \s 不含，故顯式補上。
fn header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\A[ \t　\ufeff]*(?:#{1,6}[\s\x1c-\x1f]*)?第[\s\x1c-\x1f]*([0-9０-９零〇一二三四五六七八九十百千萬万兩两]+)[\s\x1c-\x1f]*[章回節节](.*)\z",
        )
        .expect("HEADER 正則應可編譯")
    })
}

/// PS 行正則，對齊 Python 版 re.match 的 (?i)^p\.?\s*s\.?\s*[:：]。
fn ps_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\Ap\.?[\s\x1c-\x1f]*s\.?[\s\x1c-\x1f]*[:：]").expect("PS 正則應可編譯")
    })
}

/// 獨立網址行正則，對齊 Python 版 (?i)^(?:https?://|www\.)\S+$。
fn url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\A(?:https?://|www\.)[^\s\x1c-\x1f]+\z").expect("URL 正則應可編譯")
    })
}

/// 分隔行正則，對齊 Python 版 render 內的 fullmatch 字元類。
fn separator_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\A[-—*＊=~～·…◆◇☆★※＿_─━•\s\x1c-\x1f]{3,}\z").expect("分隔行正則應可編譯")
    })
}

/// 章號字串轉整數，支援全形數字與中文數字，含萬位進位。
fn number(s: &str) -> i64 {
    fn digit(c: char) -> Option<i64> {
        match c {
            '0'..='9' => Some(c as i64 - '0' as i64),
            '０'..='９' => Some(c as i64 - '０' as i64),
            _ => None,
        }
    }
    if !s.is_empty() && s.chars().all(|c| digit(c).is_some()) {
        return s.chars().fold(0i64, |acc, c| {
            acc.saturating_mul(10).saturating_add(digit(c).unwrap_or(0))
        });
    }
    let mut total = 0i64;
    let mut val = 0i64;
    for c in s.chars() {
        let c = match c {
            '〇' => '零',
            '两' | '兩' => '二',
            '万' => '萬',
            other => other,
        };
        if let Some(pos) = "十百千萬".chars().position(|u| u == c) {
            let unit = 10i64.pow(pos as u32 + 1);
            total = if unit == 10000 {
                total.saturating_add(val).saturating_mul(unit)
            } else {
                total.saturating_add(if val == 0 { 1 } else { val }.saturating_mul(unit))
            };
            val = 0;
        } else {
            let d = digit(c).unwrap_or_else(|| {
                "零一二三四五六七八九"
                    .chars()
                    .position(|u| u == c)
                    .unwrap_or(0) as i64
            });
            val = val.saturating_mul(10).saturating_add(d);
        }
    }
    total.saturating_add(val)
}

/// 產生單章閱讀本。段落逐一累積，超過 500 字在句末標點處切段。
/// 分隔行自成一段並沖出累積中的段落。
fn render(raw: &[char], m: &Manifest, n: usize) -> Result<String> {
    let title = m
        .chapters
        .get(n - 1)
        .map(|chapter| chapter.title.as_str())
        .unwrap_or_default();
    let mut out = vec![format!(
        "### 第{n}章{}",
        if title.is_empty() {
            String::new()
        } else {
            format!(" {title}")
        }
    )];
    let mut buf: Vec<char> = Vec::new();
    for (_, s) in body_from(raw, m, n)? {
        if separator_re().is_match(&s) {
            if !buf.is_empty() {
                out.push(buf.iter().collect());
                buf.clear();
            }
            out.push(s);
            continue;
        }
        buf.extend(s.chars());
        while buf.len() > 500 {
            let k = (299..500)
                .rev()
                .find(|&i| matches!(buf[i], '。' | '！' | '？' | '；' | '」' | '』'))
                .map(|i| i + 1)
                .unwrap_or(450);
            out.push(buf[..k].iter().collect());
            buf.drain(..k);
        }
    }
    if !buf.is_empty() {
        out.push(buf.iter().collect());
    }
    Ok(out.join("\n") + "\n")
}

/// 批次劃分 DP。在合法邊界上最小化篇幅罰分，尾批一併納入。
/// 回傳 1-based 含端點的章節區間。
pub fn groups(lengths: &[usize]) -> Vec<(usize, usize)> {
    let mut prefix = vec![0usize];
    for len in lengths {
        prefix.push(prefix.last().copied().unwrap_or(0) + len);
    }
    let mut dp: Vec<(f64, usize)> = vec![(0.0, 0)];
    for j in 1..=lengths.len() {
        let mut best: Option<(f64, usize)> = None;
        for i in j.saturating_sub(25)..j {
            let size = prefix[j] - prefix[i];
            // 字數預算優先，章數只是軟偏好。長章書每章可達數萬字，
            // 章數下限若壓過字數，一批會膨脹到數十萬字讀不完。
            // 用相對偏差計價，短章書字數遠低於預算時章數偏好仍有效。
            let size_dev = (size as f64 - 47500.0) / 47500.0;
            let count_dev = 20.0 - (j - i) as f64;
            let cost = dp[i].0 + size_dev * size_dev * 10000.0 + count_dev * count_dev * 10.0;
            if best.is_none_or(|(best_cost, _)| cost < best_cost) {
                best = Some((cost, i));
            }
        }
        dp.push(best.unwrap_or((0.0, 0)));
    }
    let mut result = Vec::new();
    let mut j = lengths.len();
    while j > 0 {
        let i = dp[j].1;
        result.push((i + 1, j));
        j = i;
    }
    result.reverse();
    result
}

/// Python str.isspace 的字元集合。Rust is_whitespace 不含 \x1c 至 \x1f。
fn is_py_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

/// 對齊 Python 版 line.strip().lstrip("\ufeff").strip()。
/// 回傳保留區間在 line 內的起訖索引。
fn strip_range(line: &[char]) -> (usize, usize) {
    let mut l = 0;
    let mut r = line.len();
    while l < r && is_py_space(line[l]) {
        l += 1;
    }
    while r > l && is_py_space(line[r - 1]) {
        r -= 1;
    }
    while l < r && line[l] == '\u{feff}' {
        l += 1;
    }
    while l < r && is_py_space(line[l]) {
        l += 1;
    }
    while r > l && is_py_space(line[r - 1]) {
        r -= 1;
    }
    (l, r)
}

/// 對齊 Python str.strip()。
fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

/// 對齊 Python splitlines(keepends=True) 的行邊界集合。
/// 回傳每行在 raw 內的起訖座標，含行尾符號。
fn split_lines(raw: &[char]) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < raw.len() {
        let c = raw[i];
        if c == '\r' {
            let end = if i + 1 < raw.len() && raw[i + 1] == '\n' {
                i + 2
            } else {
                i + 1
            };
            lines.push((start, end));
            i = end;
            start = end;
        } else if matches!(
            c,
            '\n' | '\u{b}'
                | '\u{c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            lines.push((start, i + 1));
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < raw.len() {
        lines.push((start, raw.len()));
    }
    lines
}

/// 詞彙層級的路徑正規化，處理 . 與 ..。
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
        }
    }
    out
}

/// 對齊 Python Path.resolve()。存在的前綴解析符號連結，不存在的尾段詞彙正規化。
fn resolve_like_python(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let comps: Vec<Component> = abs.components().collect();
    for i in (0..=comps.len()).rev() {
        let prefix: PathBuf = comps[..i].iter().collect();
        if let Ok(resolved) = std::fs::canonicalize(&prefix) {
            let mut out = resolved;
            for comp in &comps[i..] {
                out.push(comp.as_os_str());
            }
            return normalize_lexical(&out);
        }
    }
    normalize_lexical(&abs)
}

/// 來源檔必須位於 raw 目錄下，回傳 raw/... 形式的相對路徑。
fn resolve_in_raw(file: &str) -> Result<String> {
    let raw_abs = resolve_like_python(Path::new("raw"));
    let file_abs = resolve_like_python(Path::new(file));
    let rel = file_abs.strip_prefix(&raw_abs).map_err(|_| {
        anyhow::anyhow!(
            "'{}' is not in the subpath of '{}'",
            file_abs.display(),
            raw_abs.display()
        )
    })?;
    if rel.as_os_str().is_empty() {
        return Ok("raw".to_string());
    }
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Ok(format!("raw/{}", parts.join("/")))
}

fn ensure_folders() -> Result<()> {
    for folder in [
        "chapters",
        "batches",
        "staging",
        "accepted/L1_slices",
        "accepted/L1_5",
        "accepted/L2_arcs",
        "accepted/L3_master",
        "state",
        "index",
    ] {
        std::fs::create_dir_all(folder)?;
    }
    Ok(())
}

fn ensure_index_files() -> Result<()> {
    for f in [
        "index/entities.jsonl",
        "index/foreshadowing.jsonl",
        "index/quotes.jsonl",
        "accepted/L2_arcs/master_quotes_index.md",
        "state/rolling_state.md",
        "state/recap.md",
    ] {
        if !Path::new(f).exists() {
            write(
                f,
                if f.ends_with("rolling_state.md") {
                    "# Meta\n# Recap\n# Motifs\n# Active\n# Threads\n"
                } else {
                    ""
                },
            )?;
        }
    }
    Ok(())
}

fn batch_is_exception(count: usize, size: usize) -> bool {
    // 字數在預算內就不算例外，長章書章數少是正常分批。
    !(40000..=55000).contains(&size) && !(17..=25).contains(&count) || size > 80000
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    chapters: &[ChapterRecord],
    story_count: usize,
    duplicates: Vec<Value>,
    gaps: Vec<Value>,
    empty: Vec<Value>,
    sizes: &[usize],
    batches: usize,
    exceptions: Vec<Value>,
) -> Value {
    json!({
        "chapters": chapters.len(),
        "story_chapters": story_count,
        "non_story": chapters
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.story)
            .map(|(i, c)| json!({"chapter": i + 1, "title": c.title}))
            .collect::<Vec<_>>(),
        "duplicates": duplicates,
        "gaps": gaps,
        "empty_chapters": empty,
        "short_chapters": chapters
            .iter()
            .enumerate()
            .filter(|(i, c)| c.story && sizes.get(*i).copied().unwrap_or(0) < 800)
            .map(|(i, c)| json!({
                "chapter": i + 1,
                "title": c.title,
                "chars": sizes.get(i).copied().unwrap_or(0),
            }))
            .collect::<Vec<_>>(),
        "batches": batches,
        "batch_exceptions": exceptions,
    })
}

fn print_summary(report: &Value) {
    let count = |key: &str| report[key].as_array().map_or(0, |a| a.len());
    println!(
        "異常摘要：重號 {}、缺號或跳號 {}、非正文 {}、異常短章 {}、批次例外 {}，詳見 state/source_report.json",
        count("duplicates"),
        count("gaps"),
        count("non_story"),
        count("short_chapters"),
        count("batch_exceptions"),
    );
}

/// progress 補齊 L1 批次狀態與後續階段預設值。已有值不覆寫，缺值才補。
fn extend_progress(progress: &mut Progress, batch_ids: impl Iterator<Item = u64>) {
    for id in batch_ids {
        progress
            .l1
            .entry(id.to_string())
            .or_insert(BatchStatus::Pending);
    }
    progress.l1_5.get_or_insert_with(|| "pending".to_string());
    progress.l2.get_or_insert_with(Default::default);
    progress.l3.get_or_insert_with(|| "pending".to_string());
    progress.window_end.get_or_insert(0);
}

/// 連載增量追加。只切新增章節，不動已驗收產物與既有進度狀態。
fn append_import(
    mut m: Manifest,
    raw: &[char],
    mut log: Vec<String>,
    duplicates: Vec<Value>,
    gaps: Vec<Value>,
    empty: Vec<Value>,
    story_count: usize,
) -> Result<Value> {
    check(
        Path::new("state/manifest.json").exists() && Path::new("progress.json").exists(),
        "--append 需要既有匯入，請先一般匯入",
    )?;
    // 舊 manifest 缺 exclude_title、story_limit 與章節 story 時，
    // 由 schema 的 serde default 補預設，語意與舊 normalize 相同。
    let old = load_manifest()?;
    let mut cs = m.chapters.clone();
    let old_count = old.chapters.len();
    check(
        cs.len() >= old_count,
        "來源前段與既有 manifest 不一致，請使用獨立目錄或 --force（無驗收時）",
    )?;
    // 前段逐章核對章號、標題、正文標記、座標與閱讀本雜湊。
    // 座標也須一致，否則既有引文位置會失效。末章 end 可因後接新章而延伸。
    for n in 1..=old_count {
        let new = &cs[n - 1];
        let prev = &old.chapters[n - 1];
        let mut same = new.number == prev.number
            && new.title == prev.title
            && new.story == prev.story
            && new.start == prev.start
            && new.spans == prev.spans
            && (n == old_count || new.end == prev.end);
        if same {
            same =
                digest(render(raw, &m, n)?.as_bytes()) == prev.sha.as_deref().unwrap_or_default();
        }
        check(
            same,
            "來源前段與既有 manifest 不一致，請使用獨立目錄或 --force（無驗收時）",
        )?;
    }
    let mut progress = current()?;
    ensure_folders()?;
    let mut sizes = Vec::new();
    for n in 1..=old_count {
        sizes.push(read(&format!("chapters/ch_{n:04}.txt"))?.chars().count());
    }
    let mut new_chapters: Vec<(usize, String)> = Vec::new();
    for n in old_count + 1..=cs.len() {
        check(
            !cs[n - 1].spans.is_empty() || !cs[n - 1].story,
            format!("Ch.{n} 無正文，請核對切章"),
        )?;
        let text = render(raw, &m, n)?;
        cs[n - 1].sha = Some(digest(text.as_bytes()));
        sizes.push(text.chars().count());
        new_chapters.push((n, text));
    }
    let mut chapters = old.chapters.clone();
    if old_count > 0 {
        chapters[old_count - 1].end = cs[old_count - 1].end;
    }
    chapters.extend(cs[old_count..].iter().cloned());
    let mut batches = old.batches.clone();
    let mut new_batches: Vec<(BatchRecord, String)> = Vec::new();
    if !new_chapters.is_empty() {
        let by_chapter: HashMap<usize, &str> = new_chapters
            .iter()
            .map(|(n, text)| (*n, text.as_str()))
            .collect();
        for (a, b) in groups(&sizes[old_count..]) {
            let start = old_count + a;
            let end = old_count + b;
            let text: String = (start..=end)
                .map(|n| by_chapter.get(&n).copied().unwrap_or_default())
                .collect();
            let batch = BatchRecord {
                id: batches.len() as u64 + 1,
                start: start as u64,
                end: end as u64,
                size: text.chars().count() as u64,
                sha: digest(text.as_bytes()),
                extra: Default::default(),
            };
            batches.push(batch.clone());
            if batch_is_exception(end - start + 1, text.chars().count()) {
                log.push(format!(
                    "批次 {} 篇幅例外 {}章 {}字元",
                    batch.id,
                    end - start + 1,
                    text.chars().count()
                ));
            }
            new_batches.push((batch, text));
        }
    }
    for (n, text) in &new_chapters {
        write(&format!("chapters/ch_{n:04}.txt"), text)?;
    }
    for (batch, text) in &new_batches {
        write(&format!("batches/batch_{:03}.txt", batch.id), text)?;
    }
    m.chapters = chapters.clone();
    m.batches = batches.clone();
    write("state/chapter_anomalies.log", &(log.join("\n") + "\n"))?;
    write("state/manifest.json", &dump_typed(&m))?;
    let exceptions: Vec<Value> = batches
        .iter()
        .filter(|b| batch_is_exception((b.end + 1 - b.start) as usize, b.size as usize))
        .map(|b| {
            json!({
                "batch": b.id,
                "chapters": (b.end + 1 - b.start) as usize,
                "size": b.size,
            })
        })
        .collect();
    let report = build_report(
        &chapters,
        story_count,
        duplicates,
        gaps,
        empty,
        &sizes,
        batches.len(),
        exceptions,
    );
    write("state/source_report.json", &dump(&report))?;
    extend_progress(&mut progress, batches.iter().map(|b| b.id));
    write("progress.json", &dump_typed(&progress))?;
    ensure_index_files()?;
    println!(
        "新增 {} 章、{} 批，總批數 {}，總章數 {}，正文 {} 章",
        new_chapters.len(),
        new_batches.len(),
        batches.len(),
        chapters.len(),
        story_count
    );
    print_summary(&report);
    Ok(json!({
        "added_chapters": new_chapters.len(),
        "added_batches": new_batches.len(),
        "batches": batches.len(),
    }))
}

#[allow(clippy::too_many_arguments)]
pub fn prepare(
    file: &str,
    encoding: &str,
    limit: Option<usize>,
    ad: Option<&str>,
    exclude_title: &[String],
    story_limit: Option<usize>,
    force: bool,
    append: bool,
) -> Result<Value> {
    check(!(force && append), "--force 與 --append 不可同時使用")?;
    let path = resolve_in_raw(file)?;
    let enc = encoding_name(encoding)?;
    let patterns: Vec<Regex> = exclude_title
        .iter()
        .map(|x| Regex::new(x))
        .collect::<std::result::Result<_, _>>()?;
    let sha = digest(&std::fs::read(&path)?);
    let mut m = Manifest {
        path,
        sha,
        encoding: enc,
        chapters: Vec::new(),
        batches: Vec::new(),
        ad: ad.map(str::to_string),
        limit: limit.map(|value| value as u64),
        exclude_title: exclude_title.to_vec(),
        story_limit: story_limit.map(|value| value as u64),
        extra: Default::default(),
    };
    let raw = original(&m)?;
    let mut log: Vec<String> = Vec::new();
    let mut duplicates: Vec<Value> = Vec::new();
    let mut gaps: Vec<Value> = Vec::new();
    let mut last: Option<i64> = None;
    let mut seen: HashSet<i64> = HashSet::new();
    let mut story_count = 0usize;
    let mut ad_re: Option<Regex> = None;
    for (start, offset) in split_lines(&raw) {
        let line = &raw[start..offset];
        let (l, r) = strip_range(line);
        if l >= r {
            continue;
        }
        let s = char_slice(line, l, r);
        if let Some(cap) = header_re().captures(&s) {
            // Python 版以真值判斷上限，0 視為未啟用。
            if limit.is_some_and(|limit| limit != 0 && m.chapters.len() >= limit) {
                break;
            }
            if story_limit.is_some_and(|limit| limit != 0 && story_count >= limit) {
                break;
            }
            let num_str = cap[1].to_string();
            let title = clean(py_strip(&cap[2]));
            let story = !patterns.iter().any(|x| x.is_match(&title));
            let num = number(&num_str);
            let chapter_no = m.chapters.len() + 1;
            let mut flag = if seen.contains(&num) {
                "重號"
            } else if last.is_some_and(|last| num != last + 1) {
                "缺號或跳號"
            } else {
                ""
            }
            .to_string();
            let entry = json!({
                "chapter": chapter_no,
                "number": num_str,
                "title": title,
            });
            if seen.contains(&num) {
                duplicates.push(entry);
            } else if last.is_some_and(|last| num != last + 1) {
                gaps.push(entry);
            }
            if !story {
                flag = py_strip(&format!("{flag} 非正文")).to_string();
            }
            log.push(format!("{chapter_no} 原章號 {num_str} {flag}"));
            seen.insert(num);
            last = Some(num);
            story_count += story as usize;
            m.chapters.push(ChapterRecord {
                start: start as u64,
                end: offset as u64,
                number: num_str,
                title,
                story,
                spans: Vec::new(),
                sha: None,
                extra: Default::default(),
            });
        } else if m.chapters.is_empty() {
            log.push(format!("章前略過 @{start}"));
        } else {
            let chapter_no = m.chapters.len();
            m.chapters.last_mut().expect("章節非空").end = offset as u64;
            let mut skip = ps_re().is_match(&s) || url_re().is_match(&s);
            if !skip && let Some(pattern) = ad.filter(|a| !a.is_empty()) {
                if ad_re.is_none() {
                    ad_re = Some(Regex::new(pattern)?);
                }
                skip = ad_re.as_ref().expect("廣告正則已編譯").is_match(&s);
            }
            if skip {
                log.push(format!("{chapter_no} PS/廣告 @{start}"));
                continue;
            }
            let a = start + l;
            m.chapters
                .last_mut()
                .expect("章節非空")
                .spans
                .push([a as u64, (a + (r - l)) as u64]);
        }
    }
    let cs_len = m.chapters.len();
    check(
        cs_len > 0 && limit.is_none_or(|limit| cs_len == limit),
        "找不到章節或上限超出來源",
    )?;
    let mut empty: Vec<Value> = Vec::new();
    for (i, chapter) in m.chapters.iter_mut().enumerate() {
        if chapter.spans.is_empty() && chapter.story {
            chapter.story = false;
            empty.push(json!({"chapter": i + 1, "title": chapter.title}));
            log.push(format!("{} 空章自動標記非正文 {}", i + 1, chapter.title));
        }
    }
    story_count = m.chapters.iter().filter(|c| c.story).count();
    check(
        story_limit.is_none_or(|limit| story_count == limit),
        "正文章數上限超出來源或範圍內含空章，請調整上限",
    )?;
    if append {
        return append_import(m, &raw, log, duplicates, gaps, empty, story_count);
    }
    if force {
        if Path::new("progress.json").exists() {
            // 此處不經 current，避免新增 .transaction 檢查而改變 force 順序。
            let old_progress = load_typed::<Progress>("progress.json")?;
            let verified = old_progress
                .l1
                .values()
                .any(|status| *status == BatchStatus::Verified);
            check(
                !verified,
                "已有已驗收批次，--force 拒絕覆寫，請使用獨立書目錄",
            )?;
        }
        for target in [
            "progress.json",
            "state",
            "chapters",
            "batches",
            "index",
            "staging",
            "accepted",
        ] {
            let target_path = Path::new(target);
            let is_dir =
                std::fs::symlink_metadata(target_path).is_ok_and(|meta| meta.file_type().is_dir());
            if is_dir {
                std::fs::remove_dir_all(target_path)?;
            } else if target_path.exists() {
                std::fs::remove_file(target_path)?;
            }
        }
    }
    let mut p = if Path::new("progress.json").exists() {
        current()?
    } else {
        Progress::default()
    };
    let mut old: Option<Manifest> = None;
    if Path::new("state/manifest.json").exists() {
        // 缺 exclude_title、story_limit 與章節 story 時由 serde default 補預設。
        let loaded = load_manifest()?;
        check(
            m.path == loaded.path
                && m.sha == loaded.sha
                && m.encoding == loaded.encoding
                && m.ad == loaded.ad
                && m.limit == loaded.limit
                && m.exclude_title == loaded.exclude_title
                && m.story_limit == loaded.story_limit,
            "來源或範圍已變更，請使用獨立書目錄",
        )?;
        old = Some(loaded);
    }
    ensure_folders()?;
    let mut sizes = Vec::new();
    for n in 1..=cs_len {
        check(
            !m.chapters[n - 1].spans.is_empty() || !m.chapters[n - 1].story,
            format!("Ch.{n} 無正文，請核對切章"),
        )?;
        let text = render(&raw, &m, n)?;
        m.chapters[n - 1].sha = Some(digest(text.as_bytes()));
        sizes.push(text.chars().count());
        write(&format!("chapters/ch_{n:04}.txt"), &text)?;
    }
    let mut exceptions: Vec<Value> = Vec::new();
    for (i, (a, b)) in groups(&sizes).into_iter().enumerate() {
        let i = i + 1;
        let text: String = (a..=b)
            .map(|n| read(&format!("chapters/ch_{n:04}.txt")))
            .collect::<Result<Vec<_>>>()?
            .concat();
        m.batches.push(BatchRecord {
            id: i as u64,
            start: a as u64,
            end: b as u64,
            size: text.chars().count() as u64,
            sha: digest(text.as_bytes()),
            extra: Default::default(),
        });
        if batch_is_exception(b - a + 1, text.chars().count()) {
            log.push(format!(
                "批次 {i} 篇幅例外 {}章 {}字元",
                b - a + 1,
                text.chars().count()
            ));
            exceptions.push(json!({
                "batch": i,
                "chapters": b - a + 1,
                "size": text.chars().count(),
            }));
        }
    }
    if let Some(old) = &old {
        check(*old == m, "批次劃分改變，請另建書目錄")?;
    }
    let batches = m.batches.clone();
    for batch in &batches {
        let text: String = (batch.start..=batch.end)
            .map(|n| read(&format!("chapters/ch_{n:04}.txt")))
            .collect::<Result<Vec<_>>>()?
            .concat();
        write(&format!("batches/batch_{:03}.txt", batch.id), &text)?;
    }
    write("state/chapter_anomalies.log", &(log.join("\n") + "\n"))?;
    write("state/manifest.json", &dump_typed(&m))?;
    let report = build_report(
        &m.chapters,
        story_count,
        duplicates,
        gaps,
        empty,
        &sizes,
        batches.len(),
        exceptions,
    );
    write("state/source_report.json", &dump(&report))?;
    extend_progress(&mut p, batches.iter().map(|batch| batch.id));
    write("progress.json", &dump_typed(&p))?;
    ensure_index_files()?;
    println!(
        "{cs_len} chapters {story_count} story {} batches",
        batches.len()
    );
    print_summary(&report);
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_parses_digits_and_chinese() {
        assert_eq!(number("101"), 101);
        assert_eq!(number("１０１"), 101);
        assert_eq!(number("十"), 10);
        assert_eq!(number("十一"), 11);
        assert_eq!(number("二十"), 20);
        assert_eq!(number("一百零一"), 101);
        assert_eq!(number("兩百"), 200);
        assert_eq!(number("一〇一"), 101);
        assert_eq!(number("一萬二千三百四十五"), 12345);
        assert_eq!(number("一万"), 10000);
        assert_eq!(number("十万"), 100000);
    }

    #[test]
    fn groups_splits_even_batches() {
        assert_eq!(groups(&[]), Vec::<(usize, usize)>::new());
        assert_eq!(groups(&[1000]), vec![(1, 1)]);
        assert_eq!(groups(&[2375; 20]), vec![(1, 20)]);
        assert_eq!(groups(&vec![2375; 40]), vec![(1, 20), (21, 40)]);
        assert_eq!(groups(&[1900; 25]), vec![(1, 25)]);
        // 長章書，字數預算優先於章數下限。
        let long = groups(&[20000; 6]);
        assert!(long.iter().all(|(a, b)| (b - a + 1) * 20000 <= 60000));
        assert_eq!(long.last().unwrap().1, 6);
    }

    fn manifest_with(title: &str, spans: Vec<[u64; 2]>) -> Manifest {
        Manifest {
            path: String::new(),
            sha: String::new(),
            encoding: String::new(),
            chapters: vec![ChapterRecord {
                start: 0,
                end: 0,
                number: "1".to_string(),
                title: title.to_string(),
                story: true,
                spans,
                sha: None,
                extra: Default::default(),
            }],
            batches: Vec::new(),
            ad: None,
            limit: None,
            exclude_title: Vec::new(),
            story_limit: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn render_segments_long_paragraph() {
        let text = format!("{}。{}", "甲".repeat(400), "乙".repeat(200));
        let raw: Vec<char> = text.chars().collect();
        let m = manifest_with("開始", vec![[0, raw.len() as u64]]);
        let rendered = render(&raw, &m, 1).unwrap();
        let lines: Vec<&str> = rendered.trim_end_matches('\n').split('\n').collect();
        assert_eq!(lines[0], "### 第1章 開始");
        assert_eq!(lines[1].chars().count(), 401);
        assert_eq!(lines[2].chars().count(), 200);
        assert!(rendered.ends_with('\n'));
    }

    #[test]
    fn render_separator_line_flushes_buffer() {
        let text = "正文---後文";
        let raw: Vec<char> = text.chars().collect();
        let m = manifest_with("", vec![[0, 2], [2, 5], [5, 7]]);
        assert_eq!(render(&raw, &m, 1).unwrap(), "### 第1章\n正文\n---\n後文\n");
    }
}
