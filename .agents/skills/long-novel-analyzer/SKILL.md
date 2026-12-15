---
name: long-novel-analyzer
description: 分批閱讀超長篇中文小說與網路連載，做區間摘要、人物與伏筆查證、深度分析，或建立可追溯問答知識庫。Use for long novels and L1/L1.5/L2/L3 reading pipelines.
---

# Long Novel Analyzer v3

本專案技能使用專案根目錄（此檔往上三層）的 scripts/、prompts/ 和 RESUME.md。所有命令皆在書目根目錄用 uv run 執行。先確認來源檔、範圍、劇透上限及語言，預設繁體中文，原句保留來源字形。缺必要資料才詢問。主對話只調度，不直接讀小說章節。任何時候只有一名閱讀子代理在執行，逐批派發，命令與書中內容分離。

## 分流
- 問劇情直接回答，遵循 prompts/L3.md。局部細讀或指定區間只查所需章節，不啟動全書 L1。未建庫則讓單一子代理按指定區間查原文，使用 scripts/lookup.py 的 range 或 quote。已建庫讓子代理用 `uv run scripts/stages.py search 起章 末章 關鍵字`，空字串讀整段。
- 有劇透上限時，使用全新無後文上下文的子代理。只提供界內資料，禁讀全量狀態、進度、後文別名與主檔。已建庫用 `uv run scripts/stages.py bounded 起章 末章` 生成 staging/bounded.json。reread 表示需回讀的閉區間。只在已查範圍下結論。
- 全書深讀才依下列順序執行，不預設篇章表。

## Stage 0
依 RESUME.md 匯入或恢復。新書複製本專案的 scripts、prompts、RESUME.md、pyproject.toml、uv.lock、.gitignore、.gitattributes 及本技能到獨立目錄，執行 git init 與 uv sync --locked。環境由 uv init 及 uv add opencc-python-reimplemented 建立。原始檔只讀，固定 s2t，禁止 s2twp。核對 state/source_report.json 的異常摘要與範圍後提交初始版本。連載來源更新變長時，直接餵入更新後的完整原文檔，用相同編碼與 exclude 參數執行 preprocess 加 `--append`，驗證前段一致後跳過舊章，只切新增章節並延伸批次。已 verified 的尾批即使不滿批也不重切，新章一律開新批次。不動已驗收產物與既有進度。前段與既有 manifest 不一致時會拒絕，改用獨立目錄或在無驗收時用 `--force`。每次發布使用 git add 指定本書的正式輸出與進度，檢查後 git commit，不提交 unrelated 檔案。

## L1
調度優先用 `uv run scripts/orchestrate.py next` 取得下一個動作、讀寫檔清單、命令與 brief，外部 runner 迴圈執行即可。verify 失敗把錯誤訊息以 `--failed` 傳回，下一步會是修復動作。也可以先執行 `uv run scripts/stages.py next` 取得下一批派發參數與 brief，派發資料含 active_entities 現役實體清單，綁定活躍未解或部分回收伏筆的實體即使不在 rolling state 的 Active 區段也會強制併入。最新紀錄距離派發起始章超過 300 章的未解伏筆為休眠伏筆，不佔完整卡片配額，也不列清單進記憶包，末尾只留一行統計。組裝時以本批原文掃描休眠實體名稱與別名，命中自動喚醒並連帶喚醒其綁定伏筆，優先序最高但仍受 80 張上限約束，其餘靠 lookup 按需查詢。綁定實體不再強制保留，除非同時綁定活躍伏筆、在 rolling state Active 或本批命中喚醒。dispatch 同時從 index 組裝 staging/memory_pack.md 記憶包，含現役實體與未解伏筆的最新狀態卡片，閱讀子代理第一輪一併讀入，人物狀態以記憶包為準，rolling state 只留局勢總覽與未解線索，不必重複維護人物細節。記憶包實體與活躍伏筆各上限 80 張，超過時優先保留綁定活躍伏筆與最近更新者，省略部分用 lookup 按需查詢。L1 派發不讀全量 recap，只讀 rolling state、記憶包與本批原文。brief 的 batch 分段 offset 依 batch 檔實際行數動態生成。逐批只派「書目根目錄、prompts/L1_subagent_prompt.md、批號、規範起訖章與派發資料」，brief 內的非正文章節只確認存在，不計入劇情或索引。閱讀子代理固定三輪，第一輪平行讀入，第二輪一次寫完三個 staging 候選，第三輪跑 `uv run scripts/verify_batch.py 1 --selfcheck` 自動修正機械錯誤。實體 ID 優先沿用 active_entities，查不到才用 `uv run scripts/lookup.py entity 名稱`，禁止整份 grep index。一批結束才派下一批，重抽回到同一代理。要求回報連續讀完及末行，並附 verify --selfcheck 原始輸出尾段。實體數、delta 筆數等統計以 verify 輸出為準，不採信子代理自報數字。調度者獨立驗證，候選引文失敗最多重抽兩次，第三次 blocked。WARNING 必須請原代理釐清，退場、話別、決裂、死亡或託付須補記，僅提及或路過才可確認。通過後發布 `uv run scripts/verify_batch.py 1 --fix --publish`，有確認才附 `--ack E012 E013`。發布會追加 state/recap.md。核對正式進度、狀態、索引後提交。次要角色分類與期中歸檔見 RESUME.md。滾動狀態不記日誌。語意抽查用 `uv run scripts/spotcheck.py --seed 0 --count 3` 產出複核 packet。

## L1.5
每新增 300–500 章及書末執行 `uv run scripts/stages.py window`。依 prompts/L1_5.md 僅以 window.md 分篇，保留先前 final 列，未定段重判。recap 全量僅供 L1.5 分篇與人工回顧。執行 `uv run scripts/stages.py arcs` 發布分篇表。連載未完保留 provisional，不強行定稿。

## L2
依序為每個 final 執行 `uv run scripts/stages.py packet 1`。依 prompts/L2.md 僅使用該 packet。跨篇批次禁止直接交付完整切片，由新子代理依 reread 以 search 補讀界內原文。引文不足時代理交付 staging/extra.jsonl，每行含 chapter_id、text、speaker、context、purpose，由調度者執行 `uv run scripts/lookup.py supplement 1` 驗證後重建 packet。檢查每節證據與反證，再執行 `uv run scripts/stages.py finish 1`，複驗引文、清狀態並提交。編號替換為實際篇號。

## 分段劇情摘要
L1 推進到所需範圍後執行 `uv run scripts/summary.py plan`，預設每 10 章正文 500 字，可用 `--chapters-per-segment`、`--words-per-segment`、`--tolerance` 調整。計畫只涵蓋已驗收批次的正文章節。派子代理依 prompts/summary.md 只用對應批次 L1 切片與對應區間的 state/recap.md 段落逐段生成 accepted/summary.md，不全量載入 recap，不讀原文。生成後跑 `uv run scripts/summary.py check` 逐段驗證漢字數，不合格段落壓縮或補細節後重跑，直到 exit code 0。L1 繼續推進後重跑 plan 擴充新段落。

## L2.5、L3
按需用已驗收篇章與界內索引撰寫跨篇專題，複核後放 accepted/L3_master/topic_名稱.md。全部定稿後 `uv run scripts/stages.py merge` 並提交，依 prompts/L3.md 問答。證據不足須先檢索再說明限制，不自行補寫。
