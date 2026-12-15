import contextlib
import io
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from core import (
    current,
    dump,
    lines,
    load,
    locate,
    original,
    read,
    recover,
    rows,
    validate_quote,
    write,
)
from lookup import entity, segment, supplement
from orchestrate import next_action
from preprocess import groups, prepare
from spotcheck import spotcheck
from stages import (
    MASTER,
    arcs,
    bounded,
    dispatch,
    finish,
    memory_pack,
    merge,
    packet,
    read_segments,
    recap,
    search,
    window,
)
from summary import check_summary
from summary import plan as summary_plan
from verify_batch import (
    ENTITY,
    FIELDS,
    QUOTES,
    THREAD,
    archive,
    fix_staging,
    quote_format_errors,
    same_name_warnings,
    schema,
    state_ids,
    verify,
)

EMPTY = "# Meta\n# Recap\n# Motifs\n# Active\n# Threads\n"
E = {
    "record_type": "entity",
    "id": "E001",
    "name": "方明",
    "aliases": ["小方", "阿明"],
    "category": "character",
    "status": "active",
    "chapter": 1,
    "note": "入城",
}
F = {
    "record_type": "foreshadowing",
    "id": "F001",
    "title": "燈",
    "status": "未解",
    "chapter": 1,
    "related_entities": ["E001"],
    "note": "來歷",
}


class Pipeline(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir=".")
        self.addCleanup(tmp.cleanup)
        self.enterContext(contextlib.chdir(tmp.name))
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.raw = "\ufeff" + "".join(
            f"第{1 if n == 2 else n}章 標題{n}\r\n　“风 起了……”\r\n灯亮了。😀\r\n回家吧。\r\n天晴了。\r\nPS:公告\r\n***\r\n"
            + ("阿明小方阿明小方阿明後文機密\r\n" if n == 34 else "")
            for n in range(1, 35)
        )
        write("raw/a.txt", self.raw)
        prepare("raw/a.txt")
        self.m = load("state/manifest.json")

    def stage(self, i):
        b = self.m["batches"][i - 1]
        a = b["start"]
        report = f"### [Batch {i:03} | Ch. {a} - {b['end']} | 測試]\n"
        for k in FIELDS:
            report += f"- **{k}**："
            if k == FIELDS[5]:
                report += "\n" + "".join(
                    f"  - 「{t}」（Ch. {a}｜說話者：旁白｜語境：正常｜用途：映照）\n"
                    for t in ["「風起了……」", "燈亮了。😀", "回家吧。"]
                )
            else:
                report += "[FACT] 事件\n"
        write(f"staging/L1_batch_{i:03}.md", report)
        write(
            "staging/rolling_state.next.md",
            EMPTY.replace("# Threads", "- E001 方明入城\n# Threads\n- F001 [未解] 燈")
            if i == 1
            else EMPTY,
        )
        write(
            "staging/index_delta.jsonl",
            lines(
                [E, F]
                if i == 1
                else [
                    dict(E, chapter=34, aliases=["未來別名"]),
                    dict(F, chapter=34, status="已解"),
                ]
            ),
        )

    def both(self):
        self.stage(1)
        verify(1, True)
        self.stage(2)
        self.assertEqual(verify(2), ["E001"])
        with self.assertRaises(ValueError):
            verify(2, True)
        verify(2, True, ["E001"])

    def test_pipeline(self):
        self.both()
        self.assertEqual(len(rows(QUOTES)), 6)
        q = rows(QUOTES)[0]
        self.assertEqual(q["text"], "“风 起了……”")
        self.assertEqual(q["text"], self.raw[q["start"] : q["end"]])
        prepare("raw/a.txt")
        self.assertEqual(current()["L1"]["2"], "verified")
        with self.assertRaises(ValueError):
            verify(1, True)
        window()
        self.assertNotIn("引證", read("staging/window.md"))
        write(
            "staging/arcs.md",
            "|標題|\n|---|\n| Arc 01・甲 | Ch. 1 - 16 | 離開 | 入城 | final |\n| Arc 02・乙 | Ch. 17 - 34 | 結局 | 出城 | final |\n",
        )
        arcs()
        packet(1)
        d = load("staging/packet_01.json")
        self.assertEqual(d["reread"], [[1, 16]])
        self.assertNotIn("未來別名", dump(d))
        self.assertNotIn("已解", dump(d))
        write(
            "staging/extra.jsonl",
            lines(
                [
                    {
                        "chapter_id": 16,
                        "text": "天晴了。",
                        "speaker": "旁白",
                        "context": "正常",
                        "purpose": "對照",
                    }
                ]
            ),
        )
        supplement(1)
        for i, name in enumerate(["甲", "乙"], 1):
            packet(i)
            data = load(f"staging/packet_{i:02}.json")
            report = (
                f"## 篇章分析：Arc {i:02}・{name}（Ch. {data['start']} - {data['end']}）\n"
                + "".join(f"### {k}. 主題\nCh. 1 事件\n" for k in range(1, 5))
                + "### 5. 精選\n"
                + "".join("- {{" + q["id"] + "}} 意義\n" for q in data["quotes"][:3])
            )
            write(f"staging/arc_{i:02}.md", report)
            finish(i)
        merge()
        self.assertEqual(current()["L3"], "verified")
        self.assertIn("“风 起了……”", read(MASTER))
        self.assertIn("Arc 02", read("accepted/L3_master/master_arc_analysis.md"))

    def test_raw(self):
        self.assertIn("重號", read("state/chapter_anomalies.log"))
        self.assertIn("缺號", read("state/chapter_anomalies.log"))
        self.assertNotIn("公告", read("batches/batch_001.txt"))
        q = locate(self.m, 1, "了……」燈亮了")
        self.assertIn("\r\n", q["text"])
        with self.assertRaises(ValueError):
            validate_quote(self.m, dict(q, start=0))
        with self.assertRaises(ValueError):
            locate(self.m, 1, "了")
        with self.assertRaises(ValueError):
            locate(self.m, 1, "天晴了。***")
        self.assertEqual(original(self.m), self.raw)

    def test_no_leak(self):
        self.both()
        self.assertNotIn("後文機密", dump(bounded(1, 33)))
        self.assertNotIn("未來別名", dump(bounded(1, 33)))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            search(1, 33, "後文機密")
        self.assertEqual(out.getvalue(), "")
        m = segment("raw/a.txt", 5, 7)
        self.assertEqual(len(m["chapters"]), 7)
        self.assertFalse(m["chapters"][3]["spans"])

    def test_fail_closed(self):
        self.stage(1)
        path = "staging/L1_batch_001.md"
        write(path, read(path).replace("燈亮了", "偽造"))
        with self.assertRaises(ValueError):
            verify(1, True)
        self.assertFalse(rows(ENTITY))
        self.assertFalse(rows(QUOTES))
        self.assertEqual(current()["L1"]["1"], "pending")
        with self.assertRaises(ValueError):
            prepare("raw/a.txt", limit=4)

    def test_schema(self):
        for x in [
            dict(E, chapter=True),
            dict(E, extra=1),
            dict(E, aliases="bad"),
            dict(F, status="unknown"),
            dict(F, related_entities=["E999"]),
        ]:
            with self.assertRaises(ValueError):
                schema([x], self.m["batches"][0], [])
        with self.assertRaises(ValueError):
            state_ids("字" * 3000, {})
        with self.assertRaises(ValueError):
            state_ids(EMPTY + "- F001 [未解] " + "字" * 41, {"F001": F})

    def test_archive(self):
        s = EMPTY.replace("# Threads", "- E001 方明\n# Threads\n- F001 [已解] 燈")
        last = {"E001": dict(E, status="dead"), "F001": dict(F, status="已解")}
        self.assertEqual(archive(s, last, {}, self.m, 1, True), EMPTY)
        s = s + "a" * (7169 - len(s.encode()))
        self.assertNotIn(
            "E001",
            archive(
                s,
                last,
                {"secondary": ["E001"], "E001": 1},
                {"batches": [{"end": 1}] * 4},
                4,
            ),
        )

    def test_recovery(self):
        write(
            ".transaction",
            dump(
                {"index/entities.jsonl": lines([E]), "progress.json": dump(current())}
            ),
        )
        with self.assertRaises(ValueError):
            current()
        recover()
        self.assertEqual(rows(ENTITY), [E])

    def test_story_limit_and_dispatch(self):
        Path("book2").mkdir()
        with contextlib.chdir("book2"):
            write(
                "raw/b.txt",
                "".join(
                    f"第{n}章 {'宣傳新書' if n == 2 else f'標題{n}'}\n"
                    + ("" if n == 2 else f"正文{n}。\n")
                    for n in range(1, 6)
                ),
            )
            prepare("raw/b.txt", exclude_title=["宣傳"], story_limit=3)
            m = load("state/manifest.json")
            self.assertEqual(len(m["chapters"]), 4)
            self.assertEqual(
                [c["story"] for c in m["chapters"]], [True, False, True, True]
            )
            self.assertIn("非正文", read("state/chapter_anomalies.log"))
            data = dispatch()
            self.assertEqual(data["next"]["batch"], 1)
            self.assertEqual(data["next"]["story_start"], 1)
            self.assertEqual(data["next"]["story_end"], 3)
            self.assertEqual(data["next"]["non_story_chapters"], [2])
            self.assertIn("非正文章節", data["next"]["brief"])
            with self.assertRaises(ValueError):
                prepare("raw/b.txt", exclude_title=["宣傳"], story_limit=99)

    def test_quote_format_line_number(self):
        self.stage(1)
        path = "staging/L1_batch_001.md"
        report = read(path).replace("「燈亮了。😀」", "「燈亮了。😀")
        write(path, report)
        line = next(n for n, x in enumerate(report.splitlines(), 1) if "燈亮了" in x)
        self.assertEqual(quote_format_errors(report), [line])
        with self.assertRaisesRegex(ValueError, f"引文格式錯誤：第 {line} 行"):
            verify(1)

    def test_same_name_warning(self):
        self.assertEqual(
            same_name_warnings([E], [dict(E, id="E002", chapter=2)]), ["E002"]
        )
        self.assertEqual(same_name_warnings([E], [dict(E, chapter=2)]), [])
        self.stage(1)
        verify(1, True)
        self.stage(2)
        write(
            "staging/index_delta.jsonl",
            lines(
                [
                    dict(E, id="E002", chapter=34, aliases=[]),
                    dict(F, chapter=34, status="已解"),
                ]
            ),
        )
        warnings = verify(2)
        self.assertIn("E002", warnings)
        with self.assertRaises(ValueError):
            verify(2, True, ["E001"])
        verify(2, True, warnings)

    def test_fix_mechanical_errors(self):
        self.stage(1)
        verify(1, True)
        self.stage(2)
        write(
            "staging/rolling_state.next.md",
            EMPTY.replace("# Threads", "- E001 方明入城\n# Threads\n- F001 [已解] 燈"),
        )
        write(
            "staging/index_delta.jsonl",
            lines(
                [
                    dict(
                        E,
                        chapter=34,
                        category="item",
                        name="漂移名",
                        aliases=["漂移別名"],
                    ),
                    {
                        "record_type": "entity",
                        "id": "E002",
                        "name": "新物",
                        "aliases": [],
                        "category": "item",
                        "status": "active",
                        "chapter": 34,
                        "note": "出現",
                    },
                    {
                        "record_type": "foreshadowing",
                        "id": "F002",
                        "title": "新線",
                        "status": "未解",
                        "chapter": 33,
                        "related_entities": ["E002"],
                        "note": "關聯",
                    },
                ]
            ),
        )
        fixes = fix_staging(2)
        self.assertEqual(len(fixes), 3)
        delta = rows("staging/index_delta.jsonl")
        by_id = {x["id"]: x for x in delta}
        self.assertEqual(by_id["E001"]["category"], "character")
        self.assertEqual(by_id["E001"]["name"], "方明")
        self.assertEqual(by_id["E001"]["aliases"], ["小方", "阿明"])
        self.assertEqual(by_id["E002"]["chapter"], 33)
        self.assertEqual(by_id["F001"]["status"], "已解")
        self.assertEqual(by_id["F001"]["title"], "燈")
        self.assertEqual(verify(2, fix=True), [])

    def test_lookup_entity(self):
        self.stage(1)
        verify(1, True)
        found = entity("小方")
        self.assertTrue(found["found"])
        hit = found["entities"][0]
        self.assertEqual(hit["id"], "E001")
        self.assertEqual(hit["first_chapter"], 1)
        self.assertIn("阿明", hit["aliases"])
        self.assertEqual(hit["canonical"]["name"], "方明")
        missing = entity("方")
        self.assertFalse(missing["found"])
        self.assertIn("方明", missing["candidates"])

    def test_dispatch_active_entities_and_recap(self):
        self.stage(1)
        verify(1, True)
        data = dispatch()
        active = data["next"]["active_entities"]
        self.assertEqual([x["id"] for x in active], ["E001"])
        self.assertEqual(active[0]["name"], "方明")
        self.assertEqual(active[0]["category"], "character")
        self.assertIn("--selfcheck", data["next"]["verify_command"])
        text = read("state/recap.md")
        self.assertIn("## Batch 001", text)
        self.assertIn("表層劇情骨架", text)
        Path("state/recap.md").unlink()
        self.assertEqual(recap(), 1)
        self.assertIn("## Batch 001", read("state/recap.md"))

    def test_source_report(self):
        report = load("state/source_report.json")
        self.assertEqual(report["chapters"], 34)
        self.assertEqual(report["story_chapters"], 34)
        self.assertEqual(report["non_story"], [])
        self.assertTrue(report["duplicates"])
        self.assertTrue(report["gaps"])
        self.assertTrue(report["short_chapters"])
        self.assertTrue(all(x["chars"] < 800 for x in report["short_chapters"]))
        self.assertGreaterEqual(report["batches"], 1)
        self.assertIn("batch_exceptions", report)
        prepare("raw/a.txt")
        self.assertEqual(load("state/source_report.json"), report)

    def test_orchestrate_states(self):
        self.assertEqual(next_action()["action"], "L1 read")
        self.stage(1)
        self.assertEqual(next_action()["action"], "L1 verify")
        repair = next_action(failed="類別不符")
        self.assertEqual(repair["action"], "L1 repair")
        self.assertIn("類別不符", repair["brief"])
        self.both()
        self.assertEqual(next_action()["action"], "L1.5 window")
        write(
            "staging/arcs.md",
            "|標題|\n|---|\n| Arc 01・甲 | Ch. 1 - 16 | 離開 | 入城 | final |\n| Arc 02・乙 | Ch. 17 - 34 | 結局 | 出城 | final |\n",
        )
        self.assertEqual(next_action()["action"], "L1.5 arcs")
        arcs()
        self.assertEqual(next_action()["action"], "L2 packet")
        packet(1)
        self.assertEqual(next_action()["action"], "L2 read")
        write("staging/arc_01.md", "草稿\n")
        self.assertEqual(next_action()["action"], "L2 finish")

    def test_spotcheck_reproducible(self):
        self.both()
        first = spotcheck(seed=7, count=1)
        second = spotcheck(seed=7, count=1)
        self.assertEqual(first, second)
        self.assertEqual(first["count"], 1)
        item = first["items"][0]
        self.assertIn(item["batch"], (1, 2))
        self.assertIn("表層劇情骨架", item["skeleton"])
        self.assertTrue(item["chapters"])
        self.assertTrue(Path("staging/spotcheck_packet.json").exists())

    def test_empty_chapter_auto_non_story(self):
        Path("book3").mkdir()
        with contextlib.chdir("book3"):
            write(
                "raw/c.txt",
                "第1章 甲\n正文一。\n第2章 空章\n第3章 乙\n正文三。\n",
            )
            prepare("raw/c.txt")
            m = load("state/manifest.json")
            self.assertEqual([c["story"] for c in m["chapters"]], [True, False, True])
            report = load("state/source_report.json")
            self.assertEqual(report["empty_chapters"][0]["chapter"], 2)
            self.assertEqual(report["story_chapters"], 2)

    def test_summary_plan_excludes_unverified(self):
        with self.assertRaises(ValueError):
            summary_plan()
        self.stage(1)
        verify(1, True)
        end = self.m["batches"][0]["end"]
        data = summary_plan()
        self.assertEqual(data["covered_story_chapters"], end)
        self.assertEqual(data["unverified_story_chapters"], 34 - end)
        self.assertEqual(data["segments"][0]["start"], 1)
        self.assertEqual(data["segments"][-1]["end"], end)
        self.assertTrue(all(s["batches"] == [1] for s in data["segments"]))
        self.assertEqual(sum(s["story_chapters"] for s in data["segments"]), end)
        self.assertEqual(load("staging/summary_plan.json"), data)

    def test_summary_check_word_count(self):
        self.both()
        data = summary_plan()
        self.assertEqual(len(data["segments"]), 4)
        self.assertEqual(data["segments"][-1]["story_chapters"], 4)
        self.assertEqual(data["segments"][-1]["target_words"], 200)
        self.assertEqual(data["total_target_words"], 1700)
        text = "".join(
            f"## Ch. {s['start']}-{s['end']}\n" + "字" * s["target_words"] + "\n"
            for s in data["segments"]
        )
        write("accepted/summary.md", text)
        self.assertEqual(check_summary(), 0)
        write("accepted/summary.md", text.replace("字" * 500, "字" * 600, 1))
        self.assertEqual(check_summary(), 1)
        write("accepted/summary.md", text.replace("## Ch. 1-10", "## Ch. 1-9"))
        self.assertEqual(check_summary(), 1)

    def test_force_reimport(self):
        with self.assertRaises(ValueError):
            prepare("raw/a.txt", limit=4)
        prepare("raw/a.txt", limit=4, force=True)
        self.m = load("state/manifest.json")
        self.assertEqual(len(self.m["chapters"]), 4)
        self.assertEqual(current()["L1"], {"1": "pending"})
        self.stage(1)
        verify(1, True)
        with self.assertRaisesRegex(ValueError, "已有已驗收批次"):
            prepare("raw/a.txt", force=True)
        self.assertEqual(len(load("state/manifest.json")["chapters"]), 4)
        self.assertEqual(current()["L1"]["1"], "verified")

    def test_dispatch_segments_and_thread_entities(self):
        self.assertEqual([x["offset"] for x in read_segments(138)], [1, 41, 81, 121])
        self.assertEqual(
            [x["offset"] for x in read_segments(161)], [1, 41, 81, 121, 161]
        )
        self.assertEqual([x["offset"] for x in read_segments(40)], [1])
        self.stage(1)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            verify(1, True)
        self.assertIn("delta 2 entities 1 threads 1", out.getvalue())
        # 模擬精簡時 E001 被移出 Active，未解伏筆 F001 仍綁定它。
        write(
            "state/rolling_state.md",
            EMPTY.replace("# Threads", "# Threads\n- F001 [未解] 燈"),
        )
        data = dispatch()
        self.assertEqual([x["id"] for x in data["next"]["active_entities"]], ["E001"])
        lines_count = len(read("batches/batch_002.txt").splitlines())
        segments = data["next"]["read_segments"]
        self.assertEqual(
            [x["offset"] for x in segments],
            [x["offset"] for x in read_segments(lines_count)],
        )
        self.assertIn(f"共 {lines_count} 行", data["next"]["brief"])
        self.assertIn("原始輸出尾段", data["next"]["brief"])

    def test_dispatch_memory_pack(self):
        self.stage(1)
        verify(1, True)
        # 補一筆較新的實體狀態與一條已回收伏筆，驗證卡片取最新且已回收不出現。
        write(
            ENTITY,
            read(ENTITY)
            + lines([dict(E, chapter=16, status="inactive", note="離城遠行")]),
        )
        write(
            THREAD,
            read(THREAD)
            + lines(
                [
                    dict(
                        F,
                        id="F002",
                        title="舊謎",
                        status="已解",
                        chapter=16,
                        note="已回收",
                    )
                ]
            ),
        )
        data = dispatch()
        pack = data["next"]["memory_pack"]
        self.assertEqual(pack["path"], "staging/memory_pack.md")
        self.assertEqual(pack["entities"], 1)
        self.assertEqual(pack["threads"], 1)
        self.assertIn("staging/memory_pack.md", data["next"]["read"])
        self.assertIn("memory_pack.md", data["next"]["brief"])
        text = read("staging/memory_pack.md")
        self.assertIn("E001 方明", text)
        self.assertIn("inactive", text)
        self.assertIn("離城遠行", text)
        self.assertIn("首見 Ch. 1", text)
        self.assertIn("F001 燈 [未解]", text)
        self.assertNotIn("F002", text)
        self.assertNotIn("舊謎", text)

    def test_memory_pack_dormant_threads(self):
        entities = [
            dict(E, id=f"E{n:03}", name=f"人物{n}", chapter=1 if n == 1 else 400)
            for n in range(1, 82)
        ]
        threads = [dict(F, chapter=1, related_entities=["E001"])] + [
            dict(
                F,
                id=f"F{n:03}",
                title=f"活躍線{n}",
                chapter=400,
                related_entities=["E002"],
            )
            for n in range(2, 82)
        ]
        pack = memory_pack(
            [x["id"] for x in entities],
            entities,
            threads,
            batch=20,
            start_chapter=400,
        )
        self.assertEqual(pack["entities"], 80)
        self.assertEqual(pack["threads"], 80)
        self.assertEqual(pack["dormant_threads"], 1)
        self.assertEqual(pack["awakened_threads"], 0)
        self.assertEqual(pack["omitted_threads"], 0)
        text = read("staging/memory_pack.md")
        # 休眠伏筆不列清單，末尾只留一行統計。
        self.assertNotIn("## 休眠伏筆索引", text)
        self.assertNotIn("F001", text)
        self.assertIn("休眠伏筆 1 條未列入，本批命中已自動喚醒 0 條", text)
        # E001 只綁定休眠伏筆且最久未更新，不再享有強制保留優先序。
        self.assertNotIn("- E001 ", text)
        self.assertIn("- E081 ", text)
        # 本批原文命中休眠實體名稱，自動喚醒實體與其綁定伏筆，優先序最高。
        pack = memory_pack(
            [x["id"] for x in entities],
            entities,
            threads,
            batch=20,
            start_chapter=400,
            source_text="人物1推門而入，燈還亮著。",
        )
        self.assertEqual(pack["entities"], 80)
        self.assertEqual(pack["threads"], 80)
        self.assertEqual(pack["awakened_entities"], 1)
        self.assertEqual(pack["awakened_threads"], 1)
        self.assertEqual(pack["dormant_threads"], 0)
        text = read("staging/memory_pack.md")
        self.assertIn("- E001 ", text)
        self.assertIn("- F001 ", text)
        self.assertIn("休眠伏筆 0 條未列入，本批命中已自動喚醒 1 條", text)
        self.assertNotIn("推門而入", text)

    def test_dispatch_dormant_thread_not_forced(self):
        self.stage(1)
        verify(1, True)
        write("state/rolling_state.md", EMPTY)
        manifest = load("state/manifest.json")
        manifest["batches"][1]["start"] = 400
        manifest["batches"][1]["end"] = 416
        write("state/manifest.json", dump(manifest))
        data = dispatch()
        # 休眠綁定實體不強制併入 active_entities。
        self.assertEqual(data["next"]["active_entities"], [])
        # 本批原文命中別名阿明與小方，記憶包自動喚醒實體與伏筆。
        self.assertEqual(data["next"]["memory_pack"]["awakened_threads"], 1)
        self.assertEqual(data["next"]["memory_pack"]["dormant_threads"], 0)
        text = read("staging/memory_pack.md")
        self.assertNotIn("## 休眠伏筆索引", text)
        self.assertIn("- E001 方明", text)
        self.assertIn("- F001 燈", text)
        self.assertIn("休眠伏筆 0 條未列入，本批命中已自動喚醒 1 條", text)

    def test_append_extends_batches_and_rejects_prefix_change(self):
        self.stage(1)
        verify(1, True)
        old_manifest = load("state/manifest.json")
        old_progress = current()
        protected = {
            path: read(path)
            for path in [
                "accepted/L1_slices/L1_batch_001.md",
                ENTITY,
                THREAD,
                QUOTES,
                "state/recap.md",
            ]
        }
        write(
            "raw/a.txt",
            self.raw
            + "".join(
                f"第{n}章 {'宣傳新書' if n == 40 else f'標題{n}'}\n正文{n}。\n"
                for n in range(35, 55)
            ),
        )
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            result = prepare("raw/a.txt", exclude_title=["宣傳"], append=True)
        self.assertIn("新增 20 章、1 批，總批數 3", out.getvalue())
        self.assertEqual(result["added_chapters"], 20)
        self.assertEqual(result["added_batches"], 1)
        manifest = load("state/manifest.json")
        self.assertEqual(len(manifest["chapters"]), 54)
        self.assertEqual(manifest["batches"][:2], old_manifest["batches"])
        self.assertEqual(manifest["batches"][2]["start"], 35)
        self.assertEqual(manifest["batches"][2]["end"], 54)
        self.assertFalse(manifest["chapters"][39]["story"])
        for old, new in zip(old_manifest["chapters"], manifest["chapters"]):
            self.assertEqual(
                {k: v for k, v in new.items() if k != "end"},
                {k: v for k, v in old.items() if k != "end"},
            )
        progress = current()
        self.assertEqual(progress["L1"]["1"], "verified")
        self.assertEqual(progress["L1"]["2"], old_progress["L1"]["2"])
        self.assertEqual(progress["L1"]["3"], "pending")
        self.assertTrue(Path("batches/batch_003.txt").exists())
        self.assertEqual(load("state/source_report.json")["chapters"], 54)
        for path, text in protected.items():
            self.assertEqual(read(path), text)
        manifest_text = read("state/manifest.json")
        progress_text = read("progress.json")
        write(
            "raw/a.txt",
            read("raw/a.txt").replace("第1章 標題1", "第1章 標題X", 1),
        )
        with self.assertRaisesRegex(ValueError, "來源前段與既有 manifest 不一致"):
            prepare("raw/a.txt", exclude_title=["宣傳"], append=True)
        self.assertEqual(read("state/manifest.json"), manifest_text)
        self.assertEqual(read("progress.json"), progress_text)

    def test_append_full_file_after_verified_tail(self):
        # 完整新檔餵入：舊章跳過，已 verified 的不滿批尾批不重切。
        self.both()
        old_manifest = load("state/manifest.json")
        self.assertEqual(len(old_manifest["batches"]), 2)
        write(
            "raw/a.txt",
            self.raw + "".join(f"第{n}章 標題{n}\n正文{n}。\n" for n in range(35, 40)),
        )
        result = prepare("raw/a.txt", append=True)
        self.assertEqual(result["added_chapters"], 5)
        self.assertEqual(result["added_batches"], 1)
        manifest = load("state/manifest.json")
        self.assertEqual(manifest["batches"][:2], old_manifest["batches"])
        self.assertEqual(manifest["batches"][2]["start"], 35)
        self.assertEqual(manifest["batches"][2]["end"], 39)
        progress = current()
        self.assertEqual(progress["L1"]["1"], "verified")
        self.assertEqual(progress["L1"]["2"], "verified")
        self.assertEqual(progress["L1"]["3"], "pending")

    def test_groups(self):
        g = groups([2300] * 1000)
        self.assertEqual(sum(b - a + 1 for a, b in g), 1000)
        self.assertTrue(
            all(
                17 <= b - a + 1 <= 25 and 40000 <= (b - a + 1) * 2300 <= 55000
                for a, b in g
            )
        )
