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
  config.rs                   設定層，preset 數值表、CLI 覆寫合併、合法性檢查，零業務邏輯
  schema.rs                   serde 強型別契約（Manifest, Progress, EntityRecord, ForeshadowingRecord, QuoteRecord, SummaryPlan）
  text.rs                     編碼解碼（encoding_rs）、四分法字集閘門與標點正規化、CJK 計數、碰撞忽略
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
state/config.json             書級設定快照，preprocess 落盤的 ResolvedConfig，之後指令讀快照為準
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
staging/                      未發布候選檔，含 L1_batch_XXX.entries.json 條目、memory_pack.md、summary_plan.json、summary_flow.json 摘要流程狀態、summary_segments/ 分段檔、summary_material/ 素材包、summary_review_points.md 修訂點、summary_writer_response.md 寫手回應與 summary_review.md 審核憑證
```

契約原則：

- `progress.json` 是唯一進度依據。批次狀態只有 `pending` 與 `verified`（強型別 enum），已驗收不可回退。
- `index/*.jsonl` 是 append-only 事件紀錄。實體與伏筆的最新狀態取最後一筆，不修改歷史紀錄；所有讀寫皆透過 `serde_json` 強型別反序列化驗證。
- 實體與伏筆紀錄含時序欄位 `valid_from` 與 `valid_to`，皆為可選章號。publish 寫入 index 時，缺 `valid_from` 自動填該筆 `chapter`，`valid_to` 不填，因為下一筆紀錄尚未出現，留待查詢推導或回填腳本處理。判定時 `valid_from` 缺值退回 `chapter`，`valid_to` 缺值視為尚未結束。
- `staging/` 是候選區。未經驗證發布的內容不算產出，重跑可覆蓋。
- 章號一律指輸入順序的規範章號（`u32`，1-based）。來源重號、缺號、宣傳章造成的偏移記錄在 `source_report.json`，不自行補寫缺失內容。
- 狀態與索引寫入一律採**原子寫入（write temp + rename）**，避免中斷造成 JSON 損毀。
- **統一文件寫入**：所有產出文件經 `schema::write_document` 或交易發布 `schema::publish` 寫入，依路徑自動正規化。Markdown 跑四分法閘門加全半形標點與引號統一，引號內文照抄原文不轉字形。JSON 與 JSONL 只過閘門字串值，保留帶座標的引文文字及來源清單。閱讀本原編碼，章節與批次寫檔不轉換。`raw/` 原始檔與 `progress.json` 永遠不正規化。子代理只管內容，格式與字形由程式保證。

## 3.3 密度檔位與參數分離

參數唯一真相來源是 `src/config.rs`。處理模組只收不可變子設定（`L1BudgetConfig`、`StateConfig`、`SummaryBudgetConfig`、`CheckThresholds`、`BatchConfig`），管線內不留寫死的壓縮比、字數上限與門檻常數。演算法內部常數（編輯距離、相似度算法、讀取分段）留在模組內。繁簡詞組修補與專名變體等靜態語料規則在 `src/text.rs`，不與 preset 混檔。派發 brief 的骨架上限、引文則數、state 上限與 preset 名由 config 注入，與 verify 實際檢查同源。preset 跟著書走：`preprocess` 把合併 CLI 覆寫後的 `ResolvedConfig` 落盤為書級快照 `state/config.json`，之後所有指令（verify、entries、stages brief、orchestrate、summary plan/check/assemble 等）讀快照為準，不依賴每條指令帶 `--preset`。CLI 未給 preset 與覆寫時用快照不降檔，明確給了與快照不同的 preset 或覆寫直接報錯，訊息逐欄列快照值與 CLI 值，明確給同檔 preset 或同值覆寫放行。換檔位唯一入口是 `preprocess --force` 重匯入（僅無已驗收批次時），未明確給 preset 時沿用既有快照整份。`--append` 沿用既有快照，舊書無快照時以本次 CLI 設定補落盤。無快照的舊書目錄相容：退回本次 CLI 設定（未給 preset 時 default）並印提示，不破壞已跑完的書。`recover` 不因設定不符被擋。`summary plan` 另把當時生效設定快照寫入 `summary_plan.json` 的 `config` 欄位，check 與 assemble 以 plan 快照為準（鎖 plan 當時參數），plan 無快照欄位時退回書級快照，兩者皆無才退回本次 CLI 設定。覆寫參數（`--hanzi-per-segment`、`--words-per-segment`、`--material-ratio`、`--tolerance`、`--skeleton-divisor`）為全域參數，在 preprocess 時給定並進快照。

三檔以成品壓縮比為綱，素材必大於成品，不走膨脹。乾淨轉換率 0.80–0.95，引文與骨架比值約 0.42，成品約骨架 × 1.42 × 0.85，骨架除數 = 成品壓縮比 × 1.207。`material_ratio` 1.2 只作防灌水上限，不參與公式推導。骨架上限依批次字數比例浮動，公式值加 15% 容差帶，只在極短尾批設 100 字防呆底線，不用固定常數夾層。啟動前驗證字數門檻順序災難下限小於軟下限小於目標小於軟上限，且災難上限倍率大於軟上限對應水準（軟上限倍率乘素材封頂倍率），推導素材不低於目標成品，不合格直接報錯。舊書級快照與舊 plan 快照缺雙層上限欄位時以 config 預設值補齊相容讀取，不要求手改。不設 40:1 preset，需要時以個別參數 CLI 覆寫，仍受素材大於成品檢查。

| 檔位 | 成品壓縮比 | 骨架除數 | 引文/批 | state 目標/硬限 | 每 20,000 原文漢字成品 | 適用情境 |
|---|---|---|---|---|---|---|
| compact | 150:1 | ÷181 | 3–5 | 7 KiB / 8 KiB | 約 133 字 | 超長注水網文、純事件索引與快查 |
| default | 90:1 | ÷109 | 3–8 | 7 KiB / 8 KiB | 約 222 字 | 絕大多數長篇小說標準劇情回顧 |
| detailed | 60:1 | ÷72 | 5–12 | 12 KiB / 16 KiB | 約 333 字 | 高密度輕小說、懸疑推理、短中篇精讀 |

## 4. `preprocess` 匯入

命令：`novel-reader preprocess [--input <PATH> | <PATH>] [--encoding gb18030] [--exclude-title <REGEX>] [--story-limit <N>] [--force | --append]`。來源檔同時支援位置參數與 `--input` 兩種寫法，兩者都給時以 `--input` 為準。

行為：

- 以 `encoding_rs` 解碼來源 TXT（預設支援 UTF-8 / GB18030 自動或指定解碼）。
- 切章保留原書編碼產生閱讀本，不預轉。偵測原書文字系統，純簡體字與純繁體字計數多數決，記錄 `state/manifest.json` 的 `script` 欄位（traditional 或 simplified），後續指令讀取。座標以 Unicode scalar 計，`raw/` 與閱讀本 1:1 對齊。舊書目錄無 `script` 時相容退回閘門轉換加 t2s 相容比對並印提示，不破壞已跑完的書。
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
- 原文引證依 preset 則數（compact 3–5、default 3–8、detailed 5–12），逐字摘錄、章內唯一，格式含章號、說話者、語境與用途，verify 檢查讀書級快照的引文上下限
- 疑點欄，來源筆誤、截斷、未確認推論如實記錄，不自行補寫

骨架歸因紀律要求每句只寫一個事件並標章號範圍。關鍵轉折保留有據的起因、手段與結果，含觸發行動的口令、驗證動作與所得結論。真正脫離主線的序章、倒敘或平行視角須在骨架或孤立片段標明，順敘中的戰前商議不標跳敘。禁止跨事件合併主語，禁止把不同對象的行動壓成一句。章節級覆蓋門檻在條目驗證源頭執行，本批每個正文章節至少對應一條骨架事件，或一筆 `unlinked_fragments` 孤立片段紀錄，孤立序章、間章、換視角斷章不得靜默蒸發。`unlinked_fragments` 每筆含 chapter 與一到兩句事件描述 text，空殼佔位、重複章號、章號越界直接報錯，組裝進切片孤立片段節，摘要素材包組裝器讀入該節並加上「〔孤立片段〕」供審核辨識，標記不計字。只做章節級覆蓋，不掃場景分隔符。素材缺口的修復路徑是 L1 定點修復補抽進切片，原文不直進摘要素材包，L1 是單一事實來源。

條目契約：`staging/L1_batch_XXX.entries.json` 欄位為 batch、title、skeleton、breakpoint、motif、mirror、callback、quotes（text、chapter、speaker、context、purpose）、unlinked_fragments（chapter、text，可省略）、exits（id、name、chapter、kind、permanent、leave_stage）、doubts、state（meta、recap、motifs、active、threads）、delta（既有紀錄結構陣列）。未知欄位與缺欄位直接報錯。組裝前先過四分法閘門正規化並回寫條目，一對一簡體與異體字在此收斂，一對多簡體字標位置報錯退回。源頭驗證一次列齊全部問題：骨架上限與批次原文漢字數連動，上限為批次漢字數除以 preset 骨架除數再加 15% 容差帶，極短尾批底線 100 漢字，派發 brief 寫明本批上限與引文則數，無須填滿。其他敘述欄位除數為骨架除數的 1.25 倍，同樣比例浮動。title 上限 40 字、state 每項與 delta note 上限 40 字，超限報錯給具體指示，程式不截斷內容。分析文字混入非中文詞條報錯，例外只有證據標籤與模板詞、全大寫縮寫、本批原文實際出現的專名，框架不硬編碼題材詞彙。引文原句不做詞條檢查，照抄原文用詞，繁體書逐字比對，簡體書 t2s 比較鍵比對。context、exits.kind、threads.status 為枚舉，值錯誤報錯。`novel-reader entries <N>` 可單獨組裝，`verify` 一律先組裝條目再驗證。組裝與 verify 時 exits 死亡與永久退場自動同步 delta，見 5.5。

### 5.3 記憶分層

三層記憶，真相來源只有一層：

- 永久索引 `index/`：實體與伏筆的 append-only 事件紀錄，是 Single Source of Truth。
- 派發記憶包 `staging/memory_pack.md`：派發時由程式從 index 自動組裝，標題帶批號。實體卡與伏筆卡各上限 80 張，每卡一行，含 ID、名稱、別名、類別、狀態、首見章、最新章與備註。子代理發現批號不一致或檔案不存在時，先重跑派發重新組裝。
- `state/rolling_state.md`：只留局勢總覽、未解線索與本批關鍵變化，目標與硬限依 preset（compact 與 default 7 KiB / 8 KiB，detailed 12 KiB / 16 KiB），錯誤訊息印實際上限。人物狀態細節靠 index 與記憶包，不在 state 重複維護。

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
- 警告層 `WARNING`：提及警告、同名新實體警告與去向決定離開舞台缺狀態更新警告由驗證者判斷，確認後以 `--ack` 發布。L1 密度低標另跳 `WARNING density:skeleton` 與 `WARNING density:entities`，骨架事件低於 1.0/萬字或本批實體紀錄低於 1.2/萬字時提示核對漏記，密度以批次原文漢字為分母，骨架事件以骨架句數計，實體紀錄以同步後 delta 的 entity 筆數計。正常批次量測下限約事件 1.24/萬字、實體 1.43/萬字，低標留緩衝。密度警告不進 `--ack` 確認集合，不擋發布。死亡與永久退場的 delta 聯動由程式自動同步，不產出漏更新警告。決裂、話別、託付必須補記才可確認。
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

- 依原文漢字量決定段界，逐段依可用素材量限制篇幅，段間不借用餘額。
- `raw_target_words` 為每段原文漢字數乘上 `words_per_segment / hanzi_per_segment`，四捨六入、五取偶，至少 1。計畫和素材包從同一批已驗收切片取完整落在段內的 FACT、引文本身、退場去向及孤立片段，合計漢字數為 `material_hanzi`。不計提示文字、欄位標籤、引證附註、缺口警告與實體卡。缺少有效段內資料或漢字數為零時，plan 報錯且不覆蓋舊計畫。
- `target_words = min(raw_target_words, max(1, floor(material_hanzi × material_ratio)))`。倍率預設 1.2，允許 0.9 到 1.2，屬篇幅估算參數。字數門檻四段對稱，倍率在 `src/config.rs` 的 `SummaryBudgetConfig` 可調，軟下限與軟上限各以有效目標乘倍率後取最近整數，正好一半時取偶數，災難上限以實際素材乘倍率取下限。事件因果完整與現代漢語自然通順優先於貼近建議字數，不為省字省略並列人名連接詞（與、、）、主語或必要謂語，單段事件過密允許超出軟上限把句子寫順，遠超篇幅時優先略去無關主線推進的瑣碎明細，絕不靠刪文法字元硬塞。全書 `total_target_words` 為各段有效目標之和。修補 L1 後若素材字數改變，舊預算會被拒用，需重跑 plan 和 material。舊 plan 無 `hard_max_words` 時 `max_words` 視為舊硬上限不沿用，軟上限以目標乘 config 倍率推導、災難上限以 plan `material_hanzi` 乘 config 倍率推導，相容讀取不破壞舊書。

| 門檻 | 錨點與倍率 | 處置 |
|---|---|---|
| 災難下限 | 有效目標 30% 與 50 漢字取較嚴者，不超過軟下限 | 低於 Hard Fail |
| 軟下限 | 有效目標 65%（`min_words`） | 低於 Warning，不擋交付 |
| 軟上限 | 有效目標 1.15 倍（`max_words`，config `soft_ceiling_ratio`） | 超過 Warning，不擋交付 |
| 災難上限 | 段內實際素材 `material_hanzi` 1.45 倍取下限（`hard_max_words`，config `hard_ceiling_material_ratio`） | 超過 Hard Fail |
- `novel-reader summary plan`：密度讀書級快照，preset 與覆寫在 preprocess 時定案落盤，plan 不再接受覆寫參數，明確給了與快照不同的全域覆寫會在啟動時報錯。每段原文預算 20000 漢字，每段成品字數由 preset 壓縮比推導，素材倍率上限 1.2，軟上限容差預設 0.15（`--tolerance` 覆寫軟上限倍率）。只涵蓋從第一批起連續驗收的正文章節，依原文漢字數切段，累積正文章節，下一章會超預算且本段已達半預算就切，本段未達半預算時併入下一章避免短章自成一段，章節邊界對齊不切章中間，單章超預算自成一段。本段原文漢字低於預算一成時不切段，下一章即使超過預算也併入本段，短序章不被孤立成段。尾段低於預算一成時併入前段。合併段按合併後原文與素材量重新估算。產出 `staging/summary_plan.json`，每段含段號、章號起訖、正文章數、原文漢字數、素材漢字數、原估字數、有效目標字數、軟下限、軟上限、災難上限與涵蓋批次。`min_words` 為軟下限，`max_words` 為軟上限，兩端超過都只警告不擋交付，慢節奏段落不逼複讀灌水，事件過密段落不逼砍文法黏著劑。寫作與素材包標頭給軟下限到軟上限的參考區間作密度錨點並列災難上限，目標僅供參考。事件覆蓋與句子通順優先於字數，素材事件未寫完不得因已達軟下限、目標或軟上限早停，事件寫完停筆，不為貼近區間或目標補評論句。重跑 plan 產生新分段，既有 `accepted/summary.md` 不動，需依新 plan 重寫分段再組裝。
- 連載追加銜接規則：`--append` 追加新章並重跑 `summary plan` 時，**僅將先前未滿漢字預算的舊尾段標記為需重寫（併入新段）**，其餘已滿段的舊摘要段落鎖定不動。
- 生成：專用摘要子代理依 prompts/summary.md skill 規格執行。`novel-reader summary material` 依既有模板安裝規則更新提示，保留自訂檔並另存上游版，再產出 `staging/summary_material/segment_NNN.md` 分段素材包，每段只含該段章號範圍的骨架 FACT、關鍵引證、退場去向與該時點有效且與素材相關的實體，母題、鏡像、回扣與疑點不進素材包，批次切片涵蓋後續章節時範圍外句子逐句排除，每筆事實須獨立標章且完整落在段內，禁止沿用上一句章號。空素材段會阻擋組裝與驗證。實體取紀錄章號與生效章號均不晚於段末的最新紀錄，並檢查有效期限。寫手與審核者只讀該段素材包，不直接讀切片、recap 與 index 全量，不讀原文，避免後文揭露倒灌與推論搬運。素材包附實體分類與名稱、別名各自的索引首見章號。人物按事件當章已揭露的稱呼敘述，真名揭露時才可使用，後文用簡稱，每段獨立寫作不重置首見，段間不重複介紹，簡稱不升級全名洗版。每段寫入 `staging/summary_segments/segment_NNN.md`，staging 分段檔是驗證態，每句以句末章號引註結尾，格式如事件（Ch. 12）。`novel-reader summary assemble` 依 plan 組裝為交付態 `accepted/summary.md`，句末引註全數剝除，引註對映另存 `accepted/summary.citations.json`，含段號、句序、章號與剝離後句文，staging 分段檔保留帶引註版供審核，中文章題 `## 第 1–3 章` 或 `## 第 1 章`（讀取時也相容舊版 `## Ch. 起-訖`）、段間空行、長段落句界分行、字形與專名統一由程式保證，不靠子代理手拼。禁止段內複述與分析筆記拼接，禁止段尾評論腔結語，純劇情摘要。禁止解釋回音句，事件句後不另起這意味著、這句話說明、這場交易中、換句話說等註解句重述事實，因果融進事件句，連續過碎短句合併為一句。字數以軟下限到軟上限為錨點，超過軟上限只警告，素材事件寫完停筆，目標僅供參考，不為省字省略連接詞、主語或必要謂語。跨段去重，只寫該段章號範圍事件，分輪生成須讀上一輪尾段避開重演。段內嚴格時間順序，禁止段尾倒敘補丁、相鄰句複讀與相鄰句墊話，前句講完事實下句不准換說法重複結論。相鄰兩句另套較嚴格組合門檻警告，bigram Dice 0.18 以上且共享 bigram 至少五個，只警告不判不合格，逐組確認。同段非相鄰句另做去重，句距至少兩句，引註先剝除，Dice 0.18 以上、共享 bigram 至少五個、較短句涵蓋率 0.25 以上三者同時成立跳警告，同一後句只報 Dice 最高一組。單組 Dice 0.28 以上且涵蓋率 0.35 以上判不合格，同段累積三組以上警告判不合格，整段重排刪複述。同句分句頭尾回音另做分句層級警告，事件講完寧短勿靠重述補字數。墊話與回音字面重疊低時程式不能保證抓全，靠子代理逐句自查。只有角色追問、刻意懸置等有據的劇情懸念才寫未明。缺載的瑣事省略，缺關鍵轉折回報定點查證，禁止列「內容未明」「緣由未明」或改以同義詞羅列。覆寫主語或判定實體類型前引用當段證據，不把能力術式名預設為人名。目的因果引證，摘要出現為了、藉此、因為、由於、因此、導致等目的或因果推論，素材包必須有明寫目的、動機或因果的依據，素材只寫動作沒寫目的只准寫動作，禁止補合理化動機，禁止把先後寫成因果。實體卡回填禁令，前文已建立的靜態人物設定、頭銜、身分與能力除非與本段事件直接構成因果，禁止重複抄錄實體卡或前情提要，禁止為補足字數回填，修訂刪去墊話後允許段落自然變短。倒敘、插敘序章與平行斷章禁止用隨後、接著等順時序詞硬接主線，改時間中性標記並明示回主線，標記體例全篇統一，序章、間章、跳敘、平行斷章用同一種明確標記，禁止混用另一場景中等模糊場景詞。序數與累計次數以當章原文明寫為準，原文未明講改相對描述，禁止自行累計推算，禁止把卷章編號混進劇情次數。專名以 index canonical 與切片寫法為準，同一實體只用一種寫法，音譯專名裡形統一為里形。
- 調度狀態機與閉環：摘要尾段由 `orchestrate` 狀態機調度，不靠協調者記憶流程。步驟依序 plan、material、draft、review_points、writer_response、recheck、credential、assemble、check、done，狀態落盤 `staging/summary_flow.json`，每步完成以檔案證據判定，缺前置產物不跳步，憑證未落盤 assemble 照舊被擋。狀態檔記錄目前步驟開始時間與每步 history（開始、完成時間與產物 digest，Unix 秒），下一步開始時間取前置產物落盤時刻，調度者漏接回報期間的停留可被量測。舊版狀態檔缺時間欄位時以產物 mtime 推斷相容。`orchestrate drive` 連續執行所有程式步驟（plan、material、assemble、check），驗證產物、推進狀態，直到需要派子代理的步驟（draft、review_points、writer_response、recheck、credential）才停下，輸出 JSON 含 `executed` 已執行步驟與 `next` 下一動作（executor、讀寫檔、brief）。程式步驟失敗時 drive 停下輸出 blocked 與錯誤，check 不合格輸出派寫手修訂動作，錯誤明細印在 JSON 之前。調度協議寫死：調度者每收到子代理回報就跑 `orchestrate drive`，next 為派工就照 brief 派、為完成或後續階段就照該動作處理，不手動判斷流程、不手跑 assemble 或 check、不自行跳步或補流程。`orchestrate status` 輸出機械可判定的 JSON：phase、step、action、executor、next_kind（dispatch、program、none）、step_started_at、dwell_seconds、stall_threshold_seconds、stalled、wake、history。停滯門檻寫死框架，程式步驟 300 秒（drive 內即時執行，逾時表示未跑 drive），派工步驟與 L1 階段 1800 秒（逾時表示子代理未派、已死或異常緩慢）。外部看門狗職責：定時查 `orchestrate status`，wake 為真時叫醒調度者續跑 drive，派工步驟先確認子代理是否仍在跑，未派或已死才重新派工。框架只提供 status 與 drive，看門狗由調度環境實作，判定只看 JSON 欄位不讀散文。派工拆批：writer_response 待修段數超過 10 段或 recheck 複核超過 20 段時，drive 自動切小批次子任務，brief 含批次編號、總批數與本批段號，每批處置落盤批次檔（staging/summary_writer_response_batch_NN.md 或 summary_recheck_batch_NN.md）即推進狀態與時間戳，全部批次完成才進下一步，批次未齊時彙總回應或憑證不算完成不跳步。狀態檔 batches 記錄每步總批數、已完成批次與最後更新時間，中斷後由批次檔與狀態檔續跑，已完成批次不重派。未超門檻維持單次派工。協調者重啟或換人後狀態由磁碟重建，舊書目錄無狀態檔時由既有產物推斷，無 plan 但已有交付摘要視為舊版完成。plan 指紋變更重置流程，舊輪產物須新於新 plan 才算完成，連載追加已完成輪次的鎖定分段可沿用但辯論重跑。check 通過記錄交付摘要雜湊，摘要被改動自動退回 check。L1 全驗收後 orchestrate 先走摘要，done 才進 L1.5。
- 審核辯論：摘要分段初稿完成後，必須由另一名獨立審核子代理依 prompts/summary_review.md 審核，寫手與審核者不得為同一名子代理。審核者不直接改分段檔，只輸出結構化修訂點，每點含段號與章號、類型、證據、事件節點與要求，類型限勘誤、補漏、歸屬、時序、重複、計數、L1 衝突。審核清單含事實因果、重要遺漏、動作與能力歸屬、時序、重複墊話與同句分句回音、解釋回音與過碎短句、電報腔與連接詞主語謂語省略、同段狀態互斥、實體詞性與代詞一致、引證強制、目的因果引證、實體卡回填、非線性敘事連接詞與標記體例一致性、跳敘標記分寸、計數與專名完整性。解釋回音句列重複修訂點要求刪除，過碎短句要求合併，不因字數低於目標保留。同段狀態互斥逐角色核，同一角色同段兩套互斥處置、脫困或生死結果列勘誤，素材確有轉折者須寫明轉折事件與先後。實體詞性一致，未定義為地點的名詞禁套在 X 開會、前往 X 等場所介詞，已交代性別角色代詞不漂移，性別未明不擅自定代詞。跳敘標記不過度，連續主線進度不標跳敘，該標的序章跳敘不漏標，過度標記與漏標都列時序修訂點。實體卡回填逐段核，靜態設定重述與前情複述列重複修訂點要求刪掉並允許自然變短，不要求補字。目的因果句逐項核對素材依據，無依據的合理化動機列勘誤要求刪目的因果只留動作。修訂點證據必須引用素材包骨架句、引證編號或實體備註，未明與主語覆寫無證據不成立。歸屬核對特別檢查借用他人能力或資源、經中介轉手、由他人代行是否被誤壓成焦點人物自己施展、擁有或完成。寫手逐點以當段素材包證據接受或反駁，辯論到共識，分歧由調度者依證據裁決。整合修訂採整段重排，禁止段內插補、逗號中段插句、句號後補無主語殘句與段尾硬塞補丁，禁止死亡、退場、結案等終結事件後倒帶補述前置背景，審核者逐句比對修訂段與原段，只改修訂點句子者退回整段重寫。修訂定案落憑證後跑 assemble 與 check --fix，確定性 check 是最後一道 gate，去重 check 排在最後一道，警告逐組記錄處置，辯論共識不能取代 check。審核定案後須落檔憑證 `staging/summary_review.md`，格式固定為標題「# 摘要獨立審核憑證」、審核者獨立聲明行「- 審核者：獨立審核子代理（非寫手）」、定案狀態標記行「- 定案狀態：定案」、「## 獨立審核意見」段落逐點記錄修訂點與處置或明寫無修訂點、「## L1 衝突」逐筆記錄段號與章號、雙方來源與原句、正文取捨及待查項目，無則寫無。正文只保留能確認的事件，禁止強選主語、推定身分或虛構先後。影響主線且無法安全敘述時先回報調度者查證再定案。「## 定案說明」段落記錄辯論共識或調度者裁決與 check 結果。`summary assemble` 與 `summary check --fix` 產交付版前檢查憑證，缺檔、缺審核者獨立聲明、意見段落空缺或缺定案標記一律報錯不產交付版，既有交付版不動，純 `summary check` 驗證不擋。錯誤訊息含憑證格式與舊目錄補憑證方式，舊目錄不需重跑 L1 與摘要，由非寫手的獨立審核子代理依現行分段檔與素材包複核落檔後重跑 assemble，無審核紀錄可憑時重新派審核，不得由寫手自填放行。初稿分段完成後先交審核辯論定案落憑證，再 assemble 產交付版，不再先組裝初稿交付版。
- `novel-reader summary check [--fix]`：先驗引註，帶引註的驗證態每句須以句末引註結尾且章號落在本段範圍，缺引註、引註不在句末或章號越界不合格。完全無引註的交付態跳過引註檢查。剝除合法句末引註後，正文出現「素材」「骨架」「實體備註」「實體卡」「L1 切片」「〔遮蔽〕」「〔孤立片段〕」或裸露章號 `Ch. N`，一律不合格。組裝與修復同樣檢查。診斷由獨立審核者記錄，程式不自動改寫審核憑證。相似度檢查在內部剝除引註後進行，引註的 Ch 與章號數字不進 bigram 計算。逐段計漢字數（只計 CJK Unified Ideographs 區段），與 plan 對照段數、章號範圍與容差。字數四段對稱門檻見上表。低於軟下限或超過軟上限印警告列段號、實際字數與對應門檻，不擋交付，assemble 照常產交付版。低於災難下限或超過災難上限不合格，災難下限防標題式偷懶與輸出截斷，災難上限擋膨脹灌水，壓縮指示為略去瑣碎明細整段重排，不靠刪文法字元硬塞。check 與 assemble 依 plan 快照取值，plan 無快照退回書級快照，兩者皆無退回本次 CLI 設定，舊快照缺新欄位補預設值。品質檢查含段內與相鄰跨段重複偵測，子句去標點至少 12 字且字元 bigram Dice 相似度 0.55 以上警告、0.75 以上不合格，給段號章號與兩處子句。相鄰兩句墊話另以 Dice 0.18 以上且共享 bigram 至少五個警告，只警告不判不合格。同段非相鄰句去重句距至少兩句，Dice 0.18 以上、共享 bigram 至少五個、較短句涵蓋率 0.25 以上警告，同一後句只報最高分一組，單組 Dice 0.28 以上且涵蓋率 0.35 以上不合格，同段累積三組以上警告不合格。同句分句回音檢查下鑽到句號內逗號分句，只比相隔至少一個分句的分句，分句去標點至少 6 字、共享 bigram 至少三個、Dice 0.25 以上且較短分句涵蓋三成以上警告，同一後分句只報最高分一組。專名變體檢查以 index 最新紀錄名稱與別名分組，長度接近且編輯距離小的相近寫法視為同一譯名變體，摘要出現非選定寫法不合格，選定寫法以當段素材出現次數最高者為準，描述性別名與全名簡稱不統一。歷時稱號防誤併：aliases 混有歷時稱號與組織舊名，改名前後都正確，變體在段內素材與 index 歷史紀錄出現次數達選定寫法三成以上且不超過選定寫法三倍時視為獨立稱號不統一，選定寫法在證據中缺席而變體有出現時同樣保護，少數異體低於三成照舊收斂，變體壓倒性高頻超過三倍屬暱稱通稱仍收斂到 canonical 正式名。index 專名與馬甲中的裡視為音譯異體，生成里形變體並選定里形，一般詞彙的裡面、心裡不受影響，二字簡稱只在之字結構或句讀前替換。術語異體如回與迴混用，以當段素材多數寫法為準統一，變體在切片至少五次且為原寫法兩倍以上才成立，不硬編碼術語。轉換殘留檢查會比對官方轉換及專名統一後的文字。語句完整性檢查要求每段落以句號、問號、驚嘆號或省略號結束，允許其後接右引號或右括號，斷在逗號、頓號、冒號或分號不合格。U+FFFD 替換字元 gate，全文任一處出現即不合格並以非零 exit code 報錯，逐段給位置，段外內容出現也擋，組裝與修復不寫入含替換字元的摘要。引號或括號未配對、分隔標點間缺字判不合格。前後句有共同用語而中句完全沒有共同雙字詞時提醒審查。主語省略和轉折合理性由審核者對照情境確認。各段專名統一僅使用段末有效實體和段內素材。名稱及別名分別計算首次可見時間，驗證稿按每句引註末章，交付稿按段末，提前出現且截至當時的素材未提名時警告。實體前綴子串對齊，全名三字以上且前二字含裡時生成簡稱變體，簡稱與全名同段出現時放寬後接字元統一里形，方位詞與理由裡等一般詞彙不誤改，全名內部子串不另計簡稱。index alias 中的簡稱與全名是不同稱呼層級，專名統一只統一異體寫法，簡稱保持簡稱、全名保持全名，簡稱是全名前綴或後綴短寫法時不與全名分同組也不被升級，簡稱出現不算專名不統一。有效名稱與別名中的音譯全名以 `·` 為間隔號，修復全漏、單處漏寫或使用 `・`、`‧` 的變體，歐美音譯全名漏中點補回，簡稱不擴寫。日式漢字姓名不加歐美中點，canonical 無中點者摘要插入中點統一移除，canonical 帶中點但同二字姓氏另有無中點人物名且中點後一至三字者統一為無中點，歐美音譯全名無此證據仍補中點。`--fix` 先正規化字形標點、修正轉換誤判、統一專名、長段落分行並核對段號與章界後重建標題。章界錯置或首段前有未歸屬內容時拒絕修復。組裝和修復均在記憶體內驗證成功才寫入，assemble 同樣統一專名與分行。順序先正規化再專名統一，統一後直接寫入不重跑閘門，避免音譯里形被轉回裡形。不合格以非零 exit code 報錯，生成迴圈靠它刪重複、壓縮或補細節到合格。
- 字形處理採四分法字集閘門，不跑 s2tw 全文轉換。字集由 `scripts/gen_char_tables.py` 自 OpenCC 官方字典推導並產出 `src/text/tables.rs` 進版控，執行期不需 Node 與字典檔，推導零人工維護詞表。取捨：建置期推導產物進版控，換字典版本重跑腳本即可，執行期零相依。STCharacters 值集合為合法繁體字形集合。鍵不在值集合且值唯一為純簡體一對一字 3734 字，自動轉換。TWVariants 單值為純異體字 38 字，自動統一台灣正體。簡轉繁與異體統一迭代到固定點，閘門保證冪等，秘與群不被映為祕與羣再判殘留。鍵不在值集合且值多個為純簡體一對多字 73 字，嚴禁盲轉，entries 驗證與 summary check 標位置報錯退回依語意修正，紫发不被洗成紫發。鍵同時在值集合為繁簡共用重疊字 205 字，本身是合法繁體，禁止單字轉換，東征、獲准、准許、亞爾伯里奇、庫里什、索布列娃、岩王帝君過閘門原樣保留。只保留極小繁體語境絕對非法詞組整詞修復，之后、里面、干燥與舊過轉產物幹擾、剋制、執唸，不觸碰單字退回。舊詞組補丁表移除：顏色加髮、鐵煉轉鐵鍊、短版轉短板、不準語境還原皆屬語意選字，歸 LLM 與審核，程式不猜。引號內文照抄原文不轉字形。引文比對分流：繁體書逐字嚴格比對，簡體書雙邊 t2s 比較鍵比對，TSCharacters 多對一映回簡體只在記憶體，不污染存檔，引文繁體書寫可過，改詞漏字換句照樣攔截，鬆的只有同簡多繁選字。L1 讀原文以語意輸出原生台灣繁體，引文照抄原文用詞。摘要禁止繼承骨架電報句法，缺並列連接詞、主語或謂語的電報句審核退回整段重排，L1 骨架維持精煉。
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
- `novel-reader orchestrate [drive|status]`：內建調度狀態機，依 progress、staging、window、arcs、L2、L3 狀態輸出下一個動作、executor（subagent 或 program）、參數、讀寫檔、命令與子代理 brief（JSON 或 Markdown）。涵蓋 L1 read、verify、repair、摘要尾段 plan 到 check、L1.5、L2、L3、done、blocked。無子命令只輸出下一步。`drive` 連續執行摘要程式步驟直到需要派工才停下輸出派工 brief，調度者每收到子代理回報就跑 drive，不手跑程式步驟。`status` 輸出目前步驟、停留秒數與停滯判定 JSON，外部看門狗定時查，wake 為真叫醒調度者續跑 drive，停滯門檻程式步驟 300 秒、派工步驟 1800 秒。協調者只派工，流程以 orchestrate 輸出為準。外部 runner 只需迴圈呼叫 drive 並派工。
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

- `cargo test` 覆蓋書級設定快照（preprocess 落盤、後續指令不帶 preset 讀快照不降檔、preset 或覆寫不符報錯列快照與 CLI 值、舊目錄無快照相容、detailed 12 則引文通過 verify、state 錯誤訊息印實際上限）、匯入、四分法閘門（重疊字原樣、一對多攔截、一對一與異體自動轉、t2s 鍵、編碼偵測）、文件正規化、格式修復、條目組裝格式、簡體條目正規化、骨架超限報錯不截斷、非中文詞條偵測與原文專名放行、繁體書引文逐字比對與簡體書 t2s 比對、舊目錄無編碼記錄相容、統一寫入與組裝、驗證、派發、記憶包、冷卻喚醒、共用泛稱過濾、提及交叉檢查、退場自動同步 delta（含缺紀錄補入、章號對齊保留 note、死亡後再生）、append、摘要 plan（含逐段素材封頂、四段門檻、軟上限警告不擋交付、災難上限硬擋、舊 plan 與舊快照相容、config 門檻順序合法性、修補後重估、尾段銜接與過小段合併）、assemble（含審核憑證 gate 與舊目錄補憑證錯誤訊息）、摘要調度狀態機（各狀態 next 輸出與 executor、由磁碟重建、缺產物不跳步、舊目錄推斷、drive 連續推進程式步驟與派工停下、status 停滯機械判定與 history 起訖 digest、舊版狀態檔相容、writer_response 超門檻拆批推進與批次未齊不跳步）、check（含管線後設詞與七組診斷回測、語句完整性、全名間隔號、簡稱不升級、歷時稱號頻率門檻防誤併與少數異體仍收斂、U+FFFD gate、跨詞分界、引文邊界、同段非相鄰句去重分級）、L1 密度低標警告、非法詞組修復（之后、里面、干燥、幹擾、剋制、執唸）與審核 prompt 內嵌安裝。
- `cargo clippy --all-targets -- -D warnings` 與 `cargo fmt --check` 全過才推送。
- 推送只加框架檔案，不帶入未追蹤書資料目錄。
- commit 身分使用 GitHub noreply 信箱，不用私人信箱。

## 11. 已知邊界與未決事項

- 80 張卡上限在超長篇後期會省略次要實體，靠喚醒與 `lookup` 補查，不保證全覆蓋。
- 語意漏記無法歸零。抽查實測模式：主線事實與立場可靠，次要人物去向與狀態變化是主要漏記來源。
- 連載書追加新章後，摘要 plan 需重跑擴充；僅先前不滿段的尾段會標記重寫，其餘已滿段舊摘要鎖定不自動失效。

- 文件組合路徑盤點：preprocess 匯入、L1 條目組裝與發布、recap、window、memory pack、packet、spotcheck、arcs 表格、L2 finish、L3 merge、summary assemble、彙總 report 全經程式組裝與統一寫入。子代理交的是結構化內容：L1 條目 JSON、摘要分段檔、arcs 表格列、L2 篇章、L3 topic 專題。L1 切片、rolling state 與 delta 的 MD 與 jsonl 全由程式模板組裝，格式源頭正確，不靠事後修復。
