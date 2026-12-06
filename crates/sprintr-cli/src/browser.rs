// SPDX-License-Identifier: Apache-2.0

use clap::Args;
use serde_json::json;
use sha2::{Digest, Sha256};
use sprintr_prototype::{
    Definition, IdScope, IdentityValue, Message, OtelSpanIds, RECORD, RELATION_PREFIX,
    RecordingScope, Renderer, STATEMENT, symbols::RecordedSymbols,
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
            let properties = recorded_properties(&event, &reader, &body)?;
            Ok(
                json!({"address":scope.address(address),"guid":namespace,"source":source,
                "thread":address.thread().to_string(),"seq":event.attrs[RECORD].to_string(),
                "statement":event.attrs[STATEMENT].to_string(),"ts_ns":event.timestamp,
                "message":body,"template":stmt.msg,"stack_frames":frames,"schemas":schemas,"properties":properties,
                "encoding_trace_id":event.otel.as_ref().map(|e|format!("{:032x}",e.observation.trace_id)),
                "encoding_span_id":event.otel.as_ref().map(|e|format!("{:016x}",e.observation.span_id)),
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

type Property = (String, String, String, bool); // entity, name, value, immutable definition field

/// Facts are attached to the record that supplies them. A mention never
/// overwrites a property and a missing end never implies that work ended.
fn recorded_properties(
    event: &Message,
    reader: &Renderer,
    body: &str,
) -> io::Result<Vec<Property>> {
    let mut facts = Vec::new();
    for (key, def) in &event.defs {
        let Definition::Entity(object) = def else {
            continue;
        };
        for component in reader.identity_components(key).map_err(invalid)? {
            let schema = reader
                .relation(&component.entity_type)
                .expect("accepted relation");
            for (name, value) in schema.id_keys.iter().zip(component.values) {
                let value = match value {
                    IdentityValue::String(s) => s,
                    IdentityValue::Unsigned(n) => n.to_string(),
                };
                facts.push((key.clone(), name.clone(), value, false));
            }
        }
        // Symbol packs are bulk binary artifacts, not inspector text.
        if key.starts_with("log.symbol_bundle:") {
            continue;
        }
        for (name, value) in object {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            facts.push((key.clone(), name.clone(), value, true));
        }
    }
    let stmt = reader
        .statement(event.attrs[STATEMENT])
        .expect("accepted template");
    if let Some(links) = event.span_links().map_err(invalid)? {
        let key = OtelSpanIds {
            trace_id: links.root.id,
            span_id: links.current.id,
        }
        .span_key();
        let kind = stmt.attrs.get("log.kind").map(String::as_str);
        if kind == Some("SPAN_START") {
            facts.push((key.clone(), "name".into(), body.into(), false));
            facts.push((
                key.clone(),
                "start.time_unix_nano".into(),
                event.timestamp.to_string(),
                false,
            ));
            if let Some(parent) = links.parent
                && !facts
                    .iter()
                    .any(|(k, name, _, _)| k == &key && name == "parent.span_id")
            {
                facts.push((
                    key.clone(),
                    "parent.span_id".into(),
                    format!("{:016x}", parent.id),
                    true,
                ));
            }
            for (role, bound) in &event.context {
                facts.push((
                    key.clone(),
                    format!("context.{role}"),
                    bound.entity.clone(),
                    false,
                ));
            }
        }
        match kind {
            Some("SPAN_START" | "SPAN_AMEND") => {
                for (role, binding) in stmt.refs.iter().flatten() {
                    let value = serde_json::to_value(&event.args[binding.argument])?;
                    facts.push((
                        key.clone(),
                        role.clone(),
                        value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_owned),
                        false,
                    ));
                }
            }
            Some("SPAN_END") => facts.push((
                key,
                "end.time_unix_nano".into(),
                event.timestamp.to_string(),
                false,
            )),
            _ => (),
        }
    }
    Ok(facts)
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
        /// Selected input for a child operation
        current_input: entity(input_file) = "build.current_input";
    }

    /// Scenario: two children are started with different active input bindings.
    /// Guarantees: each start shows the value captured then, each end supplies
    /// its own time, and logging about a child does not change its properties.
    #[test]
    fn span_properties_come_from_their_source_records() {
        let mut logger = Logger::new(Vec::new());
        logger.start().unwrap();
        logger.with_default(|| {
            sprintr_prototype::span!("parent").in_scope(|| {
                for path in ["one", "two"] {
                    let input = input_file.new(json!({"path":path})).unwrap();
                    current_input.context(&input).unwrap().in_scope(|| {
                        let child = sprintr_prototype::span!("child");
                        child.in_scope(|| info!("inside {child}"));
                    });
                }
            });
        });
        let mut reader = Renderer::default();
        let mut inputs = Vec::new();
        let mut ends = 0;
        for event in
            serde_json::Deserializer::from_slice(&logger.into_inner()).into_iter::<Message>()
        {
            let event = event.unwrap();
            let body = reader.render_body(&event).unwrap();
            let facts = recorded_properties(&event, &reader, &body).unwrap();
            if body == "child" {
                let expected = &event.context["build.current_input"].entity;
                let (key, _, value, _) = facts
                    .iter()
                    .find(|f| f.1 == "context.build.current_input")
                    .unwrap();
                assert!(key.starts_with("span:"));
                assert_eq!(value, expected);
                assert!(facts.iter().any(|f| &f.0 == key && f.1 == "parent.span_id"));
                inputs.push(value.clone());
            } else if body.starts_with("inside ") {
                assert!(facts.iter().all(|f| !f.0.starts_with("span:")));
            } else if body == "span ended" {
                assert!(
                    facts
                        .iter()
                        .any(|f| f.1 == "end.time_unix_nano" && f.2 == event.timestamp.to_string())
                );
                ends += 1;
            }
        }
        assert_eq!(inputs.len(), 2);
        assert_ne!(inputs[0], inputs[1]);
        assert_eq!(ends, 3);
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
        assert!(event["properties"].as_array().unwrap().contains(&json!([
            file["key"],
            "path",
            "main.rs"
        ])));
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
