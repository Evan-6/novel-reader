//! 匯入和直接查詢共用原文字元座標，保留 BOM 與行尾。
use regex::Regex;
use std::sync::OnceLock;

/// 章標正則。regex crate 不支援 lookahead，此處本來就不需要。
/// Python 版 \s 含 \x1c 至 \x1f，Rust 版 \s 不含，故顯式補上。
pub fn header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\A[ \t　\ufeff]*(?:#{1,6}[\s\x1c-\x1f]*)?第[\s\x1c-\x1f]*([0-9０-９零〇一二三四五六七八九十百千萬万兩两]+)[\s\x1c-\x1f]*[章回節节](.*)\z",
        )
        .expect("HEADER 正則應可編譯")
    })
}

/// Python str.isspace 的字元集合。Rust is_whitespace 不含 \x1c 至 \x1f。
fn is_py_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

/// 對齊 Python 版 line.strip().lstrip("\ufeff").strip()。
/// 回傳保留區間在 line 內的起訖索引。
fn strip_range(line: &[char]) -> (usize, usize) {
    let mut l = 0;
    let mut r = line.len();
    while l < r && is_py_space(line[l]) {
        l += 1;
    }
    while r > l && is_py_space(line[r - 1]) {
        r -= 1;
    }
    while l < r && line[l] == '\u{feff}' {
        l += 1;
    }
    while l < r && is_py_space(line[l]) {
        l += 1;
    }
    while r > l && is_py_space(line[r - 1]) {
        r -= 1;
    }
    (l, r)
}

/// 對齊 Python str.strip()。
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

pub struct Line {
    pub start: usize,
    pub end: usize,
    pub span: [u64; 2],
    pub text: String,
}

/// 逐行產生非空行，遇到章數上限即可停止。CRLF 佔兩個座標。
pub fn lines(raw: &[char]) -> impl Iterator<Item = Line> + '_ {
    let mut pos = 0;
    std::iter::from_fn(move || {
        while pos < raw.len() {
            let start = pos;
            while pos < raw.len() {
                let c = raw[pos];
                pos += 1;
                if c == '\r' {
                    pos += usize::from(raw.get(pos) == Some(&'\n'));
                    break;
                }
                if matches!(
                    c,
                    '\n' | '\u{b}' | '\u{c}' | '\u{1c}'
                        ..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
                ) {
                    break;
                }
            }
            let line = &raw[start..pos];
            let (l, r) = strip_range(line);
            if l < r {
                return Some(Line {
                    start,
                    end: pos,
                    span: [(start + l) as u64, (start + r) as u64],
                    text: line[l..r].iter().collect(),
                });
            }
        }
        None
    })
}
