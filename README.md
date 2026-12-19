# novel-reader

長篇中文小說可查證分析管線。逐批閱讀產出切片、實體與伏筆索引、分段劇情摘要，再做分篇與跨篇分析。引文回原文驗證。本 repo 不含小說正文與分析成果。

匯入與直接檢索共用章標、換行與字元座標規則。章號依來源順序從 1 起算。引文的 `start`、`end` 以解碼後的 Unicode 字元計算，從 0 起算，右端不含。UTF-8 BOM 佔一個位置，CRLF 佔兩個。直接檢索保留章標及未過濾的原文。驗證指令會核對來源雜湊，同一次執行的所有引文共用這份原文，下一次執行會重新核對。

## 建置

需要 Rust stable（Edition 2024）、Node.js 22 或 26 和 npm。請在專案根目錄執行下列命令。

```bash
npm ci --ignore-scripts
cargo build --release --locked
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

已驗收批次的切片需要補記時，修正該批條目檔後用定點修復，只替換切片，不重複追加 index、recap 與 rolling state：

```bash
novel-reader verify 1 --repair --publish
```

密度三檔以成品壓縮比為綱，`--preset compact|default|detailed` 全域參數，preprocess 時連同覆寫落盤書級快照 `state/config.json`，之後指令讀快照為準，不帶 preset 不降檔，明確給了與快照不同的 preset 或覆寫會報錯。素材必大於成品，骨架係數依乾淨轉換率反推，不逼寫手膨脹湊字。

| 檔位 | 成品壓縮比 | 骨架除數 | 每 20,000 原文漢字成品 | 適用 |
|---|---|---|---|---|
| compact | 150:1 | ÷181 | 約 133 字 | 超長注水網文、事件索引 |
| default | 90:1 | ÷109 | 約 222 字 | 絕大多數長篇劇情回顧 |
| detailed | 60:1 | ÷72 | 約 333 字 | 高密度輕小說、懸疑、精讀 |

L1 驗收後可產摘要，逐段依可用素材量封頂。

```bash
novel-reader summary plan
novel-reader summary material
# 依 prompts/summary.md 專用摘要 skill 逐段寫入 staging/summary_segments/
# 另一名審核子代理依 prompts/summary_review.md 輸出結構化修訂點，寫手辯論後整段重排
# 定案後審核者落檔 staging/summary_review.md 憑證，缺憑證或缺定案標記 assemble 報錯不產交付版
novel-reader summary assemble
novel-reader summary check --fix
```

### 如何讀字數計畫

`summary plan` 會列出原估、素材漢字總數、有效目標、軟下限與軟上限合計。每段 `target_words` 取 `raw_target_words` 和 `floor(material_hanzi × material_ratio)` 的較小值，最少 1 字。倍率預設 1.2，可設 0.9 到 1.2。字數門檻四段對稱，事件因果完整與句子通順優先於貼近建議字數，不為省字省略連接詞、主語或必要謂語。例如原估 500 字、事件與引文共 100 漢字，目標為 120 字，參考區間為 78 到 138 字，災難上限 145 字。

| 門檻 | 錨點與倍率 | 處置 |
|---|---|---|
| 災難下限 | 有效目標 30% 與 50 漢字取較嚴者，不超過軟下限 | 低於 Hard Fail |
| 軟下限 | 有效目標 65%（`min_words`） | 低於 Warning，不擋交付 |
| 軟上限 | 有效目標 1.15 倍（`max_words`，config `soft_ceiling_ratio`） | 超過 Warning，不擋交付 |
| 災難上限 | 段內實際素材 `material_hanzi` 1.45 倍取下限（`hard_max_words`，config `hard_ceiling_material_ratio`） | 超過 Hard Fail |

舊 plan 無 `hard_max_words` 時以 config 預設倍率推導軟上限與災難上限，舊書級與 plan 快照缺新欄位同樣補預設值，不需手改。

`material_hanzi` 只計完整落在段內的骨架事實、引文本身、退場去向及孤立片段。標頭、欄名、引證註記與實體卡都不計。這個數字用來估算篇幅。若重要事件缺少手段、口令或驗證結果，優先定點修復 L1。骨架上限依 preset 骨架係數與批次字數比例浮動，公式值加 15% 容差帶，不用固定常數夾層，不必填滿。

舊計畫仍可讀。升級或修正 L1 後依序重跑 `summary plan` 與 `summary material`，再複核受影響段落。後者同步更新未自訂的模板，自訂檔保留，另存 `.upstream.md` 供比對。

### 寫作與交付

每筆骨架事實須標明章號，例如 `[FACT] 守衛封城（Ch. 12）。`。L1 章節覆蓋門檻要求本批每個正文章節至少一條骨架事件或一筆 `unlinked_fragments` 孤立片段描述，缺章在 verify 源頭擋下。素材章號須完整落在段內，跨界事件應按原文拆分，孤立片段由素材包組裝器讀入。素材缺口回報 L1 定點修復補抽，原文不直進素材包。摘要 staging 分段檔每句帶句末章號引註，check 先驗引註再剝離跑相似度，assemble 產出無引註的 accepted/summary.md 與 accepted/summary.citations.json 對照表。交付標題採「第 1–10 章」或「第 1 章」，仍可讀取舊版章題。組裝與修復通過驗證才會寫入，失敗時原檔保持不變。摘要字數四段對稱門檻見上表，低於軟下限或超過軟上限只警告不擋交付，低於災難下限或超過災難上限不合格。寫作與素材包標頭給軟下限到軟上限的參考區間作密度錨點並列災難上限，目標僅供參考，事件因果完整與句子通順優先，未寫完不得早停，單段事件過密允許超出軟上限把句子寫順，遠超篇幅時略去無關主線推進的瑣碎明細，絕不靠刪文法字元硬塞，寫完停筆，不為貼近區間或目標補評論句。審核另查電報腔與連接詞、主語、謂語省略。L1 verify 另有密度低標警告，骨架事件低於 1.0/萬字或實體紀錄低於 1.2/萬字跳 WARNING，只警告不擋發布、不需 --ack。

摘要寫手與審核者必須是不同子代理。審核只給附證據的修訂點，寫手整段重排，禁止段尾插補、終結事件後倒帶與同句分句回音。禁止解釋回音句，事件句後不另起這意味著、這句話說明等註解句重述事實，因果融進事件句，過碎短句合併。審核另查同段狀態互斥、實體詞性與代詞一致、跳敘標記分寸，連續主線進度不標跳敘，該標的序章跳敘不漏標。缺載細節直接省略，只有故事明設的懸念才寫「未明」。衝突只留可確認的事件，由審核者把段號、章號、兩處原句與處置記進 `staging/summary_review.md` 的「L1 衝突」節。`check`、`assemble` 與 `check --fix` 會擋下正文中的「素材」「骨架」「實體備註」「實體卡」與裸露章號 `Ch. N`。主語判定須引證，目的因果句須有素材依據，素材只寫動作不補動機，插敘不用順時序詞硬接主線。人物按當章已知名稱書寫，全名已揭露才可用，後文用簡稱，每段獨立寫作不重置首見，程式只統一異體寫法不把簡稱升級全名。切段時低於預算一成的段落併入相鄰段，短序章不孤立成段，尾段過小併入前段，合併後重新計算素材量與目標。審核定案須落檔 staging/summary_review.md 憑證，含審核者獨立聲明、獨立審核意見段落與「定案狀態：定案」標記，格式見 SPEC 與兩份 skill，舊目錄由非寫手的獨立審核子代理依現行分段檔與素材包複核補憑證，不需重跑 L1 與摘要。定案後跑 assemble 與 check，同段非相鄰句去重、專名、字形、字數、語句完整性與 U+FFFD 替換字元全過才放行，非相鄰句單組強重複或同段累積三組以上警告不合格。

分篇與跨篇分析同樣由 `orchestrate` 派發，順序是 L1、摘要、L1.5 分篇、L2、L3。產出在書目錄 `accepted/`，切片在 `accepted/L1_slices/`，摘要是 `accepted/summary.md`。查實體與原文用 `novel-reader lookup --help`。

## 文件

- [SPEC.md](SPEC.md)：完整規格，行為以此為準。
- [RESUME.md](RESUME.md)：工作區入口與續讀規則。
- `prompts/`：各階段子代理提示模板，preprocess、orchestrate 與 summary material 時自動安裝到書目錄。
- [.agents/skills/long-novel-analyzer/SKILL.md](.agents/skills/long-novel-analyzer/SKILL.md)：操作流程與調度規則。

## 測試

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

書資料目錄已列入 `.gitignore`，不要把正文與分析成果推上 repo。

## 繁簡轉換與引文

閱讀版使用官方 OpenCC 與 opencc-jieba 1.4.2，配置為 `s2tw_jieba.json`。每次命令在本機啟動一個 Node.js 程序並重用詞典，正文不會傳送到網路。執行時需保留 Node.js 及專案的 `node_modules`。搬移專案後可用 `NOVEL_READER_HOME` 指向包含該目錄的專案根目錄。安裝方式適用於官方有提供預編譯套件的平台。

原始 TXT 保留不動。每章整批傳入，各段獨立分詞並驗證字元長度。閱讀本完成轉換後才計算雜湊，寫入章節與批次檔時沿用相同文字。引文以完整段落的轉換結果按原始座標截取。分詞仍可能誤判量詞、髮色及專名，審核時請對照段內證據。

轉換後通用詞組還原，幹擾統一為干擾，禁止義不準依語境還原為不准，不準確、不準時、不準備與說不準等準確義不誤改。顏色字加發還原為髮，涵蓋紫髮、橘髮等冷門色，發作、發熱等動詞用法與出發、發生、發現不誤改。鐵煉指鎖鏈時轉鐵鍊，冶煉語境不誤改。短版指弱點時轉短板，短版外套、短版影片等正常用法不誤改。`summary check` 會比對轉換及段內專名統一後的結果，每段最多顯示八處差異，全文出現 U+FFFD 替換字元即不合格。若舊書的閱讀版字形與目前轉換結果不同，請在獨立書目錄重新匯入。
