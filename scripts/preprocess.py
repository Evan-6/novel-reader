import argparse
import codecs
import re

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


def prepare(file, encoding="utf8", limit=None, ad=None):
    path = P(file).resolve().relative_to(P("raw").resolve())
    path = (P("raw") / path).as_posix()
    enc = codecs.lookup(encoding).name
    if enc == "utf-8-sig":
        enc = "utf-8"
    m = {
        "path": path,
        "sha": digest(P(path).read_bytes()),
        "encoding": enc,
        "chapters": [],
        "batches": [],
        "ad": ad,
        "limit": limit,
    }
    raw = original(m)
    log = []
    cs = m["chapters"]
    last = None
    seen = set()
    offset = 0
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
            num = number(h[1])
            flag = (
                "重號"
                if num in seen
                else ("缺號或跳號" if last is not None and num != last + 1 else "")
            )
            log.append(f"{len(cs) + 1} 原章號 {h[1]} {flag}")
            seen.add(num)
            last = num
            cs.append(
                {
                    "start": start,
                    "end": offset,
                    "number": h[1],
                    "title": clean(h[2].strip()),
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
    p = current() if P("progress.json").exists() else {}
    if P("state/manifest.json").exists():
        old = load("state/manifest.json")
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
        check(c["spans"], f"Ch.{n} 無正文，請核對切章")
        text = render(m, n)
        c["sha"] = digest(text.encode())
        sizes.append(len(text))
        write(f"chapters/ch_{n:04}.txt", text)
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
    for k, v in [("L1_5", "pending"), ("L2", {}), ("L3", "pending"), ("window_end", 0)]:
        p.setdefault(k, v)
    write("progress.json", dump(p))
    for f in [
        "index/entities.jsonl",
        "index/foreshadowing.jsonl",
        "index/quotes.jsonl",
        "accepted/L2_arcs/master_quotes_index.md",
        "state/rolling_state.md",
    ]:
        if not P(f).exists():
            write(
                f,
                "# Meta\n# Recap\n# Motifs\n# Active\n# Threads\n"
                if f.startswith("state")
                else "",
            )
    print(len(cs), "chapters", len(m["batches"]), "batches")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("file")
    parser.add_argument("--encoding", default="utf8")
    parser.add_argument("--limit", type=int)
    parser.add_argument("--ad")
    prepare(**vars(parser.parse_args()))
