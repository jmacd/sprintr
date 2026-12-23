// SPDX-License-Identifier: Apache-2.0

//! Two loopback RPCs, one counter, one recording.
//! `cargo run -q -p sprintr-prototype --example rpc_lock > calls.jsonl`

use sprintr_prototype::{
    Context, OtelSpanIds, RecordAddress, TracePropagation, attributes, info, prelude::*, span,
};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::Barrier,
    thread,
};

#[path = "rpc_lock/mutex.rs"]
mod mutex;
use mutex::InstrumentedMutex;

attributes! {
    /// Counter value after this increment
    count: u64 = "counter.value";
}

fn client(address: SocketAddr, name: &str) -> io::Result<()> {
    let _call = span!("client {name:s}: increment").enter();
    let mut stream = TcpStream::connect(address)?;
    writeln!(stream, "increment {name}")?;
    inject(&Context::current(), &mut stream)?;

    let reply = line(&mut BufReader::new(stream))?;
    info!("received {reply:s}");
    Ok(())
}

fn server(stream: TcpStream, counter: &InstrumentedMutex<u64>) -> io::Result<()> {
    let mut request = BufReader::new(stream);
    let method = line(&mut request)?;
    let headers = read_headers(&mut request)?;

    let _parent = extract(&headers).enter();
    let _handler = span!("server: {method:s}").enter();
    let reply = {
        let mut value = counter.lock().unwrap();
        *value += 1;
        info!("counter is now {}", count = *value);
        *value
    };
    writeln!(request.get_mut(), "{reply}")
}

fn main() -> io::Result<()> {
    sprintr_prototype::start()?;
    // Keep the winner inside lock() until the other handler observes contention.
    let counter = &InstrumentedMutex::new("counter", 0_u64).with_rendezvous(Barrier::new(2));
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    thread::scope(|scope| {
        let clients = ["Ada", "Grace"].map(|name| scope.spawn(move || client(address, name)));
        for _ in 0..2 {
            let (stream, _) = listener.accept()?;
            scope.spawn(move || server(stream, counter).unwrap());
        }
        for client in clients {
            client.join().unwrap()?;
        }
        Ok(())
    })
}

// This fixture always sends a root span. Its start is also the trace root.
// Only peers writing the same recording can use this local record address.
fn inject(context: &Context, out: &mut impl Write) -> io::Result<()> {
    if let Some(parent) = context.span() {
        let state = context.propagation();
        writeln!(
            out,
            "traceparent: 00-{:032x}-{:016x}-{:02x}",
            parent.trace_id(),
            parent.span_id(),
            state.flags
        )?;
        if let Some(value) = &state.tracestate {
            writeln!(out, "tracestate: {}", value.as_str())?;
        }
        writeln!(out, "sprintr-start: {}", parent.start().span_start_ref())?;
    }
    writeln!(out)
}

fn line(input: &mut impl BufRead) -> io::Result<String> {
    input.lines().next().ok_or(io::ErrorKind::UnexpectedEof)?
}

type Headers = BTreeMap<String, String>;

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

fn extract(headers: &Headers) -> io::Result<Context> {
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

#[cfg(test)]
#[path = "rpc_lock/tests.rs"]
mod tests;
