// SPDX-License-Identifier: Apache-2.0

mod direct;

use otel_arrow_dfe_pdata::{
    otap::OtapBatchStore, proto::opentelemetry::arrow::v1::ArrowPayloadType as Payload,
};
use sprintr_otap::{BatchSink, Logger, Logs};
use sprintr_prototype::{
    Context, DEFAULT_STACK_DEPTH, GlobalEntityRef, attributes, entities, info,
    otap::{LogRow, Sink},
    set_stack_limit, span,
};
use std::{
    cell::Cell,
    hint::black_box,
    io,
    num::{NonZeroU16, NonZeroU128, NonZeroUsize},
};

pub const CALLS: usize = 256;
const GUID: NonZeroU128 = NonZeroU128::MIN;
const LIMIT: NonZeroUsize = NonZeroUsize::new(1 << 20).unwrap();
const SCOPE: &str = "sprintr.producer";

entities! {
    /// One input file
    #[anonymous]
    file = "producer.file";
}
attributes! {
    /// File being read
    source: entity(file) = "producer.source";
}

struct Input {
    target: GlobalEntityRef,
    context: Context,
}

#[derive(Clone, Copy, Debug)]
pub enum Case {
    Fixed,
    Scalars,
    Record,
    Entity,
    Context,
    Span,
}

impl Case {
    fn emit(self, input: &Input, i: usize) {
        let n = i as u64;
        match self {
            Self::Fixed => info!("cache hit"),
            Self::Scalars => {
                let name = ["data", "index"][i % 2];
                info!("read {n:x} bytes from {name:s}");
            }
            Self::Record => info!("after {}", input.target.origin),
            Self::Entity => info!("read {}", source = &input.target),
            Self::Context => input.context.in_scope(|| info!("read {n:x} bytes")),
            Self::Span => {
                let read = span!("read");
                read.in_scope(|| info!("returned {n:x} bytes"));
                read.end();
            }
        }
    }

    pub fn rows(self) -> usize {
        CALLS * if matches!(self, Self::Span) { 3 } else { 1 }
    }
}

fn prepare<S: Sink>(sink: S, case: Case) -> (Logger<S>, Input) {
    let mut logger = Logger::new(sink, LIMIT);
    logger.start().unwrap();
    let input = logger.with_default(|| {
        let target = file
            .publish(GUID, serde_json::json!({"name":"data"}))
            .unwrap();
        let context = source.context(&target).unwrap().snapshot();
        let input = Input { target, context };
        case.emit(&input, 0);
        input
    });
    logger.flush().unwrap();
    (logger, input)
}

fn batch_sink(output: &Cell<Option<Logs>>) -> impl Sink + '_ {
    BatchSink::new(GUID, SCOPE.into(), NonZeroU16::MAX, LIMIT, |logs| {
        assert!(output.replace(Some(logs.clone())).is_none(), "extra batch");
        Ok(())
    })
    .unwrap()
}

fn emit_batch(case: Case, input: &Input) {
    for i in 0..CALLS {
        case.emit(input, black_box(i));
    }
}

fn finish_batch(logger: &mut Logger<impl Sink>, output: &Cell<Option<Logs>>, case: Case) {
    logger.flush().unwrap();
    let batch = output.take().expect("missing OTAP batch");
    assert_eq!(
        batch.get(Payload::Logs).unwrap().num_rows(),
        case.rows(),
        "rejected OTAP event"
    );
}

struct Count<'a>(&'a Cell<usize>);

impl Sink for Count<'_> {
    fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
        black_box(&row);
        self.0.set(self.0.get() + 1);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn run<T>(
    rounds: usize,
    measure: fn(&mut dyn FnMut()) -> T,
    report: fn(usize, Case, &str, &mut [T]),
) {
    let mut depths = vec![0, DEFAULT_STACK_DEPTH];
    depths.dedup();
    for depth in depths {
        set_stack_limit(depth).unwrap();
        for case in [
            Case::Fixed,
            Case::Scalars,
            Case::Record,
            Case::Entity,
            Case::Context,
            Case::Span,
        ] {
            let mut builders = direct::Builders::new();
            let rows = direct::fixture(case, &mut builders);
            let output = Cell::new(None);
            let (mut logger, input) = prepare(batch_sink(&output), case);
            drop(output.take().unwrap());
            logger.with_default(|| emit_batch(case, &input));
            finish_batch(&mut logger, &output, case);
            let count = Cell::new(0);
            let (mut staging, staged_input) = prepare(Count(&count), case);
            staging.with_default(|| emit_batch(case, &staged_input));
            count.set(0);
            let mut arrow = Vec::with_capacity(rounds);
            let mut sdk = Vec::with_capacity(rounds);
            let mut full = Vec::with_capacity(rounds);
            for _ in 0..rounds {
                arrow.push(measure(&mut || builders.append(&rows)));
                black_box(builders.finish());

                sdk.push(staging.with_default(|| measure(&mut || emit_batch(case, &staged_input))));
                assert_eq!(count.replace(0), case.rows(), "rejected SDK event");

                full.push(logger.with_default(|| measure(&mut || emit_batch(case, &input))));
                finish_batch(&mut logger, &output, case);
            }
            report(depth, case, "arrow", &mut arrow);
            report(depth, case, "sdk", &mut sdk);
            report(depth, case, "sdk+arrow", &mut full);
        }
    }
}
