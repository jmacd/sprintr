#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
work="$root/target/browser-vendor"
mkdir -p "$work"
cp "$root/tools/watertown/crates/sitegen/vendor/download.sh" "$work/download.sh"
bash "$work/download.sh"
cp "$root/tools/watertown/crates/sitegen/assets/duckdb-shared.js" "$work/dist/"
# duckdb-wasm 1.29.0 loads the Parquet reader as a signed extension.
path=v1.1.1/wasm_eh/parquet.duckdb_extension.wasm
mkdir -p "$work/dist/extensions/$(dirname "$path")"
curl --fail --silent --show-error --location --compressed \
    "https://extensions.duckdb.org/$path" --output "$work/dist/extensions/$path"
