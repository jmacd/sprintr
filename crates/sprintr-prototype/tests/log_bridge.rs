// SPDX-License-Identifier: Apache-2.0
#![cfg(feature = "log-bridge")]

mod common;

use log::{Level, Record};
use sprintr_prototype::{log_bridge::LogBridge, span};

#[test]
fn source_definitions_are_shared_by_location_not_message_or_emitting_span() {
    let bridge = LogBridge::default();
    let mut logger = common::started_logger();
    logger.with_default(|| {
        let emit = |target: &str, level, line, value| {
            bridge
                .record(
                    &Record::builder()
                        .target(target)
                        .level(level)
                        .module_path(Some("engine::reader"))
                        .file(Some("reader.rs"))
                        .line(Some(line))
                        .args(format_args!("read {value}"))
                        .build(),
                )
                .unwrap();
        };
        span!("query").in_scope(|| emit("engine", Level::Debug, 12, 1));
        emit("engine", Level::Debug, 12, 2);
        emit("storage", Level::Trace, 12, 3);
        emit("engine", Level::Debug, 16, 4);
    });
    let rows = common::records(&logger.into_inner());
    let first = common::template(&rows[1]);
    assert_eq!(first.source.target.as_deref(), Some("engine"));
    assert_eq!(
        (
            &*first.source.file,
            &*first.source.module,
            first.source.line
        ),
        ("reader.rs", "engine::reader", 12)
    );
    assert_eq!(first.attrs["log.level"], "DEBUG");
    assert_eq!(
        rows[1].attrs["log.statement"],
        rows[3].attrs["log.statement"]
    );
    assert!(rows[3].defs.is_empty());
    assert!(rows[1].span_links().unwrap().is_some());
    assert!(rows[3].span_links().unwrap().is_none());
    assert_eq!(common::template(&rows[4]).attrs["log.level"], "TRACE");
    assert_ne!(
        rows[3].attrs["log.statement"],
        rows[5].attrs["log.statement"]
    );
}
