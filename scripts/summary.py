import argparse
import re
import sys

from core import check, current, dump, load, read, write

PLAN = "staging/summary_plan.json"
SUMMARY = "accepted/summary.md"
CJK = re.compile(r"[㐀-䶿一-鿿豈-﫿\U00020000-\U0002fa1f]")
HEADING = re.compile(r"^## Ch\. (\d+)\s*[-–]\s*(\d+)\s*$", re.MULTILINE)


def plan(chapters_per_segment=10, words_per_segment=500, tolerance=0.1):
    """依已驗收批次覆蓋的正文章節切段，產出 staging/summary_plan.json。"""
    check(chapters_per_segment >= 1, "每段章數至少 1")
    check(words_per_segment >= 1, "每段字數至少 1")
    check(0 <= tolerance < 1, "容差須在 0 與 1 之間")
    m = load("state/manifest.json")
    p = current()
    verified = [b for b in m["batches"] if p["L1"].get(str(b["id"])) == "verified"]
    covered = set()
    for b in verified:
        covered.update(range(b["start"], b["end"] + 1))
    story = [
        n
        for n, c in enumerate(m["chapters"], 1)
        if c.get("story", True) and n in covered
    ]
    check(story, "尚無已驗收正文章節，先完成至少一批 L1")
    segments = []
    for i in range(0, len(story), chapters_per_segment):
        part = story[i : i + chapters_per_segment]
        target = round(words_per_segment * len(part) / chapters_per_segment)
        segments.append(
            {
                "segment": len(segments) + 1,
                "start": part[0],
                "end": part[-1],
                "story_chapters": len(part),
                "target_words": target,
                "min_words": round(target * (1 - tolerance)),
                "max_words": round(target * (1 + tolerance)),
                "batches": [
                    b["id"]
                    for b in verified
                    if b["start"] <= part[-1] and b["end"] >= part[0]
                ],
            }
        )
    total_story = sum(1 for c in m["chapters"] if c.get("story", True))
    data = {
        "chapters_per_segment": chapters_per_segment,
        "words_per_segment": words_per_segment,
        "tolerance": tolerance,
        "segments": segments,
        "total_target_words": sum(s["target_words"] for s in segments),
        "covered_story_chapters": len(story),
        "unverified_story_chapters": total_story - len(story),
    }
    write(PLAN, dump(data))
    print(
        f"{len(segments)} 段，總目標 {data['total_target_words']} 字，"
        f"覆蓋 Ch. {segments[0]['start']} - {segments[-1]['end']}"
        f"（正文 {len(story)} 章）"
    )
    if data["unverified_story_chapters"]:
        print(
            f"未驗收正文 {data['unverified_story_chapters']} 章不納入，"
            "L1 推進後重跑 plan 擴充"
        )
    return data


def hanzi(text):
    return len(CJK.findall(text))


def check_summary(file=SUMMARY, plan_path=PLAN):
    """逐段核對摘要檔的章號範圍與漢字數，全部合格回傳 0。"""
    data = load(plan_path)
    text = read(file)
    heads = list(HEADING.finditer(text))
    found = []
    for i, h in enumerate(heads):
        body = text[h.end() : heads[i + 1].start() if i + 1 < len(heads) else len(text)]
        found.append((int(h[1]), int(h[2]), hanzi(body)))
    ok = len(found) == len(data["segments"])
    if not ok:
        print(f"段數不符：摘要 {len(found)} 段，plan {len(data['segments'])} 段")
    for seg, got in zip(data["segments"], found):
        start, end, words = got
        good = (
            start == seg["start"]
            and end == seg["end"]
            and seg["min_words"] <= words <= seg["max_words"]
        )
        ok = ok and good
        print(
            f"段 {seg['segment']} Ch. {start}-{end}：{words} 字"
            f"（目標 {seg['target_words']}，範圍 {seg['min_words']}-{seg['max_words']}）"
            + ("" if good else " 不合格")
        )
    print("全部合格" if ok else "有不合格段落，依上列範圍壓縮或補細節")
    return 0 if ok else 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    subs = parser.add_subparsers(required=True)
    sub = subs.add_parser("plan")
    sub.add_argument("--chapters-per-segment", type=int, default=10)
    sub.add_argument("--words-per-segment", type=int, default=500)
    sub.add_argument("--tolerance", type=float, default=0.1)
    sub.set_defaults(
        fn=lambda a: plan(a.chapters_per_segment, a.words_per_segment, a.tolerance)
    )
    sub = subs.add_parser("check")
    sub.add_argument("--file", default=SUMMARY)
    sub.add_argument("--plan", default=PLAN)
    sub.set_defaults(fn=lambda a: sys.exit(check_summary(a.file, a.plan)))
    args = parser.parse_args()
    args.fn(args)
