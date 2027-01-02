// SPDX-License-Identifier: Apache-2.0

//! Browse, query or export Sprintr OTAP recordings.

mod entity_graph;
mod pivots;
mod queries;
mod recording;
mod span_query;
mod sql;
mod symbols;
mod trace_map;

use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse},
    routing::get,
};
use clap::Parser;
use queries::{Details, Selection};
use recording::{Input, Recording};
use serde_json::Value;
use std::{io, net::Ipv4Addr, path::PathBuf, sync::Arc};
use tokio::{net::TcpListener, sync::Semaphore};

#[derive(Parser)]
struct Options {
    /// OTAP recording directory (SQL also discovers recordings below a directory).
    #[arg(required_unless_present_any = ["input", "suite"], conflicts_with_all = ["input", "suite"])]
    parquet: Option<PathBuf>,
    /// Named recording directory; repeat to compare recordings.
    #[arg(long, value_name = "NAME=DIRECTORY")]
    input: Vec<Input>,
    /// DataFusion query pool in MiB (512 for SQL, 128 otherwise; not an RSS limit).
    #[arg(long)]
    memory_mib: Option<usize>,
    /// Existing directory for temporary Parquet indexes and query spill.
    #[arg(long)]
    scratch: Option<PathBuf>,
    /// Trusted local executable or debug object (repeat per image); must match a recorded build ID.
    #[arg(long, value_name = "FILE", conflicts_with = "export_spans")]
    symbols: Vec<PathBuf>,
    /// Loopback port; zero picks an available port.
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Write reconstructed spans to a new Parquet file instead of serving HTTP.
    #[arg(long, value_name = "NEW_FILE")]
    export_spans: Option<PathBuf>,
    /// Discover Watertown manifests recursively. Repeat for distinct jobs in one run.
    #[arg(long, value_name = "JOB=DIRECTORY", requires = "export_facts",
          conflicts_with_all = ["input", "export_spans", "symbols", "port"])]
    suite: Vec<Input>,
    /// Validate the suite, export a private Parquet dataset and exit without serving.
    #[arg(long, value_name = "NEW_DIRECTORY", requires = "suite")]
    export_facts: Option<PathBuf>,
    /// Source revision of the recorded program, not the reader.
    #[arg(long, requires = "suite")]
    revision: Option<String>,
    /// CI run attempt for all supplied jobs.
    #[arg(long, requires = "suite")]
    attempt: Option<std::num::NonZeroU32>,
    /// Require the same executions as an earlier inventory of these inputs.
    #[arg(long, requires = "suite", value_name = "INVENTORY.jsonl")]
    expect: Option<PathBuf>,
    /// Query a snapshot of Sprintr OTAP Parquet without starting HTTP.
    #[arg(long, group = "sql", requires = "parquet", allow_hyphen_values = true,
        conflicts_with_all = ["input", "suite", "export_spans", "symbols", "port"])]
    query: Option<String>,
    /// Read semicolon-terminated SQL from stdin.
    #[arg(long, group = "sql", requires = "parquet",
        conflicts_with_all = ["input", "suite", "export_spans", "symbols", "port"])]
    shell: bool,
    /// Stream SQL results as JSON Lines.
    #[arg(long, requires = "sql")]
    json: bool,
}

#[derive(Clone)]
struct App {
    recording: Arc<Recording>,
    requests: Arc<Semaphore>,
}

type Reply = Result<Json<Value>, (StatusCode, String)>;
async fn run(app: App, request: impl Future<Output = io::Result<Value>>) -> Reply {
    let _permit = tokio::time::timeout(std::time::Duration::from_secs(5), app.requests.acquire())
        .await
        .map_err(|_| {
            (
                StatusCode::TOO_MANY_REQUESTS,
                "Query in progress; retry shortly".into(),
            )
        })?
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Reader is shutting down".into(),
            )
        })?;
    request.await.map(Json).map_err(|e| {
        (
            match e.kind() {
                io::ErrorKind::InvalidInput => StatusCode::BAD_REQUEST,
                io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            },
            e.to_string(),
        )
    })
}

async fn timeline(State(app): State<App>, Query(q): Query<Selection>) -> Reply {
    run(app.clone(), app.recording.timeline(q)).await
}
async fn frequency(State(app): State<App>, Query(q): Query<Selection>) -> Reply {
    run(app.clone(), app.recording.frequency(q)).await
}
async fn detail(State(app): State<App>, Query(q): Query<Details>) -> Reply {
    run(app.clone(), app.recording.detail(q)).await
}

async fn canvas_records(
    State(app): State<App>,
    Query(q): Query<queries::canvas::CanvasQuery>,
) -> Reply {
    run(app.clone(), app.recording.canvas_records(q)).await
}
async fn canvas_occurrences(
    State(app): State<App>,
    Query(q): Query<queries::canvas::Occurrences>,
) -> Reply {
    run(app.clone(), app.recording.canvas_occurrences(q)).await
}
async fn canvas_window(State(app): State<App>, Query(q): Query<Selection>) -> Reply {
    run(app.clone(), app.recording.canvas_window(q)).await
}
async fn canvas_scope(State(app): State<App>, Query(q): Query<Selection>) -> Reply {
    run(app.clone(), app.recording.canvas_scope(q)).await
}

async fn vocabulary(State(app): State<App>, Query(q): Query<Selection>) -> Reply {
    run(app.clone(), app.recording.vocabulary(q)).await
}
async fn groups(State(app): State<App>, Query(q): Query<Selection>) -> Reply {
    run(app.clone(), app.recording.groups(q)).await
}
async fn relationships(State(app): State<App>, Query(q): Query<Selection>) -> Reply {
    run(app.clone(), app.recording.relationships(q)).await
}

async fn spans(State(app): State<App>, Query(q): Query<Selection>) -> Reply {
    run(app.clone(), app.recording.spans(q)).await
}

async fn waterfall(State(app): State<App>, Query(q): Query<Selection>) -> Reply {
    run(app.clone(), app.recording.waterfall(q)).await
}

async fn trace_map(State(app): State<App>, Query(q): Query<Selection>) -> Reply {
    run(app.clone(), app.recording.trace_map(q)).await
}

async fn entity_graph(State(app): State<App>, Query(q): Query<entity_graph::GraphQuery>) -> Reply {
    run(app.clone(), app.recording.entity_graph(q)).await
}

async fn record_stack(State(app): State<App>, Query(q): Query<entity_graph::StackQuery>) -> Reply {
    run(app.clone(), app.recording.record_stack(q)).await
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run_reader(Options::parse()).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sprintr-serve: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run_reader(o: Options) -> io::Result<()> {
    let budget = o
        .memory_mib
        .unwrap_or(if o.query.is_some() || o.shell {
            512
        } else {
            128
        })
        .checked_mul(1 << 20)
        .filter(|n| *n > 0)
        .ok_or_else(|| io::Error::other("invalid memory budget"))?;
    if o.query.is_some() || o.shell {
        return match sql::run(
            o.parquet
                .as_deref()
                .ok_or_else(|| io::Error::other("SQL requires a directory"))?,
            o.scratch.as_deref(),
            budget,
            o.query,
            o.json,
        )
        .await
        {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => result,
        };
    }
    if let Some(out) = o.export_facts {
        return recording::suite::export(
            o.suite,
            &out,
            o.revision,
            o.attempt,
            o.expect.as_deref(),
            o.scratch.as_deref(),
            budget,
        )
        .await;
    }
    let mut db = match o.parquet {
        Some(root) => Recording::open(&root, o.scratch.as_deref(), budget).await?,
        None => Recording::open_inputs(o.input, o.scratch.as_deref(), budget).await?,
    };
    if let Some(path) = o.export_spans {
        db.export_spans(&path).await?;
        println!("Derived spans: {}", path.display());
        return Ok(());
    }
    db.load_symbols(&o.symbols).await?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, o.port)).await?;
    let address = listener.local_addr()?;
    println!("Recording browser: http://{address}/");
    let app = App {
        recording: Arc::new(db),
        requests: Arc::new(Semaphore::new(2)),
    };
    let router = Router::new()
        .route("/", get(|| async { Html(include_str!("index.html")) }))
        .route(
            "/explorer.js",
            get(|| async {
                (
                    [("content-type", "text/javascript")],
                    include_str!("explorer.js"),
                )
            }),
        )
        .route(
            "/browser.js",
            get(|| async {
                (
                    [("content-type", "text/javascript")],
                    include_str!("browser.js"),
                )
                    .into_response()
            }),
        )
        .route(
            "/log-canvas.js",
            get(|| async {
                (
                    [("content-type", "text/javascript")],
                    include_str!("log-canvas.js"),
                )
            }),
        )
        .route(
            "/style.css",
            get(|| async {
                (
                    [("content-type", "text/css")],
                    concat!(
                        include_str!("../../../sprintr-cli/browser/style.css"),
                        "\n",
                        include_str!("trace-map.css"),
                        "\n",
                        include_str!("log-canvas.css"),
                        "\n",
                        include_str!("explorer.css")
                    ),
                )
                    .into_response()
            }),
        )
        .route("/api/timeline", get(timeline))
        .route("/api/canvas/records", get(canvas_records))
        .route("/api/canvas/occurrences", get(canvas_occurrences))
        .route("/api/canvas/window", get(canvas_window))
        .route("/api/canvas/scope", get(canvas_scope))
        .route("/api/vocabulary", get(vocabulary))
        .route("/api/groups", get(groups))
        .route("/api/relationships", get(relationships))
        .route("/api/frequency", get(frequency))
        .route("/api/spans", get(spans))
        .route("/api/waterfall", get(waterfall))
        .route("/api/trace-map", get(trace_map))
        .route("/api/entity-graph", get(entity_graph))
        .route("/api/record-stack", get(record_stack))
        .route(
            "/telescope.js",
            get(|| async {
                (
                    [("content-type", "text/javascript")],
                    include_str!("telescope.js"),
                )
            }),
        )
        .route(
            "/waterfall-regions.js",
            get(|| async {
                (
                    [("content-type", "text/javascript")],
                    include_str!("waterfall-regions.js"),
                )
                    .into_response()
            }),
        )
        .route(
            "/entity-graph.js",
            get(|| async {
                (
                    [("content-type", "text/javascript")],
                    include_str!("entity-graph.js"),
                )
                    .into_response()
            }),
        )
        .route(
            "/trace-map.js",
            get(|| async {
                (
                    [("content-type", "text/javascript")],
                    include_str!("trace-map.js"),
                )
                    .into_response()
            }),
        )
        .route("/api/record", get(detail))
        .with_state(app)
        .layer(middleware::from_fn(
            move |request: Request, next: Next| async move {
                let host = request
                    .headers()
                    .get(header::HOST)
                    .and_then(|v| v.to_str().ok());
                if !host.is_some_and(|h| {
                    h == address.to_string() || h == format!("localhost:{}", address.port())
                }) {
                    return StatusCode::FORBIDDEN.into_response();
                }
                next.run(request).await
            },
        ));
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            if let Err(e) = tokio::signal::ctrl_c().await {
                eprintln!("signal handler failed: {e}");
            }
        })
        .await
}
