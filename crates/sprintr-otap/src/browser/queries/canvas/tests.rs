// SPDX-License-Identifier: Apache-2.0

use super::*;
use sprintr_otap::{
    Logger,
    recording::{create_tables, parquet_sink},
};
use sprintr_prototype::{
    Context, GlobalEntityRef, attributes, context, entities, info,
    otap::{LogRow, Sink},
    span,
};
use std::{collections::BTreeSet, num::NonZeroU128};

entities! {
    /// A shared resource in the canvas fixtures
    #[anonymous]
    resource = "canvas.resource";
}
attributes! {
    /// Resource used by this operation
    held: entity(resource) = "canvas.held";
    /// Resource blocking the requester
    contested: entity(resource) = "canvas.contested";
    /// A second role for the same resource
    observed: entity(resource) = "canvas.observed";
    /// A recorded predecessor
    previous: entity(sprintr_prototype::schema::log_record) = "canvas.previous";
    /// Bytes returned by this operation
    bytes: u64 = "canvas.bytes";
}

const GUID: NonZeroU128 = NonZeroU128::new(17).unwrap();

struct Clock<S> {
    sink: S,
    now: i64,
    step: i64,
}

impl<S: Sink> Sink for Clock<S> {
    fn execution_guid(&self) -> Option<NonZeroU128> {
        self.sink.execution_guid()
    }

    fn accept(&mut self, mut row: LogRow<'_>) -> io::Result<()> {
        row.timestamp_ns = self.now;
        self.sink.accept(row)?;
        self.now += self.step;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

async fn recording<T>(step: i64, write: impl FnOnce() -> T) -> (tempfile::TempDir, Recording, T) {
    let dir = tempfile::tempdir().unwrap();
    create_tables(dir.path()).unwrap();
    let budget = (1usize << 20).try_into().unwrap();
    let sink = parquet_sink(
        dir.path(),
        GUID,
        "canvas".into(),
        128u16.try_into().unwrap(),
        budget,
    )
    .unwrap();
    let mut logger = Logger::new(
        Clock {
            sink,
            now: 1_700_000_000_000_000_001,
            step,
        },
        budget,
    );
    logger.start().unwrap();
    let fixture = logger.with_default(write);
    logger.flush().unwrap();
    drop(logger);
    let db = Recording::open(dir.path(), None, 32 << 20).await.unwrap();
    (dir, db, fixture)
}

fn address(cx: Context) -> GlobalRecordRef {
    GlobalRecordRef {
        guid: GUID,
        record: cx.origin().unwrap(),
    }
}

fn addresses(data: &Value) -> BTreeSet<GlobalRecordRef> {
    data["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| serde_json::from_value(row["address"].clone()).unwrap())
        .collect()
}

#[tokio::test]
async fn lock_uses_publications_and_participating_traces() {
    let (_dir, db, (lock, missing, request, a1, a2, a3, b1, b2, b3)) = recording(1_000_000, || {
        let publish = || resource.publish(GUID, json!({"display.name":"L"})).unwrap();
        let lock = span!("registration only").in_scope(publish);
        let other = publish();
        span!("unrelated").in_scope(|| held.context(&other).unwrap().in_scope(|| info!("C0")));
        let missing = GlobalEntityRef::new(other.origin, lock.key.clone());
        held.context(&missing)
            .unwrap()
            .in_scope(|| info!("missing target {}", held = &missing));

        let holder = held.context(&lock).unwrap();
        let a = span!("request A");
        let request = a.export(GUID).unwrap();
        let a1 = a.in_scope(|| holder.in_scope(|| address(context!("acquired"))));
        let b = span!("request B");
        let b1 = b.in_scope(|| {
            let mut cx = Context::current();
            cx.insert(contested.context(&lock).unwrap());
            cx.insert(observed.context(&lock).unwrap());
            cx.insert(held.context(&other).unwrap());
            cx.in_scope(|| {
                address(context!(
                    "waiting for {}; registration {}",
                    contested = &lock,
                    previous = lock.origin
                ))
            })
        });
        let a2 = a.in_scope(|| span!("query").in_scope(|| address(context!("read metadata"))));
        let a3 = a.in_scope(|| holder.in_scope(|| address(context!("released"))));
        a.end();
        let b2 = b.in_scope(|| {
            holder.in_scope(|| {
                address(context!(
                    "acquired after {}; observed {}",
                    previous = a3,
                    previous = a3
                ))
            })
        });
        let b3 = b.in_scope(|| address(context!("released {}", held = &lock)));
        b.end();
        (lock, missing, request, a1, a2, a3, b1, b2, b3)
    })
    .await;
    let query = |q| db.canvas_records(serde_json::from_value(q).unwrap());
    let target = lock.to_string();
    // The shelf must not borrow a name from another publication of the same key.
    for (subject, expected) in [
        (target.clone(), json!("L")),
        (missing.to_string(), Value::Null),
    ] {
        let captions = db
            .vocabulary(Selection {
                subject: Some(subject),
                ..Selection::default()
            })
            .await
            .unwrap();
        assert_eq!(captions["subject_label"], expected);
    }
    let all = query(json!({"mode":"highlight","target":target}))
        .await
        .unwrap();
    assert_eq!(all["displayed"], db.total.to_string());
    let rows = all["rows"].as_array().unwrap();
    assert_eq!(rows.iter().filter(|r| r["uses"] != 0).count(), 5);
    assert_eq!(rows.iter().filter(|r| r["defined"] == true).count(), 1);
    let waiter = rows
        .iter()
        .find(|r| r["address"] == b1.to_string())
        .unwrap();
    assert_eq!(waiter["uses"], 3);
    let facts = db
        .canvas_occurrences(serde_json::from_value(json!({"address":b1})).unwrap())
        .await
        .unwrap();
    let occurrences = facts["rows"].as_array().unwrap();
    let roles: BTreeSet<_> = occurrences
        .iter()
        .filter(|r| r["target"] == target)
        .map(|r| (r["source"].as_str().unwrap(), r["role"].as_str().unwrap()))
        .collect();
    assert_eq!(
        roles,
        BTreeSet::from([
            ("argument", "canvas.contested"),
            ("context", "canvas.contested"),
            ("context", "canvas.observed")
        ])
    );
    assert!(occurrences.iter().any(|r| r["field"] == "args.1"
        && r["role"] == "canvas.previous"
        && r["target"] == lock.origin.to_string()));
    let acquisition = db
        .canvas_occurrences(serde_json::from_value(json!({"address":a1})).unwrap())
        .await
        .unwrap();
    assert!(
        acquisition["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["source"] == "native" && r["target"] == request.to_string())
    );
    let uses = query(json!({"mode":"uses","role":"canvas.held","target":target}))
        .await
        .unwrap();
    assert_eq!(addresses(&uses), BTreeSet::from([a1, a3, b2, b3]));
    let wait = json!({"mode":"uses","role":"canvas.contested","target":target});
    assert_eq!(
        addresses(&query(wait.clone()).await.unwrap()),
        BTreeSet::from([b1])
    );
    let mut expand = wait;
    expand["mode"] = json!("expand");
    let waiting = query(expand).await.unwrap();
    assert_eq!(waiting["matched"], "1");
    assert_eq!(waiting["displayed"], "5"); // B1-B3 plus the request endpoints.
    assert!(
        waiting["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["trace_id"] == waiter["trace_id"])
    );
    let members = query(json!({"mode":"virtual","target":target}))
        .await
        .unwrap();
    assert_eq!(
        addresses(&members),
        BTreeSet::from([lock.origin, a1, a3, b1, b2, b3])
    );
    let both = query(json!({"mode":"interacting","target":target}))
        .await
        .unwrap();
    assert_eq!(both["matched"], "5");
    assert_eq!(both["displayed"], "12"); // Six events plus A, B and query endpoints.
    assert!(addresses(&both).is_superset(&BTreeSet::from([a1, a2, a3, b1, b2, b3])));
    assert!(!addresses(&both).contains(&lock.origin));
    let scoped =
        query(json!({"mode":"interacting","target":target,"scope_trace":waiter["trace_id"]}))
            .await
            .unwrap();
    assert_eq!(addresses(&scoped), addresses(&waiting));
    let time = waiter["time_ns"].as_str().unwrap().parse::<i64>().unwrap();
    let slice =
        query(json!({"mode":"interacting","target":target,"from_ns":time,"to_ns":time+1_000_000}))
            .await
            .unwrap();
    assert_eq!(addresses(&slice), BTreeSet::from([b1]));
    let parent = query(json!({"mode":"virtual","target":request.to_string()}))
        .await
        .unwrap();
    assert!(addresses(&parent).is_superset(&BTreeSet::from([request.origin, a1, a3])));
    assert!(!addresses(&parent).contains(&a2));
    assert!(
        parent["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["defined"] == true && r["uses"] == 1)
    );
    let record = query(json!({"mode":"virtual","target":lock.origin}))
        .await
        .unwrap();
    assert_eq!(addresses(&record), BTreeSet::from([lock.origin, b1]));
    let release = query(json!({"mode":"uses","target":a3,"role":"canvas.previous"}))
        .await
        .unwrap();
    assert_eq!(addresses(&release), BTreeSet::from([b2]));
    assert_eq!(release["rows"][0]["uses"], 2);
    let window = db
        .canvas_window(serde_json::from_value(json!({"focus":a2})).unwrap())
        .await
        .unwrap();
    let row = |address: GlobalRecordRef| {
        window["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["address"] == address.to_string())
            .unwrap()
    };
    assert_eq!(row(a3)["backlinks"].as_array().unwrap().len(), 2);
    assert_eq!(row(b2)["runs"][1]["target"], a3.to_string());
    assert_eq!(row(b2)["runs"][3]["slot"], 1);
    assert_eq!(row(b1)["runs"][1]["target"], target);
    assert_eq!(row(b1)["runs"][3]["target"], lock.origin.to_string());
    let fields = row(b1)["fields"].as_array().unwrap();
    for key in ["args.0", "context.canvas.contested"] {
        let field = fields.iter().find(|f| f["field"] == key).unwrap();
        assert_eq!(field["name"], "canvas.contested");
        assert_eq!(field["origin"], lock.origin.to_string());
        assert_eq!(field["entity_key"], lock.key);
        assert_eq!(field["target_name"], "L");
    }
    assert!(fields.iter().find(|f| f["field"] == "args.1").unwrap()["entity_key"].is_null());
    let child = row(a2);
    let scope = db
        .canvas_scope(
            serde_json::from_value(json!({
                "chart":child["trace_id"],"pick":child["span_id"]
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        scope["chain"][0]["start_record"],
        request.origin.to_string()
    );
    assert_eq!(scope["chain"][1]["name"], "query");
    let canvas = |params| db.canvas_window(serde_json::from_value(params).unwrap());
    let traces = canvas(
        json!({"subject":target,"mode":"interacting","group":"trace",
        "focus":b1,"summary":true}),
    )
    .await
    .unwrap();
    assert_eq!(addresses(&traces), addresses(&both));
    assert_eq!(traces["matched"], "5");
    assert_eq!(traces["lane_count"], 2);
    assert_eq!(traces["summary"]["entities"][0]["records"], "5");
    let query_work = traces["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["address"] == a2.to_string())
        .unwrap();
    assert_eq!(query_work["matched"], false);
    assert_eq!(query_work["positions"].as_array().unwrap().len(), 1);
    let waiter_only = canvas(
        json!({"subject":target,"mode":"expand","role":"canvas.contested",
        "group":"trace","focus":b1}),
    )
    .await
    .unwrap();
    assert_eq!(addresses(&waiter_only), addresses(&waiting));
    let frequency = |params| db.frequency(serde_json::from_value(params).unwrap());
    let frequencies = frequency(json!({"subject":target,"mode":"interacting","facet":"trace"}))
        .await
        .unwrap();
    assert_eq!(frequencies["matched"], traces["displayed"]);
    assert_eq!(frequencies["rows"].as_array().unwrap().len(), 2);
    assert_eq!(frequencies["rows"][0]["records"], "7");
    assert_eq!(frequencies["rows"][1]["records"], "5");
    let by_role = frequency(
        json!({"subject":target,"role":"canvas.contested","mode":"expand",
        "facet":"trace"}),
    )
    .await
    .unwrap();
    assert_eq!(by_role["matched"], waiter_only["displayed"]);
    assert_eq!(by_role["rows"][0]["value"], waiter["trace_id"]);
    let direct = frequency(json!({"subject":target,"mode":"virtual","facet":"value",
        "attr":"canvas.held","val":format!("r:{target}")}))
    .await
    .unwrap();
    assert_eq!(direct["matched"], "4");
    assert_eq!(direct["rows"][0]["records"], "4");
    let scoped = canvas(
        json!({"subject":target,"mode":"interacting","group":"trace",
        "scope_trace":waiter["trace_id"],"bins":1}),
    )
    .await
    .unwrap();
    assert_eq!(scoped["displayed"], "5");
    assert_eq!(scoped["overview"]["bins"][0]["highlighted"], "3");
    let highlighted = canvas(json!({"highlight":target,"group":"trace","summary":true}))
        .await
        .unwrap();
    assert_eq!(highlighted["displayed"], db.total.to_string());
    assert!(
        highlighted["lanes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["label"] == "No trace")
    );
    let later = canvas(json!({"group":"trace","lane_offset":3}))
        .await
        .unwrap();
    assert_eq!(later["lane_count"], highlighted["lane_count"]);
    assert!(addresses(&later).is_disjoint(&addresses(&highlighted)));
    let regrouped = canvas(json!({"group":"trace","focus":b1})).await.unwrap();
    assert_eq!(addresses(&regrouped), addresses(&later));
    assert_eq!(regrouped["outside"], false);
    let first = canvas(json!({"group":"trace","focus":b1,"lane_offset":0}))
        .await
        .unwrap();
    assert_eq!(first["outside"], true);
    assert_eq!(
        addresses(&later).len() + addresses(&highlighted).len(),
        db.total as usize
    );
    let marked = canvas(json!({"highlight":target,"focus":b1}))
        .await
        .unwrap();
    let wait_row = marked["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["address"] == b1.to_string())
        .unwrap();
    assert_eq!(
        wait_row["marked_fields"],
        json!([
            "args.0",
            "context.canvas.contested",
            "context.canvas.observed"
        ])
    );
    let coalesced = canvas(json!({"group":"role","by":"canvas.contested","focus":b1}))
        .await
        .unwrap();
    assert_eq!(coalesced["placements"], coalesced["visible"]);
    assert_eq!(
        coalesced["lanes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["target"] == target)
            .unwrap()["records"],
        "1"
    );
    let repeated = canvas(json!({"group":"role","by":"canvas.previous","focus":b2}))
        .await
        .unwrap();
    assert_eq!(repeated["placements"], repeated["visible"]);
    assert_eq!(repeated["lane_count"], 3);
    assert!(
        repeated["lanes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["label"] == "Missing")
    );
    let dangling = query(json!({"mode":"virtual","target":missing.to_string()}))
        .await
        .unwrap();
    assert_eq!(dangling["resolved"], false);
    assert_eq!(dangling["displayed"], "1");
    assert_eq!(dangling["rows"][0]["uses"], 2);
    assert!(addresses(&dangling).is_disjoint(&addresses(&members)));
}

#[tokio::test]
async fn untraced_object_counts_are_distinct_before_paging() {
    // The entire recording shares a timestamp, including the page boundary.
    let (_dir, db, object) = recording(0, || {
        let object = resource
            .publish(GUID, json!({"display.name":"2.parquet"}))
            .unwrap();
        held.context(&object).unwrap().in_scope(|| {
            for _ in 0..791 {
                info!("metadata");
            }
            for n in [364_u64, 364, 364, 364, 200, 150, 136, 81] {
                info!("returned {} bytes", bytes = n);
            }
        });
        info!("cached 2.parquet");
        object.to_string()
    })
    .await;
    let query = |q| db.canvas_records(serde_json::from_value(q).unwrap());
    let mut seed = json!({"target":object,"mode":"uses","role":"canvas.held"});
    let first = query(seed.clone()).await.unwrap();
    assert_eq!(first["matched"], "799");
    assert_eq!(first["more"], true);
    let last = first["rows"].as_array().unwrap().last().unwrap();
    let mut next = seed.clone();
    next["after_time"] = json!(last["time_ns"].as_str().unwrap().parse::<i64>().unwrap());
    next["after_address"] = last["address"].clone();
    let second = query(next).await.unwrap();
    assert_eq!(second["matched"], "799");
    assert!(addresses(&first).is_disjoint(&addresses(&second)));
    let members = query(json!({"mode":"virtual","target":object}))
        .await
        .unwrap();
    assert_eq!(members["matched"], "800");
    let expanded = query(json!({"mode":"interacting","target":object}))
        .await
        .unwrap();
    assert_eq!(expanded["displayed"], "799");
    seed["attr"] = json!("canvas.bytes");
    assert_eq!(query(seed.clone()).await.unwrap()["matched"], "8");
    seed["val"] = json!("i:81");
    assert_eq!(query(seed.clone()).await.unwrap()["matched"], "1");
    seed["val"] = json!("s:81");
    assert_eq!(query(seed).await.unwrap()["matched"], "0");

    let window = |params| db.canvas_window(serde_json::from_value(params).unwrap());
    let start = window(json!({})).await.unwrap();
    assert_eq!(start["rows"].as_array().unwrap().len(), PAGE);
    let capture = db
        .record_stack(
            serde_json::from_value(json!({
                "address":start["rows"][0]["address"]
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert!(capture["span_id"].is_null());
    let page = window(json!({"focus":start["next"]})).await.unwrap();
    assert_eq!(page["rows"][PAGE / 2]["address"], start["next"]);
    assert_eq!(page["previous_ns"], page["rows"][0]["time_ns"]);
    let fit = window(json!({"focus":start["next"],"bins":32}))
        .await
        .unwrap();
    let bins = fit["overview"]["bins"].as_array().unwrap();
    assert_eq!(bins.len(), 1);
    assert_eq!(bins[0]["n"], start["visible"]);
    assert_eq!(bins[0]["selected"], 1);
    assert!(fit["rows"].as_array().unwrap().is_empty());
    let by_role = window(json!({"group":"role","by":"canvas.held","summary":true}))
        .await
        .unwrap();
    assert!(by_role["summary"]["numeric"].is_null());
    assert_eq!(by_role["lane_count"], 2);
    assert_eq!(by_role["visible"], db.total.to_string());
    let lane = by_role["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["target"] == object)
        .unwrap();
    assert_eq!(lane["visible"], "799");
    assert!(lane["label"].as_str().unwrap().starts_with("2.parquet"));
    let searched = window(json!({"group":"role","by":"canvas.held","lane_search":"2.parquet"}))
        .await
        .unwrap();
    assert_eq!(searched["visible"], "799");
    assert_eq!(searched["displayed"], db.total.to_string());
    let top = &by_role["summary"]["entities"][0];
    assert_eq!(top["records"], "799");
    assert_eq!(top["definitions"], "1");
    let single = window(json!({"group":"role","by":"canvas.held","summary":true,
        "summary_lane":lane["lane"],"pin":lane["lane"],"measure":"canvas.bytes"}))
    .await
    .unwrap();
    assert_eq!(single["lanes"][0]["pinned"], true);
    assert_eq!(single["summary"]["statements"][0]["records"], "791");
    assert_eq!(single["summary"]["statements"][1]["records"], "8");
    assert_eq!(single["summary"]["entities"][0]["definitions"], "0");
    assert_eq!(
        single["summary"]["numeric"],
        json!({
            "name":"canvas.bytes","records":"8","occurrences":"8","total":"2023",
            "minimum":"81","maximum":"364"
        })
    );
    let missing = window(json!({"group":"role","by":"canvas.held","summary":true,
        "summary_lane":"missing","measure":"canvas.bytes"}))
    .await
    .unwrap();
    assert_eq!(missing["summary"]["numeric"]["occurrences"], "0");
    assert!(missing["summary"]["numeric"]["total"].is_null());
    let filtered = window(
        json!({"group":"role","by":"canvas.held","summary":true,"highlight":object,
        "statement":single["summary"]["statements"][1]["statement"]}),
    )
    .await
    .unwrap();
    assert_eq!(filtered["visible"], "8");
    assert_eq!(filtered["summary"]["entities"][0]["records"], "8");
    let no_trace = window(json!({"group":"trace","mode":"interacting","subject":object}))
        .await
        .unwrap();
    assert_eq!(no_trace["lanes"][0]["label"], "No trace");
    assert_eq!(no_trace["displayed"], "799");
}

#[tokio::test]
async fn multiple_values_place_one_record_in_two_lanes_with_lane_local_deltas() {
    let (_dir, db, (first, both)) = recording(1000, || {
        let first = address(context!("{} bytes", bytes = 7_u64));
        info!("{} bytes", bytes = 9_u64);
        let both = address(context!("from {} to {}", bytes = 7_u64, bytes = 9_u64));
        (first, both)
    })
    .await;
    let canvas = |params| db.canvas_window(serde_json::from_value(params).unwrap());
    let data = canvas(json!({"group":"role","by":"canvas.bytes","summary":true,"focus":both}))
        .await
        .unwrap();
    let rows = data["rows"].as_array().unwrap();
    let r = rows
        .iter()
        .find(|r| r["address"] == both.to_string())
        .unwrap();
    assert_eq!(data["placements"], (db.total + 1).to_string());
    assert_eq!(data["visible"], db.total.to_string());
    let positions = r["positions"].as_array().unwrap();
    assert_eq!(positions.len(), 2);
    let seven = positions.iter().find(|p| p["lane"] == "i:7").unwrap();
    assert_eq!(
        seven["previous_ns"],
        rows.iter()
            .find(|r| r["address"] == first.to_string())
            .unwrap()["time_ns"]
    );
    assert_ne!(positions[0]["previous_ns"], positions[1]["previous_ns"]);
    let ranked = data["summary"]["statements"].as_array().unwrap();
    assert_eq!(
        ranked
            .iter()
            .map(|r| r["records"].as_str().unwrap().parse::<i64>().unwrap())
            .sum::<i64>(),
        db.total
    );
    let t = r["time_ns"].as_str().unwrap().parse::<u64>().unwrap();
    let slice = canvas(json!({"group":"role","by":"canvas.bytes","summary":true,
        "from_ns":t,"to_ns":t+1}))
    .await
    .unwrap();
    assert_eq!(slice["visible"], "1");
    assert_eq!(slice["placements"], "2");
    assert_eq!(slice["summary"]["statements"][0]["records"], "1");

    let relative = canvas(
        json!({"group":"role","by":"canvas.bytes","relative":true,"summary":true,
        "focus":both,"focus_ns":2000,"from_ns":1,"to_ns":2001,"measure":"canvas.bytes"}),
    )
    .await
    .unwrap();
    assert_eq!(relative["visible"], "1");
    assert_eq!(relative["placements"], "2");
    assert_eq!(relative["summary"]["statements"][0]["records"], "1");
    assert_eq!(relative["summary"]["numeric"]["records"], "1");
    assert_eq!(relative["summary"]["numeric"]["occurrences"], "2");
    assert_eq!(relative["summary"]["numeric"]["total"], "16");
    let copies = relative["rows"].as_array().unwrap();
    assert_eq!(copies.len(), 2);
    for (copy, time) in copies.iter().zip(["1000", "2000"]) {
        assert_eq!(copy["address"], both.to_string());
        assert_eq!(copy["clock_ns"], time);
        assert_eq!(copy["time_ns"], t.to_string());
        assert_eq!(copy["message"], "from 7 to 9");
        assert_eq!(copy["positions"].as_array().unwrap().len(), 1);
        assert_eq!(copy["fields"], r["fields"]);
    }
}

#[tokio::test]
async fn grouped_results_feed_later_selections_by_record_address() {
    // Scenario: one record contributes two slots and the same role twice.
    // Guarantees: HAVING counts records, sums count slots, and a later query
    // sees only the surviving addresses, independent of the lane camera.
    let (_dir, db, (first, second)) = recording(1000, || {
        let a = resource
            .publish(GUID, json!({"display.name":"same"}))
            .unwrap();
        let b = resource
            .publish(GUID, json!({"display.name":"same"}))
            .unwrap();
        let first = address(context!(
            "{} {} {} {}",
            held = &a,
            held = &a,
            bytes = 7_u64,
            bytes = 9_u64
        ));
        let second = address(context!("{} {}", held = &a, bytes = 11_u64));
        info!("{} {}", held = &b, bytes = 50_u64);
        (first, second)
    })
    .await;
    let stage = json!({"attr":"canvas.bytes","group":"role","by":"canvas.held","min_records":2});
    let mut table = stage.clone();
    table["metric"] = json!("canvas.bytes");
    table["lane_offset"] = json!(99);
    let groups = db
        .groups(serde_json::from_value(table).unwrap())
        .await
        .unwrap();
    assert_eq!(groups["rows"].as_array().unwrap().len(), 1);
    assert_eq!(groups["rows"][0]["records"], "2");
    assert_eq!(groups["rows"][0]["samples"], "3");
    assert_eq!(groups["rows"][0]["total"], "27");
    let inputs = json!([stage,{"group":"source","min_records":2}]).to_string();
    let result = db
        .canvas_window(serde_json::from_value(json!({"inputs":inputs})).unwrap())
        .await
        .unwrap();
    assert_eq!(addresses(&result), BTreeSet::from([first, second]));
    let activity = db
        .canvas_window(
            serde_json::from_value(json!({
                "inputs":inputs,"group":"statement","activity":true,"bins":1
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(activity["overview"]["bins"].as_array().unwrap().len(), 2);
    let empty = db
        .groups(
            serde_json::from_value(json!({
                "inputs":json!([{"attr":"no.such.field"}]).to_string()
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty["rows"], json!([]));
}

#[tokio::test]
async fn relationship_examples_require_a_shared_record_in_the_selection() {
    // Scenario: equally named resources occur together and separately.
    // Guarantees: changing focus preserves the filter and repeated mentions
    // give one example and one count for each role.
    let (_dir, db, (a, b, event)) = recording(1000, || {
        let publish = || resource.publish(GUID, json!({"display.name":"L"})).unwrap();
        let a = publish();
        let b = publish();
        let event = address(context!(
            "{} {} {} {}",
            held = &a,
            contested = &b,
            contested = &b,
            bytes = 1_u64
        ));
        info!("{} {}", held = &a, contested = &b);
        info!("{} {}", contested = &b, bytes = 2_u64);
        (a, b, event)
    })
    .await;
    let data = db
        .relationships(
            serde_json::from_value(json!({
                "center":a.to_string(),"attr":"canvas.bytes"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(data["rows"].as_array().unwrap().len(), 1);
    let row = &data["rows"][0];
    assert_eq!(row["target"], b.to_string());
    assert_eq!(row["address"], event.to_string());
    assert_eq!(row["records"], "1");
    assert_eq!(row["role"], "canvas.contested");
}

#[tokio::test]
async fn wide_end_keeps_measures_queryable_and_renders_the_linked_failure() {
    use sprintr_prototype::{instruments, reason, span_end};
    instruments! {
        /// Change in outstanding requests
        outstanding: up_down_counter<i64> = "canvas.outstanding", unit = "{request}";
        /// Current temperature
        temperature: gauge<f64> = "canvas.temperature", unit = "Cel";
    }
    let (_dir, db, ()) = recording(1_000, || {
        let scan = span!("scan"; bytes = 42u64);
        let failure = reason!("read failed at {}", bytes = 17u64);
        let readings = [outstanding.read(-1), temperature.read(0.25)];
        span_end!(scan, result = Err::<(), _>(failure); ..readings).unwrap_err();
    })
    .await;
    let window = |params| db.canvas_window(serde_json::from_value(params).unwrap());
    let page = window(json!({"attr":"canvas.outstanding","val":"i:-1"}))
        .await
        .unwrap();
    let [end] = page["rows"].as_array().unwrap().as_slice() else {
        panic!("expected one end")
    };
    assert_eq!(end["message"], "read failed at 17");
    assert_eq!(end["span_name"], "scan");
    let fields = end["fields"].as_array().unwrap();
    let value = fields
        .iter()
        .find(|f| f["name"] == "canvas.temperature")
        .unwrap();
    assert_eq!(value["declaration"]["kind"], "metric");
    assert_eq!(value["declaration"]["unit"], "Cel");
    let summary = window(json!({"attr":"canvas.temperature","val":"f:0.25","summary":true,"measure":"canvas.temperature"}))
        .await
        .unwrap();
    assert_eq!(summary["summary"]["numeric"]["total"], "0.25");
}

#[tokio::test]
async fn numeric_summary_keeps_integer_precision_and_excludes_unbound_slots() {
    let (_dir, db, ()) = recording(1_000, || {
        let max = i64::MAX as u64;
        info!("returned {} bytes", bytes = max);
        info!("returned {} bytes", bytes = max);
        info!("unrelated {max:x}");
    })
    .await;
    let window = |params| db.canvas_window(serde_json::from_value(params).unwrap());
    let data = window(json!({"summary":true,"measure":"canvas.bytes","bins":1}))
        .await
        .unwrap();
    assert_eq!(data["summary"]["numeric"]["total"], "18446744073709551614");
    assert_eq!(data["summary"]["numeric"]["occurrences"], "2");
    let unbound = window(json!({"summary":true,"measure":"args.0"}))
        .await
        .unwrap();
    assert_eq!(unbound["summary"]["numeric"]["records"], "0");
}

fn comparison_input(
    name: &str,
    guid: NonZeroU128,
    start: i64,
    count: u64,
) -> (tempfile::TempDir, crate::recording::Input, GlobalRecordRef) {
    let dir = tempfile::tempdir().unwrap();
    create_tables(dir.path()).unwrap();
    let budget = (1usize << 20).try_into().unwrap();
    let sink = parquet_sink(
        dir.path(),
        guid,
        name.into(),
        64u16.try_into().unwrap(),
        budget,
    )
    .unwrap();
    let mut logger = Logger::new(
        Clock {
            sink,
            now: start,
            step: 1000,
        },
        budget,
    );
    logger.start().unwrap();
    let record = logger
        .with_default(|| span!("request").in_scope(|| context!("{} bytes", bytes = count)))
        .origin()
        .unwrap();
    logger.flush().unwrap();
    drop(logger);
    // Emulate two exporters that allocated identical physical partitions and IDs.
    for table in ["logs", "log_attrs", "resource_attrs", "scope_attrs"] {
        let table = dir.path().join(table);
        let part = std::fs::read_dir(&table).unwrap().next().unwrap().unwrap();
        std::fs::rename(part.path(), table.join("_part_id=same")).unwrap();
    }
    let module = json!({"modules":[{"path":name,"debug_id":"aa",
        "segments":[{"loaded":4096,"linked":256,"size":64}]}]});
    std::fs::write(
        dir.path().join(format!("modules-{guid:032x}.json")),
        module.to_string(),
    )
    .unwrap();
    let input = format!("{name}={}", dir.path().display()).parse().unwrap();
    (dir, input, GlobalRecordRef { guid, record })
}

#[tokio::test]
async fn named_sources_separate_physical_ids_and_keep_unfiltered_lane_origins() {
    let cold_start = 1_700_000_000_000_000_001i64;
    let append_start = cold_start + 4_000_000_000;
    let (_first, cold, a) = comparison_input("cold", GUID, cold_start, 7);
    let (_second, append, b) =
        comparison_input("append", 18u128.try_into().unwrap(), append_start, 9);
    let mut db = Recording::open_inputs(vec![cold, append], None, 32 << 20)
        .await
        .unwrap();
    db.load_symbols(&[]).await.unwrap();
    let canvas = |params| db.canvas_window(serde_json::from_value(params).unwrap());
    let shared = canvas(json!({"group":"source","attr":"canvas.bytes"}))
        .await
        .unwrap();
    assert_eq!(shared["sources"], json!(["cold", "append"]));
    assert_eq!(shared["visible"], "2");
    let highlighted = canvas(json!({"group":"source","relative":true,
        "highlight_attr":"canvas.bytes"}))
    .await
    .unwrap();
    assert_eq!(highlighted["visible"], db.total.to_string());
    let marked: Vec<_> = highlighted["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["uses"] == 1)
        .collect();
    assert_eq!(marked.len(), 2);
    assert!(
        marked
            .iter()
            .all(|r| r["marked_fields"] == json!(["args.0"]))
    );
    let relative = canvas(
        json!({"group":"source","relative":true,"attr":"canvas.bytes",
        "from_ns":2000,"to_ns":2001,"focus":b}),
    )
    .await
    .unwrap();
    assert_eq!(relative["outside"], false);
    assert_eq!(relative["visible"], "2");
    assert_eq!(relative["origin_ns"], "0");
    let rows = relative["rows"].as_array().unwrap();
    assert_eq!(rows[0]["stmt"], rows[1]["stmt"]);
    for (i, (name, start, record, message)) in [
        ("cold", cold_start, a, "7 bytes"),
        ("append", append_start, b, "9 bytes"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(relative["lanes"][i]["origin_ns"], start.to_string());
        assert_eq!(shared["rows"][i]["clock_ns"], (start + 2000).to_string());
        let row = &rows[i];
        assert_eq!(row["source_name"], name);
        assert_eq!(row["address"], record.to_string());
        assert_eq!(row["message"], message);
        assert_eq!(row["time_ns"], (start + 2000).to_string());
        assert_eq!(row["clock_ns"], "2000");
        assert_eq!(row["positions"][0]["lane"], name);
        let frame = json!(db.symbols.describe(row["guid"].as_str().unwrap(), 4097));
        assert!(frame["full"].as_str().unwrap().contains(name));
        let stmt = format!(
            "{}:{}",
            row["guid"].as_str().unwrap(),
            row["stmt"].as_str().unwrap()
        );
        let sparse = canvas(json!({"group":"source","relative":true,"statement":stmt}))
            .await
            .unwrap();
        assert_eq!(sparse["lanes"][1 - i]["visible"], "0");
        assert_eq!(sparse["rows"][0]["clock_ns"], "2000");
        let published = GlobalEntityAddress {
            origin: record,
            key: format!("log.statement:{}", row["stmt"].as_str().unwrap()),
        };
        let members = db
            .canvas_records(
                serde_json::from_value(json!({
                    "target":published.to_string(),"mode":"virtual"
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(addresses(&members), BTreeSet::from([record]));
    }
    let traces = canvas(json!({"group":"trace","relative":true,"attr":"canvas.bytes"}))
        .await
        .unwrap();
    assert_eq!(traces["lane_count"], 2);
    assert!(
        traces["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["clock_ns"] == "1000")
    );
    let fit = canvas(json!({"group":"source","relative":true,"attr":"canvas.bytes","bins":2}))
        .await
        .unwrap();
    assert_eq!(fit["overview"]["from_ns"], "0");
    assert_eq!(fit["overview"]["bins"][0]["n"], "2");
    let scoped = canvas(json!({"group":"source","scope_source":"append","attr":"canvas.bytes"}))
        .await
        .unwrap();
    assert_eq!(scoped["origin_ns"], append_start.to_string());
    assert_eq!(addresses(&scoped), BTreeSet::from([b]));
}

#[tokio::test]
async fn disjoint_parts_of_one_execution_must_agree_on_its_module_map() {
    let (_first, a, _) = comparison_input("before", GUID, 1000, 1);
    let (_second, b, _) = comparison_input("after", GUID, 10000, 2);
    let mut db = Recording::open_inputs(vec![a, b], None, 32 << 20)
        .await
        .unwrap();
    let err = db.load_symbols(&[]).await.unwrap_err();
    assert!(err.to_string().contains("conflicting module maps"), "{err}");
}

#[tokio::test]
async fn source_labels_cannot_disambiguate_duplicate_addresses() {
    let (_dir, original, _) = comparison_input("cold", GUID, 1_700_000_000_000_000_001, 7);
    let duplicate = crate::recording::Input {
        name: "copy".into(),
        ..original.clone()
    };
    let error = Recording::open_inputs(vec![original, duplicate], None, 32 << 20)
        .await
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("duplicate logical record address"),
        "{error}"
    );
}

#[tokio::test]
async fn reading_window_preserves_format_and_preceding_time_outside_the_bin() {
    let (_dir, db, record) = recording(23_000, || {
        let n = 31_u64;
        let event = address(context!(
            "{{batch}} {n:04x} returned {} bytes",
            bytes = 81_u64
        ));
        info!("next event");
        event
    })
    .await;
    let window = |params| db.canvas_window(serde_json::from_value(params).unwrap());
    let all = window(json!({})).await.unwrap();
    let time = all["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["address"] == record.to_string())
        .unwrap()["time_ns"]
        .as_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let slice = window(json!({"from_ns":time,"to_ns":time+23_000}))
        .await
        .unwrap();
    assert_eq!(slice["visible"], "1");
    assert_eq!(slice["previous_ns"], (time - 23_000).to_string());
    let row = &slice["rows"][0];
    assert_eq!(row["message"], "{batch} 001f returned 81 bytes");
    assert_eq!(row["runs"][0]["text"], "{batch} ");
    assert_eq!(row["runs"][1]["value"], "31");
    assert_eq!(row["runs"][1]["text"], "001f");
    assert_eq!(row["runs"][3]["slot"], 1);
    assert_eq!(row["source_file"], file!());
    let empty = window(json!({"focus":record,"from_ns":time+1,"to_ns":time+23_000}))
        .await
        .unwrap();
    assert_eq!(empty["visible"], "0");
    assert_eq!(empty["outside"], true);
    let fit = window(json!({"bins":2,"from_ns":time,"to_ns":time+46_000}))
        .await
        .unwrap();
    let bins = fit["overview"]["bins"].as_array().unwrap();
    assert_eq!(bins.len(), 2);
    assert!(bins.iter().all(|b| b["n"] == "1"));
    assert!(window(json!({"bins":0})).await.is_err());
}
