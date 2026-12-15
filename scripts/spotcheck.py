"""語意抽查工具。

以固定種子從已驗收批次 deterministic 抽樣，產出複核 packet。
複核子代理逐項核對切片骨架與章節內容是否相符。
"""

import argparse
import random

from core import current, dump, load, read, rows, write
from stages import slice_path
from verify_batch import ENTITY, THREAD


def spotcheck(seed=0, count=3):
    p = current()
    m = load("state/manifest.json")
    done = [b for b in m["batches"] if p["L1"][str(b["id"])] == "verified"]
    picked = random.Random(seed).sample(done, min(count, len(done)))
    picked.sort(key=lambda b: b["id"])
    first = {}
    for f in (ENTITY, THREAD):
        for x in rows(f):
            first.setdefault(x["id"], x)
    items = []
    for b in picked:
        skeleton = read(slice_path(b["id"])).splitlines()[1]
        chapters = []
        for n in range(b["start"], b["end"] + 1):
            lines = read(f"chapters/ch_{n:04}.txt").splitlines()
            chapters.append(
                {
                    "chapter": n,
                    "title": m["chapters"][n - 1]["title"],
                    "first_line": lines[1][:80] if len(lines) > 1 else "",
                }
            )
        new_records = [
            x for x in first.values() if b["start"] <= x["chapter"] <= b["end"]
        ]
        items.append(
            {
                "batch": b["id"],
                "start": b["start"],
                "end": b["end"],
                "skeleton": skeleton,
                "chapters": chapters,
                "new_entities": [
                    x for x in new_records if x["record_type"] == "entity"
                ],
                "new_foreshadowing": [
                    x for x in new_records if x["record_type"] == "foreshadowing"
                ],
            }
        )
    packet = {
        "seed": seed,
        "count": len(items),
        "items": items,
        "brief": (
            "你是語意複核子代理。逐批核對切片骨架是否與章節標題、首行摘要"
            "及新增實體與伏筆相符。骨架提到的事件、人物去向與因果若與章節"
            "內容不符，逐項回報批號、章號與不符之處。相符就回報相符，"
            "不要重寫切片，不要讀本批以外的正文。"
        ),
    }
    write("staging/spotcheck_packet.json", dump(packet))
    print(
        len(items),
        "batches sampled with seed",
        seed,
        "to staging/spotcheck_packet.json",
    )
    return packet


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--count", type=int, default=3)
    args = parser.parse_args()
    spotcheck(args.seed, args.count)
