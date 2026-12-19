#!/usr/bin/env python3
"""由 OpenCC 官方字典推導四分法字集，產出 src/text/tables.rs。

推導（零人工維護詞表，純資料集幾何）：
- STCharacters 的值集合 = 合法繁體字形集合。
- 鍵不在值集合且值唯一 -> 純簡體一對一，自動轉換。
- 鍵不在值集合且值多個 -> 純簡體一對多，嚴禁盲轉，check 攔截。
- 鍵同時在值集合 -> 繁簡共用重疊字，本身是合法繁體，禁止單字轉換。
- TWVariants 單值 -> 純異體字一對一，自動統一台灣正體。
- TSCharacters 首值 -> t2s 比較鍵（多對一），只供引文比對。
- 值集合減鍵集合 -> 純繁體字，供原書編碼偵測。

用法：npm ci 後執行 python3 scripts/gen_char_tables.py
產出檔進版控，執行期不需 Node 與字典檔。
"""
import pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
DICT = ROOT / "node_modules/opencc/data/dictionary"


def load(name):
    table = {}
    for line in (DICT / name).read_text(encoding="utf-8").splitlines():
        if line.startswith("#") or "\t" not in line:
            continue
        key, values = line.split("\t")
        if len(key) == 1:
            table[key] = values.split(" ")
    return table


def pairs(name, items):
    body = ",".join(f"('{k}','{v}')" for k, v in items)
    return f"pub(super) static {name}: &[(char, char)] = &[{body}];\n"


def chars(name, items):
    return f'pub(super) static {name}: &str = "{"".join(items)}";\n'


def main():
    st = load("STCharacters.txt")
    ts = load("TSCharacters.txt")
    tw = load("TWVariants.txt")
    trad_values = {v for values in st.values() for v in values}
    one = sorted((k, v[0]) for k, v in st.items() if len(v) == 1 and k not in trad_values)
    ambiguous = sorted(k for k, v in st.items() if len(v) > 1 and k not in trad_values)
    overlap = sorted(k for k in st if k in trad_values)
    variants = sorted(
        (k, v[0]) for k, v in tw.items() if len(v) == 1 and v[0] != k
    )
    t2s = sorted((k, v[0]) for k, v in ts.items() if v[0] != k)
    trad_only = sorted(trad_values - set(st))
    out = [
        "// 由 scripts/gen_char_tables.py 自 OpenCC 官方字典推導，勿手改。\n",
        "// 四分法：一對一自動轉、異體自動統一、一對多攔截、重疊字不動。\n",
        pairs("S2T_ONE_TO_ONE", one),
        pairs("TW_VARIANTS", variants),
        chars("S2T_AMBIGUOUS", ambiguous),
        "// 重疊字表僅供文件與測試核對，閘門行為是不動。\n#[allow(dead_code)]\n"
        + chars("S2T_OVERLAP", overlap),
        pairs("T2S_KEY", t2s),
        chars("TRAD_ONLY", trad_only),
    ]
    target = ROOT / "src/text/tables.rs"
    target.write_text("".join(out), encoding="utf-8")
    print(
        f"one={len(one)} variants={len(variants)} ambiguous={len(ambiguous)} "
        f"overlap={len(overlap)} t2s={len(t2s)} trad_only={len(trad_only)}"
    )


if __name__ == "__main__":
    main()
