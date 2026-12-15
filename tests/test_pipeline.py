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
from lookup import segment, supplement
from preprocess import groups, prepare
from stages import MASTER, arcs, bounded, finish, merge, packet, search, window
from verify_batch import ENTITY, FIELDS, QUOTES, archive, schema, state_ids, verify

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

    def test_groups(self):
        g = groups([2300] * 1000)
        self.assertEqual(sum(b - a + 1 for a, b in g), 1000)
        self.assertTrue(
            all(
                17 <= b - a + 1 <= 25 and 40000 <= (b - a + 1) * 2300 <= 55000
                for a, b in g
            )
        )
