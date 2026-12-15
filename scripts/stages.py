import argparse
import re

from core import (
    P,
    batch_text,
    check,
    current,
    digest,
    dump,
    load,
    publish,
    read,
    rows,
    validate_quote,
    write,
)
from verify_batch import ENTITY, QUOTES, THREAD, archive

MASTER = "accepted/L2_arcs/master_quotes_index.md"
ARCS = "accepted/L1_5/arcs.md"
MEMORY_PACK = "staging/memory_pack.md"
# 記憶包卡片上限。80 張約一萬字，夠涵蓋當前篇章人物與未解線索，
# 再多會稀釋閱讀子代理注意力，省略部分改用 lookup 按需查詢。
MEMORY_ENTITY_LIMIT = 80
MEMORY_THREAD_LIMIT = 80
# 未解伏筆最新紀錄距離派發起始章超過此章數即休眠，約 15 批。
# 休眠伏筆不列清單進記憶包，避免上千條索引提示撐爆上下文。
# 組裝時以本批原文掃描休眠實體名稱與別名，命中才自動喚醒。
MEMORY_THREAD_DORMANT_CHAPTERS = 300


def slice_path(i):
    return f"accepted/L1_slices/L1_batch_{i:03}.md"


def arc_path(i):
    return f"accepted/L2_arcs/arc_{i:02}.md"


def read_segments(total_lines):
    return [{"offset": offset, "limit": 40} for offset in range(1, total_lines + 1, 40)]


def dormant_thread(thread, start_chapter):
    return (
        start_chapter is not None
        and start_chapter - thread["chapter"] > MEMORY_THREAD_DORMANT_CHAPTERS
    )


def entity_names(rows_):
    names = []
    for x in rows_:
        for name in [x["name"], *x["aliases"]]:
            if len(name) >= 2 and name not in names:
                names.append(name)
    return names


def memory_pack(
    active_ids,
    entity_rows,
    thread_rows,
    batch=None,
    start_chapter=None,
    source_text="",
):
    """從 index 組裝派發記憶包，人物與伏筆狀態不靠 rolling state 維護。

    實體卡取 active_entities 每個實體的最新紀錄，伏筆卡只取未解與
    部分回收者。最新紀錄距離派發起始章超過
    MEMORY_THREAD_DORMANT_CHAPTERS 章的伏筆與實體視為休眠，不列清單。
    組裝前以本批原文掃描休眠實體名稱與別名，命中者自動喚醒，
    其綁定的休眠伏筆連帶喚醒，喚醒者優先序最高但仍受卡片上限約束。
    其餘休眠伏筆只留一行統計，靠 lookup 按需查詢。
    """
    entities = {}
    for x in entity_rows:
        entities.setdefault(x["id"], []).append(x)
    threads = {}
    for x in thread_rows:
        threads.setdefault(x["id"], []).append(x)
    open_threads = [
        xs[-1] for xs in threads.values() if xs[-1]["status"] in ("未解", "部分回收")
    ]
    active_threads = [t for t in open_threads if not dormant_thread(t, start_chapter)]
    dormant_threads = [t for t in open_threads if dormant_thread(t, start_chapter)]
    # 休眠實體：綁定休眠伏筆者，或最新紀錄久未更新且不在現役清單者。
    # 以本批原文掃描其名稱與別名，命中即喚醒，原文不寫進記憶包。
    dormant_bound = {e for t in dormant_threads for e in t["related_entities"]}
    stale = {
        e
        for e, xs in entities.items()
        if e not in active_ids
        and start_chapter is not None
        and start_chapter - xs[-1]["chapter"] > MEMORY_THREAD_DORMANT_CHAPTERS
    }
    awakened_entities = {
        e
        for e in dormant_bound | stale
        if e in entities
        and any(name in source_text for name in entity_names(entities[e]))
    }
    awakened_threads = [
        t
        for t in dormant_threads
        if any(e in awakened_entities for e in t["related_entities"])
    ]
    bound = {e for t in active_threads for e in t["related_entities"]}
    candidates = [e for e in active_ids if e in entities]
    for e in awakened_entities:
        if e not in candidates:
            candidates.append(e)
    candidates.sort(
        key=lambda e: (
            e in awakened_entities,
            e in bound,
            entities[e][-1]["chapter"],
        ),
        reverse=True,
    )
    selected = candidates[:MEMORY_ENTITY_LIMIT]
    omitted_entities = len(candidates) - len(selected)
    shown_threads = sorted(
        awakened_threads, key=lambda t: t["chapter"], reverse=True
    ) + sorted(active_threads, key=lambda t: t["chapter"], reverse=True)
    omitted_threads = max(0, len(shown_threads) - MEMORY_THREAD_LIMIT)
    shown_threads = shown_threads[:MEMORY_THREAD_LIMIT]
    shown_awakened = sum(1 for t in shown_threads if t in awakened_threads)
    remaining_dormant = len(dormant_threads) - shown_awakened

    lines = [
        f"# 派發記憶包 Batch {batch:03}" if batch else "# 派發記憶包",
        (
            "由 index 自動組裝。人物與伏筆狀態以本檔卡片為準，"
            "rolling state 只看局勢總覽與未解線索。"
        ),
        "",
        "## 現役實體",
    ]
    for e in selected:
        xs = entities[e]
        last = xs[-1]
        aliases = []
        for x in xs:
            for a in x["aliases"]:
                if a not in aliases and a != last["name"]:
                    aliases.append(a)
        alias = f"，別名 {'、'.join(aliases)}" if aliases else ""
        lines.append(
            f"- {e} {last['name']}（{last['category']}，{last['status']}{alias}）"
            f"首見 Ch. {xs[0]['chapter']}，最新 Ch. {last['chapter']}：{last['note']}"
        )
    lines += ["", "## 未解伏筆"]
    for t in shown_threads:
        xs = threads[t["id"]]
        related = "、".join(
            f"{e} {entities[e][-1]['name']}" if e in entities else e
            for e in t["related_entities"]
        )
        lines.append(
            f"- {t['id']} {t['title']} [{t['status']}] 埋設 Ch. {xs[0]['chapter']}，"
            f"最新 Ch. {t['chapter']}，關聯 {related}：{t['note']}"
        )
    if dormant_threads:
        lines += [
            "",
            (
                f"休眠伏筆 {remaining_dormant} 條未列入，"
                f"本批命中已自動喚醒 {shown_awakened} 條，"
                "其餘用 uv run scripts/lookup.py entity 名稱 查。"
            ),
        ]
    if omitted_entities or omitted_threads:
        lines += [
            "",
            (
                f"省略實體 {omitted_entities} 個、伏筆 {omitted_threads} 條。"
                "需要時用 uv run scripts/lookup.py entity 名稱 查詢，"
                "不要整份 grep index。"
            ),
        ]
    write(MEMORY_PACK, "\n".join(lines) + "\n")
    return {
        "path": MEMORY_PACK,
        "entities": len(selected),
        "threads": len(shown_threads),
        "omitted_entities": omitted_entities,
        "omitted_threads": omitted_threads,
        "dormant_threads": remaining_dormant,
        "awakened_threads": shown_awakened,
        "awakened_entities": len([e for e in selected if e in awakened_entities]),
    }


def verified(m, p):
    n = 0
    for b in m["batches"]:
        if p["L1"][str(b["id"])] != "verified":
            break
        n = b["end"]
    return n


def status():
    p = current()
    m = load("state/manifest.json")
    end = verified(m, p)
    pending = next((b for b in m["batches"] if b["start"] > end), None)
    print(
        dump(
            {
                "chapters": len(m["chapters"]),
                "verified_through": end,
                "next": (
                    {**pending, "status": p["L1"][str(pending["id"])]}
                    if pending
                    else None
                ),
                "window_due": end > p["window_end"]
                and (end - p["window_end"] >= 300 or end == len(m["chapters"])),
                "L2": p["L2"],
                "L3": p["L3"],
            }
        )
    )


def dispatch(print_output=True):
    """印出下一批 L1 的派發參數，調度者不必再從文件拼參數。"""
    p = current()
    m = load("state/manifest.json")
    end = verified(m, p)
    pending = next(
        (b for b in m["batches"] if p["L1"][str(b["id"])] != "verified"), None
    )
    if pending is None:
        data = {
            "next": None,
            "verified_through": end,
            "window_due": end > p["window_end"]
            and (end - p["window_end"] >= 300 or end == len(m["chapters"])),
        }
        if print_output:
            print(dump(data))
        return data
    i = pending["id"]
    story_no = {}
    count = 0
    for n, c in enumerate(m["chapters"], 1):
        if c.get("story", True):
            count += 1
            story_no[n] = count
    span = range(pending["start"], pending["end"] + 1)
    entity_rows = rows(ENTITY)
    thread_rows = rows(THREAD)
    latest = {x["id"]: x for x in entity_rows}
    active_ids = []
    in_active = False
    for line in read("state/rolling_state.md").splitlines():
        if line.startswith("# "):
            in_active = line == "# Active"
        elif in_active:
            hit = re.match(r"- (E\d{3,}) ", line)
            if hit:
                active_ids.append(hit[1])
    # 綁定活躍未解或部分回收伏筆的實體強制保留，避免精簡狀態後造新 ID。
    # 休眠伏筆綁定的實體不再強制保留，除非已在 rolling state Active。
    thread_latest = {x["id"]: x for x in thread_rows}
    for thread in thread_latest.values():
        if thread["status"] in ("未解", "部分回收") and not dormant_thread(
            thread, pending["start"]
        ):
            for e in thread["related_entities"]:
                if e not in active_ids:
                    active_ids.append(e)
    active_entities = [
        {
            "id": e,
            "name": latest[e]["name"],
            "aliases": latest[e]["aliases"],
            "category": latest[e]["category"],
            "status": latest[e]["status"],
        }
        for e in active_ids
        if e in latest
    ]
    source_text = read(f"batches/batch_{i:03}.txt")
    pack = memory_pack(
        active_ids,
        entity_rows,
        thread_rows,
        batch=i,
        start_chapter=pending["start"],
        source_text=source_text,
    )
    batch_lines = len(source_text.splitlines())
    segments = read_segments(batch_lines)
    story_span = [story_no[n] for n in span if n in story_no]
    non_story = [n for n in span if n not in story_no]
    data = {
        "next": {
            "stage": "L1",
            "batch": i,
            "status": p["L1"][str(i)],
            "start": pending["start"],
            "end": pending["end"],
            "story_start": story_span[0] if story_span else None,
            "story_end": story_span[-1] if story_span else None,
            "non_story_chapters": non_story,
            "active_entities": active_entities,
            "memory_pack": pack,
            "spoiler_cap_chapter": pending["end"],
            "prompt": "prompts/L1_subagent_prompt.md",
            "read": [
                "state/rolling_state.md",
                MEMORY_PACK,
                f"batches/batch_{i:03}.txt",
            ],
            "read_segments": segments,
            "write": [
                f"staging/L1_batch_{i:03}.md",
                "staging/rolling_state.next.md",
                "staging/index_delta.jsonl",
            ],
            "verify_command": (
                f"uv run scripts/verify_batch.py {i} --selfcheck"
                f" && uv run scripts/verify_batch.py {i}"
            ),
            "publish_command": f"uv run scripts/verify_batch.py {i} --fix --publish",
        }
    }
    note = (
        f"Ch. {'、'.join(str(n) for n in non_story)} 為非正文章節，"
        "只確認存在，不計入劇情、人物、伏筆或索引。"
        if non_story
        else ""
    )
    data["next"]["brief"] = (
        f"你是 L1 閱讀子代理，只做 Batch {i:03}，"
        f"規範章號 Ch. {pending['start']} - {pending['end']}。{note}"
        "固定三輪。第一輪平行讀入 prompts/L1_subagent_prompt.md、"
        f"state/rolling_state.md、{MEMORY_PACK} 與 batch 檔共 {batch_lines} 行，"
        f"分 {len(segments)} 段，"
        f"offset {'、'.join(str(s['offset']) for s in segments)}，limit 均為 40。"
        "人物與伏筆狀態以記憶包卡片為準，rolling state 只看局勢總覽。"
        "實體 ID 優先沿用派發資料 active_entities 的清單，"
        "查不到才跑 uv run scripts/lookup.py entity 名稱，不要整份 grep index。"
        "第二輪一次寫完三個 staging 候選檔。"
        f"第三輪跑 uv run scripts/verify_batch.py {i} --selfcheck 並修正剩餘問題。"
        f"劇透上限 Ch. {pending['end']}，禁止逐行逐章重讀 batch，不執行 publish。"
        "完成後回報已讀章號與 batch 檔最後行號，並附 verify --selfcheck 原始輸出尾段，"
        "統計以 verify 輸出為準，不貼正文。"
    )
    if print_output:
        print(dump(data))
    return data


def recap():
    """從既有 accepted slices 重建 state/recap.md，供舊書目錄補建。"""
    m = load("state/manifest.json")
    parts = []
    for b in m["batches"]:
        path = slice_path(b["id"])
        if not P(path).exists():
            continue
        title_line, skeleton_line = read(path).splitlines()[:2]
        parts.append(
            f"## Batch {b['id']:03} Ch. {b['start']} - {b['end']}\n"
            + title_line
            + "\n"
            + skeleton_line
            + "\n"
        )
    write("state/recap.md", "\n".join(parts))
    print(len(parts), "batches in state/recap.md")
    return len(parts)


def window():
    p = current()
    m = load("state/manifest.json")
    end = verified(m, p)
    check(
        end > p["window_end"]
        and (end - p["window_end"] >= 300 or end == len(m["chapters"])),
        "未達分篇視窗",
    )
    start = 1 + max(
        [a["end"] for a in p.get("arcs", []) if a["status"] == "final"] or [0]
    )
    parts = [f"Ch. {start} - {end}"]
    for b in m["batches"]:
        if b["start"] <= end and b["end"] >= start:
            parts.append("\n".join(read(slice_path(b["id"])).splitlines()[:3]))
    write("staging/window.md", "\n\n".join(parts))


def arcs():
    p = current()
    m = load("state/manifest.json")
    end = verified(m, p)
    window()
    table = read("staging/arcs.md")
    old = [a for a in p.get("arcs", []) if a["status"] == "final"]
    result = []
    start = 1
    for row in table.strip().splitlines()[2:]:
        cells = [s.strip() for s in row.strip().strip("|").split("|")]
        check(len(cells) == 5 and all(cells), "分篇表欄位錯誤")
        name, span, reason, conflict, status = cells
        i = len(result) + 1
        r = re.fullmatch(r"Ch\. (\d+) - (\d+)", span)
        check(
            name.startswith(f"Arc {i:02}・")
            and r
            and int(r[1]) == start
            and start <= int(r[2]) <= end,
            "分篇編號或區間不連續",
        )
        stop = int(r[2])
        check(
            status == "final" or (status == "provisional" and stop == end),
            "未定篇只限末段",
        )
        a = {
            "id": i,
            "name": name,
            "start": start,
            "end": stop,
            "status": status,
            "reason": reason,
            "conflict": conflict,
        }
        result.append(a)
        start = stop + 1
        if status == "final":
            p["L2"].setdefault(str(i), "pending")
    check(start == end + 1 and result[: len(old)] == old, "視窗不完整或已定篇章被改動")
    p.update(arcs=result, window_end=end, L1_5="verified")
    publish({ARCS: table}, p)


def bounded(start, end):
    m = load("state/manifest.json")
    p = current()
    check(1 <= start <= end <= len(m["chapters"]), "範圍越界")
    pieces = []
    partial = []
    for b in m["batches"]:
        i = b["id"]
        lo = max(start, b["start"])
        hi = min(end, b["end"])
        if hi < lo:
            continue
        if lo == b["start"] and hi == b["end"] and p["L1"][str(i)] == "verified":
            pieces.append(read(slice_path(i)))
        else:
            partial.append([lo, hi])
    idx = [x for f in (ENTITY, THREAD) for x in rows(f) if x["chapter"] <= end]
    qs = [q for q in rows(QUOTES) if start <= q["chapter_id"] <= end]
    for q in qs:
        validate_quote(m, q)
        if m["batches"][q["batch"] - 1]["end"] > end:
            for field in ("speaker", "context", "purpose"):
                q.pop(field, None)
    return {
        "start": start,
        "end": end,
        "index": idx,
        "quotes": qs,
        "slices": pieces,
        "reread": partial,
    }


def arc(i, p):
    check(
        1 <= i <= len(p["arcs"])
        and p["L2"].get(str(i)) == "pending"
        and all(p["L2"][str(j)] == "verified" for j in range(1, i)),
        "非下一個 final 篇章",
    )
    return p["arcs"][i - 1]


def packet(i):
    p = current()
    a = arc(i, p)
    data = bounded(a["start"], a["end"])
    data.update(
        name=a["name"],
        previous=read(arc_path(i - 1)) if i > 1 else "",
        master=read(MASTER),
    )
    write(f"staging/packet_{i:02}.json", dump(data))


def finish(i):
    p = current()
    m = load("state/manifest.json")
    a = arc(i, p)
    report = read(f"staging/arc_{i:02}.md")
    check(
        report.startswith(
            f"## 篇章分析：{a['name']}（Ch. {a['start']} - {a['end']}）\n"
        )
        and re.findall(r"^### (\d+)\.", report, re.MULTILINE) == list("12345"),
        "篇章格式錯誤",
    )
    for x, y in re.findall(r"Ch\.\s*(\d+)(?:\s*[-–]\s*(\d+))?", report):
        check(1 <= int(x) <= int(y or x) <= a["end"], "篇章錨點超界")
    qs = {q["id"]: q for q in rows(QUOTES) if a["start"] <= q["chapter_id"] <= a["end"]}
    selected = []

    def insert(r):
        key = r[1]
        check(key in qs and key not in selected, "引文重複或越界")
        q = qs[key]
        validate_quote(m, q)
        selected.append(key)
        return f"- 「{q['text']}」（Ch. {q['chapter_id']}｜L1_batch_{q['batch']:03}｜{key}｜{r[2]}）"

    body, tail = report.split("### 5.", 1)
    title, items = tail.split("\n", 1)
    pattern = r"^- \{\{(Q\d+-\d+)\}\} (.+)$"
    check(
        not re.sub(pattern, "", items, flags=re.MULTILINE).strip(), "精選引文格式錯誤"
    )
    items = re.sub(pattern, insert, items, flags=re.MULTILINE)
    check(3 <= len(selected) <= 5, "精選 3–5 句")
    report = body + "### 5." + title + "\n" + items
    last = {x["id"]: x for f in (ENTITY, THREAD) for x in rows(f)}
    s = archive(read("state/rolling_state.md"), last, {}, m, 0, True)
    p["L2"][str(i)] = "verified"
    publish(
        {
            arc_path(i): report,
            MASTER: read(MASTER) + "\n## " + a["name"] + "\n" + items + "\n",
            "state/rolling_state.md": s,
        },
        p,
    )


def merge():
    p = current()
    m = load("state/manifest.json")
    check(
        p["window_end"] == len(m["chapters"])
        and all(p["L2"].get(str(a["id"])) == "verified" for a in p["arcs"]),
        "仍有未完成篇章",
    )
    parts = [read(arc_path(a["id"])) for a in p["arcs"]]
    parts.extend(read(f) for f in sorted(P("accepted/L3_master").glob("topic_*.md")))
    p["L3"] = "verified"
    publish({"accepted/L3_master/master_arc_analysis.md": "\n\n".join(parts)}, p)


def search(start, end, word):
    m = load("state/manifest.json")
    check(1 <= start <= end <= len(m["chapters"]), "範圍越界")
    for b in m["batches"]:
        if b["end"] < start or b["start"] > end:
            continue
        text = batch_text(m, b)
        for n in range(max(start, b["start"]), min(end, b["end"]) + 1):
            s = read(f"chapters/ch_{n:04}.txt")
            check(
                digest(s.encode()) == m["chapters"][n - 1]["sha"] and s in text,
                "章檔已變更",
            )
            for line in s.splitlines():
                if word in line:
                    print(n, line)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    subs = parser.add_subparsers(required=True)
    for fn, params in [
        (status, []),
        (dispatch, []),
        (recap, []),
        (window, []),
        (arcs, []),
        (packet, ["i"]),
        (finish, ["i"]),
        (merge, []),
        (search, ["start", "end", "word"]),
        (
            lambda start, end: write("staging/bounded.json", dump(bounded(start, end))),
            ["start", "end"],
        ),
    ]:
        name = {"<lambda>": "bounded", "dispatch": "next"}.get(fn.__name__, fn.__name__)
        sub = subs.add_parser(name)
        sub.set_defaults(fn=fn)
        for name in params:
            sub.add_argument(name, type=str if name == "word" else int)
    args = vars(parser.parse_args())
    args.pop("fn")(**args)
