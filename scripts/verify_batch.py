import argparse
import re

from core import (
    P,
    batch_text,
    check,
    clean,
    current,
    dump,
    lines,
    load,
    locate,
    original,
    publish,
    read,
    rows,
    validate_quote,
    write,
)

ENTITY = "index/entities.jsonl"
THREAD = "index/foreshadowing.jsonl"
QUOTES = "index/quotes.jsonl"
STATUSES = ["未解", "部分回收", "已解", "確認誤導"]
FIELDS = [
    "表層劇情骨架",
    "篇章斷點訊號",
    "母題變異（Delta）",
    "鏡像與立場碰撞",
    "網文手藝與長線回扣",
    "關鍵原文引證",
    "疑點與反證",
]
QUOTE = re.compile(
    r"^  - 「(.+)」（Ch\. (\d+)｜說話者：([^｜\n]+)｜語境：(正常|反諷|轉述)｜用途：([^｜\n]+)）$",
    re.MULTILINE,
)


def schema(delta, b, history):
    last = {x["id"]: x for x in history}
    first_seen = {}
    for x in history:
        first_seen.setdefault(x["id"], x["chapter"])
    for x in delta:
        check(isinstance(x, dict), "JSONL 必須為物件")
        entity = x.get("record_type") == "entity"
        kind, prefix, fields, states = (
            ("entity", "E", "name aliases category", ["active", "inactive", "dead"])
            if entity
            else ("foreshadowing", "F", "title related_entities", STATUSES)
        )
        arr = "aliases" if entity else "related_entities"
        check(
            set(x) == set(("record_type id status chapter note " + fields).split())
            and x["record_type"] == kind,
            f"{x.get('id', '?')} Schema 欄位不符，期望欄位為 record_type id status chapter note {fields}",
        )
        check(
            all(
                isinstance(v, str) and v.strip() and "\n" not in v
                for k, v in x.items()
                if k not in ["chapter", arr]
            ),
            "字串欄位無效",
        )
        check(
            re.fullmatch(prefix + r"\d{3,}", x["id"])
            and x["status"] in states
            and len(x["note"]) <= 40,
            f"{x['id']} ID、狀態或短述錯誤，狀態須為 {'、'.join(states)} 且 note 限 40 字",
        )
        check(
            type(x["chapter"]) is int and b["start"] <= x["chapter"] <= b["end"],
            f"{x['id']} 索引章號 {x['chapter']} 超出本批 Ch. {b['start']} - {b['end']}",
        )
        check(
            isinstance(x[arr], list)
            and all(isinstance(a, str) and a.strip() for a in x[arr]),
            "陣列不符",
        )
        prev = last.get(x["id"], x)
        check(
            prev["chapter"] <= x["chapter"],
            f"{x['id']} 狀態時間倒序，前筆 Ch. {prev['chapter']} 本筆 Ch. {x['chapter']}",
        )
        if entity:
            check(
                x["category"] in ("character", "org", "item")
                and x["category"] == prev["category"],
                f"{x['id']} 類別不符，期望 {prev['category']} 實際 {x['category']}，"
                "請改回索引類別並還原 name 與 aliases，或先跑 --fix 自動修正",
            )
        last[x["id"]] = x
        first_seen.setdefault(x["id"], x["chapter"])
    for x in delta:
        for e in x.get("related_entities", []):
            check(
                e in last and e.startswith("E") and first_seen[e] <= x["chapter"],
                f"{x['id']} 關聯實體 {e} 不存在或首次出現 Ch. {first_seen.get(e)} "
                f"晚於伏筆 Ch. {x['chapter']}，請提前該實體首次紀錄或延後伏筆章號",
            )
    return last


def state_ids(s, last):
    names = ["Meta", "Recap", "Motifs", "Active", "Threads"]
    section = None
    seen = []
    ids = set()
    check(len(s.encode()) <= 8192, "狀態超過 8 KiB")
    for line in s.splitlines():
        if not line:
            continue
        if line.startswith("# "):
            section = line[2:]
            seen.append(section)
            continue
        r = re.fullmatch(
            r"- ([BRMEF]\d{3,}) (?:\[(未解|部分回收|已解|確認誤導)\] )?(.{1,40})", line
        )
        check(
            r
            and section in names
            and r[1][0] == "BRMEF"[names.index(section)]
            and r[1] not in ids
            and r[3].strip(),
            "狀態格式或長度錯誤",
        )
        key = r[1]
        ids.add(key)
        if key[0] in "EF":
            check(key in last, "狀態 ID 缺索引")
            if key.startswith("F"):
                check(
                    r[2] == last[key]["status"],
                    f"{key} 伏筆狀態不符，狀態檔寫 [{r[2]}] 索引最新為 "
                    f"[{last[key]['status']}]，請在 index_delta 補狀態更新或先跑 --fix",
                )
    check(seen == names, "狀態標題不符")
    return ids


def mentions(text, names):
    return len(
        re.findall(
            "|".join(re.escape(n) for n in sorted(names, key=len, reverse=True)), text
        )
    )


def archive(s, last, appearances, m, i, after_arc=False):
    if not after_arc and len(s.encode()) <= 7168:
        return s
    remove = set()
    for key, x in last.items():
        if (
            key.startswith("F")
            and x["status"] == "已解"
            and (after_arc or (i > 2 and x["chapter"] <= m["batches"][i - 3]["end"]))
        ):
            remove.add(key)
        if key.startswith("E") and (
            (after_arc and x["status"] != "active")
            or (
                not after_arc
                and i - appearances.get(key, i) >= 3
                and key in appearances.get("secondary", [])
            )
        ):
            remove.add(key)
    s = "".join(
        line
        for line in s.splitlines(True)
        if not (line.startswith("- ") and line.split()[1] in remove)
    )
    check(after_arc or len(s.encode()) <= 7168, "歸檔後仍超過 7 KiB，請精簡候選狀態")
    return s


def quote_format_errors(report):
    """回傳引文區塊中格式不符的行號，行號以報告檔第一行為 1。"""
    errors = []
    in_quotes = False
    for n, line in enumerate(report.splitlines(), 1):
        if line.startswith("- **關鍵原文引證**："):
            in_quotes = True
            continue
        if line.startswith("- **疑點與反證**："):
            break
        if in_quotes and line.strip():
            match = QUOTE.match(line)
            if not match or match.end() != len(line):
                errors.append(n)
    return errors


def same_name_warnings(hist, delta):
    """新實體 ID 與既有實體同名時警告，避免同一事物被拆成兩個 ID。"""
    known = {}
    for x in hist:
        if x["record_type"] == "entity":
            known.setdefault(clean(x["name"]), set()).add(x["id"])
    hist_ids = {x["id"] for x in hist}
    warnings = []
    for x in delta:
        if x["record_type"] != "entity" or x["id"] in hist_ids:
            continue
        name = clean(x["name"])
        others = known.get(name, set()) - {x["id"]}
        if others and x["id"] not in warnings:
            warnings.append(x["id"])
            print(
                "WARNING",
                x["id"],
                "同名新實體",
                x["name"],
                "已有",
                " ".join(sorted(others)),
            )
        known.setdefault(name, set()).add(x["id"])
    return warnings


def fix_staging(i):
    """修正 staging 候選檔中的機械錯誤，回傳修正說明清單。"""
    m = load("state/manifest.json")
    b = m["batches"][i - 1]
    delta = rows("staging/index_delta.jsonl")
    hist = rows(ENTITY) + rows(THREAD)
    hist_last = {x["id"]: x for x in hist}
    fixes = []
    # a. 既有實體類別漂移時還原類別、名稱與別名
    for x in delta:
        prev = hist_last.get(x["id"])
        if (
            x.get("record_type") == "entity"
            and prev
            and x.get("category") != prev["category"]
        ):
            fixes.append(
                f"{x['id']} 類別 {x['category']} 改回 {prev['category']}，"
                "name 與 aliases 還原為索引值"
            )
            x["category"] = prev["category"]
            x["name"] = prev["name"]
            x["aliases"] = list(prev["aliases"])
    # c. 關聯實體首次出現晚於伏筆章號時，提前其首次紀錄
    first = {}
    for x in delta:
        if x.get("record_type") == "entity" and x["id"] not in hist_last:
            first.setdefault(x["id"], x)
    for x in delta:
        for e in x.get("related_entities", []):
            rec = first.get(e)
            if (
                rec
                and rec["chapter"] > x["chapter"]
                and b["start"] <= x["chapter"] <= b["end"]
            ):
                fixes.append(
                    f"{e} 首次紀錄章號 {rec['chapter']} 提前至伏筆 {x['id']} 的 Ch. {x['chapter']}"
                )
                rec["chapter"] = x["chapter"]
    # b. 狀態檔伏筆狀態未同步到 delta 時自動補紀錄
    last = dict(hist_last)
    for x in delta:
        last[x["id"]] = x
    delta_ids = {x["id"] for x in delta}
    s = read("staging/rolling_state.next.md")
    for fid, status in re.findall(
        r"^- (F\d{3,}) \[(未解|部分回收|已解|確認誤導)\]", s, re.MULTILINE
    ):
        prev = last.get(fid)
        if prev and prev["status"] != status and fid not in delta_ids:
            delta.append(
                {
                    "record_type": "foreshadowing",
                    "id": fid,
                    "title": prev["title"],
                    "status": status,
                    "chapter": b["end"],
                    "related_entities": list(prev["related_entities"]),
                    "note": f"自動同步狀態至{status}",
                }
            )
            fixes.append(f"{fid} 狀態 [{status}] 已自動補入 index_delta")
    if fixes:
        write("staging/index_delta.jsonl", lines(delta))
        for f in fixes:
            print("FIX", f)
    return fixes


def verify(i, release=False, ack=(), fix=False):
    p = current()
    m = load("state/manifest.json")
    check(
        1 <= i <= len(m["batches"])
        and all(p["L1"][str(j)] == "verified" for j in range(1, i))
        and p["L1"][str(i)] == "pending",
        "非下一批",
    )
    b = m["batches"][i - 1]
    if fix:
        fix_staging(i)
    text = batch_text(m, b)
    original(m)
    key = f"L1_batch_{i:03}.md"
    report = read("staging/" + key)
    s = read("staging/rolling_state.next.md")
    delta = rows("staging/index_delta.jsonl")
    hist = rows(ENTITY) + rows(THREAD)
    last = schema(delta, b, hist)
    old = state_ids(read("state/rolling_state.md"), {x["id"]: x for x in hist})
    state_ids(s, last)
    check(
        re.fullmatch(
            rf"### \[Batch {i:03} \| Ch\. {b['start']} - {b['end']} \| .+\]",
            report.splitlines()[0],
        ),
        "標題或章號不符",
    )
    check(
        re.findall(r"^- \*\*(.+?)\*\*：", report, re.MULTILINE) == FIELDS,
        "報告欄位不符",
    )
    check(
        all(
            report.splitlines()[j + 1].startswith(f"- **{f}**：")
            for j, f in enumerate(FIELDS[:2])
        ),
        "首三行必須連續",
    )
    for f in FIELDS:
        if f != FIELDS[5]:
            check(
                re.search(
                    r"^- \*\*"
                    + re.escape(f)
                    + r"\*\*：\S.+|^- \*\*"
                    + re.escape(f)
                    + r"\*\*：無$",
                    report,
                    re.MULTILINE,
                ),
                "欄位缺內容",
            )
    check(re.search(r"\[(FACT|INFERENCE|HYPOTHESIS)\]", report), "缺證據標籤")
    aliases = {}
    for x in hist + delta:
        if x["record_type"] == "entity":
            aliases.setdefault(x["id"], set()).update(
                clean(a) for a in [x["name"], *x["aliases"]]
            )
    hits = p.setdefault("appearances", {})
    titles = "\n".join(line for line in text.splitlines() if line.startswith("### "))
    warnings = same_name_warnings(hist, delta)
    for e in sorted(old | {x["id"] for x in delta}):
        if e not in aliases:
            continue
        names = aliases[e]
        count = mentions(text, names)
        if count:
            hits[e] = i
        if (
            e in old
            and (count >= 5 or mentions(titles, names))
            and not mentions(clean(report + "\n" + s), names)
        ):
            if e not in warnings:
                warnings.append(e)
            name = max(names, key=len)
            print(
                "WARNING",
                e,
                name,
                f"本批提及 {count} 次但報告與狀態未點名，"
                "請在骨架或鏡像補記其退場、死亡、決裂、話別或託付，"
                "僅路過或轉述則回覆理由後以 --ack 確認",
            )
    found = []

    def match(r):
        t, n, who, context, use = r.groups()
        n = int(n)
        check(b["start"] <= n <= b["end"], "引文章號越界")
        q = locate(m, n, t)
        validate_quote(m, q)
        q.update(
            id=f"Q{i:03}-{len(found) + 1}",
            batch=i,
            speaker=who,
            context=context,
            purpose=use,
        )
        found.append(q)
        return r[0].replace("「" + t + "」", "「" + q["text"] + "」", 1) + " " + q["id"]

    head, tail = report.split("- **關鍵原文引證**：", 1)
    block, end = tail.split("- **疑點與反證**：", 1)
    bad_lines = quote_format_errors(report)
    check(
        not bad_lines and not QUOTE.sub("", block).strip(),
        "引文格式錯誤：第 "
        + "、".join(str(n) for n in bad_lines)
        + " 行，格式須為兩格縮排的「- 「引文」（Ch. X｜說話者：...｜語境：正常/反諷/轉述｜用途：...）」",
    )
    checked = (
        head
        + "- **關鍵原文引證**："
        + QUOTE.sub(match, block)
        + "- **疑點與反證**："
        + end
    )
    check(
        3 <= len(found) <= 8 and len({q["start"] for q in found}) == len(found),
        "須有 3–8 則相異引文",
    )
    s = archive(s, last, hits, m, i)
    if release:
        check(set(ack) == set(warnings), "需確認 WARNING ID")
        recap = read("state/recap.md") if P("state/recap.md").exists() else ""
        title_line, skeleton_line = report.splitlines()[:2]
        changes = {
            "accepted/L1_slices/" + key: checked,
            "state/rolling_state.md": s,
            "state/recap.md": recap
            + f"## Batch {i:03} Ch. {b['start']} - {b['end']}\n"
            + title_line
            + "\n"
            + skeleton_line
            + "\n\n",
            QUOTES: read(QUOTES) + lines(found),
        }
        for path, kind in [(ENTITY, "entity"), (THREAD, "foreshadowing")]:
            changes[path] = read(path) + lines(
                x for x in delta if x["record_type"] == kind
            )
        p["L1"][str(i)] = "verified"
        p.setdefault("warnings", {})[str(i)] = warnings
        p["L1_5"] = "pending"
        p["L3"] = "stale" if p["L3"] == "verified" else "pending"
        publish(changes, p)
    print(
        "published" if release else "checked",
        i,
        len(found),
        "quotes",
        "delta",
        len(delta),
        "entities",
        sum(1 for x in delta if x["record_type"] == "entity"),
        "threads",
        sum(1 for x in delta if x["record_type"] == "foreshadowing"),
    )
    return warnings


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("batch", type=int)
    parser.add_argument("--publish", action="store_true")
    parser.add_argument("--ack", nargs="*", default=[])
    parser.add_argument("--fix", action="store_true", help="先自動修正機械錯誤再驗證")
    parser.add_argument(
        "--selfcheck",
        action="store_true",
        help="送驗前自檢，自動修正機械錯誤並列出其餘問題",
    )
    args = parser.parse_args()
    try:
        verify(args.batch, args.publish, args.ack, fix=args.fix or args.selfcheck)
    except ValueError as exc:
        if "引文無法唯一定位" in str(exc) or "省略號不完整" in str(exc):
            p = current()
            k = str(args.batch)
            attempt = p.setdefault("quote_failures", {})
            attempt[k] = attempt.get(k, 0) + 1
            if attempt[k] >= 3:
                p["L1"][k] = "blocked"
            write("progress.json", dump(p))
        raise SystemExit(str(exc))
