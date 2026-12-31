// SPDX-License-Identifier: Apache-2.0

//! Validate closed inputs, then publish the native reader's fact tables in
//! groups. A suite never becomes a single UNION ALL plan with thousands of arms.

mod manifest;
#[cfg(all(test, feature = "recording"))]
mod tests;

use super::{IndexMode, Input, Recording, err};
use manifest::Entry;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, BufWriter, Write},
    num::NonZeroU32,
    path::Path,
};

const WORKSHEET: &str = include_str!("../../../../../.github/skills/sprintr-debug/facts.sql");

fn private_dir(parent: &Path) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(parent)
}

pub(crate) async fn export(
    jobs: Vec<Input>,
    out: &Path,
    revision: Option<String>,
    attempt: Option<NonZeroU32>,
    expect: Option<&Path>,
    scratch: Option<&Path>,
    budget: usize,
) -> io::Result<()> {
    if out.try_exists()? || out.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            out.display().to_string(),
        ));
    }
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize()?;
    let scratch = scratch.map(Path::canonicalize).transpose()?;
    for job in &jobs {
        let root = job.root.canonicalize()?;
        if parent.starts_with(&root) || scratch.as_ref().is_some_and(|dir| dir.starts_with(&root)) {
            return Err(err(
                "keep the export and scratch space outside the input suite",
            ));
        }
    }
    let entries = manifest::discover(&jobs, revision.as_deref(), attempt, expect)?;
    let stage = private_dir(&parent)?;
    let temp = private_dir(scratch.as_deref().unwrap_or(&std::env::temp_dir()))?;
    let mut inventory = BufWriter::new(File::create_new(stage.path().join("inventory.jsonl"))?);
    let mut shapes = BTreeMap::new();
    let mut remaining = entries.as_slice();
    let mut total = 0u64;
    let mut group = 0;
    // Plan for 8 KiB per event and limit the number of file sets per scan.
    // Never split an execution: definitions may be in another partition.
    let target = (budget / 8192).max(1) as u64;
    while !remaining.is_empty() {
        let mut events = 0u64;
        let mut n = 0;
        for entry in remaining.iter().take(64) {
            if n > 0 && events.saturating_add(entry.events()) > target {
                break;
            }
            events += entry.events();
            n += 1;
        }
        let (chunk, tail) = remaining.split_at(n);
        export_group(chunk, group, temp.path(), stage.path(), budget, &mut shapes)
            .await
            .map_err(|e| {
                err(format!(
                    "group {group} starting at {}: {e}",
                    chunk[0].guid()
                ))
            })?;
        for entry in chunk {
            serde_json::to_writer(&mut inventory, entry)?;
            writeln!(inventory)?;
        }
        remaining = tail;
        total += events;
        group += 1;
        eprintln!(
            "Validated {}/{} recordings ({total} events)",
            entries.len() - tail.len(),
            entries.len()
        );
    }
    inventory.flush()?;
    drop(inventory);
    fs::write(
        stage.path().join("facts.sql"),
        format!("{}\n{WORKSHEET}", include_str!("suite.sql")),
    )?;
    fs::rename(stage.path(), out)?;
    println!(
        "{} recordings, {total} events in {}",
        entries.len(),
        out.display()
    );
    Ok(())
}

async fn export_group(
    entries: &[Entry],
    group: usize,
    scratch: &Path,
    stage: &Path,
    budget: usize,
    shapes: &mut BTreeMap<String, String>,
) -> io::Result<()> {
    let parts = tempfile::tempdir_in(scratch)?;
    let mut counts = BTreeMap::new();
    for entry in entries {
        entry.stage(parts.path()).map_err(|e| {
            err(format!(
                "{}:{} ({}): {e}",
                entry.job,
                entry.path,
                entry.guid()
            ))
        })?;
        counts.insert(entry.guid(), entry.events());
    }
    let input = Input {
        name: "suite".into(),
        root: parts.path().canonicalize()?,
    };
    let db = Recording::new(vec![input], Some(scratch), budget)?;
    db.index(IndexMode::Suite).await?;
    let stats = db
        .rows(
            "SELECT r.source_name,r.guid,count(*) AS n,count(s.origin) AS defined
        FROM records r LEFT JOIN statements s
        ON s.guid=r.guid AND s.field=concat('defs.log.statement:',cast(r.stmt AS VARCHAR))
        GROUP BY r.source_name,r.guid",
            vec![],
        )
        .await?;
    for row in stats {
        let guid = row["source_name"]
            .as_str()
            .ok_or_else(|| err("missing source GUID"))?;
        if row["guid"] != guid {
            return Err(err(format!(
                "manifest {guid} contains records for {}",
                row["guid"]
            )));
        }
        let expected = counts
            .remove(guid)
            .ok_or_else(|| err(format!("unexpected execution {guid}")))?;
        if row["n"] != expected || row["defined"] != expected {
            return Err(err(format!(
                "{guid}: expected {expected} events, found {} with {} statement definitions",
                row["n"], row["defined"]
            )));
        }
    }
    if let Some(guid) = counts.keys().next() {
        return Err(err(format!("no events for {guid}")));
    }
    for row in db
        .rows(
            "SELECT DISTINCT key, sprintr_relation_shape(raw) AS shape
        FROM attrs WHERE starts_with(key,'defs.log.relation:')",
            vec![],
        )
        .await?
    {
        let name = row["key"]
            .as_str()
            .ok_or_else(|| err("missing relation name"))?;
        let shape = row["shape"]
            .as_str()
            .ok_or_else(|| err("missing relation shape"))?;
        if shapes
            .entry(name.to_owned())
            .or_insert_with(|| shape.to_owned())
            != shape
        {
            return Err(err(format!("incompatible recording schemas for {name}")));
        }
    }
    for table in [
        "records",
        "statements",
        "definitions",
        "declarations",
        "attribute_values",
        "refs",
        "chart_endpoints",
    ] {
        fs::copy(
            db._scratch.path().join(format!("{table}.parquet")),
            stage.join(format!("{table}-{group:06}.parquet")),
        )?;
    }
    Ok(())
}
