//! 整合測試：以小型 fixture 書跑完整管線。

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
            "第{number}章 标题{n}\r\n　“风 起了……”\r\n灯亮了。😀\r\n回家吧。\r\n天晴了。\r\nPS:公告\r\n***\r\n"
        ));
        if n == 34 {
            raw.push_str("阿明小方阿明小方阿明後文機密\r\n");
        }
    }
    write(&dir.path().join("raw/a.txt"), &raw);
    dir
}

fn stage_batch(book: &Path, batch: usize, start: usize, end: usize) {
    let (state, delta) = if batch == 1 {
        (
            serde_json::json!({
                "active": [{"id": "E001", "text": "方明入城"}],
                "threads": [{"id": "F001", "status": "未解", "text": "燈"}]
            }),
            serde_json::json!([
                {"record_type": "entity", "id": "E001", "name": "方明", "aliases": ["小方", "阿明"], "category": "character", "status": "active", "chapter": 1, "note": "入城"},
                {"record_type": "foreshadowing", "id": "F001", "title": "燈", "status": "未解", "chapter": 1, "related_entities": ["E001"], "note": "來歷"}
            ]),
        )
    } else {
        (
            serde_json::json!({}),
            serde_json::json!([
                {"record_type": "entity", "id": "E001", "name": "方明", "aliases": ["未來別名"], "category": "character", "status": "active", "chapter": 34, "note": "歸來"},
                {"record_type": "foreshadowing", "id": "F001", "title": "燈", "status": "已解", "chapter": 34, "related_entities": ["E001"], "note": "揭曉"}
            ]),
        )
    };
    let entries = serde_json::json!({
        "batch": batch,
        "title": "測試",
        // 章節覆蓋門檻要求每章有骨架事件，fixture 以範圍標記補齊。
        "skeleton": format!("[FACT] 起風（Ch. {start}）。回家（Ch. {}）。燈亮（Ch. {end}）。事件推進（Ch. {start}-{end}）。",(start+end)/2),
        "breakpoint": "無",
        "motif": "無",
        "mirror": "對照",
        "callback": "回扣證明歸途已定",
        "quotes": [
            {"text": "「風起了……」", "chapter": start, "speaker": "旁白", "context": "正常", "purpose": "映照"},
            {"text": "燈亮了。😀", "chapter": start, "speaker": "旁白", "context": "正常", "purpose": "映照"},
            {"text": "回家吧。", "chapter": start, "speaker": "旁白", "context": "正常", "purpose": "映照"}
        ],
        "exits": [],
        "doubts": "無",
        "state": state,
        "delta": delta
    });
    write(
        &book.join(format!("staging/L1_batch_{batch:03}.entries.json")),
        &serde_json::to_string_pretty(&entries).unwrap(),
    );
}

#[test]
fn pipeline_end_to_end() {
    let dir = fixture_book();
    let book = dir.path();
    // 覆寫在 preprocess 時連同 preset 落盤書級快照，之後指令讀快照。
    let out = run_ok(
        book,
        &[
            "--hanzi-per-segment",
            "120",
            "--words-per-segment",
            "500",
            "--skeleton-divisor",
            "0.3",
            "preprocess",
            "raw/a.txt",
        ],
    );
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
    let out = run_ok(book, &["stages", "report", "1", "1"]);
    assert!(out.contains("reports/L1_batch_001-001.md"), "{out}");
    let report = std::fs::read_to_string(book.join("reports/L1_batch_001-001.md")).unwrap();
    assert!(
        report.starts_with("# L1 彙總報告 Batch 001-001"),
        "{report}"
    );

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
    // fixture 每章約 12 漢字，預算 120 約 10 章一段。
    let out = run_ok(book, &["summary", "plan"]);
    assert!(out.contains("4 段"), "{out}");
    let plan: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(book.join("staging/summary_plan.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(plan["hanzi_per_segment"], 120);
    assert_eq!(plan["material_ratio"], 1.2);
    // 第一段有起風、回家及三則引文，跨段 FACT、引證欄名和實體備註不算。
    let first = &plan["segments"][0];
    assert_eq!(first["material_hanzi"], 13);
    assert_eq!(first["raw_target_words"], 500);
    assert_eq!(first["target_words"], 15);
    assert_eq!(first["min_words"], 10);
    // 軟上限目標 15 乘 1.15，災難上限素材 13 乘 1.45 取下限。
    assert_eq!(first["max_words"], 17);
    assert_eq!(first["hard_max_words"], 18);
    let total: u64 = plan["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["target_words"].as_u64().unwrap())
        .sum();
    assert_eq!(plan["total_target_words"], total);
    let mut summary = String::new();
    for segment in plan["segments"].as_array().unwrap() {
        let (start, end, words) = (
            segment["start"].as_u64().unwrap(),
            segment["end"].as_u64().unwrap(),
            segment["target_words"].as_u64().unwrap() as usize,
        );
        assert!(segment["source_hanzi"].as_u64().unwrap() > 0);
        summary.push_str(&format!(
            "## Ch. {start}-{end}\n{}。\n\n",
            "字".repeat(words)
        ));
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
        &summary.replacen('字', &"字".repeat(900), 1),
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
            "第{n}章 标题{n}\r\n　“风 起了……”\r\n灯亮了。😀\r\n回家吧。\r\n天晴了。\r\n"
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
fn staging_md_without_entries_is_rejected() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["preprocess", "raw/a.txt"]);
    write(&book.join("staging/L1_batch_001.md"), "手寫候選\n");
    write(
        &book.join("staging/rolling_state.next.md"),
        "# Meta\n# Recap\n# Motifs\n# Active\n# Threads\n",
    );
    write(&book.join("staging/index_delta.jsonl"), "");
    let out = run(book, &["verify", "1", "--selfcheck"]);
    assert!(!out.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(combined.contains("staging MD 候選不支援"), "{combined}");
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"L1 read\""), "{out}");
}

#[test]
fn summary_assemble_normalizes_segments() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(
        book,
        &[
            "--hanzi-per-segment",
            "120",
            "--words-per-segment",
            "500",
            "--skeleton-divisor",
            "0.3",
            "--material-ratio",
            "0.9",
            "preprocess",
            "raw/a.txt",
        ],
    );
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
    run_ok(book, &["summary", "material"]);
    let first =
        std::fs::read_to_string(book.join("staging/summary_material/segment_001.md")).unwrap();
    let last =
        std::fs::read_to_string(book.join("staging/summary_material/segment_002.md")).unwrap();
    assert!(first.contains("[Ch. 1-1] 起風") && !first.contains("[Ch. 17-17]"));
    assert!(last.contains("[Ch. 17-17] 燈亮") && !last.contains("[Ch. 1-1]"));
    assert!(first.contains("方明〔首見 Ch. 1〕") && first.contains("character"));
    assert!(first.contains("缺載細節直接省略") && !first.contains("未明者寫未明"));
    // 素材包標頭給軟下限到軟上限參考區間與災難上限，事件
    // 因果完整與句子通順優先，超過軟上限只警告不擋交付。
    assert!(
        first.contains("參考區間")
            && first.contains("災難上限")
            && first.contains("事件覆蓋與句子通順優先")
            && first.contains("超過軟上限都只警告不擋交付")
            && !first.contains("超過上限不合格"),
        "{first}"
    );
    // 分段檔混入簡體與自帶錯誤標題，組裝時由程式重建。
    let plan: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(book.join("staging/summary_plan.json")).unwrap(),
    )
    .unwrap();
    for segment in plan["segments"].as_array().unwrap() {
        let (segment, words) = (
            segment["segment"].as_u64().unwrap(),
            segment["target_words"].as_u64().unwrap() as usize,
        );
        write(
            &book.join(format!("staging/summary_segments/segment_{segment:03}.md")),
            &format!("## Ch. 999-999\n风{}。", "字".repeat(words - 1)),
        );
    }
    // 缺獨立審核憑證 assemble 報錯且不產交付版，錯誤訊息含舊目錄補憑證方式。
    let denied = run(book, &["summary", "assemble"]);
    assert!(!denied.status.success());
    let denied_text = format!(
        "{}{}",
        String::from_utf8_lossy(&denied.stdout),
        String::from_utf8_lossy(&denied.stderr)
    );
    assert!(denied_text.contains("summary_review.md"), "{denied_text}");
    assert!(denied_text.contains("舊目錄補憑證"), "{denied_text}");
    assert!(!book.join("accepted/summary.md").exists());
    write(
        &book.join("staging/summary_review.md"),
        "# 摘要獨立審核憑證\n- 審核者：獨立審核子代理（非寫手）\n- 定案狀態：定案\n## 獨立審核意見\n- 逐段核對素材包，無修訂點。\n## 定案說明\n- 辯論共識，交 assemble 與 check。\n",
    );
    let out = run_ok(book, &["summary", "assemble"]);
    assert!(out.contains("全部合格"), "{out}");
    let summary = std::fs::read_to_string(book.join("accepted/summary.md")).unwrap();
    assert!(summary.starts_with("## 第 1–10 章\n風"), "{summary}");
    assert!(!summary.contains("Ch."), "{summary}");
    assert!(!summary.contains("999"), "{summary}");
    let target = book.join("accepted/summary.md");
    write(&target, &summary.replacen("風", "风", 1));
    let mixed = run(book, &["summary", "check"]);
    assert!(!mixed.status.success());
    assert!(String::from_utf8_lossy(&mixed.stdout).contains("轉換殘留"));
    run_ok(book, &["summary", "check", "--fix"]);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), summary);
    write(
        &book.join("staging/summary_segments/segment_001.md"),
        "未完成，",
    );
    assert!(!run(book, &["summary", "assemble"]).status.success());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), summary);
    let wrong = summary.replacen("第 1–10 章", "第 8–10 章", 1);
    write(&target, &wrong);
    assert!(!run(book, &["summary", "check", "--fix"]).status.success());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), wrong);
    write(&target, &summary);
    let slice_path = book.join("accepted/L1_slices/L1_batch_001.md");
    let slice = std::fs::read_to_string(&slice_path).unwrap();
    write(&slice_path, &slice.replace("起風", "忽然起風"));
    let stale = run(book, &["summary", "material"]);
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("重跑 summary plan"));
    write(
        &slice_path,
        "- **表層劇情骨架**：[FACT] 前段有證據（Ch. 1）。",
    );
    let missing = run(book, &["summary", "material"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("段 2 缺少"));
    let old_plan = std::fs::read(book.join("staging/summary_plan.json")).unwrap();
    assert!(!run(book, &["summary", "plan"]).status.success());
    assert_eq!(
        std::fs::read(book.join("staging/summary_plan.json")).unwrap(),
        old_plan
    );
    write(&slice_path, &slice);
    run_ok(book, &["summary", "plan"]);
    let capped: serde_json::Value =
        serde_json::from_slice(&std::fs::read(book.join("staging/summary_plan.json")).unwrap())
            .unwrap();
    assert_eq!(capped["segments"][0]["target_words"], 11);
    for invalid in ["0.89", "1.21", "NaN"] {
        assert!(
            !run(book, &["summary", "plan", "--material-ratio", invalid])
                .status
                .success()
        );
    }
    write(&book.join("index/entities.jsonl"), "{broken}");
    assert!(!run(book, &["summary", "check"]).status.success());
}

#[test]
fn summary_keeps_review_diagnostics_and_citations_out_of_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path();
    // 舊計畫仍可讀。兩段含跨章範圍與單章，驗證稿保留章號，交付版剝除。
    write(
        &book.join("staging/summary_plan.json"),
        r#"{"segments":[
        {"segment":1,"start":20,"end":22,"story_chapters":3,"batches":[1],"target_words":10,"max_words":80},
        {"segment":2,"start":23,"end":23,"story_chapters":1,"batches":[1],"target_words":10,"max_words":80}
    ]}"#,
    );
    write(
        &book.join("accepted/L1_slices/L1_batch_001.md"),
        "- **表層劇情骨架**：[FACT] 旅人入城（Ch. 20）。旅人自稱白鷺（Ch. 22）。兩人仍在追查幕後委託人的身分下落（Ch. 23）。",
    );
    write(
        &book.join("index/entities.jsonl"),
        r#"{"record_type":"entity","id":"E001","category":"character","name":"旅人","aliases":["白鷺"],"status":"active","chapter":22,"note":"化名"}"#,
    );
    let review = book.join("staging/summary_review.md");
    let credential = "- 審核者：獨立審核子代理（非寫手）\n- 定案狀態：定案\n## 獨立審核意見\n- 逐段核對證據，正文省略有爭議的動機。\n## L1 衝突\n- 段 1 Ch. 20｜骨架寫主動入城｜實體備註寫被迫入城｜只保留入城，動機待查。\n";
    write(&review, credential);
    let first = book.join("staging/summary_segments/segment_001.md");
    let second = book.join("staging/summary_segments/segment_002.md");
    let clean = "旅人入城（Ch. 20）。他自稱白鷺（Ch. 22）。";
    write(&first, clean);
    write(&second, "兩人繼續追查，幕後委託人的身分仍未明（Ch. 23）。");
    let output = run_ok(book, &["summary", "assemble"]);
    assert!(!output.contains("跨章洩漏警告"), "{output}");
    let file = book.join("accepted/summary.md");
    let cites = book.join("accepted/summary.citations.json");
    let delivered = std::fs::read_to_string(&file).unwrap();
    assert!(
        delivered.contains("## 第 23 章\n兩人繼續追查"),
        "{delivered}"
    );
    assert!(!delivered.contains("Ch.") && !delivered.contains("素材"));
    let sidecar = std::fs::read_to_string(&cites).unwrap();
    let map: serde_json::Value = serde_json::from_str(&sidecar).unwrap();
    assert_eq!(
        map["segments"][0]["sentences"][1]["citations"][0]["start"],
        22
    );
    run_ok(book, &["summary", "check", "--fix"]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), delivered);
    write(&first, "白鷺入城，素材未交代動機（Ch. 20）。");
    let denied = run(book, &["summary", "assemble"]);
    let messages = String::from_utf8_lossy(&denied.stdout);
    assert!(!denied.status.success());
    assert!(
        messages.contains("管線後設詞不合格") && messages.contains("跨章洩漏警告"),
        "{messages}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), delivered);
    assert_eq!(std::fs::read_to_string(&cites).unwrap(), sidecar);
    assert_eq!(std::fs::read_to_string(&review).unwrap(), credential);
    let bad = delivered.replace("旅人入城", "旅人在 Ch. 20 入城");
    write(&file, &bad);
    for args in [vec!["summary", "check"], vec!["summary", "check", "--fix"]] {
        let out = run(book, &args);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("管線後設詞不合格"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), bad);
    }
}

fn stage_entries(book: &Path, skeleton: &str) {
    // 補齊章節覆蓋，fixture 批次為 Ch. 1-17，測試焦點不在覆蓋門檻。
    let skeleton = format!("{skeleton}事件推進（Ch. 1-17）。");
    let entries = serde_json::json!({
        "batch": 1,
        "title": "风起测试",
        "skeleton": skeleton.as_str(),
        "breakpoint": "无",
        "motif": "风由起转为灯亮，靠夜幕转。",
        "mirror": "方明入城对小方等待。",
        "callback": "回扣 Ch. 1 风起，證明歸途已定。",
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
            {"record_type": "foreshadowing", "id": "F001", "title": "灯", "status": "未解", "chapter": 1, "related_entities": ["E001"], "note": "來歷"}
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
    // 簡體條目提交，程式組裝 MD 並過閘門，引文照抄原文，簡體書 t2s 比對。
    stage_entries(book, "方明入城（Ch. 1）。风起灯亮，众人回家。");
    let out = run_ok(book, &["entries", "1"]);
    assert!(out.contains("條目已組裝"), "{out}");
    let slice = std::fs::read_to_string(book.join("staging/L1_batch_001.md")).unwrap();
    assert!(slice.starts_with("### [Batch 001 | Ch. 1 - "), "{slice}");
    assert!(slice.contains("| 風起測試]\n"), "{slice}");
    assert!(slice.contains("  - 「风起了……」"), "{slice}");
    assert!(slice.contains("- **本批退場與去向**：無\n"), "{slice}");
    assert!(slice.contains("風起燈亮"), "{slice}");
    let out = run_ok(book, &["verify", "1", "--selfcheck"]);
    assert!(out.contains("checked"), "{out}");
    run_ok(book, &["verify", "1", "--fix", "--publish"]);
    let accepted =
        std::fs::read_to_string(book.join("accepted/L1_slices/L1_batch_001.md")).unwrap();
    assert!(accepted.contains("風起"), "{accepted}");
    // 分析欄位回寫為正體，引文欄位照抄原文。
    let entries = std::fs::read_to_string(book.join("staging/L1_batch_001.entries.json")).unwrap();
    assert!(
        entries.contains("風起測試") && entries.contains("风起了"),
        "{entries}"
    );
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
    stage_entries(book, &"字".repeat(301));
    let out = run(book, &["verify", "1", "--selfcheck"]);
    assert!(!out.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(combined.contains("超過本批上限 100"), "{combined}");
    assert!(!book.join("staging/L1_batch_001.md").exists());
}

#[test]
fn lookup_and_import_share_unicode_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path();
    let prefix = "\u{feff}第一章 開端\r\n😀甲。\r## 第２回 中段\u{2028}　";
    let phrase = "星光落在湖面";
    let raw = format!("{prefix}{phrase}。\u{2029}第三節 尾聲\n乙。");
    write(&book.join("raw/book.txt"), &raw);
    run_ok(book, &["preprocess", "raw/book.txt"]);
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["chapters"].as_array().unwrap().len(), 3);
    let quote: serde_json::Value = serde_json::from_str(&run_ok(
        book,
        &["lookup", "quote", "raw/book.txt", "2", phrase],
    ))
    .unwrap();
    assert_eq!(quote["start"], prefix.chars().count());
    assert_eq!(quote["start"], manifest["chapters"][1]["spans"][0][0]);
    assert_eq!(
        quote["end"],
        prefix.chars().count() + phrase.chars().count()
    );
    let range = run_ok(book, &["lookup", "range", "raw/book.txt", "2", "3"]);
    assert!(range.contains(phrase) && range.contains("乙。") && !range.contains("甲。"));
}

#[test]
fn verify_rejects_changed_source_before_publication() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["preprocess", "raw/a.txt"]);
    stage_batch(book, 1, 1, 17);
    let progress = std::fs::read(book.join("progress.json")).unwrap();
    write(&book.join("raw/a.txt"), "第一章 修改後的來源");
    let out = run(book, &["verify", "1", "--publish"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("來源已變更"));
    assert_eq!(std::fs::read(book.join("progress.json")).unwrap(), progress);
}

#[test]
fn quote_preserves_context_at_word_boundaries() {
    let dir = fixture_book();
    let book = dir.path();
    let raw = "第一章😀\r\n皇后回宫，头发很长。\r\n  风起了。";
    write(&book.join("raw/a.txt"), raw);
    for expected in ["后回宫", "发很长", "发很长。\r\n  风起了"] {
        let input = expected.replace("\r\n  ", "");
        let q: serde_json::Value = serde_json::from_str(&run_ok(
            book,
            &["lookup", "quote", "raw/a.txt", "1", &input],
        ))
        .unwrap();
        assert_eq!(q["text"], expected);
        assert_eq!(
            q["end"].as_u64().unwrap() - q["start"].as_u64().unwrap(),
            expected.chars().count() as u64
        );
    }
}

#[test]
fn reading_text_keeps_original_encoding_and_hashed_as_written() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path();
    let source = "raw/说明.txt";
    write(
        &book.join(source),
        "第一章 开始\n获准同赴，资金发放。\n唯一出路。\n",
    );
    run_ok(book, &["preprocess", source]);
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["path"], source);
    assert_eq!(manifest["script"], "simplified");
    for (file, key) in [
        ("chapters/ch_0001.txt", "chapters"),
        ("batches/batch_001.txt", "batches"),
    ] {
        use sha2::{Digest, Sha256};
        let data = std::fs::read_to_string(book.join(file)).unwrap();
        assert!(data.contains("获准同赴，资金发放。"), "{data}");
        assert_eq!(
            format!("{:x}", Sha256::digest(data.as_bytes())),
            manifest[key][0]["sha"]
        );
    }
}

#[test]
fn book_config_snapshot_locks_preset() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["--preset", "detailed", "preprocess", "raw/a.txt"]);
    // preprocess 落盤書級快照，含 preset 與 detailed 數值。
    let snapshot: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/config.json")).unwrap())
            .unwrap();
    assert_eq!(snapshot["preset"], "detailed");
    assert_eq!(snapshot["l1"]["quotes_min"], 5);
    assert_eq!(snapshot["l1"]["quotes_max"], 12);
    assert_eq!(snapshot["state"]["state_target_bytes"], 12288);
    // 後續指令不帶 preset 讀快照不降檔，brief 數字與快照一致。
    let out = run_ok(book, &["stages", "next"]);
    assert!(out.contains("preset detailed"), "{out}");
    assert!(out.contains("引文 5 到 12 則"), "{out}");
    assert!(out.contains("rolling state 目標 12288 bytes"), "{out}");
    // 明確給同檔 preset 放行。
    run_ok(book, &["--preset", "detailed", "stages", "status"]);
    // 明確給不同 preset 報錯，訊息列快照值與 CLI 值。
    let denied = run(book, &["--preset", "default", "stages", "status"]);
    assert!(!denied.status.success());
    let text = String::from_utf8_lossy(&denied.stderr);
    assert!(text.contains("書級快照"), "{text}");
    assert!(
        text.contains("preset：快照 \"detailed\" ≠ CLI \"default\""),
        "{text}"
    );
    // 明確給不同覆寫同樣報錯。
    let denied = run(book, &["--tolerance", "0.2", "stages", "status"]);
    assert!(!denied.status.success());
    let text = String::from_utf8_lossy(&denied.stderr);
    assert!(
        text.contains("summary.soft_ceiling_ratio：快照 1.15 ≠ CLI 1.2"),
        "{text}"
    );
    // 舊版書級快照無雙層上限欄位、只有 tolerance，補預設值
    // 相容讀取，不要求手改，指令照常執行。
    let mut old_snapshot = snapshot.clone();
    let summary = old_snapshot["summary"].as_object_mut().unwrap();
    summary.remove("soft_ceiling_ratio");
    summary.remove("hard_ceiling_material_ratio");
    summary.insert("tolerance".to_string(), serde_json::json!(0.1));
    write(
        &book.join("state/config.json"),
        &serde_json::to_string(&old_snapshot).unwrap(),
    );
    run_ok(book, &["stages", "status"]);
}

#[test]
fn old_book_without_snapshot_falls_back_with_notice() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(book, &["--preset", "detailed", "preprocess", "raw/a.txt"]);
    // 模擬舊書目錄：移除快照，退回 CLI 設定並印提示，不破壞產出。
    std::fs::remove_file(book.join("state/config.json")).unwrap();
    let out = run(book, &["stages", "status"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("無書級設定快照"), "{text}");
    assert!(text.contains("preset default"), "{text}");
    // 明確給 preset 時照 CLI 執行，brief 數字跟著 CLI。
    let out = run_ok(book, &["--preset", "detailed", "stages", "next"]);
    assert!(out.contains("引文 5 到 12 則"), "{out}");
    // preprocess --append 補落盤快照，之後不帶 preset 也不降檔。
    run_ok(
        book,
        &[
            "--preset",
            "detailed",
            "preprocess",
            "raw/a.txt",
            "--append",
        ],
    );
    assert!(book.join("state/config.json").exists());
    let out = run_ok(book, &["stages", "next"]);
    assert!(out.contains("preset detailed"), "{out}");
}

#[test]
fn detailed_twelve_quotes_pass_verify() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path();
    // 12 句相異引文，detailed 上限 12 則，舊寫死 3–8 會擋。
    let lines: Vec<String> = (1..=12).map(|n| format!("第{n}句話落在湖面上。")).collect();
    let raw = format!("第一章 開端\n{}\n", lines.join("\n"));
    write(&book.join("raw/a.txt"), &raw);
    run_ok(book, &["--preset", "detailed", "preprocess", "raw/a.txt"]);
    let quotes: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| {
            serde_json::json!({
                "text": line, "chapter": 1, "speaker": "旁白",
                "context": "正常", "purpose": "映照"
            })
        })
        .collect();
    let entries = serde_json::json!({
        "batch": 1,
        "title": "湖面",
        "skeleton": "[FACT] 湖面十二句依序落下（Ch. 1）。",
        "breakpoint": "無",
        "motif": "無",
        "mirror": "對照",
        "callback": "回扣湖面",
        "quotes": quotes,
        "exits": [],
        "doubts": "無",
        "state": {
            "active": [{"id": "E001", "text": "旅人看湖"}],
            "threads": [{"id": "F001", "status": "未解", "text": "湖"}]
        },
        "delta": [
            {"record_type": "entity", "id": "E001", "name": "旅人", "aliases": [], "category": "character", "status": "active", "chapter": 1, "note": "看湖"},
            {"record_type": "foreshadowing", "id": "F001", "title": "湖", "status": "未解", "chapter": 1, "related_entities": ["E001"], "note": "來歷"}
        ]
    });
    write(
        &book.join("staging/L1_batch_001.entries.json"),
        &serde_json::to_string_pretty(&entries).unwrap(),
    );
    // 不帶 --preset，verify 讀快照 detailed，12 則引文通過。
    let out = run_ok(book, &["verify", "1", "--selfcheck"]);
    assert!(out.contains("12 quotes"), "{out}");
}

#[test]
fn script_detection_and_quote_comparison_branching() {
    // 繁體書：preprocess 不預轉，正確繁體原樣，引文逐字嚴格比對。
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path();
    write(
        &book.join("raw/book.txt"),
        "第一章 東征\n亞爾伯里奇獲准東征，庫里什與索布列娃同行，岩王帝君准許。\n",
    );
    run_ok(book, &["preprocess", "raw/book.txt"]);
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["script"], "traditional");
    let batch = std::fs::read_to_string(book.join("batches/batch_001.txt")).unwrap();
    assert!(batch.contains("亞爾伯里奇獲准東征"), "{batch}");
    run_ok(
        book,
        &["lookup", "quote", "raw/book.txt", "1", "亞爾伯里奇獲准東征"],
    );
    // 繁體書改字形即改詞，逐字比對攔截。
    let denied = run(
        book,
        &["lookup", "quote", "raw/book.txt", "1", "亞爾伯裡奇獲准東征"],
    );
    assert!(!denied.status.success());

    // 簡體書：閱讀本原編碼，引文繁體書寫過 t2s 比對，改詞攔截。
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path();
    write(
        &book.join("raw/book.txt"),
        "第一章 东征\n亚尔伯里奇获准东征，头发很长，这是一个简体故事。\n",
    );
    run_ok(book, &["preprocess", "raw/book.txt"]);
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["script"], "simplified");
    let batch = std::fs::read_to_string(book.join("batches/batch_001.txt")).unwrap();
    assert!(batch.contains("亚尔伯里奇获准东征"), "{batch}");
    let q: serde_json::Value = serde_json::from_str(&run_ok(
        book,
        &[
            "lookup",
            "quote",
            "raw/book.txt",
            "1",
            "亞爾伯里奇獲准東征，頭髮很長",
        ],
    ))
    .unwrap();
    // 存檔引文照抄原文用詞，不被 t2s 污染。
    assert_eq!(q["text"], "亚尔伯里奇获准东征，头发很长");
    let denied = run(
        book,
        &["lookup", "quote", "raw/book.txt", "1", "亞爾伯里奇獲准西征"],
    );
    assert!(!denied.status.success());

    // 舊目錄無 script 記錄：相容退回並印提示，不破壞已跑完的書。
    let manifest_path = book.join("state/manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest.as_object_mut().unwrap().remove("script");
    std::fs::write(&manifest_path, serde_json::to_string(&manifest).unwrap()).unwrap();
    let out = run(book, &["stages", "status"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn summary_flow_state_machine() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(
        book,
        &[
            "--hanzi-per-segment",
            "120",
            "--words-per-segment",
            "500",
            "--skeleton-divisor",
            "0.3",
            "--material-ratio",
            "0.9",
            "preprocess",
            "raw/a.txt",
            "--limit",
            "20",
        ],
    );
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(book.join("state/manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["batches"].as_array().unwrap().len(), 1);
    let b1 = &manifest["batches"][0];
    stage_batch(
        book,
        1,
        b1["start"].as_u64().unwrap() as usize,
        b1["end"].as_u64().unwrap() as usize,
    );
    run_ok(book, &["verify", "1", "--fix", "--publish"]);

    // L1 全驗收後 orchestrate 先派摘要 plan，程式執行。
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"summary plan\""), "{out}");
    assert!(out.contains("\"executor\": \"program\""), "{out}");
    run_ok(book, &["summary", "plan"]);
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"summary material\""), "{out}");
    run_ok(book, &["summary", "material"]);
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"summary draft\""), "{out}");
    assert!(out.contains("\"executor\": \"subagent\""), "{out}");

    // 寫手交分段檔後下一步是獨立審核，不得跳步 assemble。
    let plan: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(book.join("staging/summary_plan.json")).unwrap(),
    )
    .unwrap();
    for segment in plan["segments"].as_array().unwrap() {
        let n = segment["segment"].as_u64().unwrap();
        let start = segment["start"].as_u64().unwrap();
        let words = segment["target_words"].as_u64().unwrap() as usize;
        write(
            &book.join(format!("staging/summary_segments/segment_{n:03}.md")),
            &format!("{}（Ch. {start}）。\n", "字".repeat(words)),
        );
    }
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"summary review\""), "{out}");
    // 憑證未落盤 assemble 照舊被擋。
    let out = run(book, &["summary", "assemble"]);
    assert!(!out.status.success());

    write(
        &book.join("staging/summary_review_points.md"),
        "# 修訂點\n無修訂點。\n",
    );
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"summary respond\""), "{out}");
    write(
        &book.join("staging/summary_writer_response.md"),
        "# 回應\n無修訂點，無須修訂。\n",
    );
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"summary recheck\""), "{out}");

    // 狀態檔被改成 assemble 但憑證缺失，退回 recheck 不跳步。
    let flow = std::fs::read_to_string(book.join("staging/summary_flow.json")).unwrap();
    std::fs::write(
        book.join("staging/summary_flow.json"),
        flow.replace("\"recheck\"", "\"assemble\""),
    )
    .unwrap();
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"summary recheck\""), "{out}");

    write(
        &book.join("staging/summary_review.md"),
        "# 摘要獨立審核憑證\n- 審核者：獨立審核子代理（非寫手）\n- 定案狀態：定案\n## 獨立審核意見\n逐段複核完成，無修訂點。\n## L1 衝突\n無\n## 定案說明\n辯論共識無修訂，待 assemble 與 check。\n",
    );
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"summary assemble\""), "{out}");
    assert!(out.contains("\"executor\": \"program\""), "{out}");
    run_ok(book, &["summary", "assemble"]);
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"summary check\""), "{out}");
    run_ok(book, &["summary", "check"]);
    // check 通過後摘要完成，調度離開摘要階段。
    let out = run_ok(book, &["orchestrate"]);
    assert!(!out.contains("summary"), "{out}");

    // 刪狀態檔模擬協調者換人，由磁碟證據重建到 check，
    // 重跑 check 後再次完成，不需重跑辯論。
    std::fs::remove_file(book.join("staging/summary_flow.json")).unwrap();
    let out = run_ok(book, &["orchestrate"]);
    assert!(out.contains("\"action\": \"summary check\""), "{out}");
    run_ok(book, &["summary", "check"]);
    let out = run_ok(book, &["orchestrate"]);
    assert!(!out.contains("summary"), "{out}");
}

#[test]
fn orchestrate_drive_and_status() {
    let dir = fixture_book();
    let book = dir.path();
    run_ok(
        book,
        &[
            "--hanzi-per-segment",
            "120",
            "--words-per-segment",
            "500",
            "--skeleton-divisor",
            "0.3",
            "--material-ratio",
            "0.9",
            "preprocess",
            "raw/a.txt",
            "--limit",
            "20",
        ],
    );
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

    // drive 連續執行 plan 與 material 兩個程式步驟，
    // 到 draft 派工步驟停下，不需調度者手跑。
    let out = run_ok(book, &["orchestrate", "drive"]);
    assert!(out.contains("\"executed\""), "{out}");
    assert!(out.contains("\"plan\""), "{out}");
    assert!(out.contains("\"material\""), "{out}");
    assert!(out.contains("\"action\": \"summary draft\""), "{out}");
    assert!(out.contains("\"executor\": \"subagent\""), "{out}");
    assert!(book.join("staging/summary_plan.json").exists());

    // status 機械判定：draft 派工步驟、未停滯、history 有
    // plan 與 material 的起訖與 digest。
    let out = run_ok(book, &["orchestrate", "status"]);
    let status: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["phase"], "summary");
    assert_eq!(status["step"], "draft");
    assert_eq!(status["next_kind"], "dispatch");
    assert_eq!(status["stalled"], false);
    assert_eq!(status["wake"], false);
    assert_eq!(status["stall_threshold_seconds"], 1800);
    let history = status["history"].as_array().unwrap();
    assert_eq!(history.len(), 2);
    assert!(
        history
            .iter()
            .all(|r| r["completed_at"].as_i64().unwrap() > 0)
    );
    assert!(
        history
            .iter()
            .all(|r| !r["digest"].as_str().unwrap().is_empty())
    );

    // 產物缺失不跳步：分段檔未交，drive 仍停在 draft，
    // 不執行任何程式步驟。
    let out = run_ok(book, &["orchestrate", "drive"]);
    assert!(out.contains("\"action\": \"summary draft\""), "{out}");
    assert!(!book.join("accepted/summary.md").exists());

    // 模擬停滯：把 step_started_at 改到一小時前，status 判定
    // stalled 與 wake，看門狗可機械判斷。
    let flow_path = book.join("staging/summary_flow.json");
    let mut flow: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&flow_path).unwrap()).unwrap();
    let started = flow["step_started_at"].as_i64().unwrap();
    flow["step_started_at"] = serde_json::json!(started - 3600);
    std::fs::write(&flow_path, serde_json::to_string(&flow).unwrap()).unwrap();
    let out = run_ok(book, &["orchestrate", "status"]);
    let status: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["stalled"], true);
    assert_eq!(status["wake"], true);
    assert!(status["dwell_seconds"].as_i64().unwrap() >= 3600);

    // 交齊分段、修訂點、回應、憑證後，drive 連續執行
    // assemble 與 check 直到摘要完成。
    let plan: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(book.join("staging/summary_plan.json")).unwrap(),
    )
    .unwrap();
    for segment in plan["segments"].as_array().unwrap() {
        let n = segment["segment"].as_u64().unwrap();
        let start = segment["start"].as_u64().unwrap();
        let words = segment["target_words"].as_u64().unwrap() as usize;
        write(
            &book.join(format!("staging/summary_segments/segment_{n:03}.md")),
            &format!("{}（Ch. {start}）。\n", "字".repeat(words)),
        );
    }
    write(
        &book.join("staging/summary_review_points.md"),
        "# 修訂點\n無修訂點。\n",
    );
    write(
        &book.join("staging/summary_writer_response.md"),
        "# 回應\n無修訂點，無須修訂。\n",
    );
    write(
        &book.join("staging/summary_review.md"),
        "# 摘要獨立審核憑證\n- 審核者：獨立審核子代理（非寫手）\n- 定案狀態：定案\n## 獨立審核意見\n逐段複核完成，無修訂點。\n## L1 衝突\n無\n## 定案說明\n辯論共識無修訂，待 assemble 與 check。\n",
    );
    let out = run_ok(book, &["orchestrate", "drive"]);
    assert!(out.contains("\"assemble\""), "{out}");
    assert!(out.contains("\"check\""), "{out}");
    assert!(book.join("accepted/summary.md").exists());
    let out = run_ok(book, &["orchestrate", "status"]);
    let status: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["phase"], "post_summary");
    assert_eq!(status["step"], "done");
    assert_eq!(status["wake"], false);
    let history = status["history"].as_array().unwrap();
    assert!(history.iter().any(|r| r["step"] == "check"), "{history:?}");
    assert!(
        history.iter().any(|r| r["step"] == "assemble"),
        "{history:?}"
    );

    // 舊版狀態檔相容：只留 version 1 欄位，status 仍可判定，
    // 時間以產物 mtime 推斷不報錯。check_digest 缺失退回
    // check 重驗，不假裝完成。
    std::fs::write(
        &flow_path,
        "{\"version\":1,\"step\":\"done\",\"plan_digest\":\"\",\"check_digest\":\"\",\"fresh\":false,\"locked_ok\":false}",
    )
    .unwrap();
    let out = run_ok(book, &["orchestrate", "status"]);
    let status: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["step"], "check");
    assert_eq!(status["next_kind"], "program");
    assert_eq!(status["stalled"], false);
}

#[test]
fn orchestrate_respond_batches_over_threshold() {
    // 待修段數超過 10 自動拆批，每批落盤推進，全部批次
    // 完成才進 recheck，中斷續跑不重派已完成批次。
    let dir = fixture_book();
    let book = dir.path();
    run_ok(
        book,
        &[
            "--hanzi-per-segment",
            "120",
            "--words-per-segment",
            "500",
            "--skeleton-divisor",
            "0.3",
            "--material-ratio",
            "0.9",
            "preprocess",
            "raw/a.txt",
            "--limit",
            "20",
        ],
    );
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
    run_ok(book, &["orchestrate", "drive"]);
    let plan: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(book.join("staging/summary_plan.json")).unwrap(),
    )
    .unwrap();
    for segment in plan["segments"].as_array().unwrap() {
        let n = segment["segment"].as_u64().unwrap();
        let start = segment["start"].as_u64().unwrap();
        let words = segment["target_words"].as_u64().unwrap() as usize;
        write(
            &book.join(format!("staging/summary_segments/segment_{n:03}.md")),
            &format!("{}（Ch. {start}）。\n", "字".repeat(words)),
        );
    }
    // 修訂點涵蓋 12 段，超過拆批門檻 10。
    let points: String = (1..=12)
        .map(|n| format!("- 段 {n} 勘誤：修訂。\n"))
        .collect();
    write(
        &book.join("staging/summary_review_points.md"),
        &format!("# 修訂點\n{points}"),
    );
    let out = run_ok(book, &["orchestrate", "drive"]);
    assert!(out.contains("\"action\": \"summary respond\""), "{out}");
    assert!(out.contains("\"batch\": 1"), "{out}");
    assert!(out.contains("\"batches_total\": 2"), "{out}");
    // 第一批落盤後 drive 派第二批，不重派第一批。
    write(
        &book.join("staging/summary_writer_response_batch_01.md"),
        "# 第 1 批處置\n段 1-10 全接受。\n",
    );
    let out = run_ok(book, &["orchestrate", "drive"]);
    assert!(out.contains("\"batch\": 2"), "{out}");
    // 批次未齊時即使彙總回應已落盤也不跳步進 recheck。
    write(
        &book.join("staging/summary_writer_response.md"),
        "# 回應\n全接受。\n",
    );
    let out = run_ok(book, &["orchestrate", "drive"]);
    assert!(out.contains("\"action\": \"summary respond\""), "{out}");
    // 第二批落盤後推進 recheck，狀態檔記錄批次進度。
    write(
        &book.join("staging/summary_writer_response_batch_02.md"),
        "# 第 2 批處置\n段 11-12 全接受。\n",
    );
    let out = run_ok(book, &["orchestrate", "drive"]);
    assert!(out.contains("\"action\": \"summary recheck\""), "{out}");
    let flow: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(book.join("staging/summary_flow.json")).unwrap(),
    )
    .unwrap();
    let batches = flow["batches"].as_array().unwrap();
    assert!(
        batches
            .iter()
            .any(|b| b["step"] == "writer_response" && b["total"] == 2),
        "{flow}"
    );
}
