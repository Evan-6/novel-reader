import argparse
import codecs
import re
import shutil

from core import P, body, check, clean, current, digest, dump, load, original, write

HEADER = re.compile(
    r"^[ \t　\ufeff]*(?:#{1,6}\s*)?第\s*([0-9０-９零〇一二三四五六七八九十百千萬万兩两]+)\s*[章回節节](.*)$"
)


def number(s):
    if s.isdecimal():
        return int(s)
    s = (
        s.replace("〇", "零")
        .replace("两", "二")
        .replace("兩", "二")
        .replace("万", "萬")
    )
    total = val = 0
    for c in s:
        if c in "十百千萬":
            unit = 10 ** ("十百千萬".index(c) + 1)
            total = (total + val) * unit if unit == 10000 else total + (val or 1) * unit
            val = 0
        else:
            val = val * 10 + int(
                c if c.isdecimal() else "零一二三四五六七八九".index(c)
            )
    return total + val


def render(m, n):
    out = [
        f"### 第{n}章"
        + (" " + m["chapters"][n - 1]["title"] if m["chapters"][n - 1]["title"] else "")
    ]
    buf = ""
    for _, s in body(m, n):
        if re.fullmatch(r"[-—*＊=~～·…◆◇☆★※＿_─━•\s]{3,}", s):
            if buf:
                out.append(buf)
                buf = ""
            out.append(s)
            continue
        buf += s
        while len(buf) > 500:
            k = max(
                [i + 1 for i in range(299, 500) if buf[i] in "。！？；」』"] or [450]
            )
            out.append(buf[:k])
            buf = buf[k:]
    if buf:
        out.append(buf)
    return "\n".join(out) + "\n"


def groups(lengths):
    # Minimize size penalties over legal boundaries, including the tail.
    dp = [(0, 0)]
    for j in range(1, len(lengths) + 1):
        opts = []
        for i in range(max(0, j - 25), j):
            size = sum(lengths[i:j])
            penalty = max(0, 40000 - size, size - 55000)
            opts.append(
                (
                    dp[i][0]
                    + (1000000 * (17 - j + i) if j - i < 17 else 0)
                    + penalty
                    + abs(size - 47500) / 10,
                    i,
                )
            )
        dp.append(min(opts))
    result = []
    j = len(lengths)
    while j:
        i = dp[j][1]
        result.append((i + 1, j))
        j = i
    return result[::-1]


def append_import(m, cs, log, duplicates, gaps, empty, story_count):
    """連載增量追加。只切新增章節，不動已驗收產物與既有進度狀態。"""
    check(
        P("state/manifest.json").exists() and P("progress.json").exists(),
        "--append 需要既有匯入，請先一般匯入",
    )
    old = load("state/manifest.json")
    old.setdefault("exclude_title", [])
    old.setdefault("story_limit", None)
    for c in old["chapters"]:
        c.setdefault("story", True)
    old_count = len(old["chapters"])
    check(
        len(cs) >= old_count,
        "來源前段與既有 manifest 不一致，請使用獨立目錄或 --force（無驗收時）",
    )
    # 前段逐章核對章號、標題、正文標記、座標與閱讀本雜湊。
    # 座標也須一致，否則既有引文位置會失效。末章 end 可因後接新章而延伸。
    for n in range(1, old_count + 1):
        new = cs[n - 1]
        prev = old["chapters"][n - 1]
        same = (
            new["number"] == prev["number"]
            and new["title"] == prev["title"]
            and new.get("story", True) == prev.get("story", True)
            and new["start"] == prev["start"]
            and new["spans"] == prev["spans"]
            and (n == old_count or new["end"] == prev["end"])
            and digest(render(m, n).encode()) == prev.get("sha")
        )
        check(
            same,
            "來源前段與既有 manifest 不一致，請使用獨立目錄或 --force（無驗收時）",
        )
    progress = current()
    for folder in [
        "chapters",
        "batches",
        "staging",
        "accepted/L1_slices",
        "accepted/L1_5",
        "accepted/L2_arcs",
        "accepted/L3_master",
        "state",
        "index",
    ]:
        P(folder).mkdir(parents=True, exist_ok=True)
    sizes = []
    for n in range(1, old_count + 1):
        sizes.append(len(P(f"chapters/ch_{n:04}.txt").read_text(encoding="utf8")))
    new_chapters = []
    for n in range(old_count + 1, len(cs) + 1):
        c = cs[n - 1]
        check(
            c["spans"] or not c.get("story", True),
            f"Ch.{n} 無正文，請核對切章",
        )
        text = render(m, n)
        c["sha"] = digest(text.encode())
        sizes.append(len(text))
        new_chapters.append((n, text))
    chapters = [dict(c) for c in old["chapters"]]
    if old_count:
        chapters[-1]["end"] = cs[old_count - 1]["end"]
    chapters.extend(cs[old_count:])
    batches = [dict(b) for b in old["batches"]]
    new_batches = []
    if new_chapters:
        for a, b in groups(sizes[old_count:]):
            start = old_count + a
            end = old_count + b
            text = "".join(dict(new_chapters)[n] for n in range(start, end + 1))
            batch = {
                "id": len(batches) + 1,
                "start": start,
                "end": end,
                "size": len(text),
                "sha": digest(text.encode()),
            }
            batches.append(batch)
            new_batches.append((batch, text))
            if not (17 <= end - start + 1 <= 25 and 40000 <= len(text) <= 55000):
                log.append(
                    f"批次 {batch['id']} 篇幅例外 {end - start + 1}章 {len(text)}字元"
                )
    for n, text in new_chapters:
        write(f"chapters/ch_{n:04}.txt", text)
    for batch, text in new_batches:
        write(f"batches/batch_{batch['id']:03}.txt", text)
    m["chapters"] = chapters
    m["batches"] = batches
    write("state/chapter_anomalies.log", "\n".join(log) + "\n")
    write("state/manifest.json", dump(m))
    exceptions = [
        {"batch": b["id"], "chapters": b["end"] - b["start"] + 1, "size": b["size"]}
        for b in batches
        if not (17 <= b["end"] - b["start"] + 1 <= 25 and 40000 <= b["size"] <= 55000)
    ]
    report = {
        "chapters": len(chapters),
        "story_chapters": story_count,
        "non_story": [
            {"chapter": n, "title": c["title"]}
            for n, c in enumerate(chapters, 1)
            if not c.get("story", True)
        ],
        "duplicates": duplicates,
        "gaps": gaps,
        "empty_chapters": empty,
        "short_chapters": [
            {"chapter": n, "title": chapters[n - 1]["title"], "chars": sizes[n - 1]}
            for n in range(1, len(chapters) + 1)
            if chapters[n - 1].get("story", True) and sizes[n - 1] < 800
        ],
        "batches": len(batches),
        "batch_exceptions": exceptions,
    }
    write("state/source_report.json", dump(report))
    progress.setdefault("L1", {})
    for b in batches:
        progress["L1"].setdefault(str(b["id"]), "pending")
    for k, v in [("L1_5", "pending"), ("L2", {}), ("L3", "pending"), ("window_end", 0)]:
        progress.setdefault(k, v)
    write("progress.json", dump(progress))
    for f in [
        "index/entities.jsonl",
        "index/foreshadowing.jsonl",
        "index/quotes.jsonl",
        "accepted/L2_arcs/master_quotes_index.md",
        "state/rolling_state.md",
        "state/recap.md",
    ]:
        if not P(f).exists():
            write(
                f,
                "# Meta\n# Recap\n# Motifs\n# Active\n# Threads\n"
                if f.endswith("rolling_state.md")
                else "",
            )
    print(
        f"新增 {len(new_chapters)} 章、{len(new_batches)} 批，"
        f"總批數 {len(batches)}，總章數 {len(chapters)}，正文 {story_count} 章"
    )
    print(
        f"異常摘要：重號 {len(report['duplicates'])}、"
        f"缺號或跳號 {len(report['gaps'])}、"
        f"非正文 {len(report['non_story'])}、"
        f"異常短章 {len(report['short_chapters'])}、"
        f"批次例外 {len(report['batch_exceptions'])}，"
        "詳見 state/source_report.json"
    )
    return {
        "added_chapters": len(new_chapters),
        "added_batches": len(new_batches),
        "batches": len(batches),
    }


def prepare(
    file,
    encoding="utf8",
    limit=None,
    ad=None,
    exclude_title=None,
    story_limit=None,
    force=False,
    append=False,
):
    check(not (force and append), "--force 與 --append 不可同時使用")
    path = P(file).resolve().relative_to(P("raw").resolve())
    path = (P("raw") / path).as_posix()
    enc = codecs.lookup(encoding).name
    if enc == "utf-8-sig":
        enc = "utf-8"
    exclude = list(exclude_title or [])
    patterns = [re.compile(x) for x in exclude]
    m = {
        "path": path,
        "sha": digest(P(path).read_bytes()),
        "encoding": enc,
        "chapters": [],
        "batches": [],
        "ad": ad,
        "limit": limit,
        "exclude_title": exclude,
        "story_limit": story_limit,
    }
    raw = original(m)
    log = []
    duplicates = []
    gaps = []
    cs = m["chapters"]
    last = None
    seen = set()
    offset = 0
    story_count = 0
    for line in raw.splitlines(keepends=True):
        start = offset
        offset += len(line)
        s = line.strip().lstrip("\ufeff").strip()
        if not s:
            continue
        h = HEADER.fullmatch(s)
        if h:
            if limit and len(cs) >= limit:
                break
            if story_limit and story_count >= story_limit:
                break
            title = clean(h[2].strip())
            story = not any(x.search(title) for x in patterns)
            num = number(h[1])
            flag = (
                "重號"
                if num in seen
                else ("缺號或跳號" if last is not None and num != last + 1 else "")
            )
            entry = {"chapter": len(cs) + 1, "number": h[1], "title": title}
            if num in seen:
                duplicates.append(entry)
            elif last is not None and num != last + 1:
                gaps.append(entry)
            if not story:
                flag = (flag + " 非正文").strip()
            log.append(f"{len(cs) + 1} 原章號 {h[1]} {flag}")
            seen.add(num)
            last = num
            story_count += story
            cs.append(
                {
                    "start": start,
                    "end": offset,
                    "number": h[1],
                    "title": title,
                    "story": story,
                    "spans": [],
                }
            )
        elif not cs:
            log.append(f"章前略過 @{start}")
        else:
            cs[-1]["end"] = offset
            if (
                re.match(r"(?i)^p\.?\s*s\.?\s*[:：]", s)
                or re.match(r"(?i)^(?:https?://|www\.)\S+$", s)
                or (ad and re.search(ad, s))
            ):
                log.append(f"{len(cs)} PS/廣告 @{start}")
                continue
            a = start + line.index(s)
            cs[-1]["spans"].append([a, a + len(s)])
    check(cs and (limit is None or len(cs) == limit), "找不到章節或上限超出來源")
    empty = []
    for n, c in enumerate(cs, 1):
        if not c["spans"] and c.get("story", True):
            c["story"] = False
            empty.append({"chapter": n, "title": c["title"]})
            log.append(f"{n} 空章自動標記非正文 {c['title']}")
    story_count = sum(1 for c in cs if c.get("story", True))
    check(
        story_limit is None or story_count == story_limit,
        "正文章數上限超出來源或範圍內含空章，請調整上限",
    )
    if append:
        return append_import(m, cs, log, duplicates, gaps, empty, story_count)
    if force:
        if P("progress.json").exists():
            old_progress = load("progress.json")
            check(
                not any(v == "verified" for v in old_progress.get("L1", {}).values()),
                "已有已驗收批次，--force 拒絕覆寫，請使用獨立書目錄",
            )
        for target in [
            "progress.json",
            "state",
            "chapters",
            "batches",
            "index",
            "staging",
            "accepted",
        ]:
            path = P(target)
            if path.is_dir():
                shutil.rmtree(path)
            elif path.exists():
                path.unlink()
    p = current() if P("progress.json").exists() else {}
    if P("state/manifest.json").exists():
        old = load("state/manifest.json")
        # 舊 manifest 沒有非正文欄位，缺欄位視為未排除、正文計數未啟用。
        old.setdefault("exclude_title", [])
        old.setdefault("story_limit", None)
        for c in old["chapters"]:
            c.setdefault("story", True)
        check(
            all(m[k] == old[k] for k in m if k not in ("batches", "chapters")),
            "來源或範圍已變更，請使用獨立書目錄",
        )
    for folder in [
        "chapters",
        "batches",
        "staging",
        "accepted/L1_slices",
        "accepted/L1_5",
        "accepted/L2_arcs",
        "accepted/L3_master",
        "state",
        "index",
    ]:
        P(folder).mkdir(parents=True, exist_ok=True)
    sizes = []
    for n, c in enumerate(cs, 1):
        check(
            c["spans"] or not c.get("story", True),
            f"Ch.{n} 無正文，請核對切章",
        )
        text = render(m, n)
        c["sha"] = digest(text.encode())
        sizes.append(len(text))
        write(f"chapters/ch_{n:04}.txt", text)
    exceptions = []
    for i, (a, b) in enumerate(groups(sizes), 1):
        text = "".join(
            P(f"chapters/ch_{n:04}.txt").read_text(encoding="utf8")
            for n in range(a, b + 1)
        )
        m["batches"].append(
            {
                "id": i,
                "start": a,
                "end": b,
                "size": len(text),
                "sha": digest(text.encode()),
            }
        )
        if not (17 <= b - a + 1 <= 25 and 40000 <= len(text) <= 55000):
            log.append(f"批次 {i} 篇幅例外 {b - a + 1}章 {len(text)}字元")
            exceptions.append({"batch": i, "chapters": b - a + 1, "size": len(text)})
        p.setdefault("L1", {}).setdefault(str(i), "pending")
    if P("state/manifest.json").exists():
        check(old == m, "批次劃分改變，請另建書目錄")
    for b in m["batches"]:
        write(
            f"batches/batch_{b['id']:03}.txt",
            "".join(
                P(f"chapters/ch_{n:04}.txt").read_text(encoding="utf8")
                for n in range(b["start"], b["end"] + 1)
            ),
        )
    write("state/chapter_anomalies.log", "\n".join(log) + "\n")
    write("state/manifest.json", dump(m))
    report = {
        "chapters": len(cs),
        "story_chapters": story_count,
        "non_story": [
            {"chapter": n, "title": c["title"]}
            for n, c in enumerate(cs, 1)
            if not c.get("story", True)
        ],
        "duplicates": duplicates,
        "gaps": gaps,
        "empty_chapters": empty,
        "short_chapters": [
            {"chapter": n, "title": cs[n - 1]["title"], "chars": sizes[n - 1]}
            for n in range(1, len(cs) + 1)
            if cs[n - 1].get("story", True) and sizes[n - 1] < 800
        ],
        "batches": len(m["batches"]),
        "batch_exceptions": exceptions,
    }
    write("state/source_report.json", dump(report))
    for k, v in [("L1_5", "pending"), ("L2", {}), ("L3", "pending"), ("window_end", 0)]:
        p.setdefault(k, v)
    write("progress.json", dump(p))
    for f in [
        "index/entities.jsonl",
        "index/foreshadowing.jsonl",
        "index/quotes.jsonl",
        "accepted/L2_arcs/master_quotes_index.md",
        "state/rolling_state.md",
        "state/recap.md",
    ]:
        if not P(f).exists():
            write(
                f,
                "# Meta\n# Recap\n# Motifs\n# Active\n# Threads\n"
                if f.endswith("rolling_state.md")
                else "",
            )
    print(
        len(cs),
        "chapters",
        story_count,
        "story",
        len(m["batches"]),
        "batches",
    )
    print(
        f"異常摘要：重號 {len(report['duplicates'])}、"
        f"缺號或跳號 {len(report['gaps'])}、"
        f"非正文 {len(report['non_story'])}、"
        f"異常短章 {len(report['short_chapters'])}、"
        f"批次例外 {len(report['batch_exceptions'])}，"
        "詳見 state/source_report.json"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("file")
    parser.add_argument("--encoding", default="utf8")
    parser.add_argument("--limit", type=int, help="輸入順序章數上限，含非正文")
    parser.add_argument("--ad")
    parser.add_argument(
        "--exclude-title",
        action="append",
        metavar="REGEX",
        help="章名符合此正則者標記為非正文，可重複指定",
    )
    parser.add_argument(
        "--story-limit",
        type=int,
        help="正文章數上限，非正文章節不計入",
    )
    parser.add_argument(
        "--append",
        action="store_true",
        help="連載增量追加，只切新增章節並延伸批次，不動已驗收產物",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="無已驗收批次時清除舊匯入產物並重新匯入，有已驗收批次時拒絕",
    )
    prepare(**vars(parser.parse_args()))
