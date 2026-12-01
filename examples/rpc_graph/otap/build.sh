#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu
root=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$root"
git submodule update --init -- tools/otel-arrow tools/watertown
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_INCREMENTAL=false
(cd tools/otel-arrow/rust/otap-dataflow &&
    CARGO_TARGET_DIR="$root/target/dfe" cargo build --locked --bin df_engine \
        --no-default-features --features otlp,parquet,crypto-ring)
(cd tools/watertown &&
    CARGO_TARGET_DIR="$root/target/watertown" cargo build --locked --bin pond)
cargo build --locked -p sprintr-prototype --example rpc_links
