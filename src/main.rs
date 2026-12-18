//! novel-reader CLI 入口。單一執行檔，clap subcommands。
//! 書目錄以 --book 指定或在書目錄內執行，啟動時切換工作目錄。

mod config;
mod entries;
mod lookup;
mod memory;
mod orchestrate;
mod preprocess;
mod prompts;
mod schema;
mod source;
mod spotcheck;
mod stages;
mod summary;
mod text;
mod verify;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "novel-reader", version, about = "長篇中文小說可查證分析管線")]
struct Cli {
    /// 書目錄，預設目前目錄
    #[arg(long, global = true)]
    book: Option<PathBuf>,
    /// 密度檔位，compact 150:1、default 90:1、detailed 60:1
    #[arg(long, global = true, default_value = "default")]
    preset: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 切章分批匯入原文
    Preprocess {
        /// 來源檔，位置參數或 --input 皆可
        file: Option<String>,
        /// 來源檔，與位置參數二選一，兩者都給以此為準
        #[arg(long = "input")]
        input: Option<String>,
        /// 來源編碼，utf8 失敗時自動改試 gb18030
        #[arg(long, default_value = "utf8")]
        encoding: String,
        /// 只匯入前 N 章，含非正文
        #[arg(long)]
        limit: Option<usize>,
        /// 廣告行正則，命中的行移除
        #[arg(long)]
        ad: Option<String>,
        /// 非正文章標題正則，可重複給
        #[arg(long = "exclude-title")]
        exclude_title: Vec<String>,
        /// 只匯入前 N 章正文，非正文不計
        #[arg(long = "story-limit")]
        story_limit: Option<usize>,
        /// 連載增量追加，餵更新後的完整原文，只切新章
        #[arg(long, conflicts_with = "force")]
        append: bool,
        /// 清除重匯入，僅無已驗收批次時允許
        #[arg(long)]
        force: bool,
    },
    /// 驗證並發布 L1 批次
    Verify {
        /// 批號，位置參數或 --batch 皆可
        batch: Option<usize>,
        /// 批號，與位置參數二選一，兩者都給以此為準
        #[arg(long = "batch")]
        batch_flag: Option<usize>,
        /// 閱讀子代理自檢，先自動修復再驗證，不發布
        #[arg(long)]
        selfcheck: bool,
        /// 驗證前先跑自動修復並印 FIX
        #[arg(long)]
        fix: bool,
        /// 驗證通過後發布本批，WARNING 須先以 --ack 全數確認
        #[arg(long)]
        publish: bool,
        /// 定點修復已驗收批次，只替換切片，不追加 index、recap 與 rolling state
        #[arg(long)]
        repair: bool,
        /// 確認指定 WARNING ID，可重複給，發布時須與警告全集一致
        #[arg(long)]
        ack: Vec<String>,
    },
    /// 由條目 JSON 組裝 L1 切片、rolling state 與 index delta
    Entries {
        /// 批號，位置參數或 --batch 皆可
        batch: Option<usize>,
        /// 批號，與位置參數二選一，兩者都給以此為準
        #[arg(long = "batch")]
        batch_flag: Option<usize>,
    },
    /// 階段管理，L1 派發、分篇、L2 分析與 L3 合併
    Stages {
        #[command(subcommand)]
        command: StagesCommand,
    },
    /// 調度狀態機，輸出下一個動作與子代理 brief
    Orchestrate {
        /// 上一輪 verify 失敗訊息，傳回後下一步為修復
        #[arg(long)]
        failed: Option<String>,
    },
    /// 分段劇情摘要規劃、組裝與檢查
    Summary {
        #[command(subcommand)]
        command: SummaryCommand,
    },
    /// 章節、引文與實體檢索
    Lookup {
        #[command(subcommand)]
        command: LookupCommand,
    },
    /// 固定種子抽樣已驗收批次，產出語意複核包
    Spotcheck {
        /// 抽樣種子，相同種子結果可重現
        #[arg(long, default_value_t = 0)]
        seed: u64,
        /// 抽樣批數
        #[arg(long, default_value_t = 3)]
        count: usize,
    },
    /// 套用未完成的發布交易並刪除交易檔
    Recover,
}

#[derive(Subcommand)]
enum StagesCommand {
    /// 印出章數、已驗收進度、下一批與 L2 L3 狀態
    Status,
    /// 組裝記憶包並印出下一批 L1 派發參數
    Next,
    /// 產出分篇視窗素材，未定篇區間每批切片前三行
    Window,
    /// 驗證 staging/arcs.md 分篇表並發布
    Arcs,
    /// 產出指定篇的 L2 分析素材包
    Packet {
        /// 篇號
        arc: usize,
    },
    /// 驗證指定篇 L2 分析，引文佔位符複驗填入後發布
    Finish {
        /// 篇號
        arc: usize,
    },
    /// 合併 L2 篇章與 L3 專題為總檔
    Merge,
    /// 從既有切片重建 state/recap.md
    Recap,
    /// 界內章節逐行搜尋關鍵字
    Search {
        /// 起始章號
        start: usize,
        /// 結束章號
        end: usize,
        /// 關鍵字
        word: String,
    },
    /// 產生每 N 批彙總報告，內容取自 recap，格式由程式保證
    Report {
        /// 起始批號
        from: usize,
        /// 結束批號
        to: usize,
    },
    /// 組裝界內素材，已驗收批次給切片，其餘列入重讀
    Bounded {
        /// 起始章號
        start: usize,
        /// 結束章號
        end: usize,
    },
}

#[derive(Subcommand)]
enum SummaryCommand {
    /// 依已驗收章節產出分段摘要計畫
    Plan {
        /// 每段原文漢字預算覆寫，章節邊界對齊
        #[arg(long = "hanzi-per-segment")]
        hanzi_per_segment: Option<usize>,
        /// 每段原估漢字數覆寫，實際目標另受段內素材量限制
        #[arg(long = "words-per-segment")]
        words_per_segment: Option<usize>,
        /// 防灌水上限倍率覆寫（0.9 到 1.2），不作產出目標
        #[arg(long)]
        material_ratio: Option<f64>,
        /// 上限容差比例覆寫
        #[arg(long)]
        tolerance: Option<f64>,
        /// 骨架除數覆寫，素材必大於成品仍由啟動檢查把關
        #[arg(long = "skeleton-divisor")]
        skeleton_divisor: Option<f64>,
    },
    /// 逐段計漢字並對照計畫容差
    Check {
        /// 摘要檔路徑
        #[arg(long, default_value = summary::SUMMARY)]
        file: String,
        /// 計畫檔路徑
        #[arg(long, default_value = summary::PLAN)]
        plan: String,
        /// 先正規化字形與標題格式再檢查
        #[arg(long)]
        fix: bool,
    },
    /// 產出分段素材包，只含該段章號範圍素材與該時點有效實體
    Material {
        /// 計畫檔路徑
        #[arg(long, default_value = summary::PLAN)]
        plan: String,
        /// 素材包目錄
        #[arg(long, default_value = "staging/summary_material")]
        out: String,
    },
    /// 組裝分段檔為 accepted/summary.md，須先有 staging/summary_review.md 定案憑證
    Assemble {
        /// 計畫檔路徑
        #[arg(long, default_value = summary::PLAN)]
        plan: String,
        /// 分段檔目錄
        #[arg(long, default_value = "staging/summary_segments")]
        segments: String,
        /// 輸出摘要檔路徑
        #[arg(long, default_value = summary::SUMMARY)]
        file: String,
    },
}

#[derive(Subcommand)]
enum LookupCommand {
    /// 印出原文指定章號範圍正文
    Range {
        /// 原文檔路徑
        file: String,
        /// 起始章號
        start: usize,
        /// 結束章號
        end: usize,
        /// 原文編碼，utf8 失敗時自動改試 gb18030
        #[arg(long, default_value = "utf8")]
        encoding: String,
    },
    /// 在指定章定位引文並印出座標紀錄
    Quote {
        /// 原文檔路徑
        file: String,
        /// 章號
        chapter: usize,
        /// 引文原句
        text: String,
        /// 原文編碼，utf8 失敗時自動改試 gb18030
        #[arg(long, default_value = "utf8")]
        encoding: String,
    },
    /// 查實體最新紀錄、別名與歷史變化
    Entity {
        /// 實體名稱或別名
        name: String,
        /// 只回傳在該章有效的紀錄，判定 valid_from 與 valid_to 區間。
        #[arg(long)]
        at: Option<u64>,
    },
    /// 驗證並發布 staging/extra.jsonl 補引文到指定篇
    Supplement {
        /// 篇號
        arc: usize,
    },
}

fn run(cli: Cli) -> Result<i32> {
    let preset = config::Preset::parse(&cli.preset)?;
    let cfg = config::ResolvedConfig::resolve(preset, &config::Overrides::default())?;
    if let Some(book) = &cli.book {
        std::env::set_current_dir(book)?;
    }
    match cli.command {
        Command::Preprocess {
            file,
            input,
            encoding,
            limit,
            ad,
            exclude_title,
            story_limit,
            append,
            force,
        } => {
            let file = input
                .or(file)
                .ok_or_else(|| anyhow::anyhow!("缺少來源檔，位置參數或 --input"))?;
            preprocess::prepare(
                &cfg.batch,
                &file,
                &encoding,
                limit,
                ad.as_deref(),
                &exclude_title,
                story_limit,
                force,
                append,
            )?;
            for note in prompts::install()? {
                eprintln!("{note}");
            }
        }
        Command::Verify {
            batch,
            batch_flag,
            selfcheck,
            fix,
            publish,
            repair,
            ack,
        } => {
            let batch = batch_flag
                .or(batch)
                .ok_or_else(|| anyhow::anyhow!("缺少批號，位置參數或 --batch"))?;
            verify::verify(&cfg, batch, selfcheck, fix, publish, repair, &ack)?
        }
        Command::Entries { batch, batch_flag } => {
            let batch = batch_flag
                .or(batch)
                .ok_or_else(|| anyhow::anyhow!("缺少批號，位置參數或 --batch"))?;
            let manifest = schema::load_manifest()?;
            let record = manifest
                .batches
                .get(batch.wrapping_sub(1))
                .ok_or_else(|| anyhow::anyhow!("批號 {batch} 不存在"))?;
            let batch_text = schema::batch_text(record)?;
            let story = entries::story_chapters(&manifest, record.start as i64, record.end as i64);
            for fix in entries::assemble(
                &cfg.l1,
                batch,
                record.start as i64,
                record.end as i64,
                &batch_text,
                &story,
            )? {
                println!("FIX {fix}");
            }
        }
        Command::Stages { command } => {
            let (name, arg) = match command {
                StagesCommand::Status => ("status", None),
                StagesCommand::Next => ("next", None),
                StagesCommand::Window => ("window", None),
                StagesCommand::Arcs => ("arcs", None),
                StagesCommand::Packet { arc } => ("packet", Some(arc)),
                StagesCommand::Finish { arc } => ("finish", Some(arc)),
                StagesCommand::Merge => ("merge", None),
                StagesCommand::Recap => ("recap", None),
                StagesCommand::Search { start, end, word } => {
                    return stages::search(start, end, &word).map(|_| 0);
                }
                StagesCommand::Report { from, to } => {
                    return stages::report(from, to).map(|_| 0);
                }
                StagesCommand::Bounded { start, end } => {
                    let data = stages::bounded(start, end)?;
                    print!("{}", schema::dump(&data));
                    return Ok(0);
                }
            };
            stages::run(&cfg, name, arg)?;
        }
        Command::Orchestrate { failed } => {
            for note in prompts::install()? {
                eprintln!("{note}");
            }
            orchestrate::next_action(&cfg, failed.as_deref())?;
        }
        Command::Summary { command } => match command {
            SummaryCommand::Plan {
                hanzi_per_segment,
                words_per_segment,
                material_ratio,
                tolerance,
                skeleton_divisor,
            } => {
                let cfg = config::ResolvedConfig::resolve(
                    preset,
                    &config::Overrides {
                        hanzi_per_segment,
                        words_per_segment,
                        material_ratio_cap: material_ratio,
                        tolerance,
                        skeleton_divisor,
                    },
                )?;
                summary::plan(&cfg)?;
            }
            SummaryCommand::Check { file, plan, fix } => {
                if fix {
                    return summary::fix_summary(&cfg, &file, &plan);
                }
                return summary::check_summary(&cfg, &file, &plan);
            }
            SummaryCommand::Material { plan, out } => {
                // 舊書直接重做摘要時，也要套用新版寫手與審核規則。
                for note in prompts::install()? {
                    eprintln!("{note}");
                }
                return summary::material(&plan, &out);
            }
            SummaryCommand::Assemble {
                plan,
                segments,
                file,
            } => {
                return summary::assemble(&cfg, &plan, &segments, &file);
            }
        },
        Command::Lookup { command } => match command {
            LookupCommand::Range {
                file,
                start,
                end,
                encoding,
            } => lookup::range(&file, start, end, &encoding)?,
            LookupCommand::Quote {
                file,
                chapter,
                text,
                encoding,
            } => lookup::quote(&file, chapter, &text, &encoding)?,
            LookupCommand::Entity { name, at } => lookup::entity(&name, at)?,
            LookupCommand::Supplement { arc } => lookup::supplement(arc)?,
        },
        Command::Spotcheck { seed, count } => {
            spotcheck::spotcheck(seed, count)?;
        }
        Command::Recover => schema::recover()?,
    }
    Ok(0)
}

fn main() -> ExitCode {
    let result = run(Cli::parse());
    text::converter::shutdown();
    match result {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("{err:#}");
            ExitCode::FAILURE
        }
    }
}
