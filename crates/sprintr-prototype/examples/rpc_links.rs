// SPDX-License-Identifier: Apache-2.0

//! One-shot loopback echo RPC. The request and response each carry the
//! accepted origin of a record, not a correlation ID or wall-clock time.

use serde::{Deserialize, Serialize};
#[path = "rpc_links/projection.rs"]
mod projection;
use sprintr_prototype::{
    Argument, Attribute, Context, Definition, EntityContext, EntityHandle, GlobalRecordRef,
    IdentityValue, Instrument, Logger, Message, Renderer, STATEMENT, Span, StatementTemplate,
    attributes, context, entities, span,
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
    /// Native identity of this observation's OTel span
    observation_ids: entity(native_span) = "rpc.observation_ids";
    /// Native identity carried by the peer for the referenced observation
    peer_ids: entity(native_span) = "rpc.peer_ids";
    /// Reserved identity for the end observation, distinct from the operation
    close_marker: entity(end_marker) = "rpc.close_marker";
}
entities! {
    /// A process execution
    #[named(global, id = log_guid)]
    process = "log.process";
    /// A native OTel trace/span pair
    #[named(global, id = (sprintr_prototype::schema::trace_id, sprintr_prototype::schema::span_id))]
    native_span = "rpc.native_span";
    /// End-marker nonce allocated at operation creation (never sent to the peer)
    #[named(global, id = sprintr_prototype::schema::span_id)]
    end_marker = "rpc.end_marker";
}

fn invalid(s: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s.to_string())
}

fn peer(role: &str, path: &str, run: impl FnOnce(NonZeroU128) -> io::Result<()>) -> io::Result<()> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    let guid = NonZeroU128::new(u128::from_be_bytes(bytes))
        .ok_or_else(|| invalid("zero execution GUID"))?;
    let handle = process.named(format!("{guid:032x}"), serde_json::json!({"peer":role}))?;
    let mut logger = Logger::new(File::create_new(path)?);
    origin_process.context(&handle)?.in_scope(|| {
        NativeIds::fresh(None)?
            .bind(&observation_ids)?
            .in_scope(|| logger.start())?;
        logger.with_default(|| run(guid))?;
        logger.flush()
    })
}

fn accepted(guid: NonZeroU128, event: Context) -> io::Result<GlobalRecordRef> {
    let record = event
        .origin()
        .ok_or_else(|| io::Error::other("RPC record not accepted"))?;
    Ok(GlobalRecordRef { guid, record })
}

fn random_id<const N: usize>() -> io::Result<String> {
    let mut bytes = [0; N];
    loop {
        getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
        if bytes.iter().any(|b| *b != 0) {
            return Ok(bytes.iter().map(|b| format!("{b:02x}")).collect());
        }
    }
}

// The start observation represents the operation's own native ID. Its distinct
// end observation also needs a stable carrier ID for repeated OTLP exports.
fn operation(start: impl FnOnce() -> Span) -> io::Result<Span> {
    let marker = end_marker.named(random_id::<8>()?, serde_json::json!({}))?;
    Ok(close_marker.context(&marker)?.in_scope(start))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeIds {
    trace_id: String,
    span_id: String,
}

impl NativeIds {
    fn fresh(trace: Option<&str>) -> io::Result<Self> {
        let trace_id = match trace {
            Some(id) => id.to_owned(),
            None => match Context::current().span() {
                Some(active) => format!("{:032x}", active.trace_id()),
                None => random_id::<16>()?,
            },
        };
        Ok(Self {
            trace_id,
            span_id: random_id::<8>()?,
        })
    }

    fn bytes(&self) -> io::Result<(Vec<u8>, Vec<u8>)> {
        fn decode(s: &str, n: usize) -> io::Result<Vec<u8>> {
            if s.len() != n * 2
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || s.bytes().all(|b| b == b'0')
            {
                return Err(invalid("invalid native trace/span ID"));
            }
            (0..n)
                .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(invalid))
                .collect()
        }
        Ok((decode(&self.trace_id, 16)?, decode(&self.span_id, 8)?))
    }

    fn bind(&self, attr: &'static Attribute<EntityHandle>) -> io::Result<EntityContext> {
        let handle = native_span.named(
            (self.trace_id.as_str(), self.span_id.as_str()),
            serde_json::json!({}),
        )?;
        attr.context(&handle)
    }
}

struct Origin {
    address: GlobalRecordRef,
    ids: NativeIds,
}

fn capture(
    guid: NonZeroU128,
    trace: Option<&str>,
    remote: Option<&Origin>,
    emit: impl FnOnce() -> Context,
) -> io::Result<Origin> {
    let ids = NativeIds::fresh(trace)?;
    let remote = remote.map(|r| r.ids.bind(&peer_ids)).transpose()?;
    let event = ids.bind(&observation_ids)?.in_scope(|| match remote {
        Some(binding) => binding.in_scope(emit),
        None => emit(),
    });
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
    ids: NativeIds,
}

struct Rpc(tokio::io::BufReader<TcpStream>);
impl Rpc {
    fn new(stream: TcpStream) -> Self {
        Self(tokio::io::BufReader::new(stream))
    }

    async fn send(&mut self, body: &str, origin: &Origin) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(&Packet {
            body: body.into(),
            origin: origin.address.to_string(),
            ids: origin.ids.clone(),
        })?;
        bytes.push(b'\n');
        timeout(Duration::from_secs(10), self.0.get_mut().write_all(&bytes)).await?
    }

    async fn read(&mut self) -> io::Result<(String, Origin)> {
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
        packet.ids.bytes()?;
        Ok((
            packet.body,
            Origin {
                address: packet.origin.parse().map_err(invalid)?,
                ids: packet.ids,
            },
        ))
    }
}

async fn server(guid: NonZeroU128) -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    writeln!(io::stdout().lock(), "{}", listener.local_addr()?)?;
    io::stdout().flush()?;
    let mut rpc = Rpc::new(listener.accept().await?.0);
    for _ in 0..2 {
        let (body, client) = rpc.read().await?;
        let received = capture(guid, Some(&client.ids.trace_id), Some(&client), || {
            context!("received {body:s} from {}", request_ref = client.address)
        })?;
        rpc.send(&body, &received).await?;
    }
    Ok(())
}

async fn client(guid: NonZeroU128, addr: &str) -> io::Result<()> {
    let addr: SocketAddr = addr.parse().map_err(invalid)?;
    if !addr.ip().is_loopback() {
        return Err(invalid("fixture requires a loopback RPC server"));
    }
    let mut rpc = Rpc::new(timeout(Duration::from_secs(10), TcpStream::connect(addr)).await??);
    let session = operation(|| span!("RPC client session"))?;
    async {
        for i in 1u32..=2 {
            let call = operation(|| span!("echo call {i:x}"))?;
            async {
                let sent = capture(guid, None, None, || context!("sending ping"))?;
                rpc.send("ping", &sent).await?;
                let (body, reply) = rpc.read().await?;
                if body != "ping" || reply.ids.trace_id != sent.ids.trace_id {
                    return Err(invalid("unexpected echo response"));
                }
                capture(guid, Some(&sent.ids.trace_id), Some(&reply), || {
                    context!("echo {body:s} returned by {}", response_ref = reply.address)
                })?;
                Ok::<(), io::Error>(())
            }
            .instrument(call)
            .await?;
        }
        Ok(())
    }
    .instrument(session)
    .await
}

/// Project this fixture's typed top-level RPC roles. This is intentionally
/// not a general graph loader. Each file has an independent definition stream.
fn read_log(
    path: &str,
    mut visit: impl FnMut(GlobalRecordRef, &str, &Message, &Renderer, &str, &str) -> io::Result<()>,
) -> io::Result<()> {
    let mut reader = Renderer::default();
    let mut peer = None;
    for (i, line) in BufReader::new(File::open(path)?).lines().enumerate() {
        let result = (|| -> io::Result<()> {
            let raw = line?;
            let event: Message = serde_json::from_str(&raw)?;
            let body = reader.render_body(&event).map_err(invalid)?;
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
            visit(address, name, &event, &reader, &raw, &body)
        })();
        result.map_err(|e| io::Error::new(e.kind(), format!("{path}:{}: {e}", i + 1)))?;
    }
    if peer.is_none() {
        return Err(invalid("empty RPC recording"));
    }
    Ok(())
}

fn rpc_links<'a>(
    event: &Message,
    stmt: &'a StatementTemplate,
) -> io::Result<Vec<(&'a str, String, GlobalRecordRef)>> {
    let mut links = Vec::new();
    for (role, binding) in stmt
        .refs
        .iter()
        .flatten()
        .filter(|(k, _)| matches!(k.as_str(), "rpc.request" | "rpc.response"))
    {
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
    read_log(path, |address, name, event, reader, raw, _| {
        let stmt = reader
            .statement(event.attrs[STATEMENT])
            .expect("accepted statement");
        let links: Vec<_> = rpc_links(event, stmt)?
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

fn display_rows(path: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    read_log(path, |address, peer, event, reader, _, body| {
        let id = event.attrs[STATEMENT];
        let stmt = reader.statement(id).expect("accepted statement");
        let links = event.span_links().map_err(invalid)?;
        let addr = |record| {
            GlobalRecordRef {
                guid: address.guid,
                record,
            }
            .to_string()
        };
        serde_json::to_writer(
            &mut out,
            &serde_json::json!({
                "address": address.to_string(), "peer":peer, "guid": format!("{:032x}", address.guid),
                "thread":address.record.thread().to_string(), "seq":address.record.sequence().to_string(),
                "statement":id.to_string(), "ts_ns":event.timestamp, "template":stmt.msg, "message":body,
                "memberships":reader.entity_memberships(address.guid,event).map_err(invalid)?,
                "span_start":links.map(|l|addr(l.current.address)), "trace_root":links.map(|l|addr(l.root.address)),
                "parent_start":links.and_then(|l|l.parent.map(|p|addr(p.address))),
                "app_trace_id":links.map(|l|format!("{:032x}",l.root.id)), "app_span_id":links.map(|l|format!("{:016x}",l.current.id)),
                "span_phase":links.map(|_|match stmt.attrs.get("log.kind").map(String::as_str) {
                    Some("SPAN_START")=>"start",Some("SPAN_END")=>"end",_=>"member"
                }),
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
        [cmd, log] if cmd == "server" => {
            peer("server", log, |guid| runtime()?.block_on(server(guid)))
        }
        [cmd, log, target] if cmd == "client" => peer("client", log, |guid| {
            runtime()?.block_on(client(guid, target))
        }),
        [cmd, log] if cmd == "rows" => rows(log),
        [cmd, log] if cmd == "display" => display_rows(log),
        [cmd, logs @ ..] if cmd == "spans" && !logs.is_empty() => projection::export(logs),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: rpc_links server NEW_LOG | client NEW_LOG HOST:PORT | rows LOG | display LOG | spans LOG...",
        )),
    }
}
