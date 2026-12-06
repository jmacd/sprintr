# SPDX-License-Identifier: Apache-2.0
"""Run the loopback RPC fixture and verify cross-process navigation on ClickHouse over SSH."""

import argparse
import json
import selectors
import subprocess
import uuid
from pathlib import Path


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def exchange(binary, directory, symbols):
    directory.mkdir(parents=True, exist_ok=False)
    server, client = (directory / f"{peer}.jsonl" for peer in ("server", "client"))
    options = [arg for pack in symbols for arg in ("--symbols", pack)]
    with subprocess.Popen([binary, "server", server, *options], stdout=subprocess.PIPE, text=True) as proc:
        try:
            with selectors.DefaultSelector() as ready:
                ready.register(proc.stdout, selectors.EVENT_READ)
                require(ready.select(15), "RPC server did not announce readiness")
                addr = proc.stdout.readline().strip()
            require(addr.startswith("127.0.0.1:"), f"unexpected server endpoint: {addr!r}")
            subprocess.run([binary, "client", client, addr, *options], timeout=20, check=True)
            require(proc.wait(timeout=15) == 0, "RPC server failed")
        finally:
            if proc.poll() is None:
                proc.kill()
    return server, client


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="new directory for both raw logs")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--host", help="SSH hostname of the ClickHouse server")
    mode.add_argument("--record-only", action="store_true", help="save the two logs without using a database")
    parser.add_argument("--binary", type=Path, default=Path("target/debug/examples/rpc_links"))
    parser.add_argument("--symbols", type=Path, action="append", default=[], metavar="PACK",
                        help="embed a matching GSYM pack in each peer's recording (repeatable)")
    args = parser.parse_args()
    run_id = str(uuid.uuid4())
    binary = args.binary.resolve(strict=True)
    server, client = exchange(binary, args.directory, args.symbols)
    if args.record_only:
        print(f"Recordings: {server}, {client}")
        return
    remote = ["ssh", "-oBatchMode=yes", "-oConnectTimeout=8", "--", args.host,
              'clickhouse-client --config-file="$HOME/.config/sprintr/clickhouse-client.xml" --multiquery']

    def sql(query):
        return subprocess.run(remote, input=query, text=True, capture_output=False,
                              stdout=subprocess.PIPE, check=True, timeout=60).stdout

    def ingest(log):
        projected = subprocess.check_output([binary, "rows", log], text=True)
        rows = [dict(json.loads(line), run_id=run_id) for line in projected.splitlines()]
        sql("INSERT INTO sprintr_rpc.records FORMAT JSONEachRow\n" +
            "".join(json.dumps(row) + "\n" for row in rows))
        return rows

    def navigation():
        return [json.loads(line) for line in sql(
            f"SELECT * FROM sprintr_rpc.navigation WHERE run_id='{run_id}' FORMAT JSONEachRow"
        ).splitlines()]

    sql(Path(__file__).with_name("schema.sql").read_text())
    server_rows = ingest(server)
    pending = navigation()
    require(len(pending) == 2 and all(not edge["resolved"] for edge in pending),
            "server-first ingestion should expose two unresolved request links")
    client_rows = ingest(client)
    edges = navigation()
    require(len(edges) == 4 and all(edge["resolved"] for edge in edges),
            "all four qualified links should now resolve")
    client_sends = [r["address"] for r in client_rows if r["template"] == "sending ping"]
    client_receives = [r["address"] for r in client_rows if r["links"]]
    server_receives = [r["address"] for r in server_rows if r["links"]]
    require(all(len(s) == 2 for s in (client_sends, server_receives, client_receives)),
            "expected two complete round trips")
    require(client_rows[0]["guid"] != server_rows[0]["guid"], "execution GUIDs must differ")
    expected = {(srv, "rpc.request", send, "server", "client")
                for srv, send in zip(server_receives, client_sends)}
    expected.update((rcv, "rpc.response", srv, "client", "server")
                    for rcv, srv in zip(client_receives, server_receives))
    require({(e["source"], e["role"], e["target"], e["source_peer"], e["target_peer"])
             for e in edges if e["path"] == "#/args/1"} == expected,
            "a link resolved to the wrong occurrence, role, or argument slot")
    # Click a particular record in each direction, without grouping by service or time.
    address = server_receives[0]
    forward = sql(f"SELECT target FROM sprintr_rpc.navigation WHERE run_id='{run_id}' AND source='{address}'").strip()
    backward = sql(f"SELECT source FROM sprintr_rpc.backlinks WHERE run_id='{run_id}' AND target='{address}'").strip()
    require((forward, backward) == (client_sends[0], client_receives[0]), "incorrect traversal")
    print(f"run_id={run_id}\nfocus    {address}\noutgoing {forward}\nincoming {backward}\n"
          f"Verified two RPCs, two initially unresolved targets, four resolved links. Logs: {args.directory}")


if __name__ == "__main__":
    main()
