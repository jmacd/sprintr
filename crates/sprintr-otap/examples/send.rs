// SPDX-License-Identifier: Apache-2.0

//! Replay a length-delimited OTAP log file to a loopback DFE, one batch in flight.

use otel_arrow_dfe_pdata::proto::opentelemetry::arrow::v1::{
    BatchArrowRecords, StatusCode, arrow_logs_service_client::ArrowLogsServiceClient,
};
use prost::Message as _;
use std::{
    fs::File,
    io::{self, BufReader, Read},
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};
use tokio::{sync::mpsc, time::timeout};
use tokio_stream::wrappers::ReceiverStream;

fn next(input: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<Option<BatchArrowRecords>> {
    let mut prefix = [0; 10];
    for i in 0..prefix.len() {
        if input.read(&mut prefix[i..i + 1])? == 0 {
            if i == 0 {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated batch length",
            ));
        }
        if prefix[i] & 128 == 0 {
            let len = prost::decode_length_delimiter(&prefix[..=i]).map_err(io::Error::other)?;
            if len == 0 || len > 16 << 20 {
                return Err(io::Error::other(
                    "expected an OTAP batch of 1 byte to 16 MiB",
                ));
            }
            buf.resize(len, 0);
            input.read_exact(buf)?;
            return BatchArrowRecords::decode(buf.as_slice())
                .map(Some)
                .map_err(io::Error::other);
        }
    }
    Err(io::Error::other("invalid OTAP frame length"))
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .ok_or_else(|| io::Error::other("usage: send LOG.otap [PORT]"))?;
    let port = args
        .next()
        .map(|p| p.to_string_lossy().parse::<u16>().map_err(io::Error::other))
        .transpose()?
        .unwrap_or(14327);
    if args.next().is_some() {
        return Err(io::Error::other("usage: send LOG.otap [PORT]"));
    }
    let mut input = BufReader::new(File::open(path)?);
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let wait = Duration::from_secs(30);
    let mut client = timeout(
        wait,
        ArrowLogsServiceClient::connect(format!("http://{addr}")),
    )
    .await?
    .map_err(io::Error::other)?
    .max_encoding_message_size(16 << 20);
    let mut buf = Vec::new();
    let first = next(&mut input, &mut buf)?.ok_or_else(|| io::Error::other("empty OTAP file"))?;
    let (tx, rx) = mpsc::channel(1);
    let mut id = first.batch_id;
    tx.send(first).await.map_err(io::Error::other)?;
    let mut response = timeout(wait, client.arrow_logs(ReceiverStream::new(rx)))
        .await?
        .map_err(io::Error::other)?
        .into_inner();
    let mut count = 0u64;
    loop {
        let ack = timeout(wait, response.message())
            .await?
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("stream ended before batch acknowledgement"))?;
        if ack.batch_id != id || ack.status_code != StatusCode::Ok as i32 {
            return Err(io::Error::other(format!(
                "expected OK for {id}, received {ack:?}"
            )));
        }
        count += 1;
        let Some(batch) = next(&mut input, &mut buf)? else {
            break;
        };
        id = batch.batch_id;
        tx.send(batch).await.map_err(io::Error::other)?;
    }
    drop(tx);
    if timeout(wait, response.message())
        .await?
        .map_err(io::Error::other)?
        .is_some()
    {
        return Err(io::Error::other("unexpected extra acknowledgement"));
    }
    println!("{count} OTAP batch(es) accepted by receiver at {addr}");
    Ok(())
}
