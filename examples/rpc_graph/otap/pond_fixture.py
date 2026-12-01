# SPDX-License-Identifier: Apache-2.0
"""Import one isolated DFE run into a new Watertown pond and check it against the flat logs."""

import argparse
from collections import Counter
import csv
import io
import json
from pathlib import Path
import subprocess
from uuid import UUID


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("parquet", type=Path)
    p.add_argument("new_workspace", type=Path)
    p.add_argument("logs", nargs=2, type=Path)
    p.add_argument("--pond-bin", default="pond")
    p.add_argument("--rpc-bin", default="target/debug/examples/rpc_links")
    args = p.parse_args()
    root = args.parquet.resolve(strict=True)
    work = args.new_workspace.resolve()
    work.mkdir(parents=True, exist_ok=False)

    def pond(*cmd, output=False):
        return subprocess.run([args.pond_bin, "--pond", work / "pond", "-d", root, *cmd],
                              check=True, text=True, stdout=subprocess.PIPE if output else None).stdout

    def view(name, patterns, query, *, dynamic_inputs=False):
        config = work / (name + ".yaml")
        # JSON is a YAML subset. Use distinct named sources; sql-derived-table
        # expects each pattern to match exactly one FileTable.
        config.write_text(json.dumps({"patterns": patterns, "query": query, "locality": {"type": "global"}}))
        # Watertown registers derived nodes as TableDynamic. Its series-mode
        # resolver includes those; table mode selects physical FileTables only.
        factory = "sql-derived-series" if dynamic_inputs else "sql-derived-table"
        pond("mknod", factory, f"/graph/{name}", "--config-path", config)

    pond("init", "--birthplace", "sprintr-rpc-fixture")
    pond("mkdir", "/raw")
    pond("mkdir", "/graph")
    for table in ("spans", "span_attrs", "span_events", "span_event_attrs", "span_links",
                  "span_link_attrs", "resource_attrs", "scope_attrs"):
        inputs, selects = {}, []
        for i, file in enumerate(sorted((root / table).glob("_part_id=*/*.parquet"))):
            part = str(UUID(file.parent.name.removeprefix("_part_id=")))
            alias = f"shard_{i}"
            dest = f"/raw/{table}_{i}.parquet"
            pond("copy", "host+table:///" + file.relative_to(root).as_posix(), dest)
            inputs[alias] = "table://" + dest
            selects.append(f"SELECT '{part}' AS part, * FROM {alias}")
        if not inputs:
            raise ValueError(f"no partitioned Parquet files for {table} in {root}")
        view(table, inputs, " UNION ALL ".join(selects))

    for name, tables in [("records", ("spans", "span_attrs", "resource_attrs", "scope_attrs")),
                         ("edges", ("spans", "span_attrs", "span_links", "span_link_attrs"))]:
        view(name, {t: f"series:///graph/{t}" for t in tables},
             Path(__file__).with_name(f"{name}.sql").read_text(), dynamic_inputs=True)

    def query(view, fields, where=""):
        text = pond("cat", f"/graph/{view}", "--format=csv", "--sql",
                    f"SELECT {fields} FROM source {where}", output=True)
        return list(csv.DictReader(io.StringIO(text)))

    expected, links = [], []
    for log in args.logs:
        data = subprocess.check_output([args.rpc_bin, "rows", log], text=True)
        for row in map(json.loads, data.splitlines()):
            expected.append((row["address"], row["peer"], row["guid"], str(row["thread"]), str(row["seq"])))
            links.extend((row["address"], path, role, target, target) for role, path, target in row["links"])
    rec = query("records", "address, peer, guid, thread, seq")
    edge = query("edges", "source, path, role, target, resolved_target")
    if len(links) != 4:
        raise ValueError(f"expected four links in the original two-ping exchange, got {len(links)}")
    want, got = Counter(expected), Counter(tuple(r.values()) for r in rec)
    if want != got:
        raise ValueError(f"RPC record/resource/scope join differs from flat recordings: "
                         f"expected but missing {list((want - got).elements())[:1]}; "
                         f"unexpected {list((got - want).elements())[:1]}")
    if Counter(links) != Counter(tuple(r.values()) for r in edge):
        raise ValueError("RPC forward links or native peer IDs differ from flat recordings")
    # Focus on the first receive, not merely any record in the same trace.
    focus = next(src for src, _, role, _, _ in links if role == "rpc.request")
    for key, field, wanted in [
        ("source", "resolved_target", [target for src, _, _, target, _ in links if src == focus]),
        ("target", "source", [src for src, _, _, target, _ in links if target == focus]),
    ]:
        got = query("edges", field, f"WHERE {key} = '{focus}'")
        if len(wanted) != 1 or [r[field] for r in got] != wanted:
            raise ValueError(f"wrong traversal from {focus} via {key}")
    print(f"Verified {len(rec)} records and four native links against both JSON logs. Focus: {focus}")


if __name__ == "__main__":
    main()
