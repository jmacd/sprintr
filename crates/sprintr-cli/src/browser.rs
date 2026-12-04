// SPDX-License-Identifier: Apache-2.0

use clap::Args;
use serde_json::json;
use sha2::{Digest, Sha256};
use sprintr_prototype::{
    Definition, IdScope, IdentityValue, Message, RECORD, RELATION_PREFIX, RecordingScope, Renderer,
    STATEMENT, symbols::RecordedSymbols,
};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, BufWriter, Seek, Write},
    num::NonZeroU128,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Args)]
pub(super) struct Options {
    /// New directory for the standalone site.
    #[arg(short, long)]
    output: PathBuf,
    /// Prepared DuckDB-WASM assets (see browser/assets.sh).
    #[arg(long, default_value = "target/browser-vendor/dist")]
    assets: PathBuf,
    /// Optionally verify records against this Watertown pond's /graph/records view.
    #[arg(long)]
    pond: Option<PathBuf>,
    #[arg(long, default_value = "pond", requires = "pond")]
    pond_bin: PathBuf,
    /// Input with an explicit execution GUID, for logs without an unambiguous owner.
    #[arg(long, value_name="GUID=FILE", value_parser=execution)]
    execution: Vec<(NonZeroU128, PathBuf)>,
    /// One complete, independently replayable JSON Lines stream per file.
    #[arg(required_unless_present = "execution")]
    inputs: Vec<PathBuf>,
}

fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

fn guid(hex: &str) -> Option<NonZeroU128> {
    u128::from_str_radix(hex, 16)
        .ok()
        .and_then(NonZeroU128::new)
        .filter(|id| format!("{id:032x}") == hex)
}

fn execution(arg: &str) -> Result<(NonZeroU128, PathBuf), String> {
    let (hex, file) = arg
        .split_once('=')
        .filter(|(_, f)| !f.is_empty())
        .ok_or("expected GUID=FILE")?;
    Ok((
        guid(hex).ok_or("expected a nonzero 32-digit lowercase hexadecimal execution GUID")?,
        file.into(),
    ))
}

/// Read process identity from its declared identifying property, not the
/// application-specific attribute role. A GUID may first appear after startup.
fn recording_scope(input: &mut (impl BufRead + Seek)) -> io::Result<RecordingScope> {
    let mut hash = Sha256::new();
    let mut owner = None;
    let mut slot = None;
    let mut line = String::new();
    let mut n = 0;
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            break;
        }
        n += 1;
        hash.update(line.as_bytes());
        let event: Message =
            serde_json::from_str(&line).map_err(|e| invalid(format!("line {n}: {e}")))?;
        if let Some(Definition::Relation(d)) = event.defs.get("log.relation:log.process") {
            slot = (d.id_scope == Some(IdScope::Global))
                .then(|| d.id_keys.iter().position(|k| k == "log.guid"))
                .flatten();
        }
        let Some(i) = slot else { continue };
        for context in event.context.values() {
            let Some(suffix) = context.entity.strip_prefix("log.process:") else {
                continue;
            };
            let parts: Vec<Vec<IdentityValue>> = serde_json::from_str(suffix)
                .map_err(|e| invalid(format!("line {n}: invalid process identity: {e}")))?;
            let Some(IdentityValue::String(hex)) = parts.first().and_then(|p| p.get(i)) else {
                return Err(invalid(format!("line {n}: missing log.guid")));
            };
            let id = guid(hex).ok_or_else(|| {
                invalid(format!(
                    "line {n}: invalid log.guid; specify --execution GUID=FILE"
                ))
            })?;
            if owner.replace(id).is_some_and(|prev| prev != id) {
                return Err(invalid(format!(
                    "line {n}: ambiguous process context; specify --execution GUID=FILE"
                )));
            }
        }
    }
    if n == 0 {
        return Err(invalid("empty recording"));
    }
    input.rewind()?;
    Ok(owner.map_or_else(
        || {
            let mut bytes = [0; 16];
            bytes.copy_from_slice(&hash.finalize()[..16]);
            RecordingScope::File(u128::from_be_bytes(bytes))
        },
        RecordingScope::Execution,
    ))
}

fn rows(path: &Path, execution: Option<NonZeroU128>, out: &mut impl Write) -> io::Result<()> {
    let mut input = super::open(path)?;
    let scope = match execution {
        Some(id) => RecordingScope::Execution(id),
        None => recording_scope(&mut input)?,
    };
    let namespace = scope.namespace();
    let source = path
        .file_stem()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let mut reader = Renderer::default();
    let mut symbols = RecordedSymbols::default();
    let mut any = false;
    for (i, line) in input.lines().enumerate() {
        let render = || -> io::Result<serde_json::Value> {
            let event: Message = serde_json::from_str(&line?)?;
            let body = reader.render_body(&event).map_err(invalid)?;
            symbols.observe(&event)?;
            let address = event
                .address()
                .map_err(invalid)?
                .ok_or_else(|| invalid("missing record address"))?;
            let stmt = reader
                .statement(event.attrs[STATEMENT])
                .expect("accepted template");
            let site = &stmt.source;
            let mut frames = vec![format!(
                "at {} ({}:{}:{})",
                site.module, site.file, site.line, site.column
            )];
            for pc in &event.stack {
                frames.push(
                    symbols
                        .format_frame(*pc)?
                        .unwrap_or_else(|| format!("at <unresolved> ({pc:#x})")),
                );
            }
            let schemas: BTreeMap<_, _> = event
                .defs
                .iter()
                .filter_map(|(k, v)| match v {
                    Definition::Relation(d) => Some((k.strip_prefix(RELATION_PREFIX)?, d)),
                    _ => None,
                })
                .collect();
            Ok(
                json!({"address":scope.address(address),"guid":namespace,"source":source,
                "thread":address.thread().to_string(),"seq":event.attrs[RECORD].to_string(),
                "statement":event.attrs[STATEMENT].to_string(),"ts_ns":event.timestamp,
                "message":body,"template":stmt.msg,"stack_frames":frames,"schemas":schemas,
                "memberships":reader.entity_memberships(scope,&event).map_err(invalid)?}),
            )
        };
        let row = render().map_err(|e| invalid(format!("line {}: {e}", i + 1)))?;
        serde_json::to_writer(&mut *out, &row)?;
        writeln!(out)?;
        any = true;
    }
    if !any {
        return Err(invalid("empty recording"));
    }
    Ok(())
}

pub(super) fn publish(opts: Options) -> io::Result<()> {
    if opts.output.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("output already exists: {}", opts.output.display()),
        ));
    }
    let parent = opts
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let stage = tempfile::tempdir_in(parent)?;
    let site = stage.path();
    for (name, data) in [
        ("index.html", include_str!("../browser/index.html")),
        ("browser.js", include_str!("../browser/browser.js")),
        ("style.css", include_str!("../browser/style.css")),
    ] {
        fs::write(site.join(name), data)?;
    }
    for (src, dst) in [
        ("duckdb-shared.js", "duckdb-shared.js"),
        ("duckdb-browser.mjs", "vendor/duckdb-browser.mjs"),
        ("duckdb-eh.wasm", "vendor/duckdb-eh.wasm"),
        (
            "duckdb-browser-eh.worker.js",
            "vendor/duckdb-browser-eh.worker.js",
        ),
    ] {
        let dest = site.join(dst);
        fs::create_dir_all(dest.parent().expect("within site"))?;
        fs::copy(opts.assets.join(src), dest).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("browser asset {}: {e}", opts.assets.join(src).display()),
            )
        })?;
    }
    let ext = "extensions/v1.1.1/wasm_eh/parquet.duckdb_extension.wasm";
    let data = fs::read(opts.assets.join(ext))?;
    if format!("{:x}", Sha256::digest(&data))
        != "e24fb2953c6a80e32d17fa3921f90f1f05ccbfa40f382e77702c1e6af9b79479"
    {
        return Err(invalid(
            "unexpected Parquet extension for pinned DuckDB-WASM",
        ));
    }
    fs::create_dir_all(site.join(ext).parent().unwrap())?;
    fs::write(site.join(ext), data)?;
    let mut cmd = Command::new("python3");
    cmd.args(["-c", include_str!("../browser/tables.py")])
        .arg(site);
    if let Some(pond) = opts.pond {
        cmd.arg(pond).arg(opts.pond_bin);
    }
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    let result = (|| {
        let mut out = BufWriter::new(child.stdin.take().expect("piped stdin"));
        for (input, scope) in opts
            .inputs
            .into_iter()
            .map(|p| (p, None))
            .chain(opts.execution.into_iter().map(|(id, p)| (p, Some(id))))
        {
            rows(&input, scope, &mut out)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", input.display())))?;
        }
        out.flush()
    })();
    let status = child.wait()?;
    // A publisher failure must not look like a successful stdout broken pipe.
    if let Err(e) = result
        && (status.success() || e.kind() != io::ErrorKind::BrokenPipe)
    {
        return Err(e);
    }
    if !status.success() {
        return Err(io::Error::other(format!(
            "Parquet publication failed ({status}); requires Python 3 and pyarrow"
        )));
    }
    fs::rename(site, &opts.output)?;
    eprintln!("Published {}", opts.output.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sprintr_prototype::{
        GlobalRecordRef, Logger, RecordAddress, attributes, entities, info, structured,
    };

    entities! {
        /// A local input file
        #[anonymous]
        input_file = "build.input";
    }
    attributes! {
        /// Record that scheduled this job
        scheduled_by: entity(sprintr_prototype::schema::log_record) = "build.scheduled_by";
    }

    /// Scenario: a build log has a nested local entity reference and a remote
    /// record argument. Guarantees: both are indexed from their targets, with
    /// source paths and the declared role, even without a process GUID.
    #[test]
    fn indexes_application_links_without_fixture_schema() {
        let target = GlobalRecordRef {
            guid: NonZeroU128::new(73).unwrap(),
            record: RecordAddress::new(95, 4).unwrap(),
        };
        let mut logger = Logger::new(Vec::new());
        logger.start().unwrap();
        logger.with_default(|| {
            let file = input_file.new(json!({"path":"main.rs"})).unwrap();
            let input = structured!("compiled {file}");
            info!("{input} scheduled by {}", scheduled_by = target);
        });
        let mut log = tempfile::NamedTempFile::new().unwrap();
        log.write_all(&logger.into_inner()).unwrap();
        let mut indexed = Vec::new();
        rows(log.path(), None, &mut indexed).unwrap();
        let events: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&indexed)
            .into_iter()
            .collect::<Result<_, _>>()
            .unwrap();
        let event = events.last().unwrap();
        assert!(
            event["address"]
                .as_str()
                .unwrap()
                .starts_with("#/recording/")
        );
        let members = event["memberships"].as_array().unwrap();
        let file = members
            .iter()
            .find(|m| m["key"].as_str().unwrap().starts_with("build.input:"))
            .unwrap();
        assert_eq!(file["definition_origins"], json!([event["address"]]));
        assert_eq!(file["roles"], json!(["args/0/0"]));
        let remote = members
            .iter()
            .find(|m| m["key"] == format!("log.record:{target}"))
            .unwrap();
        assert_eq!(remote["definition_origins"], json!([target.to_string()]));
        assert!(
            remote["roles"]
                .as_array()
                .unwrap()
                .contains(&json!("build.scheduled_by"))
        );
    }
}
