// SPDX-License-Identifier: Apache-2.0

//! One-shot loopback echo RPC. The request and response each carry the
//! accepted origin of a record, not a correlation ID or wall-clock time.

use serde::{Deserialize, Serialize};
#[path = "rpc_links/projection.rs"]
mod projection;
use sprintr_prototype::{
    Argument, Context, Definition, GlobalEntityRef, GlobalRecordRef, IdentityValue, Instrument,
    Logger, Message, OtelEncoding, OtelSpanIds, Renderer, STATEMENT, StatementTemplate,
    TracePropagation, attributes, context, entities, observation_ids, span,
};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Write},
    net::SocketAddr,
    num::NonZeroU128,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

attributes! {
    /// GUID of one execution
    log_guid: str = "log.guid";
    /// Process producing this record
    origin_process: entity(process) = "rpc.process";
    /// Client record carried by the request
    request_ref: entity(sprintr_prototype::schema::log_record) = "rpc.request";
    /// Server record carried by the response
    response_ref: entity(sprintr_prototype::schema::log_record) = "rpc.response";
    /// Application context exported by the client for this call
    rpc_context: entity(sprintr_prototype::schema::span) = "rpc.context";
}
entities! {
    /// A process execution
    #[named(global, id = log_guid)]
    process = "log.process";
}

fn invalid(s: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s.to_string())
}

fn usage() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "usage: rpc_links server NEW_LOG [--symbols PACK]... | client NEW_LOG HOST:PORT [--symbols PACK]... | rows LOG | spans LOG...",
    )
}

fn peer(
    role: &str,
    path: &str,
    options: &[String],
    run: impl FnOnce(NonZeroU128) -> io::Result<()>,
) -> io::Result<()> {
    let mut packs = Vec::new();
    let mut options = options.iter();
    while let Some(flag) = options.next() {
        if flag != "--symbols" {
            return Err(usage());
        }
        packs.push(options.next().ok_or_else(usage)?);
    }
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    let guid = NonZeroU128::new(u128::from_be_bytes(bytes))
        .ok_or_else(|| invalid("zero execution GUID"))?;
    let handle = process.named(format!("{guid:032x}"), serde_json::json!({"peer":role}))?;
    let mut logger = Logger::new(File::create_new(path)?);
    logger.enable_otel_encoding();
    origin_process.context(&handle)?.in_scope(|| {
        logger.start()?;
        logger.with_default(|| {
            if !packs.is_empty() {
                sprintr_prototype::symbols::record_symbols(packs)?;
            }
            run(guid)
        })?;
        logger.flush()
    })
}

fn accepted(guid: NonZeroU128, event: Context) -> io::Result<GlobalRecordRef> {
    let record = event
        .origin()
        .ok_or_else(|| io::Error::other("RPC record not accepted"))?;
    Ok(GlobalRecordRef { guid, record })
}

struct Origin {
    address: GlobalRecordRef,
    ids: OtelSpanIds,
}

fn capture(
    guid: NonZeroU128,
    context: &GlobalEntityRef,
    propagation: &TracePropagation,
    remote: Option<&Origin>,
    emit: impl FnOnce(&OtelEncoding) -> Context,
) -> io::Result<Origin> {
    let active = OtelSpanIds::from_span(context).map_err(invalid)?;
    let ids = observation_ids(Some(active.trace_id))?;
    let mut encoding = OtelEncoding::new(ids);
    encoding.propagation = Some(propagation.clone());
    if let Some(remote) = remote {
        encoding.links.insert(remote.address, remote.ids);
    }
    let binding = rpc_context.context(context)?;
    let event = binding.in_scope(|| emit(&encoding));
    Ok(Origin {
        address: accepted(guid, event)?,
        ids,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    body: String,
    origin: String,
    ids: OtelSpanIds,
    context: String,
    propagation: TracePropagation,
}

struct Rpc(tokio::io::BufReader<TcpStream>);
impl Rpc {
    fn new(stream: TcpStream) -> Self {
        Self(tokio::io::BufReader::new(stream))
    }

    async fn send(
        &mut self,
        body: &str,
        origin: &Origin,
        context: &GlobalEntityRef,
        propagation: &TracePropagation,
    ) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(&Packet {
            body: body.into(),
            origin: origin.address.to_string(),
            ids: origin.ids,
            context: context.to_string(),
            propagation: propagation.clone(),
        })?;
        bytes.push(b'\n');
        timeout(Duration::from_secs(10), self.0.get_mut().write_all(&bytes)).await?
    }

    async fn read(&mut self) -> io::Result<(String, Origin, GlobalEntityRef, TracePropagation)> {
        let mut bytes = Vec::new();
        timeout(
            Duration::from_secs(10),
            (&mut self.0).take(4097).read_until(b'\n', &mut bytes),
        )
        .await??;
        if bytes.len() > 4096 || bytes.last() != Some(&b'\n') {
            return Err(invalid("incomplete or oversized RPC packet"));
        }
        let packet: Packet = serde_json::from_slice(&bytes)?;
        let context = packet.context.parse().map_err(invalid)?;
        if OtelSpanIds::from_span(&context).map_err(invalid)?.trace_id != packet.ids.trace_id {
            return Err(invalid(
                "RPC context and observation belong to different traces",
            ));
        }
        Ok((
            packet.body,
            Origin {
                address: packet.origin.parse().map_err(invalid)?,
                ids: packet.ids,
            },
            context,
            packet.propagation,
        ))
    }
}

async fn server(guid: NonZeroU128) -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    writeln!(io::stdout().lock(), "{}", listener.local_addr()?)?;
    io::stdout().flush()?;
    let mut rpc = Rpc::new(listener.accept().await?.0);
    for _ in 0..2 {
        let (body, client, context, propagation) = rpc.read().await?;
        let received = capture(guid, &context, &propagation, Some(&client), |encoding| {
            context!(
                otel = encoding,
                "received {body:s} from {}",
                request_ref = client.address
            )
        })?;
        rpc.send(&body, &received, &context, &propagation).await?;
    }
    Ok(())
}

async fn client(guid: NonZeroU128, addr: &str) -> io::Result<()> {
    let addr: SocketAddr = addr.parse().map_err(invalid)?;
    if !addr.ip().is_loopback() {
        return Err(invalid("fixture requires a loopback RPC server"));
    }
    let mut rpc = Rpc::new(timeout(Duration::from_secs(10), TcpStream::connect(addr)).await??);
    let mut session = span!("RPC client session");
    for i in 1u32..=2 {
        if i == 2 {
            // Propagate an externally supplied sampling threshold, not a local sampler.
            session.set_propagation(TracePropagation {
                flags: 1,
                tracestate: Some("ot=th:0".parse().map_err(invalid)?),
            });
        }
        let call = session.in_scope(|| span!("echo call {i:x}"));
        let context = call
            .export(guid)
            .ok_or_else(|| invalid("call context has no accepted definition"))?;
        async {
            let active = Context::current();
            let propagation = active.propagation();
            let sent = capture(guid, &context, propagation, None, |encoding| {
                context!(otel = encoding, "sending ping")
            })?;
            rpc.send("ping", &sent, &context, propagation).await?;
            let (body, reply, returned, echoed) = rpc.read().await?;
            if body != "ping" || returned != context || echoed != *propagation {
                return Err(invalid("unexpected echo response"));
            }
            capture(guid, &context, propagation, Some(&reply), |encoding| {
                context!(
                    otel = encoding,
                    "echo {body:s} returned by {}",
                    response_ref = reply.address
                )
            })?;
            Ok::<(), io::Error>(())
        }
        .instrument(call)
        .await?;
    }
    Ok(())
}

/// Project this fixture's typed top-level RPC roles. This is intentionally
/// not a general graph loader. Each file has an independent definition stream.
fn read_log(
    path: &str,
    mut visit: impl FnMut(GlobalRecordRef, &str, &Message, &Renderer, &str) -> io::Result<()>,
) -> io::Result<()> {
    let mut reader = Renderer::default();
    let mut peer = None;
    for (i, line) in BufReader::new(File::open(path)?).lines().enumerate() {
        let result = (|| -> io::Result<()> {
            let raw = line?;
            let event: Message = serde_json::from_str(&raw)?;
            reader.render(&event).map_err(invalid)?;
            let key = &event
                .context
                .get(origin_process.name())
                .ok_or_else(|| invalid("missing rpc.process"))?
                .entity;
            if peer.is_none() {
                let ids = reader.identity_components(key).map_err(invalid)?;
                let [component] = ids.as_slice() else {
                    return Err(invalid("invalid execution identity"));
                };
                let [IdentityValue::String(hex)] = component.values.as_slice() else {
                    return Err(invalid("missing process GUID"));
                };
                let guid = u128::from_str_radix(hex, 16)
                    .ok()
                    .and_then(NonZeroU128::new)
                    .ok_or_else(|| invalid("invalid GUID"))?;
                if format!("{guid:032x}") != *hex {
                    return Err(invalid("noncanonical GUID"));
                }
                let Some(Definition::Entity(obj)) = event.defs.get(key) else {
                    return Err(invalid("missing process definition"));
                };
                let name = obj
                    .get("peer")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| invalid("missing process description"))?;
                peer = Some((key.clone(), guid, name.to_owned()));
            }
            let (origin, guid, name) = peer.as_ref().unwrap();
            if key != origin {
                return Err(invalid("multiple processes in fixture file"));
            }
            let record = event
                .address()
                .map_err(invalid)?
                .ok_or_else(|| invalid("unaddressed event"))?;
            let address = GlobalRecordRef {
                guid: *guid,
                record,
            };
            visit(address, name, &event, &reader, &raw)
        })();
        result.map_err(|e| io::Error::new(e.kind(), format!("{path}:{}: {e}", i + 1)))?;
    }
    if peer.is_none() {
        return Err(invalid("empty RPC recording"));
    }
    Ok(())
}

fn record_arguments<'a>(
    event: &Message,
    stmt: &'a StatementTemplate,
    reader: &Renderer,
) -> io::Result<Vec<(&'a str, String, GlobalRecordRef)>> {
    let mut links = Vec::new();
    for (role, binding) in stmt.refs.iter().flatten() {
        if !matches!(reader.relation(role).map(|d|&d.value_type),Some(sprintr_prototype::RelationType::Entity(r)) if r==sprintr_prototype::RECORD)
        {
            continue;
        }
        let n = binding.argument;
        let Some(Argument::Reference { target }) = event.args.get(n) else {
            return Err(invalid("missing RPC argument reference"));
        };
        let dst: GlobalRecordRef = target.parse().map_err(invalid)?;
        links.push((role.as_str(), format!("#/args/{n}"), dst));
    }
    Ok(links)
}

fn rows(path: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    read_log(path, |address, name, event, reader, raw| {
        let stmt = reader
            .statement(event.attrs[STATEMENT])
            .expect("accepted statement");
        let links: Vec<_> = record_arguments(event, stmt, reader)?
            .into_iter()
            .map(|(r, p, t)| (r, p, t.to_string()))
            .collect();
        let GlobalRecordRef { guid, record } = address;
        serde_json::to_writer(
            &mut out,
            &serde_json::json!({
                "address":address.to_string(),"guid":format!("{guid:032x}"),"thread":record.thread(),"seq":record.sequence(),
                "peer":name,"template":stmt.msg,"record_json":raw,"links":links,
            }),
        )?;
        writeln!(out)
    })?;
    out.flush()
}

fn main() -> io::Result<()> {
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    };
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [cmd, log, options @ ..] if cmd == "server" => peer("server", log, options, |guid| {
            runtime()?.block_on(server(guid))
        }),
        [cmd, log, target, options @ ..] if cmd == "client" => {
            peer("client", log, options, |guid| {
                runtime()?.block_on(client(guid, target))
            })
        }
        [cmd, log] if cmd == "rows" => rows(log),
        [cmd, logs @ ..] if cmd == "spans" && !logs.is_empty() => projection::export(logs),
        _ => Err(usage()),
    }
}
