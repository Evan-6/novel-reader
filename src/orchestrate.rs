//! 內建調度狀態機。
//! 外部 runner 只需迴圈呼叫 next_action，依輸出派子代理或執行命令。
//! verify 失敗時把錯誤訊息以 failed 傳回，下一步會是 L1 repair。
//! manifest 與 progress 經 schema 強型別契約讀取，Value 只保留在 action 輸出組裝。

use anyhow::Result;
use serde_json::{Value, json};
use std::path::Path;

use crate::schema::{self, BatchStatus};
use crate::stages;

/// 舊 MD 直寫候選三檔，僅相容讀取已在 staging 的舊候選。
const LEGACY_STAGING: [&str; 2] = ["staging/rolling_state.next.md", "staging/index_delta.jsonl"];

fn action(
    name: &str,
    params: Value,
    read: Value,
    write: Value,
    commands: Value,
    brief: &str,
) -> Value {
    json!({
        "action": name,
        "params": params,
        "read": read,
        "write": write,
        "commands": commands,
        "brief": brief,
    })
}

/// 把舊 Python 腳本命令改寫成 novel-reader CLI 形式。
fn cli_brief(brief: &str) -> String {
    brief
        .replace("uv run scripts/verify_batch.py", "novel-reader verify")
        .replace("uv run scripts/stages.py", "novel-reader stages")
        .replace(
            "uv run scripts/orchestrate.py next",
            "novel-reader orchestrate",
        )
        .replace("orchestrate.py next", "novel-reader orchestrate")
}

fn window_due(end: u64, window_end: u64, total: u64) -> bool {
    end > window_end && (end - window_end >= 300 || end == total)
}

pub fn next_action(failed: Option<&str>) -> Result<Value> {
    let result = decide(failed)?;
    print!("{}", schema::dump(&result));
    Ok(result)
}

fn decide(failed: Option<&str>) -> Result<Value> {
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
        // 條目檔是唯一提交來源。無條目但舊三檔齊全時走相容路徑。
        let entries = crate::entries::entries_path(i as usize);
        let staging = if Path::new(&entries).exists() {
            vec![entries]
        } else {
            let mut legacy = vec![format!("staging/L1_batch_{i:03}.md")];
            legacy.extend(LEGACY_STAGING.iter().map(|path| path.to_string()));
            legacy
        };
        if staging.iter().all(|path| Path::new(path).exists()) {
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
        let data = stages::dispatch(false)?;
        let next = &data["next"];
        let brief = cli_brief(next["brief"].as_str().unwrap_or_default());
        return Ok(action(
            "L1 read",
            params,
            next["read"].clone(),
            next["write"].clone(),
            json!([]),
            &brief,
        ));
    }

    let window_end = progress.window_end();
    if window_due(end, window_end, total) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{Manifest, Progress};

    #[test]
    fn brief_commands_use_cli_form() {
        assert_eq!(
            cli_brief("uv run scripts/verify_batch.py 1 --fix --publish"),
            "novel-reader verify 1 --fix --publish"
        );
        assert_eq!(
            cli_brief("uv run scripts/stages.py next"),
            "novel-reader stages next"
        );
    }

    #[test]
    fn window_due_boundaries() {
        assert!(!window_due(299, 0, 1000));
        assert!(window_due(300, 0, 1000));
        assert!(window_due(100, 0, 100));
        assert!(!window_due(100, 100, 100));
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
