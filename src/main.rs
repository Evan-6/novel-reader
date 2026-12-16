//! novel-reader CLI 入口。單一執行檔，clap subcommands。
//! 書目錄以 --book 指定或在書目錄內執行，啟動時切換工作目錄。

mod entries;
mod lookup;
mod memory;
mod orchestrate;
mod preprocess;
mod prompts;
mod schema;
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
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 切章分批匯入原文
    Preprocess {
        /// 來源檔，位置參數或 --input 皆可
        file: Option<String>,
        #[arg(long = "input")]
        input: Option<String>,
        #[arg(long, default_value = "utf8")]
        encoding: String,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        ad: Option<String>,
        #[arg(long = "exclude-title")]
        exclude_title: Vec<String>,
        #[arg(long = "story-limit")]
        story_limit: Option<usize>,
        #[arg(long, conflicts_with = "force")]
        append: bool,
        #[arg(long)]
        force: bool,
    },
    /// 驗證並發布 L1 批次
    Verify {
        /// 批號，位置參數或 --batch 皆可
        batch: Option<usize>,
        #[arg(long = "batch")]
        batch_flag: Option<usize>,
        #[arg(long)]
        selfcheck: bool,
        #[arg(long)]
        fix: bool,
        #[arg(long)]
        publish: bool,
        #[arg(long)]
        ack: Vec<String>,
    },
    /// 由條目 JSON 組裝 L1 切片、rolling state 與 index delta
    Entries {
        /// 批號，位置參數或 --batch 皆可
        batch: Option<usize>,
        #[arg(long = "batch")]
        batch_flag: Option<usize>,
    },
    Stages {
        #[command(subcommand)]
        command: StagesCommand,
    },
    Orchestrate {
        #[arg(long)]
        failed: Option<String>,
    },
    Summary {
        #[command(subcommand)]
        command: SummaryCommand,
    },
    Lookup {
        #[command(subcommand)]
        command: LookupCommand,
    },
    Spotcheck {
        #[arg(long, default_value_t = 0)]
        seed: u64,
        #[arg(long, default_value_t = 3)]
        count: usize,
    },
    Recover,
}

#[derive(Subcommand)]
enum StagesCommand {
    Status,
    Next,
    Window,
    Arcs,
    Packet {
        arc: usize,
    },
    Finish {
        arc: usize,
    },
    Merge,
    Recap,
    Search {
        start: usize,
        end: usize,
        word: String,
    },
    /// 產生每 N 批彙總報告，內容取自 recap，格式由程式保證
    Report {
        from: usize,
        to: usize,
    },
    Bounded {
        start: usize,
        end: usize,
    },
}

#[derive(Subcommand)]
enum SummaryCommand {
    Plan {
        #[arg(long = "chapters-per-segment", default_value_t = 10)]
        chapters_per_segment: usize,
        #[arg(long = "words-per-segment", default_value_t = 500)]
        words_per_segment: usize,
        #[arg(long, default_value_t = 0.1)]
        tolerance: f64,
    },
    Check {
        #[arg(long, default_value = "accepted/summary.md")]
        file: String,
        #[arg(long, default_value = "staging/summary_plan.json")]
        plan: String,
        /// 先正規化字形與標題格式再檢查
        #[arg(long)]
        fix: bool,
    },
    /// 組裝分段檔為 accepted/summary.md，標題與字形由程式保證
    Assemble {
        #[arg(long, default_value = "staging/summary_plan.json")]
        plan: String,
        #[arg(long, default_value = "staging/summary_segments")]
        segments: String,
        #[arg(long, default_value = "accepted/summary.md")]
        file: String,
    },
}

#[derive(Subcommand)]
enum LookupCommand {
    Range {
        file: String,
        start: usize,
        end: usize,
        #[arg(long, default_value = "utf8")]
        encoding: String,
    },
    Quote {
        file: String,
        chapter: usize,
        text: String,
        #[arg(long, default_value = "utf8")]
        encoding: String,
    },
    Entity {
        name: String,
        /// 只回傳在該章有效的紀錄，判定 valid_from 與 valid_to 區間。
        #[arg(long)]
        at: Option<u64>,
    },
    Supplement {
        arc: usize,
    },
}

fn run(cli: Cli) -> Result<i32> {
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
            ack,
        } => {
            let batch = batch_flag
                .or(batch)
                .ok_or_else(|| anyhow::anyhow!("缺少批號，位置參數或 --batch"))?;
            verify::verify(batch, selfcheck, fix, publish, &ack)?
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
            for fix in
                entries::assemble(batch, record.start as i64, record.end as i64, &batch_text)?
            {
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
            stages::run(name, arg)?;
        }
        Command::Orchestrate { failed } => {
            for note in prompts::install()? {
                eprintln!("{note}");
            }
            orchestrate::next_action(failed.as_deref())?;
        }
        Command::Summary { command } => match command {
            SummaryCommand::Plan {
                chapters_per_segment,
                words_per_segment,
                tolerance,
            } => {
                summary::plan(chapters_per_segment, words_per_segment, tolerance)?;
            }
            SummaryCommand::Check { file, plan, fix } => {
                if fix {
                    summary::fix_summary(&file, &plan)?;
                }
                return summary::check_summary(&file, &plan);
            }
            SummaryCommand::Assemble {
                plan,
                segments,
                file,
            } => {
                return summary::assemble(&plan, &segments, &file);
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
    match run(Cli::parse()) {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("{err:#}");
            ExitCode::FAILURE
        }
    }
}
