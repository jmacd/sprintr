// SPDX-License-Identifier: Apache-2.0

//! Import filtered `log` records without installing a process logger.

use crate::{StatementSource, StatementTemplate, Value, schema::log_level, statement::Statement};
use log::Record;
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

#[derive(Hash, PartialEq, Eq)]
struct Site {
    level: log::Level,
    target: String,
    module: Option<String>,
    file: Option<String>,
    line: Option<u32>,
}

/// Definitions live as long as this bridge; rendered messages are never used as cache keys.
#[derive(Default)]
pub struct LogBridge {
    sites: Mutex<HashMap<Site, Arc<Statement>>>,
}

impl LogBridge {
    pub fn record(&self, record: &Record<'_>) -> io::Result<()> {
        let key = Site {
            level: record.level(),
            target: record.target().into(),
            module: record.module_path().map(Into::into),
            file: record.file().map(Into::into),
            line: record.line(),
        };
        let statement = {
            let mut sites = self
                .sites
                .lock()
                .map_err(|_| io::Error::other("log callsite cache poisoned"))?;
            match sites.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => Arc::clone(entry.get()),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let key = entry.key();
                    static LEVELS: [&crate::Named; 5] = [
                        &log_level::TRACE,
                        &log_level::DEBUG,
                        &log_level::INFO,
                        &log_level::WARN,
                        &log_level::ERROR,
                    ];
                    let index = match key.level {
                        log::Level::Trace => 0,
                        log::Level::Debug => 1,
                        log::Level::Info => 2,
                        log::Level::Warn => 3,
                        log::Level::Error => 4,
                    };
                    let template = StatementTemplate {
                        attrs: [("log.level".into(), key.level.as_str().into())].into(),
                        refs: vec![],
                        msg: "{message}".into(),
                        source: StatementSource {
                            module: key.module.clone().unwrap_or_default(),
                            file: key.file.clone().unwrap_or_default(),
                            line: key.line.unwrap_or_default(),
                            column: 0,
                            target: Some(key.target.clone()),
                        },
                    };
                    Arc::clone(entry.insert(Arc::new(Statement::imported(
                        template,
                        &LEVELS[index..=index],
                    )?)))
                }
            }
        };
        let msg = record.args().to_string();
        let mut pcs = [0; crate::MAX_STACK_DEPTH];
        crate::__private::write_event(
            &statement,
            crate::stack::capture_stack(&mut pcs),
            &[Value::String(&msg)],
            None,
        )?
        .ok_or_else(|| io::Error::other("log record had no active output"))?;
        Ok(())
    }
}
