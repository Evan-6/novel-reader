# novel-reader

長篇中文小說可查證分析管線。逐批閱讀產出切片、實體與伏筆索引、分段劇情摘要，再做分篇與跨篇分析。引文回原文驗證。本 repo 不含小說正文與分析成果。

## 建置

需要 Rust stable，Edition 2024。

```bash
cargo build --release
```

執行檔在 `target/release/novel-reader`，以下範例假設它已在 PATH。書目錄用 `--book <DIR>` 指定，或在書目錄內執行。指令細節看 `novel-reader <指令> --help`，完整規格看 SPEC.md。

## 跑一本書

```bash
mkdir -p my-book/raw
cp book.txt my-book/raw/
cd my-book
novel-reader preprocess raw/book.txt
novel-reader orchestrate
```

原文是純文字，章節標題一行一章，例如 `第1章 標題`。編碼、非正文標記與範圍選項看 `novel-reader preprocess --help`。異常摘要只記錄不阻擋，細節在 `state/source_report.json`。

`orchestrate` 輸出下一步動作、讀寫檔清單、命令與子代理 brief。照輸出迴圈執行，逐批串行。閱讀子代理只交條目檔，格式以書目錄 `prompts/` 內自動安裝的模板為準。驗證者發布，`1` 是批號：

```bash
novel-reader verify 1 --selfcheck
novel-reader verify 1 --fix --publish
novel-reader orchestrate
```

L1 全部驗收後產摘要，預設每 20000 漢字原文一段 500 字：

```bash
novel-reader summary plan
# 依 prompts/summary.md 專用摘要 skill 逐段寫入 staging/summary_segments/
novel-reader summary assemble
# 另一名審核子代理依 prompts/summary_review.md 輸出結構化修訂點，寫手辯論後整段重排
novel-reader summary assemble
novel-reader summary check --fix
```

摘要寫手與審核者必須是不同子代理。審核只給附證據的修訂點，寫手整段重排，禁止段尾插補、終結事件後倒帶與同句分句回音。未明與主語判定須引素材證據，插敘不用順時序詞硬接主線。修訂後重跑 assemble 與 check，去重、專名、字形、字數與語句完整性全過才放行。

分篇與跨篇分析同樣由 `orchestrate` 派發，順序是 L1、摘要、L1.5 分篇、L2、L3。產出在書目錄 `accepted/`，切片在 `accepted/L1_slices/`，摘要是 `accepted/summary.md`。查實體與原文用 `novel-reader lookup --help`。

## 文件

- [SPEC.md](SPEC.md)：完整規格，行為以此為準。
- [RESUME.md](RESUME.md)：工作區入口與續讀規則。
- `prompts/`：各階段子代理提示模板，preprocess 與派發時自動安裝到書目錄。
- [.agents/skills/long-novel-analyzer/SKILL.md](.agents/skills/long-novel-analyzer/SKILL.md)：操作流程與調度規則。

## 測試

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

書資料目錄已列入 `.gitignore`，不要把正文與分析成果推上 repo。
