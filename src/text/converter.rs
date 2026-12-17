//! 一次 CLI 執行共用一份官方 OpenCC 與 Jieba 詞典。
use anyhow::{Context, Result, ensure};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;

struct Converter {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Converter {
    fn start() -> Result<Self> {
        let root = std::env::var_os("NOVEL_READER_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").into());
        ensure!(
            root.join("node_modules/opencc").is_dir()
                && root.join("node_modules/opencc-jieba").is_dir(),
            "請在 {} 執行 npm ci 安裝 OpenCC 及 Jieba",
            root.display()
        );
        let mut cmd = Command::new("node");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd
            .current_dir(root)
            .args(["--input-type=commonjs", "-e", include_str!("converter.cjs")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("無法啟動 Node.js，請檢查 PATH")?;
        Ok(Self {
            input: child.stdin.take().context("轉換器輸入不可用")?,
            output: BufReader::new(child.stdout.take().context("轉換器輸出不可用")?),
            child,
        })
    }

    fn convert(&mut self, text: &[String]) -> Result<Vec<String>> {
        let mut request = serde_json::to_vec(text)?;
        request.push(b'\n');
        self.input.write_all(&request)?;
        let mut result = String::new();
        ensure!(
            self.output.read_line(&mut result)? != 0,
            "OpenCC + Jieba 程序中止，請檢查套件及平台支援"
        );
        let output: Vec<String> = serde_json::from_str(&result)?;
        ensure!(output.len() == text.len(), "轉換器回傳的段落數不符");
        Ok(output)
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static ENGINE: Mutex<Option<Converter>> = Mutex::new(None);

pub(super) fn convert(text: &[String]) -> Result<Vec<String>> {
    if text.iter().all(|s| s.is_ascii()) {
        return Ok(text.to_owned());
    }
    let mut engine = ENGINE.lock().expect("轉換器鎖定失敗");
    if engine.is_none() {
        *engine = Some(Converter::start()?);
    }
    engine.as_mut().unwrap().convert(text)
}

pub(crate) fn shutdown() {
    if let Ok(mut engine) = ENGINE.lock() {
        engine.take();
    }
}
