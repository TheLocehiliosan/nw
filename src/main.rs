#![allow(clippy::collapsible_if)]
#![allow(clippy::too_many_arguments)]

mod audit;
mod db;
mod document;
mod dump;
mod layout;
mod paths;
mod table_sort;
mod tui;
mod update;
mod wikitext;

use crate::audit::{run_audit, AuditKind};
use crate::db::Db;
use crate::paths::db_path;
use crate::tui::{ensure_db_or_hint, run_reader, ReaderOptions};
use crate::update::{run_update, UpdateOptions};
use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "nw", version, about = "NetHackWiki terminal reader")]
struct Cli {
    /// Override data directory (default: XDG `$XDG_DATA_HOME/nw` or `~/.local/share/nw`)
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,

    /// Open this page in the interactive reader (when no subcommand)
    #[arg(trailing_var_arg = true)]
    title: Vec<String>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Download / refresh the local wiki database
    Update {
        /// Rebuild even if the remote dump identity is unchanged
        #[arg(long, short)]
        force: bool,
        /// Use a local XML/XML.GZ dump instead of downloading
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Print a page to stdout and exit
    Print {
        /// Page title
        #[arg(required = true)]
        title: Vec<String>,
    },
    /// Full-text search across article bodies
    Search {
        /// Search phrase (quote multi-word queries)
        #[arg(required = true)]
        query: Vec<String>,
        /// Max results
        #[arg(long, short = 'n', default_value_t = 30)]
        limit: usize,
    },
    /// Inspect dump-derived statistics to guide inclusion / rendering
    Audit {
        #[command(subcommand)]
        kind: AuditCommands,
    },
}

#[derive(Subcommand, Debug)]
enum AuditCommands {
    /// Namespace counts and inclusion notes
    Namespaces,
    /// Top templates by usage
    Templates,
    /// Scribunto / Module: evidence
    Modules,
    /// Unresolved ttymap/replacechars legend glyph RHSes
    Ttymap,
    /// Leftover `[[` / `]]` in rendered article bodies
    Brackets,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Some(Commands::Update { force, from }) => run_update(UpdateOptions {
            data_dir: cli.data_dir,
            force,
            local_dump: from,
        }),
        Some(Commands::Print { title }) => {
            ensure_db_or_hint(cli.data_dir.as_ref())?;
            run_reader(ReaderOptions {
                data_dir: cli.data_dir,
                initial_title: Some(title.join(" ")),
                print_only: true,
            })
        }
        Some(Commands::Search { query, limit }) => {
            ensure_db_or_hint(cli.data_dir.as_ref())?;
            let path = db_path(cli.data_dir.as_ref());
            {
                let db = Db::open_readwrite(&path)?;
                db.ensure_fts()?;
            }
            let db = Db::open_readonly(&path)?;
            let q = query.join(" ");
            let hits = db.search_fulltext(&q, limit)?;
            if hits.is_empty() {
                println!("No pages matched {q:?}");
            } else {
                for hit in hits {
                    println!("{}", hit.title);
                    if !hit.snippet.is_empty() {
                        println!("  {}", hit.snippet);
                    }
                }
            }
            Ok(())
        }
        Some(Commands::Audit { kind }) => {
            ensure_db_or_hint(cli.data_dir.as_ref())?;
            let kind = match kind {
                AuditCommands::Namespaces => AuditKind::Namespaces,
                AuditCommands::Templates => AuditKind::Templates,
                AuditCommands::Modules => AuditKind::Modules,
                AuditCommands::Ttymap => AuditKind::Ttymap,
                AuditCommands::Brackets => AuditKind::Brackets,
            };
            run_audit(kind, cli.data_dir)
        }
        None => {
            ensure_db_or_hint(cli.data_dir.as_ref())?;
            let initial = if cli.title.is_empty() {
                None
            } else {
                Some(cli.title.join(" "))
            };
            run_reader(ReaderOptions {
                data_dir: cli.data_dir,
                initial_title: initial,
                print_only: false,
            })
        }
    }
}
