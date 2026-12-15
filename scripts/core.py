import hashlib
import json
import os
import re
import sys
from functools import lru_cache
from pathlib import Path as P

from opencc import OpenCC

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
cc = OpenCC("s2t")
quotes = str.maketrans("“”‘’", "「」『』")


def check(ok, msg):
    if not ok:
        raise ValueError(msg)


def read(path):
    return P(path).read_bytes().decode("utf8")


def load(path):
    return json.loads(read(path))


def dump(data):
    return json.dumps(data, ensure_ascii=False, indent=2) + "\n"


def lines(data):
    return "".join(json.dumps(x, ensure_ascii=False) + "\n" for x in data)


def rows(path):
    return [json.loads(x) for x in read(path).splitlines()]


def digest(b):
    return hashlib.sha256(b).hexdigest()


def write(path, data):
    p = P(path)
    p.parent.mkdir(parents=True, exist_ok=True)
    tmp = p.with_name(p.name + ".tmp")
    tmp.write_bytes(data.encode())
    os.replace(tmp, p)


def publish(changes, progress):
    check(not P(".transaction").exists(), "先執行 uv run scripts/core.py recover")
    changes["progress.json"] = dump(progress)
    write(".transaction", dump(changes))
    recover()


def recover():
    for path, data in load(".transaction").items():
        check(
            path == "progress.json"
            or (
                re.match(r"^(accepted|state|index)/", path)
                and ".." not in P(path).parts
            ),
            "invalid transaction",
        )
        write(path, data)
    P(".transaction").unlink()


def current():
    check(not P(".transaction").exists(), "先執行 uv run scripts/core.py recover")
    return load("progress.json")


@lru_cache(maxsize=2)
def source(path, sha, encoding):
    b = P(path).read_bytes()
    check(digest(b) == sha, "來源已變更，請核對版本")
    return b.decode(encoding)


def original(m):
    return source(m["path"], m["sha"], m["encoding"])


def clean(s):
    return cc.convert(s.translate(quotes))


def compact(s, offset=0):
    chars = []
    pos = []
    for x in re.finditer(r"\.{3}|…|\S", s.translate(quotes)):
        v = x.group()
        for c in "..." if v == "…" else v:
            chars.append(c)
            pos.append((offset + x.start(), offset + x.end()))
    return "".join(chars), pos


def body(m, n):
    c = m["chapters"][n - 1]
    raw = original(m)
    for a, b in c["spans"]:
        s = clean(raw[a:b])
        check(len(s) == b - a, "s2t 長度變動，無法安全對齊")
        yield a, s


def locate(m, n, text):
    raw = original(m)
    parts = []
    loc = []
    prev = None
    for a, s in body(m, n):
        if prev is not None and raw[prev:a].strip():
            parts.append("\0")
            loc.append(None)
        t, p = compact(s, a)
        parts.append(t)
        loc.extend(p)
        prev = a + len(s)
    hay = "".join(parts)
    key = compact(text)[0]
    i = hay.find(key)
    check(
        key and "\0" not in key and i >= 0 and hay.find(key, i + 1) < 0,
        f"Ch.{n} 引文無法唯一定位，請重抽或延長",
    )
    j = i + len(key) - 1
    a, b = loc[i][0], loc[j][1]
    check(
        (i == 0 or loc[i - 1] != loc[i])
        and (j + 1 == len(loc) or loc[j + 1] != loc[j]),
        "省略號不完整",
    )
    return {"chapter_id": n, "start": a, "end": b, "text": raw[a:b]}


def validate_quote(m, q):
    c = m["chapters"][q["chapter_id"] - 1]
    a, b = q["start"], q["end"]
    check(
        c["start"] <= a < b <= c["end"] and original(m)[a:b] == q["text"],
        "引文座標錯誤",
    )


def batch_text(m, b):
    s = read(f"batches/batch_{b['id']:03}.txt")
    check(digest(s.encode()) == b["sha"], "批次檔已變更")
    return s


if __name__ == "__main__":
    check(sys.argv[1:] == ["recover"], "core.py recover")
    recover()
