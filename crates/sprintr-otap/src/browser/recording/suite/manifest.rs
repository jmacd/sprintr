// SPDX-License-Identifier: Apache-2.0

//! Watertown's manifest is an input adapter. The OTAP reader below it only
//! needs a physical namespace, an expected execution GUID and a row count.

use super::super::{Input, err};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufRead, BufReader},
    num::NonZeroU32,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

#[derive(Deserialize)]
struct FileInfo {
    bytes: u64,
    blake3: String,
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    format: String,
    complete: bool,
    execution_guid: String,
    events: u64,
    instance: String,
    command: String,
    command_outcome: String,
    factory: Option<String>,
    argv: Vec<String>,
    pond_version: String,
    started_at: String,
    finished_at: String,
    elapsed_ms: u64,
    writer: String,
    stack_depth: u64,
    #[serde(skip_serializing)]
    files: BTreeMap<String, FileInfo>,
}

#[derive(Serialize)]
pub(super) struct Entry {
    pub job: String,
    pub path: String,
    fixture: String,
    revision: Option<String>,
    attempt: Option<NonZeroU32>,
    manifest_blake3: String,
    #[serde(flatten)]
    manifest: Manifest,
    #[serde(skip)]
    root: PathBuf,
}

// The suite runner appends -YYYYMMDDTHHMMSSZ.random to a fixture name.
fn fixture(instance: &str) -> &str {
    if let Some((name, suffix)) = instance.rsplit_once('-')
        && let Some((stamp, _)) = suffix.split_once('.')
        && stamp.len() == 16
        && stamp.bytes().enumerate().all(|(i, b)| match i {
            8 => b == b'T',
            15 => b == b'Z',
            _ => b.is_ascii_digit(),
        })
    {
        return name;
    }
    instance
}

impl Entry {
    fn read(
        job: &Input,
        dir: &Path,
        revision: Option<&str>,
        attempt: Option<NonZeroU32>,
    ) -> io::Result<Self> {
        if dir.join("INCOMPLETE").try_exists()? {
            return Err(err("partial recording: INCOMPLETE marker"));
        }
        let path = dir.join("manifest.json");
        if !path.try_exists()? {
            return Err(err("missing manifest.json"));
        }
        let bytes = fs::read(path)?;
        let document: serde_json::Value = serde_json::from_slice(&bytes).map_err(err)?;
        if document["complete"] == false {
            return Err(err("partial recording: complete=false"));
        }
        let manifest: Manifest = serde_json::from_value(document).map_err(err)?;
        if manifest.format != "watertown.sprintr.v1" {
            return Err(err(format!(
                "unsupported manifest format {:?}",
                manifest.format
            )));
        }
        let guid = &manifest.execution_guid;
        if guid.len() != 32
            || !guid
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || guid == "00000000000000000000000000000000"
        {
            return Err(err("invalid execution GUID"));
        }
        if manifest.events == 0 || !matches!(manifest.command_outcome.as_str(), "success" | "error")
        {
            return Err(err("invalid event count or command outcome"));
        }
        let relative = dir.strip_prefix(&job.root).map_err(err)?;
        Ok(Self {
            job: job.name.clone(),
            path: relative
                .to_str()
                .ok_or_else(|| err("non-UTF8 recording path"))?
                .into(),
            fixture: fixture(&manifest.instance).into(),
            revision: revision.map(str::to_owned),
            attempt,
            manifest_blake3: blake3::hash(&bytes).to_hex().to_string(),
            manifest,
            root: dir.to_owned(),
        })
    }

    pub fn guid(&self) -> &str {
        &self.manifest.execution_guid
    }

    pub fn events(&self) -> u64 {
        self.manifest.events
    }

    /// Copy only files found under this capture, never paths supplied by
    /// the manifest. Verify the exact bytes the query engine will read.
    pub fn stage(&self, dest: &Path) -> io::Result<()> {
        let capture = self.root.join("capture");
        if !capture.try_exists()? {
            return Err(err("missing capture directory"));
        }
        let mut missing: BTreeSet<_> = self.manifest.files.keys().map(String::as_str).collect();
        let mut tables = BTreeSet::new();
        for item in WalkDir::new(&capture)
            .follow_root_links(false)
            .sort_by_file_name()
        {
            let item = item.map_err(err)?;
            if item.file_type().is_dir() {
                continue;
            }
            let relative = item.path().strip_prefix(&self.root).map_err(err)?;
            let key = relative
                .to_str()
                .ok_or_else(|| err("non-UTF8 capture path"))?;
            if !item.file_type().is_file() || !missing.remove(key) {
                return Err(err(format!("unexpected capture entry {key}")));
            }
            let info = &self.manifest.files[key];
            let [_, table, partition, file] = key.split('/').collect::<Vec<_>>()[..] else {
                return Err(err(format!("invalid capture layout: {key}")));
            };
            if !matches!(
                table,
                "logs" | "log_attrs" | "scope_attrs" | "resource_attrs"
            ) || !partition.starts_with("_part_id=")
                || partition == "_part_id="
                || !file.ends_with(".parquet")
            {
                return Err(err(format!("invalid OTAP file: {key}")));
            }
            tables.insert(table.to_owned());
            let part = format!(
                "_part_id={}-{}",
                self.guid(),
                blake3::hash(partition.as_bytes())
            );
            let dir = dest.join(table).join(part);
            fs::create_dir_all(&dir)?;
            let staged = dir.join(file);
            if fs::copy(item.path(), &staged)? != info.bytes {
                return Err(err(format!("size mismatch for {key}")));
            }
            let digest = blake3::Hasher::new()
                .update_reader(File::open(staged)?)?
                .finalize();
            if digest.to_hex().as_str() != info.blake3 {
                return Err(err(format!("BLAKE3 mismatch for {key}")));
            }
        }
        if let Some(file) = missing.first() {
            return Err(err(format!("missing file {file}")));
        }
        if tables.len() != 4 {
            return Err(err("missing OTAP table"));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Expected {
    job: String,
    execution_guid: String,
    manifest_blake3: String,
}

pub(super) fn discover(
    jobs: &[Input],
    revision: Option<&str>,
    attempt: Option<NonZeroU32>,
    expect: Option<&Path>,
) -> io::Result<Vec<Entry>> {
    let mut expected = BTreeMap::new();
    if let Some(path) = expect {
        for line in BufReader::new(File::open(path)?).lines() {
            let row: Expected = serde_json::from_str(&line?).map_err(err)?;
            if expected
                .insert(row.execution_guid, (row.job, row.manifest_blake3))
                .is_some()
            {
                return Err(err("duplicate GUID in expected inventory"));
            }
        }
    }
    let mut entries = Vec::new();
    let mut names = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for job in jobs {
        if !names.insert(&job.name) {
            return Err(err(format!("duplicate suite job {:?}", job.name)));
        }
        let mut roots = BTreeSet::new();
        for item in WalkDir::new(&job.root).follow_root_links(false) {
            let item = item.map_err(err)?;
            if !item.file_type().is_dir() && !item.file_type().is_file() {
                return Err(err(format!(
                    "expected regular file or directory: {}",
                    item.path().display()
                )));
            }
            if item.depth() > 0
                && (item.file_name() == "manifest.json"
                    || item.file_name() == "INCOMPLETE"
                    || item.file_name() == "capture")
            {
                roots.insert(item.path().parent().expect("child entry").to_owned());
            }
        }
        if roots.is_empty() {
            problems.push(format!("{}: no recordings found", job.name));
        }
        for root in roots {
            let entry = match Entry::read(job, &root, revision, attempt) {
                Ok(entry) => entry,
                Err(error) => {
                    problems.push(format!("{}: {error}", root.display()));
                    continue;
                }
            };
            if !seen.insert(entry.guid().to_owned()) {
                problems.push(format!(
                    "{}: duplicate execution {}",
                    root.display(),
                    entry.guid()
                ));
            }
            if expect.is_some() {
                match expected.remove(entry.guid()) {
                    Some((job, hash)) if job == entry.job && hash == entry.manifest_blake3 => {}
                    Some(_) => {
                        problems.push(format!("changed job or manifest for {}", entry.guid()))
                    }
                    None => problems.push(format!("unexpected execution {}", entry.guid())),
                }
            }
            entries.push(entry);
        }
    }
    for (guid, (job, _)) in expected {
        problems.push(format!("missing execution {guid} in {job}"));
    }
    if problems.is_empty() {
        Ok(entries)
    } else {
        Err(err(problems.join("\n")))
    }
}
