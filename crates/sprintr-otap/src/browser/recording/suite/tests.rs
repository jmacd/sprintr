// SPDX-License-Identifier: Apache-2.0

use super::*;
use parquet::file::reader::{FileReader, SerializedFileReader};
use serde_json::{Value, json};
use sprintr_otap::{
    Logger,
    recording::{create_tables, parquet_sink},
};
use sprintr_prototype::{reason, span};

fn capture(root: &Path, guid: u128) -> Value {
    let path = root.join("capture");
    fs::create_dir_all(&path).unwrap();
    create_tables(&path).unwrap();
    let bytes = (1usize << 20).try_into().unwrap();
    let sink = parquet_sink(
        &path,
        guid.try_into().unwrap(),
        "suite".into(),
        64u16.try_into().unwrap(),
        bytes,
    )
    .unwrap();
    let mut logger = Logger::new(sink, bytes);
    logger.start().unwrap();
    logger.with_default(|| {
        span!("pond")
            .finish(Err::<(), _>(reason!("refused")))
            .unwrap_err();
    });
    logger.flush().unwrap();
    drop(logger);

    let mut files = BTreeMap::new();
    let mut events = 0;
    for table in ["logs", "log_attrs", "resource_attrs", "scope_attrs"] {
        // Force the same partition and row IDs in different executions.
        let dir = path.join(table);
        let part = fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
        let shared = dir.join("_part_id=same");
        fs::rename(part.path(), &shared).unwrap();
        for file in fs::read_dir(shared).unwrap() {
            let file = file.unwrap().path();
            if table == "logs" {
                events += SerializedFileReader::new(File::open(&file).unwrap())
                    .unwrap()
                    .metadata()
                    .file_metadata()
                    .num_rows();
            }
            let data = fs::read(&file).unwrap();
            files.insert(
                file.strip_prefix(root).unwrap().to_path_buf(),
                json!({"bytes":data.len(),"blake3":blake3::hash(&data).to_hex().to_string()}),
            );
        }
    }
    let doc = json!({
        "format":"watertown.sprintr.v1","complete":true,"execution_guid":format!("{guid:032x}"),
        "instance":"044-copy-20261229T071346Z.zf5cDI","events":events,"files":files,
        "command":"apply","command_outcome":"error","argv":["pond","apply"],
        "pond_version":"fixture","writer":"threaded","stack_depth":0,
        "started_at":"2026-12-29T07:13:46Z","finished_at":"2026-12-29T07:13:47Z","elapsed_ms":1000
    });
    fs::write(root.join("manifest.json"), doc.to_string()).unwrap();
    doc
}

async fn run(root: &Path, out: &Path, expected: Option<&Path>) -> io::Result<()> {
    let job = Input {
        name: "container".into(),
        root: root.to_owned(),
    };
    export(
        vec![job],
        out,
        Some("build".into()),
        NonZeroU32::new(1),
        expected,
        None,
        128 << 20,
    )
    .await
}

#[tokio::test]
async fn failed_commands_remain_distinct_and_a_withheld_execution_is_a_gap() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("job");
    let a = capture(&root.join("first"), 17);
    let mut b = capture(&root.join("nested/retry"), 18);
    let out = tmp.path().join("export");
    run(&root, &out, None).await.unwrap();
    let inventory = out.join("inventory.jsonl");
    let rows: Vec<Value> = fs::read_to_string(&inventory)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["fixture"], "044-copy");
    assert_eq!(rows[1]["command_outcome"], "error");
    let reader =
        SerializedFileReader::new(File::open(out.join("records-000000.parquet")).unwrap()).unwrap();
    assert_eq!(
        reader.metadata().file_metadata().num_rows(),
        a["events"].as_i64().unwrap() + b["events"].as_i64().unwrap()
    );

    fs::rename(root.join("first"), tmp.path().join("withheld")).unwrap();
    let next = tmp.path().join("next");
    let error = run(&root, &next, Some(&inventory)).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains(&format!("missing execution {:032x}", 17))
    );
    assert!(!next.exists());

    b["execution_guid"] = a["execution_guid"].clone();
    fs::write(root.join("nested/retry/manifest.json"), b.to_string()).unwrap();
    let error = run(&root, &next, None).await.unwrap_err();
    assert!(
        error.to_string().contains("contains records for"),
        "{error}"
    );
    assert!(!next.exists());
}

#[tokio::test]
async fn refuse_inconsistent_inputs_without_publishing_partial_facts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("job");
    let out = tmp.path().join("export");
    let mut doc = capture(&root, 17);
    let manifest = root.join("manifest.json");
    doc["events"] = json!(999);
    fs::write(&manifest, doc.to_string()).unwrap();
    let error = run(&root, &out, None).await.unwrap_err();
    assert!(error.to_string().contains("expected 999 events"), "{error}");
    let digest = doc["files"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .next()
        .unwrap();
    digest["blake3"] = json!("wrong");
    fs::write(&manifest, doc.to_string()).unwrap();
    let error = run(&root, &out, None).await.unwrap_err();
    assert!(error.to_string().contains("BLAKE3 mismatch"), "{error}");
    fs::write(root.join("INCOMPLETE"), "").unwrap();
    let error = run(&root, &out, None).await.unwrap_err();
    assert!(error.to_string().contains("INCOMPLETE"), "{error}");
    assert!(!out.exists());
}
