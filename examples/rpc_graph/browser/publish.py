# SPDX-License-Identifier: Apache-2.0
"""Publish a small RPC recording with entity membership and record links."""

import argparse
import csv
import hashlib
import io
import json
from pathlib import Path
import shutil
import subprocess
import tempfile

import pyarrow as pa
import pyarrow.parquet as pq

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
SITEGEN = ROOT / "tools/watertown/crates/sitegen"
SPAN_FIELDS = ("span_start", "trace_root", "parent_start", "span_phase", "app_trace_id", "app_span_id")
RECORDS = pa.schema([(k, pa.string()) for k in (
    "address", "guid", "thread", "seq", "peer", "statement", "template", "message"
)] + [(k, pa.string()) for k in SPAN_FIELDS] + [("ts_ns", pa.uint64())])
EDGES = pa.schema([(k, pa.string()) for k in ("source", "path", "role", "target", "resolved_target")])
MEMBERSHIPS = pa.schema([("address", pa.string()), ("entity", pa.string()), ("key", pa.string()),
                         ("scope", pa.string()), ("defined", pa.bool_()), ("roles", pa.string())])


def publish(args, site):
    def graph(view, fields):
        sql = "SELECT " + ", ".join(fields) + " FROM source"
        data = subprocess.check_output([args.pond_bin, "--pond", args.pond, "cat", f"/graph/{view}",
                                        "--format=csv", "--sql", sql], text=True)
        return csv.DictReader(io.StringIO(data))

    display = {}
    for log in args.logs:
        rows = subprocess.check_output([args.rpc_bin, "display", log], text=True)
        for line in io.StringIO(rows):
            row = json.loads(line)
            if row["address"] in display:
                raise ValueError(f"duplicate recording address: {row['address']}")
            display[row["address"]] = row

    records = []
    # Older, unspanned recordings can still use their original pond views.
    span_fields = SPAN_FIELDS if any(row.get("span_start") for row in display.values()) else ()
    for row in graph("records", ("address", "guid", "thread", "seq", "peer", "statement", *span_fields)):
        for key in span_fields:
            row[key] = row[key] or None
        label = display.pop(row["address"], None)
        if label is None or any(label[k] != v for k, v in row.items()):
            raise ValueError(f"pond and flat recording disagree at {row['address']}")
        records.append(label)
    if display or not records:
        raise ValueError("pond and flat recording have different record sets")
    memberships = []
    for r in records:
        for m in r.pop("memberships"):
            memberships.append({
                "address": r["address"], "entity": json.dumps([m["scope"], m["key"]], separators=(",", ":")),
                "key": m["key"], "scope": m["scope"], "defined": m["defined"], "roles": ", ".join(m["roles"]),
            })
    addresses = {r["address"] for r in records}
    edges = list(graph("edges", EDGES.names))
    for e in edges:
        e["resolved_target"] = e["resolved_target"] or None
        if e["source"] not in addresses or (e["resolved_target"] is not None and
                (e["resolved_target"] != e["target"] or e["resolved_target"] not in addresses)):
            raise ValueError(f"inconsistent edge: {e}")

    pq.write_table(pa.Table.from_pylist(sorted(records, key=lambda r: (r["ts_ns"], r["address"])),
                                        schema=RECORDS), site / "records.parquet")
    pq.write_table(pa.Table.from_pylist(edges, schema=EDGES), site / "edges.parquet")
    pq.write_table(pa.Table.from_pylist(memberships, schema=MEMBERSHIPS), site / "memberships.parquet")
    for name in ("index.html", "browser.js", "style.css"):
        shutil.copyfile(HERE / name, site / name)
    shutil.copyfile(SITEGEN / "assets/duckdb-shared.js", site / "duckdb-shared.js")
    (site / "vendor").mkdir()
    for name in ("duckdb-browser.mjs", "duckdb-eh.wasm", "duckdb-browser-eh.worker.js"):
        shutil.copyfile(args.vendor / name, site / "vendor" / name)
    extension = Path("extensions/v1.1.1/wasm_eh/parquet.duckdb_extension.wasm")
    data = (args.vendor / extension).read_bytes()
    if hashlib.sha256(data).hexdigest() != "e24fb2953c6a80e32d17fa3921f90f1f05ccbfa40f382e77702c1e6af9b79479":
        raise ValueError("unexpected Parquet extension for the pinned DuckDB-WASM runtime")
    (site / extension).parent.mkdir(parents=True)
    (site / extension).write_bytes(data)
    print(f"Publishing {len(records)} records and {len(edges)} links to {args.output}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pond", type=Path)
    parser.add_argument("output", type=Path, help="new site directory")
    parser.add_argument("logs", nargs="+", type=Path, help="the matching flat RPC recordings")
    parser.add_argument("--pond-bin", type=Path, default=ROOT / "target/watertown/debug/pond")
    parser.add_argument("--rpc-bin", type=Path, default=ROOT / "target/debug/examples/rpc_links")
    parser.add_argument("--vendor", type=Path, default=ROOT / "target/browser-vendor/dist")
    args = parser.parse_args()
    if args.output.exists():
        parser.error("output must be a new directory")
    if not (args.vendor / "duckdb-eh.wasm").is_file():
        parser.error("DuckDB-WASM assets missing: build the pinned Watertown vendor assets or pass --vendor")
    args.output.parent.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory(dir=args.output.parent) as tmp:
        site = Path(tmp) / "site"
        site.mkdir()
        publish(args, site)
        site.rename(args.output)


if __name__ == "__main__":
    main()
