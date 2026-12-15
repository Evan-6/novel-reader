import argparse
import re

from core import (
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
            "Schema 欄位不符",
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
            "ID、狀態或短述錯誤",
        )
        check(
            type(x["chapter"]) is int and b["start"] <= x["chapter"] <= b["end"],
            "索引超出本批",
        )
        check(
            isinstance(x[arr], list)
            and all(isinstance(a, str) and a.strip() for a in x[arr]),
            "陣列不符",
        )
        prev = last.get(x["id"], x)
        check(prev["chapter"] <= x["chapter"], "狀態時間倒序")
        if entity:
            check(
                x["category"] in ("character", "org", "item")
                and x["category"] == prev["category"],
                "類別不符",
            )
        last[x["id"]] = x
        first_seen.setdefault(x["id"], x["chapter"])
    for x in delta:
        for e in x.get("related_entities", []):
            check(
                e in last and e.startswith("E") and first_seen[e] <= x["chapter"],
                "關聯實體不存在或尚未出現",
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
                check(r[2] == last[key]["status"], "伏筆狀態不符")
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


def verify(i, release=False, ack=()):
    p = current()
    m = load("state/manifest.json")
    check(
        1 <= i <= len(m["batches"])
        and all(p["L1"][str(j)] == "verified" for j in range(1, i))
        and p["L1"][str(i)] == "pending",
        "非下一批",
    )
    b = m["batches"][i - 1]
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
    warnings = []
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
            warnings.append(e)
            print("WARNING", e, count)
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
    check(not QUOTE.sub("", block).strip(), "引文格式錯誤")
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
        changes = {
            "accepted/L1_slices/" + key: checked,
            "state/rolling_state.md": s,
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
    print("published" if release else "checked", i, len(found), "quotes")
    return warnings


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("batch", type=int)
    parser.add_argument("--publish", action="store_true")
    parser.add_argument("--ack", nargs="*", default=[])
    args = parser.parse_args()
    try:
        verify(args.batch, args.publish, args.ack)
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
