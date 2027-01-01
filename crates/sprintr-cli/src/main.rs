// SPDX-License-Identifier: Apache-2.0

use clap::{Args, Parser, Subcommand};
use sprintr_prototype::{ReplayMode, symbols::ModuleMap};
use std::fs::File;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod browser;
mod schema;

#[derive(Parser)]
#[command(name = "sprintr", version, about = "Read sprintr recordings")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run read-only DataFusion SQL over a directory of Sprintr OTAP Parquet.
    Query {
        #[command(flatten)]
        options: SqlOptions,
        /// One SQL query, e.g. 'SELECT * FROM exceptions'.
        sql: String,
    },
    /// Open a read-only SQL session. Terminate queries with ; and use .refresh to rediscover files.
    Shell(SqlOptions),
    /// Publish a static, navigable browser for sprintr JSON Lines recordings.
    Browse(browser::Options),
    /// Compare catalogs exported by instrumented applications.
    #[command(subcommand)]
    Schema(schema::Command),
    /// Stream a JSON Lines recording as formatted text.
    Replay {
        /// Recording to read (default: stdin; use - for stdin explicitly).
        input: Option<PathBuf>,
        /// Print call stacks using symbol packs embedded in the recording.
        #[arg(long, conflicts_with = "module_map")]
        symbols: bool,
        /// Print call stacks with linked addresses from the originating process's module map.
        #[arg(long, value_name = "FILE")]
        module_map: Option<PathBuf>,
    },
}

#[derive(Args)]
struct SqlOptions {
    /// Recording directory or tree of recording directories.
    directory: PathBuf,
    /// Stream one JSON object per row instead of printing tables.
    #[arg(long)]
    json: bool,
    /// DataFusion query pool in MiB.
    #[arg(long)]
    memory_mib: Option<usize>,
    /// Existing directory for private scratch space.
    #[arg(long)]
    scratch: Option<PathBuf>,
}

// Keep the JSON-only CLI build independent of the Arrow workspace and its submodule.
fn sql_reader(options: SqlOptions, sql: Option<String>) -> io::Result<()> {
    let binary = format!("sprintr-serve{}", std::env::consts::EXE_SUFFIX);
    let sibling = std::env::current_exe()?.with_file_name(&binary);
    let mut reader = std::process::Command::new(if sibling.try_exists()? {
        sibling
    } else {
        PathBuf::from(binary)
    });
    if let Some(sql) = sql {
        reader.arg("--query").arg(sql);
    } else {
        reader.arg("--shell");
    }
    if options.json {
        reader.arg("--json");
    }
    if let Some(mib) = options.memory_mib {
        reader.arg("--memory-mib").arg(mib.to_string());
    }
    if let Some(dir) = options.scratch {
        reader.arg("--scratch").arg(dir);
    }
    reader.arg("--").arg(options.directory);
    #[cfg(unix)]
    let error = {
        use std::os::unix::process::CommandExt;
        reader.exec()
    };
    #[cfg(not(unix))]
    let error = match reader.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(e) => e,
    };
    Err(io::Error::new(
        error.kind(),
        format!(
            "cannot start sprintr-serve: {error}; install the OTAP reader alongside sprintr or on PATH"
        ),
    ))
}

fn open(path: &Path) -> io::Result<BufReader<File>> {
    File::open(path)
        .map(BufReader::new)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

fn run(command: Command) -> io::Result<()> {
    let (input, symbols, module_map) = match command {
        Command::Query { options, sql } => return sql_reader(options, Some(sql)),
        Command::Shell(options) => return sql_reader(options, None),
        Command::Browse(options) => return browser::publish(options),
        Command::Schema(command) => return schema::run(command),
        Command::Replay {
            input,
            symbols,
            module_map,
        } => (input, symbols, module_map),
    };
    let map: ModuleMap;
    let mode = if let Some(path) = module_map {
        map = serde_json::from_reader(open(&path)?).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {e}", path.display()),
            )
        })?;
        ReplayMode::ModuleMap(&map)
    } else if symbols {
        ReplayMode::EmbeddedSymbols
    } else {
        ReplayMode::Plain
    };
    let out = io::stdout().lock();
    match input.as_deref() {
        Some(path) if path != Path::new("-") => mode
            .replay(open(path)?, out)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
        _ => mode.replay(io::stdin().lock(), out),
    }
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sprintr: {e}");
            ExitCode::FAILURE
        }
    }
}
