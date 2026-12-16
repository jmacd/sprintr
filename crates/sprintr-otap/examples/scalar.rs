// SPDX-License-Identifier: Apache-2.0

//! Save a direct OTAP stream and a downstream OTLP readback of each batch.

#[path = "scalar/readback.rs"]
mod readback;

use otel_arrow_dfe_pdata::{
    encode::producer::Producer,
    otap::OtapBatchStore,
    otlp::{ProtoBuffer, ProtoBytesEncoder, logs::LogsProtoBytesEncoder},
    proto::opentelemetry::arrow::v1::ArrowPayloadType,
};
use prost::Message as _;
use serde_json::json;
use sprintr_otap::{BatchSink, Logger, Logs};
use sprintr_prototype::{attributes, info};
use std::{
    fs,
    io::{self, Write},
    num::NonZeroU128,
    path::PathBuf,
};

attributes! {
    /// Name of the peer receiving the request
    peer_name: str = "example.peer.name";
}

fn main() -> io::Result<()> {
    let dest = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or_else(|| io::Error::other("usage: scalar NEW_OUTPUT_DIRECTORY"))?,
    );
    fs::create_dir(&dest)?;
    let mut stream = fs::File::create_new(dest.join("logs.otap"))?;
    let mut producer = Producer::new();
    let mut decoder = LogsProtoBytesEncoder::new();
    let mut reader = sprintr_prototype::Renderer::default();
    let mut samples = Vec::new();
    let mut batches = Vec::new();
    let mut guid_bytes = [0; 16];
    getrandom::fill(&mut guid_bytes).map_err(|e| io::Error::other(e.to_string()))?;
    let guid = NonZeroU128::new(u128::from_be_bytes(guid_bytes))
        .ok_or_else(|| io::Error::other("zero execution GUID"))?;
    let budget = 65536usize.try_into().unwrap();
    let sink = BatchSink::new(
        guid,
        "example.scalar".into(),
        2u16.try_into().unwrap(),
        budget,
        |logs: &Logs| {
            batches.push(logs.clone());
            Ok(())
        },
    )?;
    let mut logger = Logger::new(sink, budget);
    logger.start()?;
    logger.with_default(|| {
        for (peer, attempt) in [("checkout", 1u32), ("inventory", 2)] {
            info!("connected to {} on attempt {attempt:x}", peer_name = peer);
        }
    });
    logger.flush()?;
    drop(logger);
    let count = batches.len();
    for (n, logs) in batches.into_iter().enumerate() {
        // Save the actual column batch with plain parent IDs for DataFusion.
        let attrs = logs
            .get(ArrowPayloadType::LogAttrs)
            .ok_or_else(|| io::Error::other("missing LOG_ATTRS"))?;
        let file = fs::File::create_new(dest.join(format!("log_attrs-{n:04}.arrow")))?;
        let mut ipc = arrow_ipc::writer::FileWriter::try_new(file, attrs.schema().as_ref())
            .map_err(io::Error::other)?;
        ipc.write(attrs)
            .and_then(|_| ipc.finish())
            .map_err(io::Error::other)?;
        let mut batch = logs.into();
        let bar = producer.produce_bar(&mut batch).map_err(io::Error::other)?;
        stream.write_all(&bar.encode_length_delimited_to_vec())?;
        // This readback is for inspection; the SDK itself builds no OTLP objects.
        let mut buf = ProtoBuffer::default();
        decoder
            .encode(&mut batch, &mut buf)
            .map_err(io::Error::other)?;
        readback::inspect(buf.as_ref(), &mut reader, &mut samples)?;
        fs::write(dest.join(format!("batch-{n:04}.otlp")), buf.as_ref())?;
    }
    stream.flush()?;
    let registry = dest.join("registry");
    fs::create_dir(&registry)?;
    let arg_fields = sprintr_otap::schema::argument_fields(&sprintr_prototype::schema::catalog()?);
    let mut definitions: Vec<_> = sprintr_otap::schema::LOG.into_iter()
        .chain([sprintr_otap::schema::RESOURCE, sprintr_otap::schema::SCOPE])
        .map(|(key, ty, brief)| json!({"key":key, "type":ty, "brief":brief, "stability":"development"})).collect();
    definitions.extend(arg_fields.iter().map(|(key, ty)| {
        json!({
            "key":key, "type":ty, "brief":"Positional scalar argument.", "stability":"development"
        })
    }));
    // JSON is a YAML subset. Generate from the emitter's physical vocabulary.
    let mut groups = Vec::new();
    let mut matchers = String::new();
    for (sample, fields) in [
        ("log", sprintr_otap::schema::LOG.as_slice()),
        (
            "resource",
            std::slice::from_ref(&sprintr_otap::schema::RESOURCE),
        ),
        (
            "instrumentation_scope",
            std::slice::from_ref(&sprintr_otap::schema::SCOPE),
        ),
    ] {
        let id = format!("sprintr.{sample}");
        let mut refs: Vec<_> = fields
            .iter()
            .map(|(key, _, _)| {
                json!({
                    "ref":key,"requirement_level":if matches!(*key, "defs" | "context") { "opt_in" } else { "required" }
                })
            })
            .collect();
        if sample == "log" {
            refs.extend(
                arg_fields
                    .iter()
                    .map(|(key, _)| json!({"ref":key,"requirement_level":"opt_in"})),
            );
        }
        groups.push(
            json!({"id":id,"visibility":"public","stability":"development",
            "brief":format!("Sprintr {sample} attributes."),"attributes":refs}),
        );
        matchers.push_str(&format!("[[live-check.matchers]]\nid = \"{id}\"\nsample_type = \"{sample}\"\nstrict_attribute_groups = [\"{id}\"]\n"));
    }
    fs::write(
        registry.join("schema.yaml"),
        serde_json::to_vec_pretty(
            &json!({"file_format":"definition/2","attributes":definitions,"attribute_groups":groups}),
        )?,
    )?;
    fs::write(dest.join("matchers.toml"), matchers)?;
    fs::write(
        registry.join("manifest.yaml"),
        "file_format: definition_manifest/2.0\ndescription: Direct sprintr scalar logs\nschema_url: https://example.org/sprintr/0.1.0\n",
    )?;
    fs::write(
        dest.join("samples.json"),
        serde_json::to_vec_pretty(&samples)?,
    )?;
    println!("{count} batches in {}", dest.display());
    Ok(())
}
