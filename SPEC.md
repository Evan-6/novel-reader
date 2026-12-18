# novel-reader 框架規格（Rust 版）

本文件是完整規格，README 是使用說明，RESUME 是續讀入口，SKILL 是調度操作流程，三者與本規格衝突時以本規格為準並應修正文件。

## 1. 定位與取捨

novel-reader 是長篇中文小說的可查證分析管線，實作為單一可執行檔 CLI（`novel-reader`）。核心取捨是速度讓給一致性：逐批串行閱讀加確定性程式驗證，換取實體 ID 連貫、劇透邊界可控、每項結論可回溯原文章號與引文。

已知代價：

- 串行 L1 是速度瓶頸，約每批 1 到 1.5 分鐘，千章級長篇需數小時。
- 摘要與後續分析的品質上限受 L1 切片品質限制。切片漏記的次要人物去向，摘要不會自己補回來。
- 語意正確性無法由程式完全驗證，靠抽查與警告機制降低風險，不保證零漏記。

非目標：不做讀者向百科網站，不做並行抽取，不附帶任何書籍內容。

## 2. 資料流總覽

```text
原文檔
  -> novel-reader preprocess 切章分批
  -> L1 逐批閱讀、verify 驗證、發布
  -> novel-reader summary 分段劇情摘要（正式產出）
  -> L1.5 分篇
  -> L2 逐篇分析
  -> L3 merge 總檔與界內問答
```

每本書一個獨立工作目錄（透過 `--book <DIR>` 或在書目錄內執行）。repo 只含 Rust 原始碼、提示模板、測試與文件，不含小說正文與分析成果。

## 3. 目錄與檔案契約

### 3.1 專案原始碼結構（Repo）

```text
Cargo.toml                    單一 crate 或 workspace，產出二進位檔 novel-reader
src/
  main.rs                     CLI 入口（clap subcommands）
  schema.rs                   serde 強型別契約（Manifest, Progress, EntityRecord, ForeshadowingRecord, QuoteRecord, SummaryPlan）
  text.rs                     編碼解碼（encoding_rs）、OpenCC s2tw_jieba 與標點正規化、CJK 計數、碰撞忽略
  preprocess.rs               切章、來源異常檢測、--force 與 --append
  memory.rs                   記憶包組裝、冷卻降權、aho-corasick 關鍵字喚醒
  entries.rs                  L1 條目驗證與組裝，條目 JSON 組裝切片、state、delta
  verify.rs                   切片格式、引文座標核對、--selfcheck、--fix、提及交叉檢查、退場連動
  stages.rs                   status、next、window、arcs、packet、finish、merge、recap 重建
  orchestrate.rs              調度狀態機與動態分段 brief 生成
  summary.rs                  分段摘要 plan 與 check
  lookup.rs                   range、quote、entity 檢索
  spotcheck.rs                固定種子（StdRng）抽樣與複核包產出
prompts.rs                    提示模板內嵌與安裝，include_str 內嵌 prompts/ 全部模板
prompts/                      子代理提示模板，編譯時內嵌進執行檔
tests/                        整合測試（含 fixture）
```

### 3.2 書籍工作目錄結構（Book Workspace）

```text
raw/book.txt                  使用者提供的來源檔，不進版控
batches/batch_XXX.txt         切批後的閱讀本，繁體轉換後文本（UTF-8）
chapters/                     切章產物（UTF-8）
state/manifest.json           章節與批次清單，含正文標記、座標與雜湊
state/source_report.json      來源異常報告
state/rolling_state.md        短期工作記憶，局勢總覽與未解線索
state/recap.md                每批骨架追加的連貫回顧
progress.json                 唯一進度依據，批次狀態機
index/entities.jsonl          實體永久索引，append-only
index/foreshadowing.jsonl     伏筆永久索引，append-only
index/quotes.jsonl            引文索引，append-only
accepted/L1_slices/           已驗收 L1 切片
accepted/summary.md           分段劇情摘要產出
accepted/L2_arcs/             L2 篇章分析
accepted/L3_master/           L3 總檔
staging/                      未發布候選檔，含 L1_batch_XXX.entries.json 條目、memory_pack.md 與 summary_plan.json
```

契約原則：

- `progress.json` 是唯一進度依據。批次狀態只有 `pending` 與 `verified`（強型別 enum），已驗收不可回退。
- `index/*.jsonl` 是 append-only 事件紀錄。實體與伏筆的最新狀態取最後一筆，不修改歷史紀錄；所有讀寫皆透過 `serde_json` 強型別反序列化驗證。
- 實體與伏筆紀錄含時序欄位 `valid_from` 與 `valid_to`，皆為可選章號。publish 寫入 index 時，缺 `valid_from` 自動填該筆 `chapter`，`valid_to` 不填，因為下一筆紀錄尚未出現，留待查詢推導或回填腳本處理。判定時 `valid_from` 缺值退回 `chapter`，`valid_to` 缺值視為尚未結束。
- `staging/` 是候選區。未經驗證發布的內容不算產出，重跑可覆蓋。
- 章號一律指輸入順序的規範章號（`u32`，1-based）。來源重號、缺號、宣傳章造成的偏移記錄在 `source_report.json`，不自行補寫缺失內容。
- 狀態與索引寫入一律採**原子寫入（write temp + rename）**，避免中斷造成 JSON 損毀。
- **統一文件寫入**：所有產出文件經 `schema::write_document` 或交易發布 `schema::publish` 寫入，依路徑自動正規化。Markdown 跑 s2tw_jieba 加全半形標點與引號統一，引號內文只轉字形不動標點，引文與批次原文逐字對齊。JSON 與 JSONL 只轉字串值，保留帶座標的引文文字及來源清單。閱讀本只在逐段擷取時轉換，章節與批次寫檔不再轉換。`raw/` 原始檔與 `progress.json` 永遠不正規化。子代理只管內容，格式與字形由程式保證。

## 4. `preprocess` 匯入

命令：`novel-reader preprocess [--input <PATH> | <PATH>] [--encoding gb18030] [--exclude-title <REGEX>] [--story-limit <N>] [--force | --append]`。來源檔同時支援位置參數與 `--input` 兩種寫法，兩者都給時以 `--input` 為準。

行為：

- 以 `encoding_rs` 解碼來源 TXT（預設支援 UTF-8 / GB18030 自動或指定解碼）。
- 切章並以官方 OpenCC + Jieba `s2tw_jieba.json` 產生繁體閱讀本。**長度不變守衛**：逐段檢查轉換前後 Unicode scalar count（`chars().count()`），若發生長度變動則立即回傳錯誤停止，確保 `raw/` 與閱讀本座標 1:1 對齊。
- 非正文章節以 `--exclude-title` 正則標記。空章自動標記非正文並記錄。`--story-limit` 以正文章數計上限，非正文不計入。
- 每批約 20 章、約 4.5 萬字。批次範圍、章節座標與每章 SHA-256 雜湊寫入 `state/manifest.json`。
- 產出 `state/source_report.json`：非正文章節、重號、缺號或跳號、異常短章、空章、批次篇幅例外。終端印異常摘要。
- 範圍守衛：來源或範圍變更時預設拒絕重匯入。`--force` 僅在無已驗收批次時允許清除重匯入，有已驗收直接拒絕。清除在來源解析與驗證成功後才執行，解析失敗不刪舊資料。
- `--append` 連載增量追加：直接餵入更新後的完整原文檔，逐章核對前段章號、標題、正文標記、座標與閱讀本雜湊，完全一致才跳過舊章，只切新章開新批次接在既有批次之後。已 `verified` 尾批即使不滿批也不重切。前段不一致拒絕並提示獨立目錄或無驗收時 `--force`。`--append` 與 `--force` 互斥（由 `clap` 參數群組強制約束）。
- 提示模板內嵌進執行檔，`preprocess` 成功後與 `orchestrate` 派發前自動安裝到書目錄 `prompts/`，派發 brief 引用的 prompt 路徑保證存在。缺檔直接寫入內嵌版。已存在且與內嵌版不同時視為使用者改過，不默默覆寫，內嵌版另存 `prompts/<名稱>.upstream.md` 供人工比對合併，安裝訊息印到 stderr 不污染 orchestrate 的 JSON 輸出。

## 5. L1 逐批閱讀

### 5.1 執行模型

- 串行逐批，同一時間只處理一批，不可並行發布。
- 每批一名閱讀子代理加一名驗證者。驗證失敗退回閱讀子代理修正，最多三輪，仍失敗停批回報。
- 閱讀子代理固定三輪：第一輪平行讀入 prompt、rolling state、記憶包與 batch 全文分段，第二輪只寫一個條目檔 `staging/L1_batch_XXX.entries.json`，第三輪跑 `novel-reader verify --selfcheck` 並依錯誤指示改條目。禁止逐章重讀 batch，禁止整份 grep index。子代理不手寫 MD，程式由條目組裝切片、rolling state 與 index delta 三個候選檔，欄位順序、標點、換行與字形全由程式保證。組裝產物被手改也會在下次 verify 被條目覆寫，條目檔是唯一真相來源。
- batch 讀取分段依實際行數與位元組數動態生成，每段至多 40 行且約 24 KiB，offset:limit 依序覆蓋全部行數，避免長行被讀檔容量上限截斷。
- 劇透上限為本批末章。不得用先驗知識或後文資訊補劇情，不得用後文別名或命運回填前文。

### 5.2 切片產出

每批切片包含：

- 表層劇情骨架，事件加章號範圍
- 母題變化與人物鏡像對照
- 本批退場與去向，見 5.5
- 原文引證 3 到 8 則，逐字摘錄、章內唯一，格式含章號、說話者、語境與用途
- 疑點欄，來源筆誤、截斷、未確認推論如實記錄，不自行補寫

骨架歸因紀律：每句只寫一個事件並標章號範圍，禁止跨事件合併主語，禁止把不同對象的行動壓成一句。章節級覆蓋門檻在條目驗證源頭執行，本批每個正文章節至少對應一條骨架事件，或一筆 `unlinked_fragments` 孤立片段紀錄，孤立序章、間章、換視角斷章不得靜默蒸發。`unlinked_fragments` 每筆含 chapter 與一到兩句事件描述 text，空殼佔位、重複章號、章號越界直接報錯，組裝進切片孤立片段節，摘要素材包組裝器讀入該節。只做章節級覆蓋，不掃場景分隔符。素材缺口的修復路徑是 L1 定點修復補抽進切片，原文不直進摘要素材包，L1 是單一事實來源。

條目契約：`staging/L1_batch_XXX.entries.json` 欄位為 batch、title、skeleton、breakpoint、motif、mirror、callback、quotes（text、chapter、speaker、context、purpose）、unlinked_fragments（chapter、text，可省略）、exits（id、name、chapter、kind、permanent、leave_stage）、doubts、state（meta、recap、motifs、active、threads）、delta（既有紀錄結構陣列）。未知欄位與缺欄位直接報錯。組裝前先 s2tw_jieba 正規化並回寫條目，簡繁混雜在此收斂。源頭驗證一次列齊全部問題：骨架上限與批次原文漢字數連動，上限為批次漢字除以 160 夾在 250 到 450，短章網文批次約 4 萬字維持 250，長章書放大，派發 brief 寫明本批上限。其他敘述欄位上限 400 漢字，骨架上限放大時不低於骨架、title 上限 40 字、state 每項與 delta note 上限 40 字，超限報錯給具體指示，程式不截斷內容。分析文字混入非中文詞條報錯，例外只有證據標籤與模板詞、全大寫縮寫、本批原文實際出現的專名，框架不硬編碼題材詞彙。引文原句不做詞條檢查，只轉字形與批次原文逐字對齊。context、exits.kind、threads.status 為枚舉，值錯誤報錯。`novel-reader entries <N>` 可單獨組裝，`verify` 一律先組裝條目再驗證。組裝與 verify 時 exits 死亡與永久退場自動同步 delta，見 5.5。

### 5.3 記憶分層

三層記憶，真相來源只有一層：

- 永久索引 `index/`：實體與伏筆的 append-only 事件紀錄，是 Single Source of Truth。
- 派發記憶包 `staging/memory_pack.md`：派發時由程式從 index 自動組裝，標題帶批號。實體卡與伏筆卡各上限 80 張，每卡一行，含 ID、名稱、別名、類別、狀態、首見章、最新章與備註。子代理發現批號不一致或檔案不存在時，先重跑派發重新組裝。
- `state/rolling_state.md`：只留局勢總覽、未解線索與本批關鍵變化，目標 7 KiB 內，硬限 8192 bytes。人物狀態細節靠 index 與記憶包，不在 state 重複維護。

記憶包組裝規則：

- `active_entities` 由 rolling state Active 區段與綁定活躍伏筆的實體聯集派生。
- 綁定未解或部分回收伏筆的實體強制保留優先序。
- 冷卻降權：未解或部分回收伏筆最新紀錄距離派發起始章超過 300 章視為休眠，不佔完整卡片配額，記憶包末尾只留一行統計。休眠綁定實體不享有強制保留。
- 關鍵字喚醒：組裝前以 `aho-corasick` 單趟掃描本批原文，休眠實體名稱或別名命中即喚醒實體卡，綁定休眠伏筆連帶喚醒，優先序最高，仍受 80 張上限。別名過濾與 5.4 共用同一規則：只排除長度 < 2 字者，兩個以上實體共用的別名視為泛稱或繼承稱號一律忽略，框架不寫死題材詞彙。源頭分流，aliases 只放專名與馬甲，職稱輩分寫進 note。原文內容不寫進記憶包。
- 超過上限時省略數量註明在記憶包末尾，子代理可用 `novel-reader lookup` 按需補查。省略是明示降級，不是靜默丟失。

### 5.4 驗證與品管

命令：`novel-reader verify [--batch <N> | <N>] [--selfcheck] [--fix] [--publish] [--repair] [--ack <ID>]`。批號同時支援位置參數與 `--batch` 兩種寫法，兩者都給時以 `--batch` 為準。

雙層品管：

- 機械層 `verify`：只接受條目檔，先驗條目並組裝三個候選檔，再驗切片格式、引文座標與逐字命中、實體 ID 連貫、伏筆狀態與 index delta 一致性、關聯實體章號順序。缺條目檔直接報錯，staging MD 候選不支援。引文逐字比對在條目正規化與組裝之後做，子代理混入簡體字時引文先轉正體與批次原文對齊，不白白失敗退回。delta 正規化涵蓋欄位順序與型別、狀態與類別同義詞、aliases 與 related_entities 去重排序、note 超長截斷，修正逐項印 `FIX`。語意修復含實體類別與名稱漂移、伏筆狀態未同步、關聯章號順序、exits 死亡與永久退場自動同步 delta。無法自動修正時印出具體修正指示，含實體 ID、期望值、實際值與修正方向。
- 警告層 `WARNING`：提及警告、同名新實體警告與去向決定離開舞台缺狀態更新警告由驗證者判斷，確認後以 `--ack` 發布。死亡與永久退場的 delta 聯動由程式自動同步，不產出漏更新警告。決裂、話別、託付必須補記才可確認。
- 語意層 `novel-reader spotcheck`：固定種子（`StdRng::seed_from_u64`）deterministic 抽樣已驗收批次，產出複核包，複核子代理核對骨架與原文是否相符。抽樣結果可重現。
- 子代理回報必須附 `verify` 原始輸出，調度者以 `verify` 輸出為準，不採信自報統計。`verify` 成功輸出含統計摘要供比對。

實體提及交叉檢查：

- `verify` 以 `aho-corasick` 掃描本批原文，比對 index 已知實體名稱與別名。
- 觸發門檻：本批出現 3 次以上，或出現在章節標題。
- 別名過濾與 5.3 一致：只排除單字別名，兩個以上實體共用的別名碰撞忽略。aliases 只放專名與馬甲，職稱輩分寫進 note，框架不維護泛稱黑名單。
- 命中但切片與 delta 均未提及，產出 `WARNING` 附實體 ID、名稱、出現次數與章號，只警告不擋發布。

### 5.5 本批退場與去向

- 切片固定一節「本批退場與去向」，逐人一行，含實體 ID、章號、類型。類型 enum 包含 `死亡`、`退場`、`去向決定`、`重傷`。沒有退場明寫「無」。
- `verify` 檢查該節存在、每行有合法實體 ID 與章號、ID 存在於 index 或本批 delta。
- 連動 index delta 收歸程式：entries 組裝與 verify 時，該節列出的 `死亡` 自動同步 delta `dead` 紀錄，永久 `退場` 自動同步 `inactive` 或既有 `dead` 紀錄。缺對應紀錄時程式自動補一筆並印 `FIX`，名稱、別名與類別優先沿用本批 delta 同 ID 紀錄，其次 index 最新紀錄，最後用 exits 點名建卡。已有對應紀錄但章號不一致時以 exits 為準自動對齊章號並印 `FIX`，閱讀者寫的 `note` 與其他欄位保留。先做同章精確配對再處理缺漏與對齊，同 ID 同批死亡、再生、再死亡各配一筆，補入後依章號排序，後續 `active` 紀錄照常保留。同步結果回寫條目檔與 staging delta，冪等不重複補。真正無法修復者才報錯，例如退場 ID 不存在且非死亡或永久退場、缺名稱可建卡，錯誤訊息給具體指示。驗證時接受「離開舞臺」與「離開舞台」。Prompt 模板告訴閱讀者聯動由程式同步，只需判斷誰死亡或永久退場，`delta` 只寫想補的 `note`。`重傷` 與 `去向決定` 仍應優先更新 `delta.note`，避免記憶包狀態過時。
- 已發布切片一般不回溯驗證，只驗新批。已驗收批次發現切片缺漏時用定點修復：先修正該批條目檔，再跑 `novel-reader verify <N> --repair --publish`。`--repair` 只適用已 verified 的批次，驗證對照基準截回本批起始章之前的 index 歷史，重現首次發布時的脈絡，不拿下游已推進的狀態誤判本批 delta 與提及。發布只替換 `accepted/L1_slices/L1_batch_XXX.md`，不追加 index、引文、recap 與 rolling state，progress 保持 verified 不變，可重複執行且結果冪等。警告仍須以 `--ack` 全數確認。pending 批次不得用 `--repair`，走一般發布。

### 5.6 recap 使用規範

- 每批發布時把批號、章號範圍、標題與骨架追加到 `state/recap.md`，納入 publish transaction。`novel-reader stages recap` 可從既有切片重建 recap。
- L1 派發不讀全量 recap，只讀 rolling state、記憶包與本批原文。
- recap 全量僅供 L1.5 分篇與人工回顧。分段摘要按區間取對應段落，不全量載入。

## 6. 分段劇情摘要

正式產出階段，解決 L1 太碎與 L2 偏文學批評之間缺少純劇情回顧的斷層。

- 規格：每段對應固定原文漢字量，預設每 20000 漢字原文一段 500 字，壓縮比約 40 比 1，長短章書密度一致。
- `novel-reader summary plan`：參數 `--hanzi-per-segment`、`--words-per-segment`、`--tolerance`，預設 20000、500、0.1。只涵蓋從第一批起連續驗收的正文章節，依原文漢字數切段，累積正文章節，下一章會超預算且本段已達半預算就切，本段未達半預算時併入下一章避免短章自成一段，章節邊界對齊不切章中間，單章超預算自成一段。本段原文漢字低於預算一成時不切段，下一章即使超過預算也併入本段，短序章不被孤立成段。尾段低於預算一成時併入前段。目標字數按段內原文漢字比例縮放，合併段按合併後原文漢字總量比例計算，尾段不足預算時比例縮小。產出 `staging/summary_plan.json`，每段含段號、章號起訖、正文章數、原文漢字數、目標字數、軟下限、上限與涵蓋批次。容差非對稱，`min_words` 為軟下限，目標 65%，低於只警告不擋交付，上限為目標加容差嚴卡防膨脹，慢節奏段落不逼複讀灌水。舊 plan 的 `min_words` 欄位不變，語意改為軟下限，相容讀取。重跑 plan 產生新分段，既有 `accepted/summary.md` 不動，需依新 plan 重寫分段再組裝。
- 連載追加銜接規則：`--append` 追加新章並重跑 `summary plan` 時，**僅將先前未滿漢字預算的舊尾段標記為需重寫（併入新段）**，其餘已滿段的舊摘要段落鎖定不動。
- 生成：專用摘要子代理依 prompts/summary.md skill 規格執行。`novel-reader summary material` 產出 `staging/summary_material/segment_NNN.md` 分段素材包，每段只含該段章號範圍的骨架 FACT、關鍵引證、退場去向與該時點有效且與素材相關的實體，母題、鏡像、回扣與疑點不進素材包，批次切片涵蓋後續章節時範圍外句子逐句排除，每筆事實須獨立標章且完整落在段內，禁止沿用上一句章號。空素材段會阻擋組裝與驗證。實體取紀錄章號與生效章號均不晚於段末的最新紀錄，並檢查有效期限。寫手與審核者只讀該段素材包，不直接讀切片、recap 與 index 全量，不讀原文，避免後文揭露倒灌與推論搬運。人物全書首次登場用全名交代身分，後文用簡稱，每段獨立寫作不重置首見，段間不重複介紹，簡稱不升級全名洗版。每段寫入 `staging/summary_segments/segment_NNN.md`，staging 分段檔是驗證態，每句以句末章號引註結尾，格式如事件（Ch. 12）。`novel-reader summary assemble` 依 plan 組裝為交付態 `accepted/summary.md`，句末引註全數剝除，引註對映另存 `accepted/summary.citations.json`，含段號、句序、章號與剝離後句文，staging 分段檔保留帶引註版供審核，標題 `## Ch. 起-訖`、段間空行、長段落句界分行、字形與專名統一由程式保證，不靠子代理手拼。禁止段內複述與分析筆記拼接，禁止段尾評論腔結語，純劇情摘要。跨段去重，只寫該段章號範圍事件，分輪生成須讀上一輪尾段避開重演。段內嚴格時間順序，禁止段尾倒敘補丁、相鄰句複讀與相鄰句墊話，前句講完事實下句不准換說法重複結論。相鄰兩句另套較嚴格組合門檻警告，bigram Dice 0.18 以上且共享 bigram 至少五個，只警告不判不合格，逐組確認。同句分句頭尾回音另做分句層級警告，事件講完寧短勿靠重述補字數。墊話與回音字面重疊低時程式不能保證抓全，靠子代理逐句自查。標記未明、覆寫事件主語或判定實體類型前必須引用素材包證據，素材不足回報定點查證，不把抽取漏記貼成未明，不把能力術式名預設為人名。目的因果引證，摘要出現為了、藉此、因為、由於、因此、導致等目的或因果推論，素材包必須有明寫目的、動機或因果的依據，素材只寫動作沒寫目的只准寫動作，禁止補合理化動機，禁止把先後寫成因果。實體卡回填禁令，前文已建立的靜態人物設定、頭銜、身分與能力除非與本段事件直接構成因果，禁止重複抄錄實體卡或前情提要，禁止為補足字數回填，修訂刪去墊話後允許段落自然變短。倒敘、插敘序章與平行斷章禁止用隨後、接著等順時序詞硬接主線，改時間中性標記並明示回主線，標記體例全篇統一，序章、間章、跳敘、平行斷章用同一種明確標記，禁止混用另一場景中等模糊場景詞。序數與累計次數以當章原文明寫為準，原文未明講改相對描述，禁止自行累計推算，禁止把卷章編號混進劇情次數。專名以 index canonical 與切片寫法為準，同一實體只用一種寫法，音譯專名裡形統一為里形。
- 審核辯論：摘要初稿組裝後，必須由另一名獨立審核子代理依 prompts/summary_review.md 審核，寫手與審核者不得為同一名子代理。審核者不直接改分段檔，只輸出結構化修訂點，每點含段號與章號、類型、證據、事件節點與要求，類型限勘誤、補漏、歸屬、時序、重複、計數。審核清單含事實因果、重要遺漏、動作與能力歸屬、時序、重複墊話與同句分句回音、引證強制、目的因果引證、實體卡回填、非線性敘事連接詞與標記體例一致性、計數與專名完整性。實體卡回填逐段核，靜態設定重述與前情複述列重複修訂點要求刪掉並允許自然變短，不要求補字。目的因果句逐項核對素材依據，無依據的合理化動機列勘誤要求刪目的因果只留動作。修訂點證據必須引用素材包骨架句、引證編號或實體備註，未明與主語覆寫無證據不成立。歸屬核對特別檢查借用他人能力或資源、經中介轉手、由他人代行是否被誤壓成焦點人物自己施展、擁有或完成。寫手逐點以切片證據接受或反駁，辯論到共識，分歧由調度者依證據裁決。整合修訂採整段重排，禁止段內插補、逗號中段插句、句號後補無主語殘句與段尾硬塞補丁，禁止死亡、退場、結案等終結事件後倒帶補述前置背景，審核者逐句比對修訂段與原段，只改修訂點句子者退回整段重寫。修訂後必須重跑 assemble 與 check --fix，確定性 check 是最後一道 gate，去重 check 排在最後一道，警告逐組記錄處置，辯論共識不能取代 check。
- `novel-reader summary check [--fix]`：先驗引註，帶引註的驗證態每句須以句末引註結尾且章號落在本段範圍，缺引註、引註不在句末或章號越界不合格。完全無引註的交付態跳過引註檢查。相似度檢查在內部剝除引註後進行，引註的 Ch 與章號數字不進 bigram 計算。逐段計漢字數（只計 CJK Unified Ideographs 區段），與 plan 對照段數、章號範圍與容差。字數雙層下限，低於軟下限（目標 65%）印警告列段號、實際字數與軟下限，不擋交付。災難性底線為目標 30% 與 50 漢字取較嚴者，絕對值不超過軟下限，目標很小的尾段不被絕對值反噬，低於底線不合格，防標題式偷懶與輸出截斷。超過上限不合格。品質檢查含段內與相鄰跨段重複偵測，子句去標點至少 12 字且字元 bigram Dice 相似度 0.55 以上警告、0.75 以上不合格，給段號章號與兩處子句。相鄰兩句墊話另以 Dice 0.18 以上且共享 bigram 至少五個警告，只警告不判不合格。同句分句回音檢查下鑽到句號內逗號分句，只比相隔至少一個分句的分句，分句去標點至少 6 字、共享 bigram 至少三個、Dice 0.25 以上且較短分句涵蓋三成以上警告，同一後分句只報最高分一組。專名變體檢查以 index 最新紀錄名稱與別名分組，長度接近且編輯距離小的相近寫法視為同一譯名變體，摘要出現非選定寫法不合格，選定寫法以當段素材出現次數最高者為準，描述性別名與全名簡稱不統一。index 專名與馬甲中的裡視為 s2tw_jieba 過度轉換，生成里形變體並選定里形，一般詞彙的裡面、心裡不受影響，二字簡稱只在之字結構或句讀前替換。術語異體如回與迴混用，以當段素材多數寫法為準統一，變體在切片至少五次且為原寫法兩倍以上才成立，不硬編碼術語。轉換殘留檢查會比對官方轉換及專名統一後的文字。語句完整性檢查要求每段落以句號、問號、驚嘆號或省略號結束，允許其後接右引號或右括號，斷在逗號、頓號、冒號或分號不合格。U+FFFD 替換字元 gate，全文任一處出現即不合格並以非零 exit code 報錯，逐段給位置，段外內容出現也擋，組裝與修復不寫入含替換字元的摘要。引號或括號未配對、分隔標點間缺字判不合格。前後句有共同用語而中句完全沒有共同雙字詞時提醒審查。主語省略和轉折合理性由審核者對照情境確認。各段專名統一僅使用段末有效實體和段內素材。名稱及別名分別計算首次可見時間，提前出現且素材未提名時警告。實體前綴子串對齊，全名三字以上且前二字含裡時生成簡稱變體，簡稱與全名同段出現時放寬後接字元統一里形，方位詞與理由裡等一般詞彙不誤改，全名內部子串不另計簡稱。index alias 中的簡稱與全名是不同稱呼層級，專名統一只統一異體寫法，簡稱保持簡稱、全名保持全名，簡稱是全名前綴或後綴短寫法時不與全名分同組也不被升級，簡稱出現不算專名不統一。index 全名間隔號遺失時生成無間隔號變體並統一回 canonical 全名，歐美音譯全名漏中點補回，簡稱不擴寫。日式漢字姓名不加歐美中點，canonical 無中點者摘要插入中點統一移除，canonical 帶中點但同二字姓氏另有無中點人物名且中點後一至三字者統一為無中點，歐美音譯全名無此證據仍補中點。`--fix` 先正規化字形標點、修正轉換誤判、統一專名、長段落分行並核對段號與章界後重建標題。章界錯置或首段前有未歸屬內容時拒絕修復。組裝和修復均在記憶體內驗證成功才寫入，assemble 同樣統一專名與分行。順序先正規化再專名統一，統一後直接寫入不重跑 s2tw_jieba，避免音譯里形被轉回裡形。不合格以非零 exit code 報錯，生成迴圈靠它刪重複、壓縮或補細節到合格。
- 字形轉換使用官方 OpenCC 和 Jieba 1.4.2，配置為 `s2tw_jieba.json`。Rust 按章傳入各段，核對回傳數目與字元長度。轉換後通用詞組還原，幹擾統一為干擾，禁止義不準依語境還原為不准，後接確、時、備的不準確、不準時、不準備與說不準、瞄不準等準確義不準不誤改。詞典和分詞無法保證語意正確，審核者需確認專名與一簡多繁的字義。
- 產出 `accepted/summary.md`。總量隨書長自然放大，不做全書固定字數壓縮。

## 7. L1.5、L2、L3

- L1.5 分篇：只依 L1 切片與斷點訊號分篇，區分 `final` 與 `provisional`，連續覆蓋全書章號。`stages arcs` 接受章號寫法與狀態同義詞變體，發布的是程式重建的正規表格。
- L2 逐篇分析：每篇五節，局勢演進、主題辯證、人物鏡像對照、母題演化、精選原文庫。交界段先補讀界內原文再寫。`stages finish` 先正規化字形、篇章標題與節標題並原地寫回，引文佔位符經原文複驗填入正體原句後發布。
- L2.5 跨篇專題按需執行。
- L3 是 `stages merge` 產出總檔後的界內問答能力，不是獨立生產階段。回答須附篇名、章號與引文證據，區分文本事實、轉述、推論與假說。有閱讀上限時只使用界內資料。

是否執行 L1.5 到 L3 由使用者決定。只生劇情摘要時可跳過。

## 8. 調度與工具（CLI 子命令）

單一執行檔 `novel-reader` 整合所有子命令：

- `novel-reader entries [--batch <N> | <N>]`：驗證條目並組裝切片、rolling state 與 index delta 三個候選檔，verify 亦自動執行。
- `novel-reader orchestrate`：內建調度狀態機，依 progress、staging、window、arcs、L2、L3 狀態輸出下一個動作、參數、讀寫檔、命令與子代理 brief（JSON 或 Markdown）。涵蓋 L1 read、verify、repair、L1.5、L2、L3、done、blocked。外部 runner 只需迴圈呼叫。
- `novel-reader stages <status|next|window|arcs|packet|finish|merge|recap|report|search|bounded>`：`report <FROM> <TO>` 從 recap 組裝每 N 批彙總報告至 `reports/L1_batch_XXX-YYY.md`，標題與格式由程式保證。各層階段管理與發布交易。`search <START> <END> <WORD>` 在界內章節逐行搜尋關鍵字，輸出章號與命中行，章檔雜湊與批次內容先核對。`bounded <START> <END>` 組裝界內素材，完整覆蓋且已驗收批次給切片，其餘區間列入 reread，index 只取界內紀錄，引文逐句複驗座標，跨界批次引文去除 speaker、context、purpose 語意欄位。
- `novel-reader lookup <range|quote|entity|supplement>`：章節檢索、引文定位與實體查詢。`entity` 回傳 canonical 最新紀錄、首次章號、全部別名與歷史變化，查不到列相近候選。`entity <名稱> --at <章號>` 做時間切片，只回傳在該章有效的紀錄，判定為 `valid_from`（缺值退回 `chapter`）小於等於該章，且 `valid_to` 為空或大於等於該章，canonical 取有效紀錄的最後一筆，別名與歷史一併切片，輸出附 `at` 欄位。無 `--at` 時行為不變。`supplement <ARC>` 驗證並發布 `staging/extra.jsonl` 的補引文，限 1 到 5 則，須在本篇範圍內，座標定位與去重後追加到 `index/quotes.jsonl` 並經交易發布。
- `novel-reader recover`：套用未完成的 `.transaction` 發布交易並刪除交易檔。存在 `.transaction` 時其他命令拒絕執行，先跑 `recover` 恢復同一發布。
- `novel-reader summary <plan|material|assemble|check>`：分段摘要規劃、分段素材包隔離產出、程式組裝與漢字容差檢查。
- `novel-reader spotcheck`：固定種子語意抽樣。
- 外部 runner 可用 workflow 逐批派發閱讀與驗證子代理，驗證失敗自動退回修正最多三輪，WARNING 必須由驗證者判斷後才發布。

## 9. 環境與建置

- 需要 Rust stable（Edition 2024），`cargo build --release` 產出單一靜態執行檔 `novel-reader`（Windows 為 `novel-reader.exe`）。
- 零外部執行期依賴，終端輸出原生 UTF-8。
- 書的分析產出不進 repo。`raw/`、`chapters/`、`batches/`、`staging/` 預設被 `.gitignore` 排除。

## 10. 測試與發布紀律

- `cargo test` 覆蓋匯入、s2tw_jieba 長度守衛、文件正規化、格式修復、條目組裝格式、簡體條目正規化、骨架超限報錯不截斷、非中文詞條偵測與原文專名放行、簡體引文正規化後逐字比對、統一寫入與組裝、驗證、派發、記憶包、冷卻喚醒、共用泛稱過濾、提及交叉檢查、退場自動同步 delta（含缺紀錄補入、章號對齊保留 note、死亡後再生）、append、摘要 plan（含尾段銜接與過小段合併）、assemble、check（含語句完整性、全名間隔號、簡稱不升級、U+FFFD gate、跨詞分界與引文邊界）、通用詞組還原（干擾與禁止義不准）與審核 prompt 內嵌安裝。
- `cargo clippy --all-targets -- -D warnings` 與 `cargo fmt --check` 全過才推送。
- 推送只加框架檔案，不帶入未追蹤書資料目錄。
- commit 身分使用 GitHub noreply 信箱，不用私人信箱。

## 11. 已知邊界與未決事項

- 80 張卡上限在超長篇後期會省略次要實體，靠喚醒與 `lookup` 補查，不保證全覆蓋。
- 語意漏記無法歸零。抽查實測模式：主線事實與立場可靠，次要人物去向與狀態變化是主要漏記來源。
- 連載書追加新章後，摘要 plan 需重跑擴充；僅先前不滿段的尾段會標記重寫，其餘已滿段舊摘要鎖定不自動失效。

- 文件組合路徑盤點：preprocess 匯入、L1 條目組裝與發布、recap、window、memory pack、packet、spotcheck、arcs 表格、L2 finish、L3 merge、summary assemble、彙總 report 全經程式組裝與統一寫入。子代理交的是結構化內容：L1 條目 JSON、摘要分段檔、arcs 表格列、L2 篇章、L3 topic 專題。L1 切片、rolling state 與 delta 的 MD 與 jsonl 全由程式模板組裝，格式源頭正確，不靠事後修復。
