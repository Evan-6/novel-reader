# Long Novel Analyzer

一套可追溯、可續讀的長篇中文小說分析流程。把長篇文本切成批次，先做章節級摘要與索引，再做篇章結構、主題批評與界內問答。所有引文都回到來源檔驗證座標與文字。

本 repo 只含工具、提示模板、測試與環境設定，**不含任何小說正文、章節檔或分析成果**。

## 流程

- **L1**：逐批閱讀，產出表層劇情骨架、母題變化、人物鏡像、原文引證、實體與伏筆索引。
- **L1.5**：只依 L1 切片與斷點訊號分篇，區分 `final` 與 `provisional`。
- **L2**：逐篇分析局勢、主題、人物對照、母題演化與精選引文。
- **L2.5 / L3**：用已驗收篇章與界內索引做跨篇專題與問答。有閱讀上限時，只使用界內資料。
- **分段劇情摘要**：依已驗收 L1 切片生成密度固定的劇情摘要，預設每 10 章正文 500 字，字數可控且逐段驗證。

## 特色

- 章號一律指輸入順序，切章異常會記錄。
- 原文引證以解碼後 Unicode 字元座標定位，發布前驗證文字、結構與邊界。
- 使用 OpenCC `s2tw` 產生繁體閱讀本。轉換長度變動時停止，避免座標錯位。所有產出文件經統一寫入自動正規化，簡體與異體字轉台灣正體，全半形標點與引號統一，子代理只管內容。
- `progress.json` 是唯一進度依據。批次可重抽、可恢復、不可並行發布。
- 分析狀態與索引分離：短期狀態滾動更新，永久索引按事件章號追加。
- 預設只讀指定範圍，避免用後文別名或命運回填前文。

## 安裝

需要 Rust stable（Edition 2024）。單一執行檔，零外部執行期依賴，OpenCC 字典內嵌。

```powershell
cargo build --release
```

產出 `target/release/novel-reader`（Windows 為 `novel-reader.exe`）。書目錄以 `--book <DIR>` 指定，或在書目錄內執行。

## 使用

把自有來源檔放入 `raw/`（此目錄預設不進版控），例如：

```powershell
novel-reader preprocess raw/book.txt --encoding gb18030 --limit 300
# 來源檔也可寫 --input raw/book.txt，兩者都給時以 --input 為準
novel-reader stages status
novel-reader stages next
```

來源混有宣傳章等非正文章節時，以 `--exclude-title '宣傳章名正則'` 標記非正文，再以 `--story-limit 100` 以正文章數計上限，非正文不計入。`novel-reader stages next` 印出下一批 L1 的派發參數與可直接使用的派發 brief，brief 的 batch 分段 offset 依實際行數動態生成。匯入後想改範圍重匯入且尚無已驗收批次時，加 `--force` 清除舊匯入產物重新產生。有已驗收批次時 `--force` 會拒絕。連載來源更新變長時，直接餵入更新後的完整原文檔，用相同編碼與 `--exclude-title` 參數加 `--append` 增量追加，驗證前段一致後跳過舊章，只切新增章節並延伸 manifest 與 progress，新批次接在既有批次之後且為 pending。已 verified 的尾批即使不滿批也不重切，新章一律開新批次。不動已驗收切片、index、recap 與既有進度狀態。追加前會逐章核對新來源前段的章號、標題、正文標記、座標與閱讀本雜湊，前段不一致就拒絕，須改用獨立目錄或在無驗收時用 `--force`。

匯入時會產出 state/source_report.json，含非正文章節、重號、缺號、異常短章與批次例外，終端也會印出異常摘要。派發資料含 active_entities 現役實體清單，綁定活躍未解或部分回收伏筆的實體強制保留在清單內。dispatch 另從 index 組裝 staging/memory_pack.md 記憶包，現役實體與活躍未解伏筆各一張最新狀態卡片，上限各 80 張，超過時優先保留綁定活躍伏筆與最近更新者。未解或部分回收伏筆的最新紀錄距離派發起始章超過 300 章（約 15 批，門檻常數 MEMORY_THREAD_DORMANT_CHAPTERS）即視為休眠伏筆，不佔完整卡片配額，也不列清單進記憶包，末尾只留一行統計。組裝記憶包時以本批原文掃描休眠實體名稱與別名，命中者自動喚醒納入卡片，其綁定的休眠伏筆連帶喚醒，喚醒者優先序最高但仍受 80 張上限約束。其餘休眠伏筆靠 lookup 按需查詢。綁定實體不再強制保留，除非同時綁定活躍伏筆、在 rolling state Active 或本批命中喚醒。閱讀子代理第一輪一併讀記憶包，人物狀態以卡片為準，rolling state 只留局勢總覽與未解線索。閱讀子代理固定三輪完成一批，回報須附 verify 原始輸出尾段，統計以 verify 輸出為準。第一輪平行讀入，第二輪只寫一個條目檔 staging/L1_batch_XXX.entries.json，第三輪跑自檢。子代理不手寫 MD，程式由條目組裝切片、rolling state 與 index delta，格式源頭正確。骨架超限、混入非中文詞條會在組裝前一次列齊報錯，程式不截斷內容。發布成功會把本批標題與骨架追加到 state/recap.md，舊書目錄可用 `novel-reader stages recap` 從既有切片重建。recap 使用規範：L1 派發不讀全量 recap，只讀 rolling state、記憶包與本批原文。recap 全量僅供 L1.5 分篇與人工回顧，分段摘要只按區間取對應 recap 段落，不全量載入。

後續批次、分篇、篇章分析與合併：

```powershell
novel-reader entries 1
novel-reader verify 1 --selfcheck
novel-reader verify --batch 1 --fix --publish
novel-reader stages window
novel-reader stages arcs
novel-reader stages packet 1
novel-reader stages finish 1
novel-reader stages merge
```

`entries` 與 `verify` 會先驗條目、跑 s2tw 正規化並組裝三個候選檔，再做引文逐字比對，混入簡體字不會白白失敗。exits 死亡與永久退場由程式自動同步 delta，缺 dead 或 inactive 紀錄自動補入，章號不一致以 exits 為準對齊並保留 note，逐項印 FIX，閱讀者不必手寫聯動紀錄。條目欄位、枚舉、字數與非中文詞條在源頭擋下，錯誤一次列齊，只改條目檔重跑。舊 MD 直寫候選僅相容讀取供在途批次續跑，新提交一律交條目。

內建調度狀態機讓外部 runner 只需迴圈呼叫，輸出含下一個動作、讀寫檔清單、命令與子代理 brief。verify 失敗時把錯誤訊息以 `--failed` 傳回，下一步會是修復動作。

```powershell
novel-reader orchestrate
novel-reader orchestrate --failed "驗證錯誤訊息"
novel-reader spotcheck --seed 0 --count 3
```

spotcheck 以固定種子從已驗收批次抽樣，產出 staging/spotcheck_packet.json 供複核子代理核對骨架與章節內容是否相符，抽樣結果可重現。

分段劇情摘要先產出切段計畫，再依 prompts/summary.md 由子代理逐段生成，最後逐段驗證字數。計畫只涵蓋已驗收批次的正文章節，未驗收範圍不納入。最後一段正文章數不足時，目標字數按比例縮小。

```powershell
novel-reader summary plan
novel-reader summary plan --chapters-per-segment 20 --words-per-segment 800 --tolerance 0.1
novel-reader summary assemble
novel-reader summary check --fix
```

plan 產出 staging/summary_plan.json，含每段章號起訖、目標字數、字數上下限與涵蓋批次。摘要生成只取對應區間的 recap 段落，不全量載入 recap。每段寫入 staging/summary_segments/segment_NNN.md，summary assemble 依 plan 組裝為 accepted/summary.md，標題、段間空行與字形由程式保證。check 逐段計算漢字數並與計畫對照，全部在容差內才以 exit code 0 結束。

局部檢索與引文定位：

```powershell
novel-reader lookup range raw/book.txt 1 5 --encoding gb18030
novel-reader lookup quote raw/book.txt 1 "閱讀版原句" --encoding gb18030
novel-reader lookup entity 角色名稱或別名
novel-reader lookup entity 角色名稱或別名 --at 500
```

entity 查詢回傳 canonical 最新紀錄、首次出現章號、全部別名與歷史狀態變化。查不到會列出相近名稱候選。加 `--at <章號>` 做時間切片，只回傳在該章有效的紀錄，依紀錄的 `valid_from` 與 `valid_to` 時序欄位判定，`valid_from` 缺值退回該筆 `chapter`，`valid_to` 缺值視為尚未結束，canonical 取有效紀錄的最後一筆。publish 寫入 index 時缺 `valid_from` 會自動填 `chapter`，`valid_to` 不填，舊 index 無此二欄位可直接查詢。

輔助命令：

```powershell
novel-reader recover
novel-reader stages search 1 100 關鍵字
novel-reader stages bounded 1 100
novel-reader stages report 1 10
novel-reader lookup supplement 1
```

`recover` 套用未完成的 `.transaction` 發布交易。有 `.transaction` 時其他命令會拒絕執行，先跑 `recover`。`stages search` 在界內章節逐行搜尋關鍵字，輸出章號與命中行。`stages bounded` 組裝界內素材，已驗收完整批次給切片，其餘區間列入 reread，index 與引文只取界內，跨界引文去除語意欄位。`lookup supplement <ARC>` 驗證並發布 staging/extra.jsonl 的補引文，限 1 到 5 則且須在本篇範圍內。

## 測試

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## 文件

- [RESUME.md](RESUME.md)：工作區入口、續讀規則與驗證範圍。
- [.agents/skills/long-novel-analyzer/SKILL.md](.agents/skills/long-novel-analyzer/SKILL.md)：完整操作流程與調度規則。
- `prompts/`：L1、L1.5、L2、L3 與分段劇情摘要的子代理提示模板。

## 注意

- `raw/`、`chapters/`、`batches/`、`staging/` 預設被 `.gitignore` 排除。
- 分析與索引可能含劇透及原文片段。是否公開或推送請自行判斷。
- 本工具不附帶任何書籍內容，使用時請確認來源檔的授權與使用範圍。
