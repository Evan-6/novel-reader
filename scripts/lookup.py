"""Read only the requested range, or verify supplementary quotations."""

import argparse
import codecs
import difflib

from core import (
    P,
    body,
    check,
    clean,
    current,
    digest,
    dump,
    lines,
    load,
    locate,
    original,
    publish,
    read,
    rows,
    validate_quote,
)
from preprocess import HEADER
from stages import QUOTES, arc
from verify_batch import ENTITY


def segment(file, start, end, encoding="utf8"):
    enc = codecs.lookup(encoding).name
    if enc == "utf-8-sig":
        enc = "utf-8"
    m = {
        "path": file,
        "sha": digest(P(file).read_bytes()),
        "encoding": enc,
        "chapters": [],
    }
    check(1 <= start <= end, "範圍錯誤")
    offset = 0
    count = 0
    for line in original(m).splitlines(True):
        s = line.strip().lstrip("\ufeff").strip()
        if HEADER.fullmatch(s):
            count += 1
            if count > end:
                break
            m["chapters"].append(
                {"start": offset, "end": offset + len(line), "spans": []}
            )
        if start <= count <= end and s:
            c = m["chapters"][-1]
            a = offset + line.index(s)
            c["spans"].append([a, a + len(s)])
            c["end"] = offset + len(line)
        offset += len(line)
    check(count >= end, "找不到指定章號")
    return m


def read_range(file, start, end, encoding):
    m = segment(file, start, end, encoding)
    for n in range(start, end + 1):
        print("Ch.", n)
        for _, s in body(m, n):
            print(s)


def quote(file, chapter, text, encoding):
    m = segment(file, chapter, chapter, encoding)
    q = locate(m, chapter, text)
    validate_quote(m, q)
    print(dump(q))


def entity(name):
    """依名稱或別名查實體索引，回傳 canonical 紀錄與歷史。"""
    records = rows(ENTITY)
    by_id = {}
    for x in records:
        by_id.setdefault(x["id"], []).append(x)
    key = clean(name)
    hits = [
        eid
        for eid, xs in by_id.items()
        if any(clean(a) == key for x in xs for a in [x["name"], *x["aliases"]])
    ]
    if not hits:
        names = sorted({a for x in records for a in [x["name"], *x["aliases"]]})
        candidates = [n for n in names if key in clean(n) or clean(n) in key]
        candidates += [
            n
            for n in difflib.get_close_matches(name, names, n=5)
            if n not in candidates
        ]
        data = {"found": False, "query": name, "candidates": candidates[:8]}
        print(f"查不到實體「{name}」")
        if candidates:
            print("相近名稱候選：" + "、".join(candidates[:8]))
        print(dump(data))
        return data
    out = []
    for eid in hits:
        xs = by_id[eid]
        aliases = []
        for x in xs:
            for a in [x["name"], *x["aliases"]]:
                if a not in aliases:
                    aliases.append(a)
        out.append(
            {
                "id": eid,
                "canonical": xs[-1],
                "first_chapter": xs[0]["chapter"],
                "aliases": aliases,
                "history": [
                    {
                        "chapter": x["chapter"],
                        "status": x["status"],
                        "name": x["name"],
                        "note": x["note"],
                    }
                    for x in xs
                ],
            }
        )
    data = {"found": True, "query": name, "entities": out}
    print(dump(data))
    return data


def supplement(i):
    p = current()
    m = load("state/manifest.json")
    a = arc(i, p)
    extra = rows("staging/extra.jsonl")
    qs = rows(QUOTES)
    out = []
    check(1 <= len(extra) <= 5, "補引文限 1–5 則")
    for x in extra:
        check(
            set(x) == {"chapter_id", "text", "speaker", "context", "purpose"}
            and all(
                isinstance(v, str) and v.strip()
                for k, v in x.items()
                if k != "chapter_id"
            )
            and x["context"] in ["正常", "反諷", "轉述"],
            "補引文格式不符",
        )
        n = x["chapter_id"]
        check(type(n) is int and a["start"] <= n <= a["end"], "超出本篇")
        q = locate(m, n, x["text"])
        validate_quote(m, q)
        b = next(b["id"] for b in m["batches"] if b["start"] <= n <= b["end"])
        check(all(t["start"] != q["start"] for t in qs + out), "引文已存在")
        seq = 1 + max(
            [int(t["id"].split("-")[1]) for t in qs + out if t["batch"] == b] or [0]
        )
        out.append({**x, **q, "batch": b, "id": f"Q{b:03}-{seq}", "supplement": True})
    publish({QUOTES: read(QUOTES) + lines(out)}, p)
    print(len(out), "verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    subs = parser.add_subparsers(required=True)
    for fn, name, fields in [
        (read_range, "range", ["file", "start", "end"]),
        (quote, "quote", ["file", "chapter", "text"]),
        (supplement, "supplement", ["i"]),
        (entity, "entity", ["name"]),
    ]:
        sub = subs.add_parser(name)
        sub.set_defaults(fn=fn)
        for field in fields:
            sub.add_argument(
                field, type=str if field in ("file", "text", "name") else int
            )
        if "file" in fields:
            sub.add_argument("--encoding", default="utf8")
    args = vars(parser.parse_args())
    args.pop("fn")(**args)
