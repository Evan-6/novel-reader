//! 內建調度狀態機。
//! 外部 runner 只需迴圈呼叫 next_action，依輸出派子代理或執行命令。
//! verify 失敗時把錯誤訊息以 failed 傳回，下一步會是 L1 repair。
//! manifest 與 progress 經 schema 強型別契約讀取，Value 只保留在 action 輸出組裝。
//!
//! 摘要尾段同樣由狀態機調度，不靠協調者記憶流程。狀態落盤
//! staging/summary_flow.json，每步完成以檔案證據判定，協調者
//! 重啟或換人後呼叫 orchestrate 即可由磁碟重建下一步。舊書
//! 目錄無狀態檔時由既有產物推斷。協調者只派工，流程以
//! orchestrate 輸出為準，不自行跳步或補流程。
//!
//! 調度閉環：`orchestrate drive` 連續執行所有程式步驟（plan、
//! material、assemble、check），直到需要派子代理才停下輸出
//! 派工 brief。調度者每收到子代理回報就跑 drive，不手動判斷
//! 或手跑程式步驟。`orchestrate status` 輸出機械可判定的停滯
//! 狀態，外部看門狗定時查 status，wake 為真時叫醒調度者續跑
//! drive。框架只提供 status 與 drive，看門狗由調度環境實作。

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use std::time::SystemTime;

use crate::config::ResolvedConfig;
use crate::schema::{self, BatchStatus, SummaryPlan};
use crate::stages;
use crate::summary;

fn action(
    name: &str,
    params: Value,
    read: Value,
    write: Value,
    commands: Value,
    brief: &str,
) -> Value {
    // executor 區分派子代理與程式直接執行，調度者照做不猜。
    let executor = match name {
        "L1 read" | "L1 repair" | "L1.5 window" | "L2 read" => "subagent",
        "blocked" => "coordinator",
        "done" => "none",
        _ => "program",
    };
    json!({
        "action": name,
        "executor": executor,
        "params": params,
        "read": read,
        "write": write,
        "commands": commands,
        "brief": brief,
    })
}

fn window_due(cfg: &ResolvedConfig, end: u64, window_end: u64, total: u64) -> bool {
    end > window_end && (end - window_end >= cfg.state.window_chapters || end == total)
}

pub fn next_action(cfg: &ResolvedConfig, failed: Option<&str>) -> Result<Value> {
    let result = decide(cfg, failed)?;
    print!("{}", schema::dump(&result));
    Ok(result)
}

fn decide(cfg: &ResolvedConfig, failed: Option<&str>) -> Result<Value> {
    let progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    let total = manifest.chapters.len() as u64;
    let end = stages::verified_through(&manifest, &progress) as u64;
    let batches = &manifest.batches;

    if let Some(blocked) = batches
        .iter()
        .find(|batch| progress.l1_status(batch.id) == Some(BatchStatus::Blocked))
    {
        let i = blocked.id;
        return Ok(action(
            "blocked",
            json!({"batch": i}),
            json!([]),
            json!([]),
            json!([]),
            &format!(
                "Batch {i:03} 已 blocked，先查明失敗原因並人工修正，再把 progress.json 中該批改回 pending。"
            ),
        ));
    }

    if let Some(pending) = batches
        .iter()
        .find(|batch| progress.l1_status(batch.id) != Some(BatchStatus::Verified))
    {
        let i = pending.id;
        let params = json!({
            "batch": i,
            "start": pending.start,
            "end": pending.end,
        });
        // 條目檔是唯一提交來源。
        let entries = crate::entries::entries_path(i as usize);
        let staging = if Path::new(&entries).exists() {
            vec![entries]
        } else {
            Vec::new()
        };
        if !staging.is_empty() && staging.iter().all(|path| Path::new(path).exists()) {
            if let Some(failed) = failed.filter(|text| !text.is_empty()) {
                return Ok(action(
                    "L1 repair",
                    params,
                    json!(staging),
                    json!(staging),
                    json!([format!("novel-reader verify {i} --selfcheck")]),
                    &format!(
                        "修正 Batch {i:03} 的 staging 候選檔，驗證錯誤如下：{failed}。只改條目檔，修完跑自檢，不要執行 publish。"
                    ),
                ));
            }
            return Ok(action(
                "L1 verify",
                params,
                json!(staging),
                json!([]),
                json!([
                    format!("novel-reader verify {i} --selfcheck"),
                    format!("novel-reader verify {i} --fix --publish"),
                ]),
                "調度者獨立驗證。WARNING 必須釐清後才以 --ack 確認發布，驗證失敗把錯誤訊息以 novel-reader orchestrate --failed 傳回。",
            ));
        }
        let data = stages::dispatch(cfg, false)?;
        let next = &data["next"];
        let brief = next["brief"].as_str().unwrap_or_default();
        return Ok(action(
            "L1 read",
            params,
            next["read"].clone(),
            next["write"].clone(),
            json!([]),
            brief,
        ));
    }

    // L1 全驗收後先走摘要尾段狀態機，done 才進 L1.5。
    if let Some(value) = summary_next(failed)? {
        return Ok(value);
    }

    let window_end = progress.window_end();
    if window_due(cfg, end, window_end, total) {
        if Path::new("staging/arcs.md").exists() {
            return Ok(action(
                "L1.5 arcs",
                json!({"window_end": end}),
                json!(["staging/arcs.md"]),
                json!(["accepted/L1_5/arcs.md"]),
                json!(["novel-reader stages arcs"]),
                "發布分篇表，已定 final 列不得改動。",
            ));
        }
        return Ok(action(
            "L1.5 window",
            json!({"window_end": end}),
            json!(["staging/window.md", "prompts/L1_5.md"]),
            json!(["staging/arcs.md"]),
            json!(["novel-reader stages window"]),
            "先執行 window 命令，再依 prompts/L1_5.md 只以 window.md 分篇，交付 staging/arcs.md 分篇表。",
        ));
    }

    let arcs = progress.arcs();
    for arc in arcs {
        let i = arc.id;
        if arc.status != "final" || progress.l2_status(i) == Some("verified") {
            continue;
        }
        let params = json!({
            "arc": i,
            "start": arc.start,
            "end": arc.end,
        });
        let packet = format!("staging/packet_{i:02}.json");
        if !Path::new(&packet).exists() {
            return Ok(action(
                "L2 packet",
                params,
                json!([]),
                json!([packet]),
                json!([format!("novel-reader stages packet {i}")]),
                "產生本篇 packet，reread 區間需另派子代理補讀界內原文。",
            ));
        }
        let arc_file = format!("staging/arc_{i:02}.md");
        if !Path::new(&arc_file).exists() {
            return Ok(action(
                "L2 read",
                params,
                json!([packet, "prompts/L2.md"]),
                json!([arc_file]),
                json!([]),
                &format!(
                    "依 prompts/L2.md 只使用 packet 寫 {} 篇章分析，每項判斷附章號或引文 ID。",
                    arc.name
                ),
            ));
        }
        return Ok(action(
            "L2 finish",
            params,
            json!([arc_file]),
            json!([format!("accepted/L2_arcs/arc_{i:02}.md")]),
            json!([format!("novel-reader stages finish {i}")]),
            "複驗引文並發布本篇分析。",
        ));
    }

    if !arcs.is_empty()
        && window_end == total
        && arcs.iter().any(|arc| arc.status == "final")
        && arcs
            .iter()
            .filter(|arc| arc.status == "final")
            .all(|arc| progress.l2_status(arc.id) == Some("verified"))
    {
        if progress.l3.as_deref() != Some("verified") {
            return Ok(action(
                "L3 merge",
                json!({}),
                json!(["accepted/L2_arcs/"]),
                json!(["accepted/L3_master/master_arc_analysis.md"]),
                json!(["novel-reader stages merge"]),
                "合併全部篇章分析為全書總檔，之後依 prompts/L3.md 問答。",
            ));
        }
        return Ok(action(
            "done",
            json!({}),
            json!([]),
            json!([]),
            json!([]),
            "全書 L1、L1.5、L2、L3 均已完成。",
        ));
    }

    Ok(action(
        "blocked",
        json!({"verified_through": end}),
        json!([]),
        json!([]),
        json!([]),
        "狀態無法自動判斷下一步，請檢查 progress.json 的 arcs、L2 與 window_end。",
    ))
}

// ---- 摘要尾段調度狀態機 ----

pub const SUMMARY_FLOW: &str = "staging/summary_flow.json";
const REVIEW_POINTS: &str = "staging/summary_review_points.md";
const WRITER_RESPONSE: &str = "staging/summary_writer_response.md";
const MATERIAL_DIR: &str = "staging/summary_material";
const SEGMENTS_DIR: &str = "staging/summary_segments";

/// 摘要流程步驟，順序即推進順序，不跳步。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SummaryStep {
    Plan,
    Material,
    Draft,
    ReviewPoints,
    WriterResponse,
    Recheck,
    Credential,
    Assemble,
    Check,
    Done,
}

impl SummaryStep {
    const ALL: [SummaryStep; 10] = [
        SummaryStep::Plan,
        SummaryStep::Material,
        SummaryStep::Draft,
        SummaryStep::ReviewPoints,
        SummaryStep::WriterResponse,
        SummaryStep::Recheck,
        SummaryStep::Credential,
        SummaryStep::Assemble,
        SummaryStep::Check,
        SummaryStep::Done,
    ];

    fn name(self) -> &'static str {
        match self {
            SummaryStep::Plan => "plan",
            SummaryStep::Material => "material",
            SummaryStep::Draft => "draft",
            SummaryStep::ReviewPoints => "review_points",
            SummaryStep::WriterResponse => "writer_response",
            SummaryStep::Recheck => "recheck",
            SummaryStep::Credential => "credential",
            SummaryStep::Assemble => "assemble",
            SummaryStep::Check => "check",
            SummaryStep::Done => "done",
        }
    }

    fn from_name(name: &str) -> Option<SummaryStep> {
        SummaryStep::ALL.iter().copied().find(|s| s.name() == name)
    }

    fn next(self) -> SummaryStep {
        let i = SummaryStep::ALL
            .iter()
            .position(|s| *s == self)
            .unwrap_or(9);
        SummaryStep::ALL[(i + 1).min(9)]
    }
}

/// 單一步驟的起訖紀錄。started_at 是該步變得可執行的時刻
/// （前置產物落盤時間），completed_at 是本步產物落盤時間，
/// digest 是產物雜湊。皆為 Unix 秒，0 表示舊狀態檔無紀錄。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StepRecord {
    step: String,
    #[serde(default)]
    started_at: i64,
    #[serde(default)]
    completed_at: i64,
    #[serde(default)]
    digest: String,
}

/// 落盤的流程狀態。step 是下一步待做步驟，plan_digest 鎖定
/// 本輪 plan，plan 變更即重置。fresh 表示本輪產物須新於
/// plan，舊輪殘留檔案不算完成。locked_ok 表示連載追加時
/// 未標 rewrite 的舊分段可沿用。check_digest 記錄 check
/// 通過當下的交付摘要雜湊，摘要被改動即失效重驗。
/// step_started_at 供停滯判定，history 記錄每步起訖與產物
/// digest。舊版狀態檔缺時間欄位時以產物 mtime 補齊推斷。
/// 拆批派工進度。writer_response 待修段數超過門檻或
/// recheck 複核段數超過門檻時自動切小批次，每批落盤
/// 批次檔即推進，全部批次完成才進下一步。中斷後由
/// 批次檔與本紀錄續跑，不重派已完成批次。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct BatchProgress {
    step: String,
    total: usize,
    done: Vec<usize>,
    #[serde(default)]
    updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SummaryFlow {
    #[serde(default = "flow_version")]
    version: u32,
    step: String,
    #[serde(default)]
    plan_digest: String,
    #[serde(default)]
    check_digest: String,
    #[serde(default)]
    fresh: bool,
    #[serde(default)]
    locked_ok: bool,
    #[serde(default)]
    step_started_at: i64,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    history: Vec<StepRecord>,
    #[serde(default)]
    batches: Vec<BatchProgress>,
}

fn flow_version() -> u32 {
    1
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl SummaryFlow {
    fn new(step: SummaryStep) -> SummaryFlow {
        SummaryFlow {
            version: 2,
            step: step.name().to_string(),
            plan_digest: String::new(),
            check_digest: String::new(),
            fresh: false,
            locked_ok: false,
            step_started_at: 0,
            updated_at: 0,
            history: Vec::new(),
            batches: Vec::new(),
        }
    }

    fn save(&mut self) -> Result<()> {
        self.version = 2;
        self.updated_at = now_unix();
        schema::write(SUMMARY_FLOW, &schema::dump_typed(self))
    }
}

fn load_flow() -> Option<SummaryFlow> {
    schema::load_typed::<SummaryFlow>(SUMMARY_FLOW).ok()
}

fn file_digest(path: &str) -> String {
    std::fs::read(path)
        .map(|bytes| schema::digest(&bytes))
        .unwrap_or_default()
}

fn mtime(path: &str) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn nonempty(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn mtime_unix(path: &str) -> i64 {
    mtime(path)
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 每步的產物路徑，供 digest 與完成時間判定。
fn artifact_paths(step: SummaryStep, ev: &SummaryEvidence) -> Vec<String> {
    match step {
        SummaryStep::Plan => vec![summary::PLAN.to_string()],
        SummaryStep::Material => ev
            .plan
            .as_ref()
            .map(|p| segment_files(p, MATERIAL_DIR))
            .unwrap_or_default(),
        SummaryStep::Draft => ev
            .plan
            .as_ref()
            .map(|p| segment_files(p, SEGMENTS_DIR))
            .unwrap_or_default(),
        SummaryStep::ReviewPoints => vec![REVIEW_POINTS.to_string()],
        SummaryStep::WriterResponse => vec![WRITER_RESPONSE.to_string()],
        SummaryStep::Recheck | SummaryStep::Credential => {
            vec![summary::REVIEW_CREDENTIAL.to_string()]
        }
        SummaryStep::Assemble | SummaryStep::Check | SummaryStep::Done => {
            vec![summary::SUMMARY.to_string()]
        }
    }
}

/// 產物落盤時間，取全部產物中最晚者。缺產物回 0。
fn artifact_completed_at(step: SummaryStep, ev: &SummaryEvidence) -> i64 {
    artifact_paths(step, ev)
        .iter()
        .map(|p| mtime_unix(p))
        .max()
        .unwrap_or(0)
}

/// 產物 digest，多檔時雜湊各檔 digest 的串接。
fn artifact_digest(step: SummaryStep, ev: &SummaryEvidence) -> String {
    let joined: String = artifact_paths(step, ev)
        .iter()
        .map(|p| file_digest(p))
        .collect();
    if joined.is_empty() {
        String::new()
    } else {
        schema::digest(joined.as_bytes())
    }
}

/// 磁碟證據快照。每步完成與否只看產物，不看協調者自報。
struct SummaryEvidence {
    plan: Option<SummaryPlan>,
    plan_digest: String,
    material_complete: bool,
    draft_complete: bool,
    points: bool,
    response: bool,
    credential_exists: bool,
    credential_issues: Vec<String>,
    summary_exists: bool,
    summary_fresh: bool,
    // fresh 模式下各產物是否新於其前置產物
    material_fresh: bool,
    draft_fresh: bool,
    points_fresh: bool,
    response_fresh: bool,
    credential_fresh: bool,
}

fn segment_files(plan: &SummaryPlan, dir: &str) -> Vec<String> {
    plan.segments
        .iter()
        .map(|s| format!("{dir}/segment_{:03}.md", s.segment))
        .collect()
}

/// 拆批門檻。單次子代理任務太重是尾段停滯的放大器，
/// 待修段數超過 10 或複核超過 20 自動切小批次。
const RESPOND_BATCH_MAX: usize = 10;
const RECHECK_BATCH_MAX: usize = 20;

fn batch_file(step: SummaryStep, batch: usize) -> String {
    match step {
        SummaryStep::WriterResponse => {
            format!("staging/summary_writer_response_batch_{batch:02}.md")
        }
        _ => format!("staging/summary_recheck_batch_{batch:02}.md"),
    }
}

/// 從修訂點檔解析待修段號。修訂點格式含段號，掃描
/// 「段」後數字取相異段號排序，不解析散文語意。
fn point_segments(content: &str) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    let chars: Vec<char> = content.chars().collect();
    for i in 0..chars.len() {
        if chars[i] != '段' {
            continue;
        }
        let digits: String = chars[i + 1..]
            .iter()
            .skip_while(|c| **c == ' ')
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(n) = digits.parse::<u64>()
            && n > 0
            && !out.contains(&n)
        {
            out.push(n);
        }
    }
    out.sort_unstable();
    out
}

/// 該步的拆批計畫。回傳每批段號清單，空表示不拆批
/// （段數未超門檻，單次派工照舊）。
fn batch_plan(step: SummaryStep, ev: &SummaryEvidence) -> Vec<Vec<u64>> {
    let (segments, max) = match step {
        SummaryStep::WriterResponse => {
            let content = schema::read(REVIEW_POINTS).unwrap_or_default();
            (point_segments(&content), RESPOND_BATCH_MAX)
        }
        SummaryStep::Recheck => {
            let all: Vec<u64> = ev
                .plan
                .as_ref()
                .map(|p| p.segments.iter().map(|s| s.segment).collect())
                .unwrap_or_default();
            (all, RECHECK_BATCH_MAX)
        }
        _ => return Vec::new(),
    };
    if segments.len() <= max {
        return Vec::new();
    }
    segments.chunks(max).map(|c| c.to_vec()).collect()
}

/// 已落盤的批次編號（1-based）。
fn batches_done(step: SummaryStep, plan: &[Vec<u64>]) -> Vec<usize> {
    (1..=plan.len())
        .filter(|b| nonempty(&batch_file(step, *b)))
        .collect()
}

fn batches_complete(step: SummaryStep, ev: &SummaryEvidence) -> bool {
    let plan = batch_plan(step, ev);
    plan.is_empty() || batches_done(step, &plan).len() == plan.len()
}

fn gather_evidence() -> SummaryEvidence {
    let plan = schema::load_typed::<SummaryPlan>(summary::PLAN)
        .ok()
        .filter(|p| !p.segments.is_empty());
    let plan_digest = file_digest(summary::PLAN);
    let plan_mtime = mtime(summary::PLAN);
    let (mut material_complete, mut draft_complete) = (false, false);
    let (mut material_fresh, mut draft_fresh) = (false, false);
    if let Some(plan) = &plan {
        let materials = segment_files(plan, MATERIAL_DIR);
        let segments = segment_files(plan, SEGMENTS_DIR);
        material_complete = materials.iter().all(|p| nonempty(p));
        draft_complete = segments.iter().all(|p| nonempty(p));
        material_fresh = material_complete
            && plan_mtime
                .is_some_and(|t| materials.iter().all(|p| mtime(p).is_some_and(|m| m >= t)));
        let material_latest = materials.iter().filter_map(|p| mtime(p)).max();
        draft_fresh = draft_complete
            && material_latest.is_some_and(|t| {
                plan.segments.iter().zip(&segments).all(|(seg, path)| {
                    // 連載追加鎖定段不需重寫，rewrite 段必須新於素材包。
                    !seg.rewrite || mtime(path).is_some_and(|m| m >= t)
                })
            });
    }
    let credential_exists = nonempty(summary::REVIEW_CREDENTIAL);
    let credential_issues = if credential_exists {
        schema::read(summary::REVIEW_CREDENTIAL)
            .map(|c| summary::review_credential_issues(&c))
            .unwrap_or_else(|e| vec![e.to_string()])
    } else {
        vec![format!("缺審核憑證檔 {}", summary::REVIEW_CREDENTIAL)]
    };
    let summary_exists = nonempty(summary::SUMMARY);
    let summary_fresh = summary_exists
        && mtime(summary::REVIEW_CREDENTIAL)
            .is_none_or(|t| mtime(summary::SUMMARY).is_some_and(|m| m >= t));
    let seg_latest = plan.as_ref().and_then(|plan| {
        segment_files(plan, SEGMENTS_DIR)
            .iter()
            .filter_map(|p| mtime(p))
            .max()
    });
    SummaryEvidence {
        plan,
        plan_digest,
        material_complete,
        draft_complete,
        points: nonempty(REVIEW_POINTS),
        response: nonempty(WRITER_RESPONSE),
        credential_exists,
        credential_issues,
        summary_exists,
        summary_fresh,
        material_fresh,
        draft_fresh,
        points_fresh: nonempty(REVIEW_POINTS)
            && seg_latest.is_some_and(|t| mtime(REVIEW_POINTS).is_some_and(|m| m >= t)),
        response_fresh: nonempty(WRITER_RESPONSE)
            && mtime(REVIEW_POINTS).is_some_and(|t| mtime(WRITER_RESPONSE).is_some_and(|m| m >= t)),
        credential_fresh: credential_exists
            && mtime(WRITER_RESPONSE)
                .is_some_and(|t| mtime(summary::REVIEW_CREDENTIAL).is_some_and(|m| m >= t)),
    }
}

impl SummaryEvidence {
    /// 該步產物是否存在。fresh 為真時另要求產物新於前置，
    /// 舊輪殘留不算本輪完成。locked_ok 放寬鎖定分段的新鮮度，
    /// 但審核辯論產物仍須本輪新產。
    fn complete(&self, step: SummaryStep, flow: &SummaryFlow) -> bool {
        let fresh = flow.fresh;
        match step {
            SummaryStep::Plan => self.plan.is_some(),
            SummaryStep::Material => self.material_complete && (!fresh || self.material_fresh),
            SummaryStep::Draft => {
                self.draft_complete
                    && (!fresh || self.draft_fresh || flow.locked_ok && self.draft_complete)
            }
            SummaryStep::ReviewPoints => self.points && (!fresh || self.points_fresh),
            SummaryStep::WriterResponse => {
                self.response && (!fresh || self.response_fresh) && batches_complete(step, self)
            }
            SummaryStep::Recheck => {
                self.credential_exists
                    && (!fresh || self.credential_fresh)
                    && batches_complete(step, self)
            }
            SummaryStep::Credential => self.credential_issues.is_empty(),
            SummaryStep::Assemble => self.summary_exists && self.summary_fresh,
            SummaryStep::Check => {
                self.summary_exists
                    && !flow.check_digest.is_empty()
                    && flow.check_digest == file_digest(summary::SUMMARY)
            }
            SummaryStep::Done => true,
        }
    }
}

/// 由證據推斷目前步驟。狀態檔存在時以記錄步驟為準，但前置
/// 產物缺失時退回最早缺漏步，不跳步。無狀態檔的舊目錄由
/// 既有產物推斷。推進後落盤，換人接續不靠記憶。
fn summary_flow_state() -> Result<(SummaryStep, SummaryFlow, SummaryEvidence)> {
    let ev = gather_evidence();
    let recorded = load_flow();
    let mut flow = match recorded {
        Some(flow) if !flow.plan_digest.is_empty() && flow.plan_digest != ev.plan_digest => {
            // plan 已變更，舊輪產物不算本輪完成。上一輪已 done
            // 視為連載追加，鎖定分段可沿用，辯論須重跑。
            let locked_ok = flow.step == SummaryStep::Done.name();
            SummaryFlow {
                step: if ev.plan.is_some() {
                    SummaryStep::Material.name().to_string()
                } else {
                    SummaryStep::Plan.name().to_string()
                },
                plan_digest: ev.plan_digest.clone(),
                fresh: true,
                locked_ok,
                ..SummaryFlow::new(SummaryStep::Plan)
            }
        }
        Some(flow) => flow,
        None => {
            // 舊目錄推斷。無 plan 但已有交付摘要視為舊版完成，
            // 不擋後續階段。缺憑證的舊目錄停在 recheck 補憑證。
            let mut flow = SummaryFlow::new(SummaryStep::Plan);
            flow.plan_digest = ev.plan_digest.clone();
            if ev.plan.is_none() && ev.summary_exists {
                flow.step = SummaryStep::Done.name().to_string();
            }
            flow
        }
    };
    if flow.plan_digest.is_empty() {
        flow.plan_digest = ev.plan_digest.clone();
    }
    let recorded_step = SummaryStep::from_name(&flow.step).unwrap_or(SummaryStep::Plan);
    let mut step = recorded_step;
    // 防跳步：記錄步驟之前有產物缺失，退回最早缺漏步。
    // 新鮮度只在推進時檢查，退回判定看產物存在即可，
    // 寫手修訂使分段新於修訂點不構成退回理由。
    let existence = SummaryFlow {
        fresh: false,
        ..flow.clone()
    };
    for prior in SummaryStep::ALL {
        if prior >= step {
            break;
        }
        if !ev.complete(prior, &existence) {
            step = prior;
            break;
        }
    }
    // 推進：證據齊全的步驟自動越過，逐歩記錄起訖與 digest。
    // 下一步的開始時間取前置產物落盤時刻，不取觀察時刻，
    // 調度者漏接回報期間的停留才會被 status 量到。
    let mut entered_at = if step < recorded_step {
        // 產物缺失退回，停留自觀察時刻重新起算。
        now_unix()
    } else if flow.step_started_at > 0 {
        flow.step_started_at
    } else if step > SummaryStep::Plan {
        // 舊狀態檔無時間紀錄，以前置產物落盤時刻推斷。
        let prev = SummaryStep::ALL[SummaryStep::ALL.iter().position(|s| *s == step).unwrap() - 1];
        artifact_completed_at(prev, &ev)
    } else {
        now_unix()
    };
    while step != SummaryStep::Done && ev.complete(step, &flow) {
        let completed_at = artifact_completed_at(step, &ev);
        flow.history.retain(|r| r.step != step.name());
        flow.history.push(StepRecord {
            step: step.name().to_string(),
            started_at: entered_at,
            completed_at,
            digest: artifact_digest(step, &ev),
        });
        entered_at = if completed_at > 0 {
            completed_at
        } else {
            now_unix()
        };
        step = step.next();
    }
    if step != recorded_step || flow.step_started_at == 0 {
        flow.step_started_at = entered_at;
    }
    flow.step = step.name().to_string();
    // 拆批進度落盤，中斷可續。每批落盤更新時間戳，
    // status 停留判定以最後批次活動為準不誤報停滯。
    for batched in [SummaryStep::WriterResponse, SummaryStep::Recheck] {
        let plan = batch_plan(batched, &ev);
        if plan.is_empty() {
            continue;
        }
        let done = batches_done(batched, &plan);
        let updated_at = done
            .iter()
            .map(|b| mtime_unix(&batch_file(batched, *b)))
            .max()
            .unwrap_or(0);
        flow.batches.retain(|b| b.step != batched.name());
        flow.batches.push(BatchProgress {
            step: batched.name().to_string(),
            total: plan.len(),
            done,
            updated_at,
        });
    }
    flow.save()?;
    Ok((step, flow, ev))
}

/// summary plan 完成後記錄。plan 指紋變更由狀態機下次呼叫
/// 時重置，plan 指令本身只落盤指紋與下一步。
pub fn record_summary_plan() -> Result<()> {
    let digest = file_digest(summary::PLAN);
    let prior = load_flow();
    let locked_ok = prior
        .as_ref()
        .is_some_and(|f| f.step == SummaryStep::Done.name());
    let changed = prior
        .as_ref()
        .is_some_and(|f| !f.plan_digest.is_empty() && f.plan_digest != digest);
    let mut flow = prior.unwrap_or_else(|| SummaryFlow::new(SummaryStep::Material));
    if changed || flow.step == SummaryStep::Plan.name() {
        // plan 完成直接記入 history，狀態機不需再觀察 plan 步。
        let completed_at = mtime_unix(summary::PLAN);
        flow.history.retain(|r| r.step != SummaryStep::Plan.name());
        flow.history.push(StepRecord {
            step: SummaryStep::Plan.name().to_string(),
            started_at: if flow.step_started_at > 0 {
                flow.step_started_at
            } else {
                completed_at
            },
            completed_at,
            digest: digest.clone(),
        });
        flow.step = SummaryStep::Material.name().to_string();
        flow.step_started_at = completed_at;
        flow.fresh = true;
        flow.locked_ok = locked_ok;
        flow.check_digest.clear();
    }
    flow.plan_digest = digest;
    flow.save()
}

/// summary check 通過後記錄交付摘要雜湊，狀態機據此判定
/// done。摘要之後被改動，雜湊不符自動退回 check 步。
pub fn record_summary_check() -> Result<()> {
    let mut flow = load_flow().unwrap_or_else(|| SummaryFlow::new(SummaryStep::Check));
    flow.check_digest = file_digest(summary::SUMMARY);
    flow.plan_digest = file_digest(summary::PLAN);
    let completed_at = now_unix();
    flow.history.retain(|r| r.step != SummaryStep::Check.name());
    flow.history.push(StepRecord {
        step: SummaryStep::Check.name().to_string(),
        started_at: flow.step_started_at,
        completed_at,
        digest: flow.check_digest.clone(),
    });
    flow.step = SummaryStep::Done.name().to_string();
    flow.step_started_at = completed_at;
    flow.save()
}

fn summary_action(step: SummaryStep, ev: &SummaryEvidence, failed: Option<&str>) -> Value {
    let segments = ev.plan.as_ref().map_or(0, |p| p.segments.len());
    let params = json!({"step": step.name(), "segments": segments});
    let mut value = match step {
        SummaryStep::Plan => action(
            "summary plan",
            params,
            json!(["accepted/L1_slices/"]),
            json!([summary::PLAN, SUMMARY_FLOW]),
            json!(["novel-reader summary plan"]),
            "程式執行。依書級快照密度產出分段計畫，密度不在此步調整。",
        ),
        SummaryStep::Material => action(
            "summary material",
            params,
            json!([summary::PLAN]),
            json!([format!("{MATERIAL_DIR}/")]),
            json!(["novel-reader summary material"]),
            "程式執行。產出分段素材包，寫手與審核者之後只讀素材包。",
        ),
        SummaryStep::Draft => action(
            "summary draft",
            params,
            json!([format!("{MATERIAL_DIR}/"), "prompts/summary.md"]),
            json!([format!("{SEGMENTS_DIR}/")]),
            json!([]),
            "派一名摘要寫手子代理。只讀分段素材包與 prompts/summary.md，逐段寫入 staging/summary_segments/segment_NNN.md，每句句末章號引註。寫手不讀原文、切片與 index。完成後調度者再跑 orchestrate drive，不自行決定下一步。",
        ),
        SummaryStep::ReviewPoints => action(
            "summary review",
            params,
            json!([
                format!("{SEGMENTS_DIR}/"),
                format!("{MATERIAL_DIR}/"),
                "prompts/summary_review.md"
            ]),
            json!([REVIEW_POINTS]),
            json!([]),
            "派一名獨立審核子代理，必須與寫手不同。只讀分段檔、素材包與 prompts/summary_review.md，結構化修訂點寫入 staging/summary_review_points.md，不直接改分段檔。電報腔列修訂點要求整段重排。無修訂點也須落檔明寫。完成後調度者再跑 orchestrate drive。",
        ),
        SummaryStep::WriterResponse => {
            let plan = batch_plan(step, ev);
            if plan.is_empty() {
                action(
                    "summary respond",
                    params,
                    json!([
                        REVIEW_POINTS,
                        format!("{MATERIAL_DIR}/"),
                        "prompts/summary.md"
                    ]),
                    json!([format!("{SEGMENTS_DIR}/"), WRITER_RESPONSE]),
                    json!([]),
                    "派原寫手子代理逐點接受或以素材證據反駁，接受者整段重排修訂分段檔，禁止段內插補。逐點處置寫入 staging/summary_writer_response.md。完成後調度者再跑 orchestrate drive。",
                )
            } else {
                let done = batches_done(step, &plan);
                let batch = (1..=plan.len())
                    .find(|b| !done.contains(b))
                    .unwrap_or(plan.len());
                let segs = &plan[batch - 1];
                let seg_list = segs
                    .iter()
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join("、");
                let mut params = params;
                params["batch"] = json!(batch);
                params["batches_total"] = json!(plan.len());
                params["batch_segments"] = json!(segs);
                action(
                    "summary respond",
                    params,
                    json!([
                        REVIEW_POINTS,
                        format!("{MATERIAL_DIR}/"),
                        "prompts/summary.md"
                    ]),
                    json!([
                        format!("{SEGMENTS_DIR}/"),
                        batch_file(step, batch),
                        WRITER_RESPONSE
                    ]),
                    json!([]),
                    &format!(
                        "拆批派工第 {batch}/{} 批。派原寫手子代理只處理段 {seg_list} 的修訂點，逐點接受或以素材證據反駁，接受者整段重排修訂分段檔，禁止段內插補。本批處置寫入 {}。全部批次完成後彙總逐點處置寫入 staging/summary_writer_response.md。每批完成後調度者再跑 orchestrate drive，狀態機自動派下一批，已完成批次不重派。",
                        plan.len(),
                        batch_file(step, batch)
                    ),
                )
            }
        }
        SummaryStep::Recheck => {
            let plan = batch_plan(step, ev);
            if plan.is_empty() {
                action(
                    "summary recheck",
                    params,
                    json!([
                        REVIEW_POINTS,
                        WRITER_RESPONSE,
                        format!("{SEGMENTS_DIR}/"),
                        format!("{MATERIAL_DIR}/"),
                        "prompts/summary_review.md"
                    ]),
                    json!([summary::REVIEW_CREDENTIAL]),
                    json!([]),
                    "派原獨立審核子代理複核修訂是否落實，分歧依素材證據裁決。定案後落檔 staging/summary_review.md 憑證，含審核者獨立聲明、定案狀態定案、獨立審核意見、L1 衝突與定案說明，格式見 SPEC 第 6 節。憑證不得由寫手自填。完成後調度者再跑 orchestrate drive。",
                )
            } else {
                let done = batches_done(step, &plan);
                let batch = (1..=plan.len())
                    .find(|b| !done.contains(b))
                    .unwrap_or(plan.len());
                let segs = &plan[batch - 1];
                let seg_list = segs
                    .iter()
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join("、");
                let mut params = params;
                params["batch"] = json!(batch);
                params["batches_total"] = json!(plan.len());
                params["batch_segments"] = json!(segs);
                action(
                    "summary recheck",
                    params,
                    json!([
                        REVIEW_POINTS,
                        WRITER_RESPONSE,
                        format!("{SEGMENTS_DIR}/"),
                        format!("{MATERIAL_DIR}/"),
                        "prompts/summary_review.md"
                    ]),
                    json!([batch_file(step, batch), summary::REVIEW_CREDENTIAL]),
                    json!([]),
                    &format!(
                        "拆批派工第 {batch}/{} 批。派原獨立審核子代理只複核段 {seg_list} 的修訂是否落實，分歧依素材證據裁決，本批複核結果寫入 {}。全部批次完成後彙總落檔 staging/summary_review.md 憑證，含審核者獨立聲明、定案狀態定案、獨立審核意見、L1 衝突與定案說明，格式見 SPEC 第 6 節。憑證不得由寫手自填，批次未齊憑證不算完成。每批完成後調度者再跑 orchestrate drive，狀態機自動派下一批，已完成批次不重派。",
                        plan.len(),
                        batch_file(step, batch)
                    ),
                )
            }
        }
        SummaryStep::Credential => action(
            "summary credential",
            params,
            json!([summary::REVIEW_CREDENTIAL]),
            json!([summary::REVIEW_CREDENTIAL]),
            json!([]),
            &format!(
                "派獨立審核子代理修正憑證。現行憑證不合格：{}。修正後調度者再跑 orchestrate drive，憑證未合格前 assemble 照舊被程式擋下。",
                ev.credential_issues.join("；")
            ),
        ),
        SummaryStep::Assemble => action(
            "summary assemble",
            params,
            json!([
                summary::PLAN,
                format!("{SEGMENTS_DIR}/"),
                summary::REVIEW_CREDENTIAL
            ]),
            json!([summary::SUMMARY, "accepted/summary.citations.json"]),
            json!(["novel-reader summary assemble"]),
            "程式執行。憑證已定案，組裝交付摘要與引註對照表。失敗時把錯誤以 orchestrate --failed 傳回，不手改交付版。",
        ),
        SummaryStep::Check => {
            if let Some(failed) = failed.filter(|t| !t.is_empty()) {
                action(
                    "summary repair",
                    params,
                    json!([format!("{SEGMENTS_DIR}/"), format!("{MATERIAL_DIR}/")]),
                    json!([format!("{SEGMENTS_DIR}/")]),
                    json!([
                        "novel-reader summary assemble",
                        "novel-reader summary check"
                    ]),
                    &format!(
                        "派寫手子代理依 check 錯誤整段重排修訂分段檔，錯誤如下：{failed}。修完調度者再跑 orchestrate drive，assemble 與 check 由程式連續執行。"
                    ),
                )
            } else {
                action(
                    "summary check",
                    params,
                    json!([summary::SUMMARY, summary::PLAN]),
                    json!([SUMMARY_FLOW]),
                    json!(["novel-reader summary check"]),
                    "程式執行。check 通過後狀態機記錄交付摘要雜湊並判定完成。失敗時把錯誤以 orchestrate --failed 傳回。",
                )
            }
        }
        SummaryStep::Done => action(
            "summary done",
            params,
            json!([summary::SUMMARY]),
            json!([]),
            json!([]),
            "摘要已組裝且 check 通過，進入後續階段。",
        ),
    };
    // 摘要動作的 executor 以步驟為準，覆寫 action() 的預設推導。
    value["executor"] = json!(match step {
        SummaryStep::Draft
        | SummaryStep::ReviewPoints
        | SummaryStep::WriterResponse
        | SummaryStep::Recheck
        | SummaryStep::Credential => "subagent",
        SummaryStep::Done => "none",
        _ => "program",
    });
    if step == SummaryStep::Check && failed.is_some_and(|t| !t.is_empty()) {
        value["executor"] = json!("subagent");
    }
    value
}

/// L1 全驗收後先走摘要狀態機，done 才進 L1.5 之後階段。
/// 回傳 None 表示摘要完成，調度繼續既有階段判定。
fn summary_next(failed: Option<&str>) -> Result<Option<Value>> {
    let (step, _flow, ev) = summary_flow_state()?;
    if step == SummaryStep::Done {
        return Ok(None);
    }
    Ok(Some(summary_action(step, &ev, failed)))
}

/// 停滯門檻（秒）。程式步驟在 drive 內即時執行，停留超過
/// 門檻表示調度者未跑 drive。派工步驟停留超過門檻表示
/// 子代理未派、已死或異常緩慢，看門狗叫醒調度者確認。
/// 門檻寫死在框架並記入 SPEC，不隨 preset 變動。
const STALL_PROGRAM_SECONDS: i64 = 300;
const STALL_DISPATCH_SECONDS: i64 = 1800;

fn stall_threshold(executor: &str) -> i64 {
    match executor {
        "program" => STALL_PROGRAM_SECONDS,
        "subagent" => STALL_DISPATCH_SECONDS,
        _ => 0,
    }
}

/// drive 連續執行程式步驟，直到需要派子代理、完成或錯誤才停。
/// 輸出最後一個 JSON 物件，含 executed 已執行步驟與 next 下一
/// 動作。程式步驟的人類可讀輸出印在 JSON 之前。調度協議：
/// 每收到子代理回報就跑 drive，next.executor 為 subagent 就
/// 照 brief 派工，為 none 或後續階段動作就照該動作處理，
/// 不手動判斷或手跑 plan、material、assemble、check。
pub fn drive(cfg: &ResolvedConfig, failed: Option<&str>) -> Result<i32> {
    let mut executed: Vec<String> = Vec::new();
    let mut last_step = String::new();
    let (next, ok) = loop {
        let current = decide(cfg, failed)?;
        let name = current["action"].as_str().unwrap_or_default().to_string();
        let step = current["params"]["step"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        // 同一步驟執行後證據未推進，停下交調度者查明，不空轉。
        if !step.is_empty() && step == last_step && executed.contains(&step) {
            break (
                action(
                    "blocked",
                    json!({"step": step}),
                    json!([]),
                    json!([]),
                    json!([]),
                    "程式步驟執行後狀態未推進，產物證據未成立，請查明後再跑 drive。",
                ),
                false,
            );
        }
        let result: Result<i32> = match name.as_str() {
            "summary plan" => summary::plan(cfg).and_then(|_| {
                record_summary_plan()?;
                Ok(0)
            }),
            "summary material" => summary::material(cfg, summary::PLAN, MATERIAL_DIR),
            "summary assemble" => {
                summary::assemble(cfg, summary::PLAN, SEGMENTS_DIR, summary::SUMMARY)
            }
            "summary check" => {
                let status = summary::check_summary(cfg, summary::SUMMARY, summary::PLAN)?;
                if status == 0 {
                    record_summary_check()?;
                }
                Ok(status)
            }
            _ => break (current, true),
        };
        match result {
            Ok(0) => {
                executed.push(step.clone());
                last_step = step;
            }
            Ok(status) => {
                // assemble 或 check 不合格等非零狀態，錯誤已印在上方。
                // 下一步是派寫手修訂，brief 指向本次輸出。
                let repair = summary_action(
                    SummaryStep::Check,
                    &gather_evidence(),
                    Some(&format!(
                        "{step} 不合格，錯誤明細見本次 drive 輸出 JSON 之前的驗證報告"
                    )),
                );
                let _ = status;
                break (repair, false);
            }
            Err(err) => {
                break (
                    action(
                        "blocked",
                        json!({"step": step, "error": format!("{err:#}")}),
                        json!([]),
                        json!([]),
                        json!([]),
                        "程式步驟執行失敗，錯誤見 params.error。查明修正後再跑 drive，不手改交付版。",
                    ),
                    false,
                );
            }
        }
        if executed.len() > SummaryStep::ALL.len() {
            break (
                action(
                    "blocked",
                    json!({}),
                    json!([]),
                    json!([]),
                    json!([]),
                    "drive 推進次數異常，停下查明狀態檔與產物。",
                ),
                false,
            );
        }
    };
    let output = json!({
        "executed": executed,
        "ok": ok,
        "next": next,
    });
    print!("{}", schema::dump(&output));
    Ok(if ok { 0 } else { 1 })
}

/// 機械可判定的調度狀態，供外部看門狗定時查。wake 為真表示
/// 停留逾門檻且下一步可執行，看門狗叫醒調度者續跑 drive；
/// 派工步驟 wake 時調度者先確認子代理是否仍在跑，未派或已死
/// 才重新派工。status 只推進狀態檔紀錄，不執行程式步驟、
/// 不派工。
pub fn status(cfg: &ResolvedConfig) -> Result<Value> {
    let _ = cfg;
    let progress = schema::current()?;
    let manifest = schema::load_manifest()?;
    let l1_done = manifest
        .batches
        .iter()
        .all(|b| progress.l1_status(b.id) == Some(BatchStatus::Verified));
    let now = now_unix();
    let output = if !l1_done {
        // L1 階段以 progress.json 落盤時間量停留。
        let dwell = now - mtime_unix("progress.json");
        let stalled = dwell > STALL_DISPATCH_SECONDS;
        json!({
            "phase": "l1",
            "step": Value::Null,
            "action": "L1 read",
            "executor": "subagent",
            "next_kind": "dispatch",
            "step_started_at": mtime_unix("progress.json"),
            "dwell_seconds": dwell,
            "stall_threshold_seconds": STALL_DISPATCH_SECONDS,
            "stalled": stalled,
            "wake": stalled,
            "history": [],
        })
    } else {
        let (step, flow, ev) = summary_flow_state()?;
        let action = summary_action(step, &ev, None);
        let executor = action["executor"].as_str().unwrap_or_default();
        let threshold = stall_threshold(executor);
        let dwell = if flow.step_started_at > 0 {
            now - flow.step_started_at
        } else {
            0
        };
        let stalled = threshold > 0 && dwell > threshold;
        json!({
            "phase": if step == SummaryStep::Done { "post_summary" } else { "summary" },
            "step": step.name(),
            "action": action["action"],
            "executor": executor,
            "next_kind": match executor {
                "program" => "program",
                "subagent" => "dispatch",
                _ => "none",
            },
            "step_started_at": flow.step_started_at,
            "dwell_seconds": dwell,
            "stall_threshold_seconds": threshold,
            "stalled": stalled,
            "wake": stalled,
            "brief": action["brief"],
            "batches": flow.batches.iter().map(|b| json!({
                "step": b.step,
                "total": b.total,
                "done": b.done,
                "updated_at": b.updated_at,
            })).collect::<Vec<_>>(),
            "history": flow.history.iter().map(|r| json!({
                "step": r.step,
                "started_at": r.started_at,
                "completed_at": r.completed_at,
                "digest": r.digest,
            })).collect::<Vec<_>>(),
        })
    };
    print!("{}", schema::dump(&output));
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Manifest, Progress};

    #[test]
    fn window_due_boundaries() {
        assert!(!window_due(&ResolvedConfig::default(), 299, 0, 1000));
        assert!(window_due(&ResolvedConfig::default(), 300, 0, 1000));
        assert!(window_due(&ResolvedConfig::default(), 100, 0, 100));
        assert!(!window_due(&ResolvedConfig::default(), 100, 100, 100));
    }

    #[test]
    fn point_segments_parsed_and_deduped() {
        let content = "段 3 勘誤。段12 補漏。段 3 重複。Ch. 40 段 7 電報腔。";
        assert_eq!(point_segments(content), vec![3, 7, 12]);
        assert!(point_segments("無修訂點").is_empty());
    }

    #[test]
    fn verified_through_stops_at_gap() {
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
        assert_eq!(stages::verified_through(&manifest, &progress), 20);
    }
}
