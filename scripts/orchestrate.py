"""內建調度狀態機。

外部 runner 只需迴圈呼叫 next，依輸出派子代理或執行命令。
verify 失敗時把錯誤訊息以 --failed 傳回，下一步會是 L1 repair。
"""

import argparse

from core import P, current, dump, load
from stages import dispatch, verified

STAGING = [
    "staging/rolling_state.next.md",
    "staging/index_delta.jsonl",
]


def action(name, params, read, write, commands, brief):
    return {
        "action": name,
        "params": params,
        "read": read,
        "write": write,
        "commands": commands,
        "brief": brief,
    }


def next_action(failed=None):
    p = current()
    m = load("state/manifest.json")
    total = len(m["chapters"])
    end = verified(m, p)
    blocked = [b for b in m["batches"] if p["L1"][str(b["id"])] == "blocked"]
    if blocked:
        i = blocked[0]["id"]
        return action(
            "blocked",
            {"batch": i},
            [],
            [],
            [],
            f"Batch {i:03} 已 blocked，先查明失敗原因並人工修正，"
            "再把 progress.json 中該批改回 pending。",
        )
    pending = next(
        (b for b in m["batches"] if p["L1"][str(b["id"])] != "verified"), None
    )
    if pending is not None:
        i = pending["id"]
        staging = [f"staging/L1_batch_{i:03}.md", *STAGING]
        if all(P(f).exists() for f in staging):
            if failed:
                return action(
                    "L1 repair",
                    {"batch": i, "start": pending["start"], "end": pending["end"]},
                    staging,
                    staging,
                    [f"uv run scripts/verify_batch.py {i} --selfcheck"],
                    f"修正 Batch {i:03} 的 staging 候選檔，驗證錯誤如下：{failed}。"
                    "只改 staging 三檔，修完跑自檢，不要執行 publish。",
                )
            return action(
                "L1 verify",
                {"batch": i, "start": pending["start"], "end": pending["end"]},
                staging,
                [],
                [
                    f"uv run scripts/verify_batch.py {i} --selfcheck",
                    f"uv run scripts/verify_batch.py {i} --fix --publish",
                ],
                "調度者獨立驗證。WARNING 必須釐清後才以 --ack 確認發布，"
                "驗證失敗把錯誤訊息以 orchestrate.py next --failed 傳回。",
            )
        data = dispatch(print_output=False)["next"]
        return action(
            "L1 read",
            {"batch": i, "start": pending["start"], "end": pending["end"]},
            data["read"],
            data["write"],
            [],
            data["brief"],
        )
    window_due = end > p["window_end"] and (
        end - p["window_end"] >= 300 or end == total
    )
    if window_due:
        if P("staging/arcs.md").exists():
            return action(
                "L1.5 arcs",
                {"window_end": end},
                ["staging/arcs.md"],
                ["accepted/L1_5/arcs.md"],
                ["uv run scripts/stages.py arcs"],
                "發布分篇表，已定 final 列不得改動。",
            )
        return action(
            "L1.5 window",
            {"window_end": end},
            ["staging/window.md", "prompts/L1_5.md"],
            ["staging/arcs.md"],
            ["uv run scripts/stages.py window"],
            "先執行 window 命令，再依 prompts/L1_5.md 只以 window.md 分篇，"
            "交付 staging/arcs.md 分篇表。",
        )
    arcs = p.get("arcs", [])
    for a in arcs:
        i = a["id"]
        if a["status"] != "final" or p["L2"].get(str(i)) == "verified":
            continue
        if not P(f"staging/packet_{i:02}.json").exists():
            return action(
                "L2 packet",
                {"arc": i, "start": a["start"], "end": a["end"]},
                [],
                [f"staging/packet_{i:02}.json"],
                [f"uv run scripts/stages.py packet {i}"],
                "產生本篇 packet，reread 區間需另派子代理補讀界內原文。",
            )
        if not P(f"staging/arc_{i:02}.md").exists():
            return action(
                "L2 read",
                {"arc": i, "start": a["start"], "end": a["end"]},
                [f"staging/packet_{i:02}.json", "prompts/L2.md"],
                [f"staging/arc_{i:02}.md"],
                [],
                f"依 prompts/L2.md 只使用 packet 寫 {a['name']} 篇章分析，"
                "每項判斷附章號或引文 ID。",
            )
        return action(
            "L2 finish",
            {"arc": i, "start": a["start"], "end": a["end"]},
            [f"staging/arc_{i:02}.md"],
            [f"accepted/L2_arcs/arc_{i:02}.md"],
            [f"uv run scripts/stages.py finish {i}"],
            "複驗引文並發布本篇分析。",
        )
    if (
        arcs
        and p["window_end"] == total
        and all(p["L2"].get(str(a["id"])) == "verified" for a in arcs)
    ):
        if p["L3"] != "verified":
            return action(
                "L3 merge",
                {},
                ["accepted/L2_arcs/"],
                ["accepted/L3_master/master_arc_analysis.md"],
                ["uv run scripts/stages.py merge"],
                "合併全部篇章分析為全書總檔，之後依 prompts/L3.md 問答。",
            )
        return action("done", {}, [], [], [], "全書 L1、L1.5、L2、L3 均已完成。")
    return action(
        "blocked",
        {"verified_through": end},
        [],
        [],
        [],
        "狀態無法自動判斷下一步，請檢查 progress.json 的 arcs、L2 與 window_end。",
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    subs = parser.add_subparsers(required=True)
    sub = subs.add_parser("next")
    sub.add_argument("--failed", help="上一輪 verify 的錯誤訊息")
    args = parser.parse_args()
    print(dump(next_action(args.failed)))
