//! Record-level decoding (any compression) and encoding, for the paths that need individual
//! records: timestamp lookups, the HTTP API, producing to a compacted topic and compaction. The
//! Kafka produce/fetch path never decodes records.
//!
//! A batch has limits ([`kafka_protocol::compression::MAX_UNPACKED`], [`kafka_protocol::records::MAX_ENTRIES`]).
//! Batches are taken one after the other, and a batch's records too ([`each`]), never collected, and few
//! are unpacked at a time ([`apart`]).

use anyhow::Context as _;
use bytes::{Bytes, BytesMut};
use kafka_protocol::compression::TooLarge;
use kafka_protocol::protocol::StrBytes;
use kafka_protocol::records::{Compression, Record, RecordBatchDecoder, RecordBatchEncoder, RecordEncodeOptions, TimestampType};
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;
use stream_log::AbortedTxn;
use stream_log::batch::{self, BatchOptions, Header, NewRecord};
use tokio::sync::Semaphore;

/// How many requests unpack batches at once on a node, and for how long one waits for that.
static UNPACKING: Semaphore = Semaphore::const_new(2);
const WAITS: Duration = Duration::from_secs(30);

/// A stream's own place: one of its requests at a time stands in line for the node's. So nobody waits
/// behind more than one request of each other stream.
#[derive(Clone)]
pub struct Place(Arc<Semaphore>);

impl Default for Place {
    fn default() -> Self {
        Place(Arc::new(Semaphore::new(1)))
    }
}

#[derive(Clone, Debug)]
pub struct Decoded {
    pub offset: i64,
    pub timestamp: i64,
    pub key: Option<Bytes>,
    pub value: Option<Bytes>,
    pub headers: Vec<(String, Option<Bytes>)>,
}

/// The batches of `buf` that hold data: no control batches and, when `aborted` is given, none of
/// aborted transactions.
pub fn data_batches(buf: &Bytes, aborted: Option<&[AbortedTxn]>) -> impl Iterator<Item = (Header, Bytes)> {
    batch::headers(buf).filter(move |(_, h)| {
        let gone = |a: &AbortedTxn| a.producer_id == h.producer_id && h.base_offset >= a.first_offset && h.base_offset < a.last_offset;
        !h.is_control() && !(h.is_transactional() && aborted.is_some_and(|ab| ab.iter().any(gone)))
    })
    .map(|(at, h)| (h, buf.slice(at..at + h.size)))
}

/// Show `f` the records of one batch, in order, until it breaks.
pub fn each(one: &Bytes, mut f: impl FnMut(Record) -> ControlFlow<()>) -> anyhow::Result<()> {
    RecordBatchDecoder::decode_each(&mut one.clone(), &mut f)
}

/// Whether a batch couldn't be decoded for its size alone.
pub fn is_too_large(e: &anyhow::Error) -> bool {
    e.is::<TooLarge>()
}

/// Run `f`, which decodes batches of the stream that `own` is of. If some are `packed` that takes a while:
/// it's done on a thread of its own, and for few requests at a time. (One that's given up goes on, and
/// keeps its places until then.)
pub async fn apart<T: Send + 'static>(own: &Place, packed: bool, f: impl FnOnce() -> T + Send + 'static) -> anyhow::Result<T> {
    if !packed {
        return Ok(f());
    }
    let places = async { anyhow::Ok((own.0.clone().acquire_owned().await?, UNPACKING.acquire().await?)) };
    let places = tokio::time::timeout(WAITS, places).await.context("too many batches are being unpacked; retry")??;
    let run = move || {
        let _places = places;
        f()
    };
    Ok(tokio::task::spawn_blocking(run).await?)
}

pub fn timestamp(h: &Header, r: &Record) -> i64 {
    if r.timestamp_type == TimestampType::LogAppend { h.max_timestamp } else { r.timestamp }
}

pub fn decoded(h: &Header, r: Record) -> Decoded {
    Decoded {
        offset: r.offset,
        timestamp: timestamp(h, &r),
        key: r.key,
        value: r.value,
        headers: r.headers.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
    }
}

/// Every data record in `buf` ([`data_batches`]), all at once: for tests, whose batches are their own.
#[doc(hidden)]
pub fn decode(buf: &Bytes, aborted: Option<&[AbortedTxn]>) -> anyhow::Result<Vec<Decoded>> {
    let mut out = Vec::new();
    for (h, one) in data_batches(buf, aborted) {
        each(&one, |r| {
            out.push(decoded(&h, r));
            ControlFlow::Continue(())
        })?;
    }
    Ok(out)
}

pub fn compression(name: &str) -> Option<Compression> {
    match name {
        "none" | "uncompressed" => Some(Compression::None),
        "gzip" => Some(Compression::Gzip),
        "snappy" => Some(Compression::Snappy),
        "lz4" => Some(Compression::Lz4),
        "zstd" => Some(Compression::Zstd),
        _ => None,
    }
}

/// Build one batch from new records, compressed with `codec`.
pub fn encode(records: &[NewRecord], codec: Compression, now_ms: i64) -> anyhow::Result<Bytes> {
    if codec == Compression::None {
        return Ok(batch::build(records, BatchOptions::default(), now_ms));
    }
    let recs: Vec<Record> = records
        .iter()
        .enumerate()
        .map(|(i, r)| Record {
            transactional: false,
            control: false,
            delete_horizon: false,
            partition_leader_epoch: 0,
            producer_id: -1,
            producer_epoch: -1,
            timestamp_type: TimestampType::Creation,
            offset: i as i64,
            // Constant offset-sequence keeps everything in one batch; base sequence stays -1.
            sequence: i as i32 - 1,
            timestamp: r.timestamp.unwrap_or(now_ms),
            key: r.key.clone(),
            value: r.value.clone(),
            headers: r.headers.iter().map(|(k, v)| (StrBytes::from_string(k.clone()), v.clone())).collect(),
        })
        .collect();
    let mut buf = BytesMut::new();
    RecordBatchEncoder::encode(&mut buf, &recs, &RecordEncodeOptions { version: 2, compression: codec })?;
    Ok(buf.freeze())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_codecs() {
        let recs: Vec<NewRecord> = (0..50)
            .map(|i| NewRecord {
                key: Some(Bytes::from(format!("k{i}"))),
                value: Some(Bytes::from("x".repeat(100))),
                headers: vec![("h".into(), Some(Bytes::from_static(b"1")))],
                timestamp: Some(1000 + i),
            })
            .collect();
        for codec in [Compression::None, Compression::Gzip, Compression::Snappy, Compression::Lz4, Compression::Zstd] {
            let b = encode(&recs, codec, 0).unwrap();
            let h = batch::validate(&b).unwrap();
            assert_eq!(h.compression(), codec as i16, "{codec:?}");
            let out = decode(&b, None).unwrap();
            assert_eq!(out.len(), 50);
            assert_eq!(out[7].key.as_deref(), Some(&b"k7"[..]));
            assert_eq!(out[7].timestamp, 1007);
            assert_eq!(out[7].headers[0].0, "h");
            if codec != Compression::None {
                assert!(b.len() < 50 * 100, "{codec:?} should compress");
            }
        }
    }

    /// Whoever has many requests in line holds up nobody for longer than one of them.
    #[tokio::test]
    async fn a_stream_has_one_place_in_line() {
        let (many, other) = (Place::default(), Place::default());
        let slow = || std::thread::sleep(Duration::from_millis(200));
        let all: Vec<_> = (0..10).map(|_| (many.clone(), slow)).map(|(p, f)| tokio::spawn(async move { apart(&p, true, f).await })).collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let began = std::time::Instant::now();
        apart(&other, true, || ()).await.unwrap();
        assert!(began.elapsed() < Duration::from_millis(150) && !all[1].is_finished(), "{:?}", began.elapsed());
        for a in all {
            a.await.unwrap().unwrap();
        }
    }

    /// What a batch unpacks to has a limit, however it's packed, and so has the number of its records and headers.
    #[test]
    fn a_batch_unpacks_to_a_limit() {
        let count = |b: &Bytes| {
            let mut n = 0;
            each(b, |_| {
                n += 1;
                ControlFlow::Continue(())
            })
            .map(|()| n)
        };
        let of = |bytes: usize| [NewRecord { key: Some(Bytes::from_static(b"k")), value: Some(Bytes::from(vec![0; bytes])), ..Default::default() }];
        for codec in [Compression::Gzip, Compression::Snappy, Compression::Lz4, Compression::Zstd] {
            assert_eq!(count(&encode(&of(63 << 20), codec, 0).unwrap()).unwrap(), 1, "{codec:?}");
            let large = encode(&of(65 << 20), codec, 0).unwrap();
            assert!(is_too_large(&count(&large).unwrap_err()), "{codec:?}");
        }
        let empty = |n: usize| vec![NewRecord::default(); n];
        for codec in [Compression::None, Compression::Zstd] {
            assert_eq!(count(&encode(&empty(500_000), codec, 0).unwrap()).unwrap(), 500_000);
            assert!(is_too_large(&count(&encode(&empty(500_001), codec, 0).unwrap()).unwrap_err()));
            let headers = |n: usize| [NewRecord { headers: (0..n).map(|i| (i.to_string(), None)).collect(), ..Default::default() }];
            assert_eq!(count(&encode(&headers(499_999), codec, 0).unwrap()).unwrap(), 1);
            assert!(is_too_large(&count(&encode(&headers(500_000), codec, 0).unwrap()).unwrap_err()));
        }
        // It ends where `f` does.
        let (mut seen, many) = (0, encode(&empty(1000), Compression::Lz4, 0).unwrap());
        each(&many, |r| {
            seen = r.offset;
            if r.offset == 3 { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        })
        .unwrap();
        assert_eq!(seen, 3);
    }

    #[test]
    fn skips_control_and_aborted() {
        let mut data = BytesMut::new();
        let rec = |v: &str| NewRecord { value: Some(Bytes::copy_from_slice(v.as_bytes())), ..Default::default() };
        let mut t = batch::build(&[rec("txn")], BatchOptions { producer_id: 9, producer_epoch: 0, base_sequence: 0, attributes: batch::TRANSACTIONAL }, 0).to_vec();
        batch::assign_offset(&mut t, 0, 0);
        data.extend_from_slice(&t);
        let mut m = batch::control_batch(9, 0, false, 0, 0).to_vec();
        batch::assign_offset(&mut m, 1, 0);
        data.extend_from_slice(&m);
        let mut p = batch::build(&[rec("plain")], BatchOptions::default(), 0).to_vec();
        batch::assign_offset(&mut p, 2, 0);
        data.extend_from_slice(&p);
        let data = data.freeze();
        assert_eq!(decode(&data, None).unwrap().len(), 2);
        let aborted = [AbortedTxn { producer_id: 9, first_offset: 0, last_offset: 1 }];
        let out = decode(&data, Some(&aborted)).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].value.as_deref(), Some(&b"plain"[..]));
    }
}
