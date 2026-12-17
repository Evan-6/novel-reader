//! 整合測試：以小型 fixture 書跑完整管線，對齊 Python 版行為。

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_novel-reader"))
}

fn run(book: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .arg("--book")
        .arg(book)
        .args(args)
        .output()
        .expect("執行 novel-reader 失敗")
}

fn run_ok(book: &Path, args: &[&str]) -> String {
    let out = run(book, args);
    assert!(
        out.status.success(),
        "命令 {args:?} 失敗：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn fixture_book() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = String::from("\u{feff}");
    for n in 1..=34 {
        let number = if n == 2 { 1 } else { n };
        raw.push_str(&format!(
            "第{number}章 標題{n}\r\n　“风 起了……”\r\n灯亮了。😀\r\n回家吧。\r\n天晴了。\r\nPS:公告\r\n***\r\n"
        ));
        if n == 34 {
            raw.push_str("阿明小方阿明小方阿明後文機密\r\n");
        }
    }
    write(&dir.path().join("raw/a.txt"), &raw);
    dir
}

const EMPTY_STATE: &str = "# Meta\n# Recap\n# Motifs\n# Active\n# Threads\n";

fn stage_batch(book: &Path, batch: usize, start: usize, end: usize) {
    let fields = [
        "表層劇情骨架",
        "篇章斷點訊號",
        "母題變異（Delta）",
        "鏡像與立場碰撞",
        "網文手藝與長線回扣",
        "關鍵原文引證",
        "本批退場與去向",
        "疑點與反證",
    ];
    let mut report = format!("### [Batch {batch:03} | Ch. {start} - {end} | 測試]\n");
    for field in fields {
        report.push_str(&format!("- **{field}**："));
        if field == "關鍵原文引證" {
            report.push('\n');
            for quote in ["「風起了……」", "燈亮了。😀", "回家吧。"] {
                report.push_str(&format!(
                    "  - 「{quote}」（Ch. {start}｜說話者：旁白｜語境：正常｜用途：映照）\n"
                ));
            }
        } else if field == "本批退場與去向" {
            report.push_str("無\n");
        } else {
            report.push_str("[FACT] 事件\n");
        }
    }
    write(
        &book.join(format!("staging/L1_batch_{batch:03}.md")),
        &report,
    );
    let state = if batch == 1 {
        EMPTY_STATE.replace("# Threads", "- E001 方明入城\n# Threads\n- F001 [未解] 燈")
    } else {
        EMPTY_STATE.to_string()
    };
    write(&book.join("staging/rolling_state.next.md"), &state);
    let delta = if batch == 1 {
        concat!(
            "{\"record_type\":\"entity\",\"id\":\"E001\",\"name\":\"方明\",\"aliases\":[\"小方\",\"阿明\"],\"category\":\"character\",\"status\":\"active\",\"chapter\":1,\"note\":\"入城\"}\n",
            "{\"record_type\":\"foreshadowing\",\"id\":\"F001\",\"title\":\"燈\",\"status\":\"未解\",\"chapter\":1,\"related_entities\":[\"E001\"],\"note\":\"來歷\"}\n"
        )
        .to_string()
    } else {
        concat!(
            "{\"record_type\":\"entity\",\"id\":\"E001\",\"name\":\"方明\",\"aliases\":[\"未來別名\"],\"category\":\"character\",\"status\":\"active\",\"chapter\":34,\"note\":\"歸來\"}\n",
            "{\"record_type\":\"foreshadowing\",\"id\":\"F001\",\"title\":\"燈\",\"status\":\"已解\",\"chapter\":34,\"related_entities\":[\"E001\"],\"note\":\"揭曉\"}\n"
        )
        .to_string()
    };
    write(&book.join("staging/index_delta.jsonl"), &delta);
}

#[test]
fn pipeline_end_to_end() {
    let dir = fixture_book();
    let book = dir.path();
    let out = run_ok(book, &["preprocess", "raw/a.txt"]);
    assert!(out.contains("34 chapters"), "{out}");
    assert!(out.contains("2 batches"), "{out}");

    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["chapters"].as_array().unwrap().len(), 34);
    assert_eq!(manifest["batches"].as_array().unwrap().len(), 2);

    // Batch 1 驗證發布，章號範圍取 manifest 實際分批
    let b1 = &manifest["batches"][0];
    let (s1, e1) = (
        b1["start"].as_u64().unwrap() as usize,
        b1["end"].as_u64().unwrap() as usize,
    );
    stage_batch(book, 1, s1, e1);
    // progress 缺該批狀態時視為 pending，與 orchestrate 派發判定一致。
    let progress = std::fs::read_to_string(book.join("progress.json")).unwrap();
    std::fs::write(
        book.join("progress.json"),
        progress
            .replace("\"1\": \"pending\",", "")
            .replace("\"1\":\"pending\",", ""),
    )
    .unwrap();
    let out = run_ok(book, &["verify", "1", "--selfcheck"]);
    assert!(out.contains("checked"), "{out}");
    run_ok(book, &["verify", "1", "--fix", "--publish"]);
    assert!(book.join("accepted/L1_slices/L1_batch_001.md").exists());

    // dispatch 記憶包
    let out = run_ok(book, &["stages", "next"]);
    assert!(out.contains("memory_pack"), "{out}");
    let pack = std::fs::read_to_string(book.join("staging/memory_pack.md")).unwrap();
    assert!(pack.contains("E001 方明"), "{pack}");
    assert!(pack.contains("F001"), "{pack}");

    // Batch 2
    let b2 = &manifest["batches"][1];
    stage_batch(
        book,
        2,
        b2["start"].as_u64().unwrap() as usize,
        b2["end"].as_u64().unwrap() as usize,
    );
    run_ok(
        book,
        &["verify", "2", "--fix", "--publish", "--ack", "E001"],
    );
    let out = run_ok(book, &["stages", "status"]);
    assert!(out.contains("\"verified_through\": 34"), "{out}");

    // 分段摘要 plan 與 check
    let out = run_ok(book, &["summary", "plan"]);
    assert!(out.contains("4 段"), "{out}");
    let mut summary = String::new();
    for (start, end, words) in [(1, 10, 500), (11, 20, 500), (21, 30, 500), (31, 34, 200)] {
        summary.push_str(&format!("## Ch. {start}-{end}\n{}\n\n", "字".repeat(words)));
    }
    write(&book.join("accepted/summary.md"), &summary);
    let out = run(book, &["summary", "check"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 字數超標 exit code 非零
    write(
        &book.join("accepted/summary.md"),
        &summary.replace(&"字".repeat(500), &"字".repeat(900)),
    );
    let out = run(book, &["summary", "check"]);
    assert!(!out.status.success());

    // lookup entity
    let out = run_ok(book, &["lookup", "entity", "阿明"]);
    assert!(out.contains("方明"), "{out}");

    // spotcheck 可重現
    run_ok(book, &["spotcheck", "--seed", "0", "--count", "1"]);
    assert!(book.join("staging/spotcheck_packet.json").exists());

    // orchestrate
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("action"), "{out}");
}

#[test]
fn force_and_append() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["preprocess", "raw/a.txt", "--limit", "20"]);
    // 無驗收時 --force 可改範圍重匯入
    run_ok(book, &["preprocess", "raw/a.txt", "--force"]);
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["chapters"].as_array().unwrap().len(), 34);

    // append 完整新檔加 5 章
    let mut raw = std::fs::read_to_string(book.join("raw/a.txt")).unwrap();
    for n in 35..=39 {
        raw.push_str(&format!(
            "第{n}章 標題{n}\r\n　“风 起了……”\r\n灯亮了。😀\r\n回家吧。\r\n天晴了。\r\n"
        ));
    }
    write(&book.join("raw/a.txt"), &raw);
    let out = run_ok(book, &["preprocess", "raw/a.txt", "--append"]);
    assert!(out.contains("新增 5 章"), "{out}");
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["chapters"].as_array().unwrap().len(), 39);
}

#[test]
fn exit_section_death_auto_syncs_delta() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["preprocess", "raw/a.txt"]);
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/manifest.json")).unwrap())
            .unwrap();
    let b1 = &manifest["batches"][0];
    stage_batch(
        book,
        1,
        b1["start"].as_u64().unwrap() as usize,
        b1["end"].as_u64().unwrap() as usize,
    );
    // 退場節寫死亡但 delta 無 dead 更新，程式自動補入並印 FIX，不再警告退回。
    let slice = book.join("staging/L1_batch_001.md");
    let text = std::fs::read_to_string(&slice).unwrap().replace(
        "- **本批退場與去向**：無",
        "- **本批退場與去向**：E001 方明 Ch. 5 死亡",
    );
    write(&slice, &text);
    // plain verify 也走同一條自動同步路徑，不必先跑 --fix。
    let out = run_ok(book, &["verify", "1"]);
    assert!(out.contains("FIX"), "{out}");
    assert!(out.contains("缺 delta dead 紀錄，已自動補入"), "{out}");
    assert!(!out.contains("WARNING exit:E001"), "{out}");
    let delta = std::fs::read_to_string(book.join("staging/index_delta.jsonl")).unwrap();
    assert!(
        delta.contains("\"status\": \"dead\"") || delta.contains("\"status\":\"dead\""),
        "{delta}"
    );
    run_ok(book, &["verify", "1", "--fix", "--publish"]);
    let entities = std::fs::read_to_string(book.join("index/entities.jsonl")).unwrap();
    assert!(entities.contains("\"dead\""), "{entities}");
}

#[test]
fn simplified_staging_normalized_before_quote_check() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["preprocess", "raw/a.txt"]);
    stage_batch(book, 1, 1, 23);
    // 子代理混入簡體字與半形格式，引文也是簡體。
    let slice = book.join("staging/L1_batch_001.md");
    let messy = std::fs::read_to_string(&slice)
        .unwrap()
        .replace("「風起了……」", "「风起了……」")
        .replace("「燈亮了。😀」", "「灯亮了。😀」")
        .replace("- **表層劇情骨架**：", "表层剧情骨架:");
    write(&slice, &messy);
    // selfcheck 先正規化原地寫回，再做引文逐字比對，不白白失敗。
    let out = run_ok(book, &["verify", "1", "--selfcheck"]);
    assert!(out.contains("checked"), "{out}");
    assert!(out.contains("FIX"), "{out}");
    let fixed = std::fs::read_to_string(&slice).unwrap();
    assert!(fixed.contains("風"), "{fixed}");
    assert!(!fixed.contains("风"), "{fixed}");
    assert!(fixed.contains("- **表層劇情骨架**："), "{fixed}");
    run_ok(book, &["verify", "1", "--fix", "--publish"]);
    let accepted =
        std::fs::read_to_string(book.join("accepted/L1_slices/L1_batch_001.md")).unwrap();
    assert!(accepted.contains("風"), "{accepted}");
    assert!(!accepted.contains("风"), "{accepted}");

    // 彙總報告由程式產生。
    let out = run_ok(book, &["stages", "report", "1", "1"]);
    assert!(out.contains("reports/L1_batch_001-001.md"), "{out}");
    let report = std::fs::read_to_string(book.join("reports/L1_batch_001-001.md")).unwrap();
    assert!(
        report.starts_with("# L1 彙總報告 Batch 001-001"),
        "{report}"
    );
}

#[test]
fn summary_assemble_normalizes_segments() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["preprocess", "raw/a.txt"]);
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/manifest.json")).unwrap())
            .unwrap();
    let b1 = &manifest["batches"][0];
    stage_batch(
        book,
        1,
        b1["start"].as_u64().unwrap() as usize,
        b1["end"].as_u64().unwrap() as usize,
    );
    run_ok(book, &["verify", "1", "--fix", "--publish"]);
    run_ok(book, &["summary", "plan"]);
    // 分段檔混入簡體與自帶錯誤標題，組裝時由程式重建。
    for (segment, words) in [(1, 500), (2, 350)] {
        write(
            &book.join(format!("staging/summary_segments/segment_{segment:03}.md")),
            &format!("## Ch. 999-999\n风{}", "字".repeat(words - 1)),
        );
    }
    let out = run_ok(book, &["summary", "assemble"]);
    assert!(out.contains("全部合格"), "{out}");
    let summary = std::fs::read_to_string(book.join("accepted/summary.md")).unwrap();
    assert!(summary.starts_with("## Ch. 1-10\n風"), "{summary}");
    assert!(!summary.contains("999"), "{summary}");
}

fn stage_entries(book: &Path, skeleton: &str) {
    let entries = serde_json::json!({
        "batch": 1,
        "title": "风起测试",
        "skeleton": skeleton,
        "breakpoint": "无",
        "motif": "风由起转为灯亮，靠夜幕转。",
        "mirror": "方明入城对小方等待。",
        "callback": "回扣 Ch. 1 风起，证明归途已定。",
        "quotes": [
            {"text": "风起了……", "chapter": 1, "speaker": "旁白", "context": "正常", "purpose": "映照"},
            {"text": "灯亮了。😀", "chapter": 1, "speaker": "旁白", "context": "正常", "purpose": "映照"},
            {"text": "回家吧。", "chapter": 1, "speaker": "旁白", "context": "正常", "purpose": "映照"}
        ],
        "exits": [],
        "doubts": "无",
        "state": {
            "active": [{"id": "E001", "text": "方明入城"}],
            "threads": [{"id": "F001", "status": "未解", "text": "灯"}]
        },
        "delta": [
            {"record_type": "entity", "id": "E001", "name": "方明", "aliases": ["小方", "阿明"], "category": "character", "status": "active", "chapter": 1, "note": "入城"},
            {"record_type": "foreshadowing", "id": "F001", "title": "灯", "status": "未解", "chapter": 1, "related_entities": ["E001"], "note": "来历"}
        ]
    });
    write(
        &book.join("staging/L1_batch_001.entries.json"),
        &serde_json::to_string_pretty(&entries).unwrap(),
    );
}

#[test]
fn entries_assemble_verify_publish() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["preprocess", "raw/a.txt"]);
    // 簡體條目提交，程式組裝 MD 並正規化，引文逐字比對在正規化後做。
    stage_entries(book, "方明入城（Ch. 1）。风起灯亮，众人回家。");
    let out = run_ok(book, &["entries", "1"]);
    assert!(out.contains("條目已組裝"), "{out}");
    let slice = std::fs::read_to_string(book.join("staging/L1_batch_001.md")).unwrap();
    assert!(slice.starts_with("### [Batch 001 | Ch. 1 - "), "{slice}");
    assert!(slice.contains("| 風起測試]\n"), "{slice}");
    assert!(slice.contains("  - 「風起了……」"), "{slice}");
    assert!(slice.contains("- **本批退場與去向**：無\n"), "{slice}");
    assert!(!slice.contains('风'), "{slice}");
    let out = run_ok(book, &["verify", "1", "--selfcheck"]);
    assert!(out.contains("checked"), "{out}");
    run_ok(book, &["verify", "1", "--fix", "--publish"]);
    let accepted =
        std::fs::read_to_string(book.join("accepted/L1_slices/L1_batch_001.md")).unwrap();
    assert!(accepted.contains("風起"), "{accepted}");
    // 條目檔回寫為正體，組裝產物與條目一致。
    let entries = std::fs::read_to_string(book.join("staging/L1_batch_001.entries.json")).unwrap();
    assert!(!entries.contains('风'), "{entries}");
}

#[test]
fn entries_exit_death_auto_syncs_delta_and_revival() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["preprocess", "raw/a.txt"]);
    stage_entries(book, "方明入城（Ch. 1）。方明死後再生（Ch. 8）。");
    // exits 記死亡，delta 只寫入城與再生 active，dead 由程式補入。
    let entries_path = book.join("staging/L1_batch_001.entries.json");
    let mut entries: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&entries_path).unwrap()).unwrap();
    entries["exits"] = serde_json::json!([
        {"id": "E001", "name": "方明", "chapter": 5, "kind": "死亡", "permanent": false, "leave_stage": false}
    ]);
    entries["delta"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "record_type": "entity", "id": "E001", "name": "方明", "aliases": ["小方", "阿明"],
            "category": "character", "status": "active", "chapter": 8, "note": "死而再生"
        }));
    write(
        &entries_path,
        &serde_json::to_string_pretty(&entries).unwrap(),
    );
    let out = run_ok(book, &["entries", "1"]);
    assert!(out.contains("缺 delta dead 紀錄，已自動補入"), "{out}");
    let delta = std::fs::read_to_string(book.join("staging/index_delta.jsonl")).unwrap();
    let records: Vec<serde_json::Value> = delta
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let e001: Vec<(&str, i64)> = records
        .iter()
        .filter(|x| x["id"] == "E001")
        .map(|x| {
            (
                x["status"].as_str().unwrap(),
                x["chapter"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(e001, vec![("active", 1), ("dead", 5), ("active", 8)]);
    // 同步結果回寫條目檔，再組裝冪等不重複補。
    let entries_text = std::fs::read_to_string(&entries_path).unwrap();
    assert!(entries_text.contains("\"dead\""), "{entries_text}");
    let out = run_ok(book, &["entries", "1"]);
    assert!(!out.contains("已自動補入"), "{out}");
    let out = run_ok(book, &["verify", "1", "--selfcheck"]);
    assert!(out.contains("checked"), "{out}");
    assert!(!out.contains("WARNING exit:E001"), "{out}");
}

#[test]
fn entries_reject_foreign_tokens_and_overlong_skeleton() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["preprocess", "raw/a.txt"]);
    stage_entries(book, "瘟疫 plague 蔓延，Paths 分岔（Ch. 1）。");
    let out = run(book, &["verify", "1", "--selfcheck"]);
    assert!(!out.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(combined.contains("plague"), "{combined}");
    assert!(combined.contains("Paths"), "{combined}");
    // 骨架超限報錯，內容不被截斷組裝。
    stage_entries(book, &"字".repeat(251));
    let out = run(book, &["verify", "1", "--selfcheck"]);
    assert!(!out.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(combined.contains("超過本批上限 250"), "{combined}");
    assert!(!book.join("staging/L1_batch_001.md").exists());
}
