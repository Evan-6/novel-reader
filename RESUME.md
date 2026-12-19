# 續讀入口

本目錄是單書工作區範本。燒錄進度前先確認書名、來源、範圍與劇透上限。預設繁體中文。首本書可在此工作區執行，其他書、不同版本或不同閱讀上限使用獨立目錄。操作細節見 [.agents/skills/long-novel-analyzer/SKILL.md](.agents/skills/long-novel-analyzer/SKILL.md)。

1. 在專案根目錄使用 Node.js 與 npm 執行 `npm ci --ignore-scripts`，再 `cargo build --release --locked` 取得 novel-reader 執行檔。將原始 TXT 放入 raw/，例如 `novel-reader preprocess raw/book.txt`。非 UTF-8 可加 `--encoding gb18030`。限讀前 300 章加 `--limit 300`，此為輸入順序章數。來源混有宣傳章等非正文章節時，加 `--exclude-title '章名正則'` 標記非正文，manifest 的 chapter 會帶 `story: false`，再以 `--story-limit 100` 以正文章數計上限。以 `--ad '已確認的廣告正則'` 排除特定水印行。預設移除獨立網址、PS 行及首章前文字，章標接受第 X 章、回、節及 Markdown 標題。章號一律指輸入順序。核對 state/chapter_anomalies.log、state/source_report.json、總章數和批次大小。source_report 含非正文章節、重號、缺號、異常短章與批次例外，匯入終端也會印異常摘要。章標特殊、章前序文重要或空章時先調整切章規則。
2. 無 progress.json 表示尚未匯入。若有 .transaction，先 `novel-reader recover` 恢復同一發布。progress.json 是唯一進度依據。依最小未驗收批號續讀，取 state/manifest.json 的 batches 欄位，勿輸出整份 manifest。blocked 需先查明失敗原因並人工修正後再將該批改回 pending。stale 須重新合成。不可並行發布。
3. 每批驗收與 L2 定稿後核對 Git 差異並提交。書資料不進本 repo。書目錄自建版控時納入 progress.json、state、index、accepted。raw、chapters、batches、staging、reports 不入版控。保留原檔並另行備份，重跑相同命令可再生閱讀本。分析與索引含劇透及原句，勿自行推送。
4. 測試用 `cargo test`。本專案為 Rust 單一執行檔，零外部執行期依賴。執行所有指令時工作目錄為書目根目錄。

## 驗證範圍

執行 `novel-reader stages status` 可查看已驗收章號與分篇時機。執行 `novel-reader stages next` 印出下一批 L1 的派發參數，含規範章號、正文章號、非正文章節、active_entities 現役實體清單、讀寫檔清單、verify 與 publish 命令及派發 brief。兩者都不會輸出小說正文。外部 runner 可改用 `novel-reader orchestrate` 取得下一個調度動作，verify 失敗時以 `--failed` 傳回錯誤訊息。閱讀子代理固定三輪，第二輪只寫一個條目檔 staging/L1_batch_XXX.entries.json，程式組裝切片、rolling state 與 index delta，第三輪跑 `novel-reader verify 批號 --selfcheck`，格式與字形由程式修復正規化。實體查不到時用 `novel-reader lookup entity 名稱`，不要整份 grep 索引。發布會追加 state/recap.md，`novel-reader stages recap` 可從既有切片重建 recap。已驗收批次切片缺漏時修正該批條目檔，跑 `novel-reader verify 批號 --repair --publish` 定點修復，只替換 accepted 切片，不追加 index、recap 與 rolling state，progress 不變。語意抽查用 `novel-reader spotcheck --seed 0 --count 3`。分段劇情摘要用 `novel-reader summary plan` 產出切段計畫，密度讀書級快照 `state/config.json`（preprocess 時以 `--preset` 與覆寫定案落盤，之後指令不帶 preset 讀快照，給了不同 preset 或覆寫報錯），每段成品字數由 preset 壓縮比推導，逐段以素材漢字數的 1.2 倍封頂。只涵蓋已驗收範圍。舊計畫及修補過 L1 的書目錄先重跑 plan。再以 `novel-reader summary material` 產生分段素材包。專用摘要子代理依 prompts/summary.md 只用當段素材包逐段生成 staging/summary_segments/segment_NNN.md，素材包標頭參考區間為密度錨點，事件覆蓋優先不湊字不早停。另一名獨立審核子代理依 prompts/summary_review.md 只輸出附素材證據的結構化修訂點，寫手辯論後整段重排，禁止段尾插補、終結事件後倒帶與同句分句回音，缺載細節直接省略，只有劇情有據的懸念才寫未明，主語判定須引證，插敘不用順時序詞硬接主線。正文只留可確認的事件，禁止管線用語和句末引註以外的 Ch. 章號。定案後審核者落檔 staging/summary_review.md 憑證，在「L1 衝突」節保留雙方證據、章號與待查項目，缺憑證或缺定案標記 assemble 報錯不產交付版，舊目錄由非寫手審核者依現行分段檔與素材包複核補憑證。落憑證後跑 assemble 與 `novel-reader summary check --fix`，字數、重複含同段非相鄰句去重、專名、轉換殘留與語句完整性全過才放行。L1 密度低標警告只提示漏記，不擋發布、不需 --ack。局部檢索由子代理執行 `novel-reader lookup range raw/book.txt 1 5`。若要定位原句，使用 `novel-reader lookup quote raw/book.txt 章號 "閱讀版原句"`。這兩個命令都可加 `--encoding gb18030`，無須先建庫。

引文座標為單一來源檔解碼後的 Unicode 字元，從 0 起算，右端不含。保留 UTF-8 BOM 和 CRLF。程式驗證引文文字、結構與邊界，語境、說話者、補讀完整性及分篇品質由分析者核對。s2tw_jieba 可能誤轉同形字。相同候選重複出現時請加長。分批以字數預算優先，章數為軟偏好，短書、尾批或極長章節的例外會記錄。OpenCC 轉換改變長度時停止，避免錯位。JSONL 每筆帶事件章號，調度者應把已確認的次要角色 ID 列在 progress.json 的 appearances.secondary 陣列，供超過 state 目標上限時自動歸檔。缺少分類時保留角色。

連載更新請在新目錄匯入新版本，舊進度保留。不得直接覆蓋已驗收的來源。L2 缺少足夠界內引文時，使用補引文命令，禁止拿鄰篇湊數。
