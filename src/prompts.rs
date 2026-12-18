//! 提示模板內嵌進執行檔，preprocess、orchestrate 與 summary material 時自動寫入書目錄。
//! 缺檔直接寫入。安裝紀錄 prompts/.installed.json 存上次寫入內容的雜湊，
//! 現有檔案與紀錄一致代表沒被使用者改過，內嵌版更新時可安全覆寫。
//! 與紀錄不一致才視為使用者改過，不覆寫，內嵌版另存 upstream 供比對。

use anyhow::Result;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

const PROMPTS: [(&str, &str); 6] = [
    (
        "L1_subagent_prompt.md",
        include_str!("../prompts/L1_subagent_prompt.md"),
    ),
    ("L1_5.md", include_str!("../prompts/L1_5.md")),
    ("L2.md", include_str!("../prompts/L2.md")),
    ("L3.md", include_str!("../prompts/L3.md")),
    ("summary.md", include_str!("../prompts/summary.md")),
    (
        "summary_review.md",
        include_str!("../prompts/summary_review.md"),
    ),
];

/// 把內嵌提示模板安裝到書目錄 prompts/。回傳實際寫入或提示的訊息。
pub fn install() -> Result<Vec<String>> {
    install_in(Path::new("prompts"))
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn install_in(dir: &Path) -> Result<Vec<String>> {
    std::fs::create_dir_all(dir)?;
    let record_path = dir.join(".installed.json");
    let mut record: BTreeMap<String, String> = std::fs::read_to_string(&record_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut notes = Vec::new();
    for (name, embedded) in PROMPTS {
        let path = dir.join(name);
        match std::fs::read_to_string(&path) {
            Err(_) => {
                std::fs::write(&path, embedded)?;
                record.insert(name.to_string(), digest(embedded));
                notes.push(format!("prompts/{name} 已寫入內嵌版"));
            }
            Ok(existing) if existing == embedded => {
                record.insert(name.to_string(), digest(embedded));
            }
            Ok(existing) if record.get(name) == Some(&digest(&existing)) => {
                std::fs::write(&path, embedded)?;
                record.insert(name.to_string(), digest(embedded));
                notes.push(format!("prompts/{name} 已更新為新版內嵌版"));
            }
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
    std::fs::write(&record_path, serde_json::to_string_pretty(&record)?)?;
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
        // 沒被使用者改過的舊內嵌版可安全更新。
        let dir2 = temp_dir("update");
        install_in(&dir2).unwrap();
        let target2 = dir2.join("L1_subagent_prompt.md");
        std::fs::write(&target2, "舊版內嵌內容").unwrap();
        let mut record: BTreeMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(dir2.join(".installed.json")).unwrap())
                .unwrap();
        record.insert("L1_subagent_prompt.md".to_string(), digest("舊版內嵌內容"));
        std::fs::write(
            dir2.join(".installed.json"),
            serde_json::to_string_pretty(&record).unwrap(),
        )
        .unwrap();
        let notes = install_in(&dir2).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(std::fs::read_to_string(&target2).unwrap(), PROMPTS[0].1);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }
}
