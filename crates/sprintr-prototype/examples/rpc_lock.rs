// SPDX-License-Identifier: Apache-2.0

//! Two clients, two traces, one lock.
//! `cargo run -q -p sprintr-prototype --example rpc_lock > calls.jsonl`
//! Add `-- --overflow` to let only the first increment succeed.

use sprintr_prototype::{
    Context, Reason, attributes, because, entities, info, prelude::*, reason, span, warn,
};
use std::{io, net::SocketAddr};

#[path = "rpc_lock/mutex.rs"]
mod mutex;
#[path = "rpc_lock/wire.rs"]
mod wire;
use mutex::InstrumentedMutex;
use wire::{Reply, Request, extract, inject};

entities! {
    /// An RPC server
    #[named(global)]
    server: &'static str = "server";
    /// A lock named within one server
    #[named(within = server)]
    lock: &'static str = "server.lock";
}

attributes! {
    /// Lock this handler is waiting for
    waiting_for: entity(lock) = "server.waiting_for";
    /// Lock this handler holds
    held: entity(lock) = "server.held";
    /// Value of the server counter
    count: u64 = "counter.value";
    /// Result of the server's increment
    outcome: result = "server.outcome";
}

fn main() -> io::Result<()> {
    let initial = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => 0,
        [flag] if flag == "--overflow" => u64::MAX - 1,
        _ => return Err(io::Error::other("usage: rpc_lock [--overflow]")),
    };
    sprintr_prototype::start()?;
    let service = server.named("west");
    let counter_lock = lock.within(&service).named("counter");
    let counter = InstrumentedMutex::new(counter_lock, initial);
    wire::run_pair(["Ada", "Grace"], counter)
}

fn client(address: SocketAddr, name: &str) -> io::Result<()> {
    let _call = span!("client {name:s}: increment").enter();
    let mut request = Request::increment(name);
    inject(&Context::current(), &mut request.headers);
    match request.send(address)? {
        Reply::Value(value) => info!("received {}", count = value),
        Reply::Rejected => warn!("server rejected the increment"),
    }
    Ok(())
}

fn handle(request: Request, counter: &InstrumentedMutex<u64>) -> Result<u64, Reason> {
    let _parent = extract(&request.headers).enter();
    let _handler = span!("server: {:s}", request.method).enter();

    let result = increment(counter).map_err(because!("cannot handle {:s}", request.method));
    info!("handler finished: {}", outcome = result);
    result
}

fn increment(counter: &InstrumentedMutex<u64>) -> Result<u64, Reason> {
    let mut value = counter
        .lock()
        .map_err(|_| reason!("counter lock poisoned"))?;
    *value = value
        .checked_add(1)
        .ok_or_else(|| reason!("counter overflow at {}", count = *value))?;
    info!("counter is now {}", count = *value);
    Ok(*value)
}

#[cfg(test)]
#[path = "rpc_lock/tests.rs"]
mod tests;
