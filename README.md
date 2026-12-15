# Long Novel Analyzer

一套可追溯、可續讀的長篇中文小說分析流程。把長篇文本切成批次，先做章節級摘要與索引，再做篇章結構、主題批評與界內問答；所有引文都回到來源檔驗證座標與文字。

本 repo 只含工具、提示模板、測試與環境設定，**不含任何小說正文、章節檔或分析成果**。

## 流程

- **L1**：逐批閱讀，產出表層劇情骨架、母題變化、人物鏡像、原文引證、實體與伏筆索引。
- **L1.5**：只依 L1 切片與斷點訊號分篇，區分 `final` 與 `provisional`。
- **L2**：逐篇分析局勢、主題、人物對照、母題演化與精選引文。
- **L2.5 / L3**：用已驗收篇章與界內索引做跨篇專題與問答；有閱讀上限時，只使用界內資料。

## 特色

- 章號一律指輸入順序，切章異常會記錄。
- 原文引證以解碼後 Unicode 字元座標定位，發布前驗證文字、結構與邊界。
- 使用 OpenCC `s2t` 產生繁體閱讀本；轉換長度變動時停止，避免座標錯位。
- `progress.json` 是唯一進度依據；批次可重抽、可恢復、不可並行發布。
- 分析狀態與索引分離：短期狀態滾動更新，永久索引按事件章號追加。
- 預設只讀指定範圍，避免用後文別名或命運回填前文。

## 安裝

需要 Python 3.12 以上與 [uv](https://docs.astral.sh/uv/)。

```powershell
uv sync --locked
```

Windows 若無法寫入預設快取：

```powershell
$env:UV_CACHE_DIR = Join-Path $PWD '.uv-cache'
```

## 使用

把自有來源檔放入 `raw/`（此目錄預設不進版控），例如：

```powershell
uv run scripts/preprocess.py raw/book.txt --encoding gb18030 --limit 300
uv run scripts/stages.py status
```

後續批次、分篇、篇章分析與合併：

```powershell
uv run scripts/verify_batch.py 1
uv run scripts/verify_batch.py 1 --publish
uv run scripts/stages.py window
uv run scripts/stages.py arcs
uv run scripts/stages.py packet 1
uv run scripts/stages.py finish 1
uv run scripts/stages.py merge
```

局部檢索與引文定位：

```powershell
uv run scripts/lookup.py range raw/book.txt 1 5 --encoding gb18030
uv run scripts/lookup.py quote raw/book.txt 1 "閱讀版原句" --encoding gb18030
```

## 測試

```powershell
uv run --locked python -m unittest discover -s tests
```

## 文件

- [RESUME.md](RESUME.md)：工作區入口、續讀規則與驗證範圍。
- [.agents/skills/long-novel-analyzer/SKILL.md](.agents/skills/long-novel-analyzer/SKILL.md)：完整操作流程與調度規則。
- `prompts/`：L1、L1.5、L2、L3 的子代理提示模板。

## 注意

- `raw/`、`chapters/`、`batches/`、`staging/` 預設被 `.gitignore` 排除。
- 分析與索引可能含劇透及原文片段；是否公開或推送請自行判斷。
- 本工具不附帶任何書籍內容，使用時請確認來源檔的授權與使用範圍。
