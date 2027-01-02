// SPDX-License-Identifier: Apache-2.0

use crate::recording::query::Snapshot;
use arrow_json::writer::{LineDelimited, WriterBuilder};
use datafusion::{
    arrow::error::ArrowError,
    arrow::util::pretty::pretty_format_batches,
    dataframe::DataFrame,
    sql::sqlparser::{
        dialect::GenericDialect,
        tokenizer::{Token, Tokenizer, TokenizerError},
    },
};
use std::{
    io::{self, BufRead, IsTerminal, Write},
    path::Path,
};
use tokio_stream::StreamExt;

#[cfg(all(test, feature = "recording"))]
mod tests;

fn output_error(e: ArrowError) -> io::Error {
    match e {
        ArrowError::IoError(_, e) => e,
        e => io::Error::other(e),
    }
}

async fn print(frame: DataFrame, json: bool, out: &mut impl Write) -> io::Result<()> {
    let mut rows = frame.execute_stream().await.map_err(io::Error::other)?;
    if json {
        let mut writer = WriterBuilder::new()
            .with_explicit_nulls(true)
            .build::<_, LineDelimited>(&mut *out);
        while let Some(batch) = rows.next().await {
            writer
                .write(&batch.map_err(io::Error::other)?)
                .map_err(output_error)?;
        }
        writer.finish().map_err(output_error)?;
    } else {
        let mut empty = true;
        while let Some(batch) = rows.next().await {
            let batch = batch.map_err(io::Error::other)?;
            if batch.num_rows() > 0 {
                writeln!(
                    out,
                    "{}",
                    pretty_format_batches(&[batch]).map_err(io::Error::other)?
                )?;
                empty = false;
            }
        }
        if empty {
            writeln!(out, "(0 rows)")?;
        }
    }
    out.flush()
}

pub async fn run(
    root: &Path,
    scratch: Option<&Path>,
    budget: usize,
    query: Option<String>,
    json: bool,
) -> io::Result<()> {
    let open = async || Snapshot::open(root, scratch, budget).await;
    let snapshot = open().await?;
    let mut out = io::stdout().lock();
    if let Some(query) = query {
        return print(snapshot.query(&query).await?, json, &mut out).await;
    }

    let stdin = io::stdin();
    shell(
        snapshot,
        open,
        stdin.lock(),
        stdin.is_terminal(),
        json,
        &mut out,
    )
    .await
}

async fn shell(
    mut snapshot: Snapshot,
    open: impl AsyncFn() -> io::Result<Snapshot>,
    mut input: impl BufRead,
    interactive: bool,
    json: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut sql = String::new();
    if interactive {
        eprintln!("Sprintr SQL. End a query with ;  .tables  .refresh  .quit");
    }
    loop {
        if interactive {
            eprint!(
                "{}",
                if sql.is_empty() {
                    "sprintr> "
                } else {
                    "     ... "
                }
            );
        }
        let eof = input.read_line(&mut sql)? == 0;
        match sql.trim() {
            ".quit" | ".exit" => return Ok(()),
            ".refresh" => {
                match open().await {
                    Ok(next) => snapshot = next,
                    Err(e) if interactive => {
                        eprintln!("Refresh failed; keeping previous snapshot: {e}")
                    }
                    Err(e) => return Err(e),
                }
                sql.clear();
                continue;
            }
            ".tables" => sql = "SELECT table_name FROM information_schema.tables WHERE table_schema='public' ORDER BY table_name;".into(),
            _ => {}
        }
        match last_token(&sql) {
            Ok(None) if eof => return Ok(()),
            Ok(None) => {
                sql.clear();
                continue;
            }
            Ok(Some(Token::SemiColon)) => {}
            _ if !eof => continue,
            _ => {}
        }
        let result = match snapshot.query(&sql).await {
            Ok(frame) => print(frame, json, out).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            if !interactive || error.kind() == io::ErrorKind::BrokenPipe {
                return Err(error);
            }
            eprintln!("{error}");
        }
        if eof {
            return Ok(());
        }
        sql.clear();
    }
}

fn last_token(sql: &str) -> Result<Option<Token>, TokenizerError> {
    Tokenizer::new(&GenericDialect, sql)
        .tokenize()
        .map(|tokens| {
            tokens
                .into_iter()
                .rev()
                .find(|t| !matches!(t, Token::Whitespace(_)))
        })
}
