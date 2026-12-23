// SPDX-License-Identifier: Apache-2.0

//! Two clients, two traces, one lock.
//! `cargo run -q -p sprintr-prototype --example rpc_lock > calls.jsonl`

use sprintr_prototype::{Context, attributes, entities, info, prelude::*, span};
use std::{io, net::SocketAddr};

#[path = "rpc_lock/mutex.rs"]
mod mutex;
#[path = "rpc_lock/wire.rs"]
mod wire;
use mutex::InstrumentedMutex;
use wire::{Request, extract, inject};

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
    /// Counter value after this increment
    count: u64 = "counter.value";
}

fn main() -> io::Result<()> {
    sprintr_prototype::start()?;
    let service = server.named("west");
    let counter_lock = lock.within(&service).named("counter");
    let counter = InstrumentedMutex::new(counter_lock, 0_u64);
    wire::run_pair(["Ada", "Grace"], counter)
}

fn client(address: SocketAddr, name: &str) -> io::Result<()> {
    let _call = span!("client {name:s}: increment").enter();
    let mut request = Request::increment(name);
    inject(&Context::current(), &mut request.headers);
    let reply = request.send(address)?;
    info!("received {reply:s}");
    Ok(())
}

fn handle(request: Request, counter: &InstrumentedMutex<u64>) -> u64 {
    let _parent = extract(&request.headers).enter();
    let _handler = span!("server: {:s}", request.method).enter();

    let mut value = counter.lock().unwrap();
    *value += 1;
    info!("counter is now {}", count = *value);
    *value
}

#[cfg(test)]
#[path = "rpc_lock/tests.rs"]
mod tests;
