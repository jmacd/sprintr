// SPDX-License-Identifier: Apache-2.0

use super::*;
use clap::Parser;
use serde_json::{Value, json};
use sprintr_otap::{
    Logger,
    recording::{create_tables, parquet_sink},
};
use sprintr_prototype::{
    GlobalRecordRef, attributes, context, info, instruments,
    otap::{LogRow, Sink},
    reason, span, span_end,
};
use std::{cell::Cell, fs, num::NonZeroU128};

attributes! {
    /// Request in a different process
    request: entity(sprintr_prototype::schema::log_record) = "rpc.request";
    /// Packet sequence
    packet: u64 = "rpc.packet";
}
instruments! {
    /// Rows sent
    sent: counter<u64> = "rpc.rows", unit = "{row}";
}

fn writer(path: &Path, guid: NonZeroU128) -> impl Sink {
    fs::create_dir_all(path).unwrap();
    create_tables(path).unwrap();
    let bytes = (1usize << 20).try_into().unwrap();
    parquet_sink(path, guid, "rpc".into(), 64u16.try_into().unwrap(), bytes).unwrap()
}

fn capture<T>(path: &Path, guid: u128, write: impl FnOnce(NonZeroU128) -> T) -> T {
    let guid = guid.try_into().unwrap();
    let bytes = (1usize << 20).try_into().unwrap();
    let mut logger = Logger::new(writer(path, guid), bytes);
    logger.start().unwrap();
    let result = logger.with_default(|| write(guid));
    logger.flush().unwrap();
    drop(logger);
    // Independent recordings can reuse all physical identifiers.
    for table in ["logs", "log_attrs", "resource_attrs", "scope_attrs"] {
        let dir = path.join(table);
        let part = fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
        fs::rename(part.path(), dir.join("_part_id=shared")).unwrap();
    }
    result
}

fn lines(bytes: &[u8]) -> Vec<Value> {
    bytes
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn refresh_resolves_an_earlier_request_outside_the_selected_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("input");
    let staged = tmp.path().join("staged");
    let origin = capture(&staged, 17, |guid| GlobalRecordRef {
        guid,
        record: context!("send").origin().unwrap(),
    });
    capture(&root.join("nested/server"), 18, |_| {
        info!("received {}", request = origin);
    });
    let open = async || Snapshot::open(&root, None, 128 << 20).await;
    let snapshot = open().await.unwrap();
    fs::rename(staged, root.join("client")).unwrap();

    let select = "SELECT l.target,l.target_record,l.resolved,e.source_name
                  FROM links l JOIN events e ON e.address=l.source
                  WHERE l.role='rpc.request' AND e.source_name='nested/server';";
    let commands = format!(
        "-- comment;\n{select} -- pending\n.refresh\n{select}\n\
        SELECT count(*) AS n FROM streams;\n.quit\nSELECT 1;\n"
    );
    let mut out = Vec::new();
    shell(snapshot, open, commands.as_bytes(), false, true, &mut out)
        .await
        .unwrap();
    let rows = lines(&out);
    assert_eq!(
        rows,
        [
            json!({"target":origin,"target_record":null,"resolved":false,"source_name":"nested/server"}),
            json!({"target":origin,"target_record":origin,"resolved":true,"source_name":"nested/server"}),
            json!({"n":2}),
        ]
    );
}

#[tokio::test]
async fn later_files_reuse_earlier_statements_and_span_starts() {
    struct Rotate<'a, S> {
        current: &'a Cell<usize>,
        writers: [S; 2],
    }
    impl<S: Sink> Sink for Rotate<'_, S> {
        fn execution_guid(&self) -> Option<NonZeroU128> {
            self.writers[0].execution_guid()
        }
        fn accept(&mut self, row: LogRow<'_>) -> io::Result<()> {
            self.writers[self.current.get()].accept(row)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.writers[0].flush()?;
            self.writers[1].flush()
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let current = Cell::new(0);
    let guid = 17u128.try_into().unwrap();
    let paths = ["first", "next"].map(|dir| tmp.path().join(dir));
    let sink = Rotate {
        current: &current,
        writers: paths.each_ref().map(|path| writer(path, guid)),
    };
    let mut logger = Logger::new(sink, (1usize << 20).try_into().unwrap());
    logger.start().unwrap();
    logger.with_default(|| {
        let emit = |n| info!("packet {}", packet = n);
        emit(1u64);
        let call = span!("send {}", packet = 42u64);
        current.set(1);
        emit(2u64);
        span_end!(call, result = Err::<(), _>(reason!("refused")); sent = 0).unwrap_err();
    });
    logger.flush().unwrap();
    drop(logger);
    let snapshot = Snapshot::open(tmp.path(), None, 128 << 20).await.unwrap();
    let mut out = Vec::new();
    let statement = "SELECT e.guid,f.int_value FROM events e JOIN fields f ON f.address=e.address
        JOIN events d ON d.address=e.statement_origin
        WHERE e.source_name='next' AND d.source_name='first' AND f.name='rpc.packet'";
    print(snapshot.query(statement).await.unwrap(), true, &mut out)
        .await
        .unwrap();
    assert_eq!(
        lines(&out),
        [json!({"guid":format!("{guid:032x}"),"int_value":2})]
    );
    out.clear();
    let query = "SELECT s.name,s.outcome,s.status_code,m.int_value,m.unit,x.template
        FROM spans s JOIN measurements m ON m.address=s.end_record
        JOIN links l ON l.source=s.end_record
        JOIN exceptions x ON x.address=l.target_record
        WHERE l.role='span.outcome.error' AND m.name='rpc.rows'";
    print(snapshot.query(query).await.unwrap(), true, &mut out)
        .await
        .unwrap();
    assert_eq!(
        lines(&out),
        [json!({
            "name":"send 42","outcome":"err","status_code":2,
            "int_value":0,"unit":"{row}","template":"refused"
        })]
    );
    out.clear();
    print(
        snapshot.query("SELECT guid FROM threads").await.unwrap(),
        false,
        &mut out,
    )
    .await
    .unwrap();
    let table = String::from_utf8(out).unwrap();
    assert!(table.contains("guid") && table.contains(&format!("{:032x}", 17)));
}

#[tokio::test]
async fn sql_rejects_writes_and_chained_statements() {
    let tmp = tempfile::tempdir().unwrap();
    capture(tmp.path(), 17, |_| info!("hello"));
    let open = async || Snapshot::open(tmp.path(), None, 128 << 20).await;
    let snapshot = open().await.unwrap();
    for sql in [
        "CREATE TABLE changed AS SELECT 1",
        "DROP VIEW events",
        "INSERT INTO streams SELECT * FROM streams",
        "COPY (SELECT 1) TO 'changed.parquet' STORED AS PARQUET",
        "SET datafusion.execution.batch_size = 1",
        "SELECT 1; SELECT 2",
        "SELECT * FROM input_0_logs",
    ] {
        assert!(snapshot.query(sql).await.is_err(), "{sql}");
    }
    let mut out = Vec::new();
    let input =
        "SELECT 'a;b' AS label -- ;\nFROM streams; -- done\nDROP VIEW streams;\nSELECT 2;\n";
    assert!(
        shell(snapshot, open, input.as_bytes(), false, true, &mut out)
            .await
            .is_err()
    );
    assert_eq!(lines(&out), [json!({"label":"a;b"})]);
    assert!(
        Snapshot::open(tmp.path(), Some(tmp.path()), 128 << 20)
            .await
            .is_err()
    );
    fs::write(tmp.path().join("INCOMPLETE"), "").unwrap();
    assert!(open().await.is_err());
}

#[test]
fn sql_requires_a_directory_and_its_own_output_mode() {
    use crate::Options;
    for args in [
        &["--shell", "--input", "a=logs"][..],
        &["--shell", "--suite", "a=logs", "--export-facts", "out"],
        &["logs", "--query", "SELECT 1", "--shell"],
        &["logs", "--shell", "--export-spans", "out"],
        &["logs", "--json"],
    ] {
        assert!(
            Options::try_parse_from(["reader"].into_iter().chain(args.iter().copied())).is_err(),
            "{args:?}"
        );
    }
    Options::try_parse_from(["reader", "--query", "SELECT 1", "--json", "--", "logs"]).unwrap();
}
