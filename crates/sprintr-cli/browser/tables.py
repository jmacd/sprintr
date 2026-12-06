# SPDX-License-Identifier: Apache-2.0
"""Write the browser's small-recording index from validated sprintr graph rows."""
import csv
import io
import json
from pathlib import Path
import subprocess
import sys

import pyarrow as pa
import pyarrow.parquet as pq

site = Path(sys.argv[1])
records, memberships, schemas, properties = {}, [], {}, []
for line in sys.stdin:
    row = json.loads(line)
    addr = row["address"]
    if addr in records:
        raise ValueError(f"duplicate record address: {addr}")
    for name, schema in row.pop("schemas").items():
        ty = schema["type"]
        record = {"guid": row["guid"], "name": name, "kind": schema["kind"],
                  "description": schema["desc"], "value_type": ty if isinstance(ty,str) else f"entity({ty['entity']})",
                  "identity_keys": ", ".join(schema.get("id_keys", []))}
        if schemas.setdefault((row["guid"], name), record) != record:
            raise ValueError(f"conflicting schema in {row['guid']}: {name}")
    keys = {}
    for m in row.pop("memberships"):
        def entity_id(key):
            return json.dumps([m["scope"], key], separators=(",", ":"), ensure_ascii=False)
        entity = entity_id(m["key"])
        if m["defined"] or "span.start" in m["roles"]:
            keys[m["key"]] = entity
        memberships.append(dict(m, address=addr, entity=entity, roles=", ".join(m["roles"]),
                                enclosing_entity=entity_id(m["enclosing_key"]) if m["enclosing_key"] else None))
    for key, name, value, initial in row.pop("properties"):
        properties.append({"address": addr, "entity": keys[key], "name": name, "value": value,
                           "initial": initial})
    records[addr] = row

if not records:
    raise ValueError("no records to publish")
if len(sys.argv) > 2:
    fields = ("address", "guid", "thread", "seq", "statement")
    text = subprocess.check_output([sys.argv[3], "--pond", sys.argv[2], "cat", "/graph/records",
                                    "--format=csv", "--sql", f"SELECT {', '.join(fields)} FROM source"], text=True)
    seen = set()
    for row in csv.DictReader(io.StringIO(text)):
        addr = row["address"]
        if addr in seen or addr not in records or any(records[addr][k] != row[k] for k in fields):
            raise ValueError(f"pond and flat recordings disagree at {addr}")
        seen.add(addr)
    if seen != records.keys():
        raise ValueError("pond and flat recordings have different record sets")

definitions = {(m["address"], m["entity"]) for m in memberships if m["defined"]}
for m in memberships:
    for origin in m["definition_origins"]:
        if origin in records and (origin, m["entity"]) not in definitions:
            raise ValueError(f"{origin} does not define {m['key']} referenced by {m['address']}")

def strings(names):
    return [(n, pa.string()) for n in names.split()]

def write(name, data, fields):
    pq.write_table(pa.Table.from_pylist(data, schema=pa.schema(fields)), site / f"{name}.parquet")

write("records", sorted(records.values(), key=lambda r: (r["ts_ns"],r["address"])),
      strings("address guid thread seq source statement template message encoding_trace_id encoding_span_id") +
      [("ts_ns",pa.uint64()),("stack_frames",pa.list_(pa.string()))])
write("memberships", memberships, strings("address entity key scope roles enclosing_key enclosing_entity") +
      [("defined",pa.bool_()), ("direct",pa.bool_()), ("definition_origins",pa.list_(pa.string()))])
write("schemas", list(schemas.values()), strings("guid name kind value_type description identity_keys"))
write("properties", properties, strings("address entity name value") + [("initial", pa.bool_())])
