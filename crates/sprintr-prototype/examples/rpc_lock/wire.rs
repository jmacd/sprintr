// SPDX-License-Identifier: Apache-2.0

//! Loopback transport for the two-client example.

use super::{InstrumentedMutex, client, handle};
use sprintr_prototype::{Context, OtelSpanIds, RecordAddress, TracePropagation};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::Barrier,
    thread,
};

pub(super) struct Request {
    pub method: String,
    pub headers: Headers,
}

pub(super) enum Reply {
    Value(u64),
    Rejected,
}

impl Request {
    pub fn increment(name: &str) -> Self {
        Self {
            method: format!("increment {name}"),
            headers: Headers::new(),
        }
    }

    pub fn send(self, address: SocketAddr) -> io::Result<Reply> {
        let mut stream = TcpStream::connect(address)?;
        writeln!(stream, "{}", self.method)?;
        for (key, value) in self.headers {
            writeln!(stream, "{key}: {value}")?;
        }
        writeln!(stream)?;
        match line(&mut BufReader::new(stream))?.as_str() {
            "rejected" => Ok(Reply::Rejected),
            value => value.parse().map(Reply::Value).map_err(invalid_data),
        }
    }
}

fn serve(stream: TcpStream, counter: &InstrumentedMutex<u64>) -> io::Result<()> {
    let mut stream = BufReader::new(stream);
    let request = Request {
        method: line(&mut stream)?,
        headers: read_headers(&mut stream)?,
    };
    match handle(request, counter) {
        Ok(value) => writeln!(stream.get_mut(), "{value}"),
        Err(_) => writeln!(stream.get_mut(), "rejected"),
    }
}

pub(super) fn run_pair(names: [&str; 2], counter: InstrumentedMutex<u64>) -> io::Result<()> {
    // Keep the winner inside lock() until the other handler observes contention.
    let counter = &counter.with_rendezvous(Barrier::new(2));
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    thread::scope(|scope| {
        let clients = names.map(|name| scope.spawn(move || client(address, name)));
        let mut handlers = Vec::new();
        for _ in 0..2 {
            let (stream, _) = listener.accept()?;
            handlers.push(scope.spawn(move || serve(stream, counter)));
        }
        for worker in clients.into_iter().chain(handlers) {
            worker.join().expect("RPC worker panicked")?;
        }
        Ok(())
    })
}

// This fixture always sends a root span. Its start is also the trace root.
// Only peers writing the same recording can use this local record address.
pub(super) fn inject(context: &Context, headers: &mut Headers) {
    if let Some(parent) = context.span() {
        let state = context.propagation();
        let traceparent = format!(
            "00-{:032x}-{:016x}-{:02x}",
            parent.trace_id(),
            parent.span_id(),
            state.flags
        );
        headers.insert("traceparent".into(), traceparent);
        if let Some(value) = &state.tracestate {
            headers.insert("tracestate".into(), value.as_str().to_owned());
        }
        headers.insert(
            "sprintr-start".into(),
            parent.start().span_start_ref().to_string(),
        );
    }
}

fn line(input: &mut impl BufRead) -> io::Result<String> {
    input.lines().next().ok_or(io::ErrorKind::UnexpectedEof)?
}

pub(super) type Headers = BTreeMap<String, String>;

fn read_headers(input: &mut impl BufRead) -> io::Result<Headers> {
    let mut headers = Headers::new();
    loop {
        let header = line(input)?;
        if header.is_empty() {
            return Ok(headers);
        }
        let (key, value) = header.split_once(": ").ok_or(io::ErrorKind::InvalidData)?;
        headers.insert(key.to_owned(), value.to_owned());
    }
}

pub(super) fn extract(headers: &Headers) -> io::Result<Context> {
    let Some(header) = headers.get("traceparent") else {
        return Ok(Context::root());
    };
    let fields: Vec<_> = header.split('-').collect();
    let ["00", trace, span, flags] = fields.as_slice() else {
        return Err(io::Error::other("expected traceparent version 00"));
    };
    if (trace.len(), span.len(), flags.len()) != (32, 16, 2)
        || !header
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
    {
        return Err(io::Error::other("invalid traceparent"));
    }
    let ids = OtelSpanIds {
        trace_id: u128::from_str_radix(trace, 16)
            .map_err(invalid_data)?
            .try_into()
            .map_err(invalid_data)?,
        span_id: u64::from_str_radix(span, 16)
            .map_err(invalid_data)?
            .try_into()
            .map_err(invalid_data)?,
    };
    let propagation = TracePropagation {
        flags: u8::from_str_radix(flags, 16).map_err(invalid_data)?,
        tracestate: headers
            .get("tracestate")
            .map(|v| v.parse())
            .transpose()
            .map_err(invalid_data)?,
    };
    let address = headers
        .get("sprintr-start")
        .ok_or_else(|| io::Error::other("missing client start"))?;
    let start = RecordAddress::parse_span_start_ref(address).map_err(invalid_data)?;
    Ok(Context::root().with_recorded_root(ids, start, propagation))
}

fn invalid_data(error: impl std::error::Error + Send + Sync + 'static) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}
