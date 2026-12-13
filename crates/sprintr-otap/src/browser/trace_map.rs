// SPDX-License-Identifier: Apache-2.0

use super::recording::Recording;
use serde_json::{Value, json};
use std::io;

const EXACT: usize = 1024;
const COLS: usize = 128;
const BANDS: usize = 48;

// Relative times (ns from trace start), inclusive; row interval is half-open.
#[derive(Default)]
pub(super) struct Viewport {
    pub(super) x0: Option<i64>,
    pub(super) x1: Option<i64>,
    pub(super) y0: Option<i64>,
    pub(super) y1: Option<i64>,
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

pub(super) fn trace_id(id: &str) -> io::Result<&str> {
    if hex_id(id, 32) {
        Ok(id)
    } else {
        Err(invalid("expected a trace ID"))
    }
}
pub(super) fn hex_id(id: &str, n: usize) -> bool {
    id.len() == n
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[derive(Clone, Copy)]
pub(super) struct Window {
    lo: i64,
    hi: i64,
    first: i64,
    end: i64,
}

impl Window {
    pub(super) fn json(self) -> Value {
        json!({"lo":self.lo.to_string(),"hi":self.hi.to_string(),"first":self.first.to_string(),"end":self.end.to_string()})
    }
    pub(super) fn extent(self) -> Value {
        json!({"lo":self.lo.to_string(),"hi":self.hi.to_string(),"spans":self.end.to_string()})
    }
    pub(super) fn predicate(self) -> String {
        format!(
            "p.x1>={} AND p.x0<={} AND p.lane>={} AND p.lane<{}",
            self.lo, self.hi, self.first, self.end
        )
    }
}

impl Viewport {
    pub(super) fn resolve(&self, world: Window) -> io::Result<Option<Window>> {
        match (self.x0, self.x1, self.y0, self.y1) {
            (None, None, None, None) => Ok(None),
            (Some(x), Some(z), Some(y), Some(h))
                if x >= 0
                    && x <= z
                    && z <= world.hi - world.lo
                    && y >= 0
                    && y < h
                    && h <= world.end =>
            {
                Ok(Some(Window {
                    lo: world.lo + x,
                    hi: world.lo + z,
                    first: y,
                    end: h,
                }))
            }
            _ => Err(invalid("invalid time/row window for this trace")),
        }
    }
}

impl Recording {
    pub(super) async fn chart_roles(&self, trace: &str) -> io::Result<Vec<Value>> {
        self.rows(
            "SELECT DISTINCT role FROM chart_labels WHERE trace_id=$1 ORDER BY role",
            vec![trace.into()],
        )
        .await
    }

    pub(super) async fn map_extent(&self, trace: &str) -> io::Result<Window> {
        let rows=self.rows("SELECT min(first_seen) AS lo,max(last_seen) AS hi,count(*) AS n FROM chart_positions WHERE trace_id=$1",vec![trace.into()]).await?;
        let row = &rows[0];
        let n = row["n"]
            .as_i64()
            .ok_or_else(|| io::Error::other("missing trace size"))?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::NotFound, "trace not present"));
        }
        Ok(Window {
            lo: row["lo"]
                .as_i64()
                .ok_or_else(|| io::Error::other("missing trace start"))?,
            hi: row["hi"]
                .as_i64()
                .ok_or_else(|| io::Error::other("missing trace end"))?,
            first: 0,
            end: n,
        })
    }

    pub(super) async fn trace_map(&self, q: super::queries::Selection) -> io::Result<Value> {
        let trace = trace_id(q.chart.as_deref().unwrap_or(""))?;
        let world = self.map_extent(trace).await?;
        let initial = q.viewport().resolve(world)?;
        let window = if q.canvas {
            world
        } else {
            initial.unwrap_or(world)
        };
        let mark = if let Some(addr) = &q.mark {
            let addr = addr
                .parse::<sprintr_prototype::GlobalRecordRef>()
                .map_err(|_| invalid("invalid selected record"))?;
            Some(self.rows("SELECT span_id,cast(ts AS VARCHAR) AS time_ns FROM records WHERE trace_id=$1 AND address=$2",
                vec![trace.into(),addr.to_string().into()]).await?.pop().ok_or_else(||invalid("selected record is not in this trace"))?)
        } else {
            None
        };
        let id = mark
            .as_ref()
            .and_then(|m| m["span_id"].as_str())
            .or(q.pick.as_deref());
        let picked = if let Some(id) = id {
            if !hex_id(id, 16) || q.pick.as_deref().is_some_and(|p| p != id) {
                return Err(invalid("invalid or mismatched selected span"));
            }
            Some(self.rows("SELECT p.span_id,cast(p.x0 AS VARCHAR) AS lo,cast(p.x1 AS VARCHAR) AS hi,cast(p.lane AS VARCHAR) AS lane,
                p.timed,c.name,c.start_record,c.end_record FROM chart_positions p JOIN chart_spans c USING(trace_id,span_id)
                WHERE p.trace_id=$1 AND p.span_id=$2",vec![trace.into(),id.into()]).await?.pop().ok_or_else(||invalid("selected span is not in this trace"))?)
        } else {
            None
        };
        let pred = window.predicate();
        let mut rows = self.map_bars(trace, &q, window, EXACT + 1).await?;
        let geometry = if q.regional {
            let more = rows.len() > EXACT;
            rows.truncate(EXACT);
            json!({"bars":rows,"more":more})
        } else if rows.len() <= EXACT {
            json!({"bars":rows})
        } else {
            // Bucket interval *ends*, not every pixel crossed by every interval.
            // The prefix sum reconstructs occupied cells with O(spans + cells) work.
            let width = (window.hi - window.lo).max(1);
            let height = window.end - window.first;
            let bin = |col: &str| {
                format!(
                    "least({},cast(floor(cast(greatest({lo},least({hi},{col}))-{lo} AS DOUBLE)/{width}*{COLS}) AS BIGINT))",
                    COLS - 1,
                    lo = window.lo,
                    hi = window.hi
                )
            };
            let sql=format!("WITH bins AS (SELECT least({},cast(floor(cast(lane-{} AS DOUBLE)/{height}*{BANDS}) AS BIGINT)) AS band,
                {} AS a,{} AS b FROM chart_positions p WHERE trace_id=$1 AND {pred}),
                edges AS (SELECT band,a AS col,count(*) AS delta FROM bins GROUP BY band,a UNION ALL
                          SELECT band,b+1 AS col,-count(*) AS delta FROM bins GROUP BY band,b)
                SELECT band,col,cast(sum(delta) AS BIGINT) AS delta FROM edges GROUP BY band,col",BANDS-1,window.first,bin("x0"),bin("x1"));
            let mut grid = vec![vec![0i64; COLS + 1]; BANDS];
            for edge in self.rows(&sql, vec![trace.into()]).await? {
                let index = |k: &str| {
                    edge[k]
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| io::Error::other("invalid map cell"))
                };
                let (band, col) = (index("band")?, index("col")?);
                let cell = grid
                    .get_mut(band)
                    .and_then(|b| b.get_mut(col))
                    .ok_or_else(|| io::Error::other("map cell outside grid"))?;
                *cell = edge["delta"]
                    .as_i64()
                    .ok_or_else(|| io::Error::other("invalid map count"))?;
            }
            for band in &mut grid {
                let mut active = 0;
                for cell in band.iter_mut() {
                    active += *cell;
                    *cell = active;
                }
                band.truncate(COLS);
            }
            json!({"density":grid})
        };
        let mut map = json!({"world":world.json(),"window":window.json(),"geometry":geometry,"picked":picked,"mark_ns":mark.and_then(|v|v["time_ns"].as_str().map(str::to_owned))});
        if q.canvas {
            map["initial"] = json!(initial.map(Window::json));
            map["label_roles"] = json!(self.chart_roles(trace).await?);
        }
        Ok(map)
    }
}
