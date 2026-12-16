//! 提示模板內嵌進執行檔，preprocess 與 orchestrate 時自動寫入書目錄。
//! 缺檔直接寫入。已存在且與內嵌版不同時視為使用者改過，不覆寫，
//! 內嵌版另存 prompts/<名稱>.upstream.md 供人工比對合併。

use anyhow::Result;
use std::path::Path;

const PROMPTS: [(&str, &str); 5] = [
    (
        "L1_subagent_prompt.md",
        include_str!("../prompts/L1_subagent_prompt.md"),
    ),
    ("L1_5.md", include_str!("../prompts/L1_5.md")),
    ("L2.md", include_str!("../prompts/L2.md")),
    ("L3.md", include_str!("../prompts/L3.md")),
    ("summary.md", include_str!("../prompts/summary.md")),
];

/// 把內嵌提示模板安裝到書目錄 prompts/。回傳實際寫入或提示的訊息。
pub fn install() -> Result<Vec<String>> {
    install_in(Path::new("prompts"))
}

fn install_in(dir: &Path) -> Result<Vec<String>> {
    std::fs::create_dir_all(dir)?;
    let mut notes = Vec::new();
    for (name, embedded) in PROMPTS {
        let path = dir.join(name);
        match std::fs::read_to_string(&path) {
            Err(_) => {
                std::fs::write(&path, embedded)?;
                notes.push(format!("prompts/{name} 已寫入內嵌版"));
            }
            Ok(existing) if existing == embedded => {}
            Ok(_) => {
                let upstream = dir.join(format!("{name}.upstream.md"));
                let stale = std::fs::read_to_string(&upstream)
                    .map(|old| old != embedded)
                    .unwrap_or(true);
                if stale {
                    std::fs::write(&upstream, embedded)?;
                }
                notes.push(format!(
                    "prompts/{name} 與內嵌版不同，保留現有版本，內嵌版在 prompts/{name}.upstream.md"
                ));
            }
        }
    }
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("nr-prompts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn install_writes_missing_and_keeps_user_version() {
        let dir = temp_dir("install");
        let notes = install_in(&dir).unwrap();
        assert_eq!(notes.len(), PROMPTS.len());
        for (name, embedded) in PROMPTS {
            assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), embedded);
        }
        // 第二次安裝無動作。
        assert!(install_in(&dir).unwrap().is_empty());
        // 使用者改過的版本不覆寫，內嵌版另存 upstream。
        let target = dir.join("L1_subagent_prompt.md");
        std::fs::write(&target, "使用者改過的版本").unwrap();
        let notes = install_in(&dir).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "使用者改過的版本"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("L1_subagent_prompt.md.upstream.md")).unwrap(),
            PROMPTS[0].1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
