//! 只解析 L1 契約中的事實欄位，依章節範圍與名稱首次可見時間建立證據。
use super::*;
use std::sync::LazyLock;

static TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Ch\.\s*([0-9]+)(?:\s*[-–—]\s*([0-9]+))?").unwrap());

pub(super) struct MaterialSentence {
    pub start: u64,
    pub end: u64,
    pub text: String,
}

impl MaterialSentence {
    pub fn within(&self, segment: &SummarySegment) -> bool {
        segment.start <= self.start && self.end <= segment.end
    }
}

fn tagged(s: &str, fact: bool) -> Option<MaterialSentence> {
    let mut tags = TAG.captures_iter(s);
    let cap = tags.next()?;
    if tags.next().is_some() {
        return None;
    }
    let start: u64 = cap[1].parse().ok()?;
    let end = match cap.get(2) {
        Some(value) => value.as_str().parse().ok()?,
        None => start,
    };
    if start == 0 || start > end {
        return None;
    }
    let tag = cap.get(0)?;
    let before = s[..tag.start()].trim_end();
    let after = s[tag.end()..].trim_start();
    if after.starts_with(['-', '–', '—', ',', '，', '、']) {
        return None;
    }
    let text = if fact {
        let body = if before.is_empty() {
            after.trim_start_matches(['：', ':']).trim()
        } else if before.ends_with(['（', '(']) && matches!(after, "）" | ")") {
            before.trim_end_matches(['（', '(']).trim()
        } else {
            return None;
        };
        if body.is_empty() {
            return None;
        }
        format!("{body}。")
    } else {
        s.to_string()
    };
    Some(MaterialSentence { start, end, text })
}

pub(super) fn material_sentences(slice: &str) -> Vec<MaterialSentence> {
    let mut out = Vec::new();
    let mut section = "";
    for line in slice.lines().map(str::trim) {
        if let Some(field) = line.strip_prefix("- **") {
            section = "";
            let Some((key, value)) = field.split_once("**：") else {
                continue;
            };
            section = key;
            if key == "表層劇情骨架" {
                for block in value
                    .split('[')
                    .filter_map(|part| part.strip_prefix("FACT]"))
                {
                    out.extend(
                        block
                            .split('。')
                            .filter_map(|sentence| tagged(sentence.trim(), true)),
                    );
                }
            }
        } else if line.starts_with('#') {
            section = "";
        } else if let Some(item) = line.strip_prefix("- ")
            && matches!(section, "關鍵原文引證" | "本批退場與去向" | "孤立片段")
            && let Some(sentence) = tagged(item, false)
        {
            out.push(sentence);
        }
    }
    out
}

pub(super) struct Evidence {
    batches: BTreeMap<u64, Vec<MaterialSentence>>,
    records: BTreeMap<String, Vec<EntityRecord>>,
    first: BTreeMap<String, u64>,
}

impl Evidence {
    pub fn load(plan: &SummaryPlan) -> Result<Self> {
        schema::check(!plan.segments.is_empty(), "摘要計畫為空")?;
        let mut previous = 0;
        for (i, s) in plan.segments.iter().enumerate() {
            schema::check(
                s.segment == i as u64 + 1
                    && previous < s.start
                    && s.start <= s.end
                    && !s.batches.is_empty()
                    && s.batches.windows(2).all(|w| w[0] < w[1])
                    && 0 <= s.min_words
                    && s.min_words <= s.target_words
                    && s.target_words <= s.max_words,
                format!("摘要計畫第 {} 段的段號、章界、批號或字數範圍無效", i + 1),
            )?;
            previous = s.end;
        }
        let mut batches = BTreeMap::new();
        for &batch in plan.segments.iter().flat_map(|s| &s.batches) {
            if let std::collections::btree_map::Entry::Vacant(slot) = batches.entry(batch) {
                let slice = schema::read(&format!("accepted/L1_slices/L1_batch_{batch:03}.md"))?;
                slot.insert(material_sentences(&slice));
            }
        }
        let mut evidence = Self::from_records(schema::rows_typed("index/entities.jsonl")?);
        evidence.batches = batches;
        for segment in &plan.segments {
            schema::check(
                evidence.items(segment).next().is_some(),
                format!("段 {} 缺少完整界內章標的素材，請核對 L1", segment.segment),
            )?;
        }
        Ok(evidence)
    }

    pub fn from_records(rows: Vec<EntityRecord>) -> Self {
        let mut first = BTreeMap::<String, u64>::new();
        let mut records = BTreeMap::<String, Vec<EntityRecord>>::new();
        for row in rows {
            let at = row.chapter.max(row.effective_valid_from());
            for name in std::iter::once(&row.name).chain(&row.aliases) {
                if name.chars().count() >= 2 {
                    first
                        .entry(name.clone())
                        .and_modify(|v| *v = (*v).min(at))
                        .or_insert(at);
                }
            }
            records.entry(row.id.clone()).or_default().push(row);
        }
        Self {
            batches: BTreeMap::new(),
            records,
            first,
        }
    }

    pub fn visible(&self, end: u64) -> BTreeMap<&str, &EntityRecord> {
        self.records
            .iter()
            .filter_map(|(id, rows)| {
                let latest = rows
                    .iter()
                    .filter(|r| r.chapter <= end && r.effective_valid_from() <= end)
                    .max_by_key(|r| (r.effective_valid_from(), r.chapter))?;
                latest.is_valid_at(end).then_some((id.as_str(), latest))
            })
            .collect()
    }

    fn items<'a>(
        &'a self,
        segment: &'a SummarySegment,
    ) -> impl Iterator<Item = &'a MaterialSentence> {
        segment
            .batches
            .iter()
            .flat_map(|id| &self.batches[id])
            .filter(move |s| s.within(segment))
    }

    pub fn text(&self, segment: &SummarySegment) -> String {
        self.items(segment)
            .map(|s| format!("[Ch. {}-{}] {}", s.start, s.end, s.text))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn future(&self, end: u64) -> impl Iterator<Item = (&String, u64)> {
        self.first
            .iter()
            .filter(move |(_, at)| **at > end)
            .map(|(name, at)| (name, *at))
    }
}
