//! Reading layers: from the disk cache, or from object storage with as few requests as the reads
//! allow. Who asks for bytes somebody else is fetching waits for those.

use crate::disk::Disk;
use crate::layer::{Index, Layer};
use crate::{Error, Result};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use parking_lot::Mutex;
use pg_storage::Objects;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use tokio::sync::watch;

/// A layer up to this size is read whole: its pages come with its index.
pub(crate) const WHOLE: u64 = 512 << 10;
/// Bytes nobody asked for, between two that were, cost less than a request.
const GAP: u64 = 64 << 10;
const LONGEST: u64 = 4 << 20;
const AT_ONCE: usize = 32;

type Key = (u128, u64);
type Flights = Arc<Mutex<HashMap<Key, watch::Receiver<Option<Bytes>>>>>;

pub(crate) struct Fetcher {
    pub objects: Objects,
    pub disk: Option<Arc<Disk>>,
    flights: Flights,
}

/// Bytes being fetched. Others find it until it's dropped: hold it until the bytes are in a cache.
struct Flight {
    key: Key,
    tx: watch::Sender<Option<Bytes>>,
    flights: Flights,
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.flights.lock().remove(&self.key);
    }
}

pub(crate) struct Got {
    pub data: Bytes,
    /// It was on this node already.
    pub hit: bool,
    _flight: Option<Flight>,
}

enum Turn {
    Mine(Flight),
    Theirs(watch::Receiver<Option<Bytes>>),
}

impl Fetcher {
    pub fn new(objects: Objects, disk: Option<Arc<Disk>>) -> Self {
        Self { objects, disk, flights: Flights::default() }
    }

    fn turn(&self, key: Key) -> Turn {
        let mut flights = self.flights.lock();
        if let Some(rx) = flights.get(&key) {
            return Turn::Theirs(rx.clone());
        }
        let (tx, rx) = watch::channel(None);
        flights.insert(key, rx);
        Turn::Mine(Flight { key, tx, flights: self.flights.clone() })
    }

    /// Ranges of a layer's object, each whole. `keep`: they are worth the disk cache's room. Without
    /// it (a merge) nobody waits for them either: they come in long requests.
    pub async fn ranges(&self, layer: &Arc<Layer>, want: &[Range<u64>], keep: bool) -> Result<Vec<Got>> {
        let held = |r: &Range<u64>| {
            let (start, bytes) = layer.held.get()?;
            let from = r.start.checked_sub(*start)? as usize;
            bytes.get(from..from + (r.end - r.start) as usize).map(|b| bytes.slice_ref(b))
        };
        let mut got: Vec<Option<Got>> = want.iter().map(|r| held(r).map(|data| Got { data, hit: true, _flight: None })).collect();
        if !keep {
            let missing: Vec<usize> = (0..want.len()).filter(|i| got[*i].is_none()).collect();
            let ranges = missing.iter().map(|i| want[*i].clone()).collect();
            for (i, (data, hit)) in missing.into_iter().zip(self.fetch(layer, ranges, false).await?) {
                got[i] = Some(Got { data, hit, _flight: None });
            }
        }
        // Again when somebody else gave up on what was waited for.
        while got.iter().any(Option::is_none) {
            let (mut mine, mut theirs) = (Vec::new(), Vec::new());
            for i in (0..want.len()).filter(|i| got[*i].is_none()) {
                match self.turn((layer.hash, want[i].start)) {
                    Turn::Mine(f) => mine.push((i, f)),
                    Turn::Theirs(rx) => theirs.push((i, rx)),
                }
            }
            let ranges: Vec<_> = mine.iter().map(|(i, _)| want[*i].clone()).collect();
            for ((i, flight), (data, hit)) in mine.into_iter().zip(self.fetch(layer, ranges, keep).await?) {
                flight.tx.send_replace(Some(data.clone()));
                got[i] = Some(Got { data, hit, _flight: Some(flight) });
            }
            for (i, mut rx) in theirs {
                let data = rx.wait_for(Option::is_some).await.ok().and_then(|d| d.clone());
                got[i] = data.map(|data| Got { data, hit: true, _flight: None });
            }
        }
        Ok(got.into_iter().flatten().collect())
    }

    async fn fetch(&self, layer: &Arc<Layer>, ranges: Vec<Range<u64>>, keep: bool) -> Result<Vec<(Bytes, bool)>> {
        let hash = layer.hash;
        let mut out: Vec<Option<(Bytes, bool)>> = vec![None; ranges.len()];
        if let (Some(disk), false) = (self.disk.clone(), ranges.is_empty()) {
            let ranges = ranges.clone();
            let found = blocking(move || {
                ranges.iter().map(|r| disk.get(at(hash, r.start), (r.end - r.start) as usize)).collect::<Vec<_>>()
            });
            out = found.await?.into_iter().map(|b| b.map(|b| (Bytes::from(b), true))).collect();
        }
        let mut missing: Vec<usize> = (0..ranges.len()).filter(|i| out[*i].is_none()).collect();
        missing.sort_by_key(|i| ranges[*i].start);
        let mut requests: Vec<(Range<u64>, Vec<usize>)> = Vec::new();
        for i in missing {
            let r = ranges[i].clone();
            match requests.last_mut() {
                Some((whole, of)) if r.start <= whole.end + GAP && r.end.max(whole.end) - whole.start <= LONGEST => {
                    whole.end = whole.end.max(r.end);
                    of.push(i);
                }
                _ => requests.push((r, vec![i])),
            }
        }
        let answers: Vec<_> = futures::stream::iter(requests)
            .map(|(whole, of)| async move { Ok::<_, Error>((self.get(layer, whole.clone()).await?, whole.start, of)) })
            .buffer_unordered(AT_ONCE)
            .try_collect()
            .await?;
        let mut new = Vec::new();
        for (bytes, start, of) in answers {
            for i in of {
                let r = (ranges[i].start - start) as usize..(ranges[i].end - start) as usize;
                let data = bytes.slice(r);
                new.push((at(hash, ranges[i].start), data.clone()));
                out[i] = Some((data, false));
            }
        }
        if keep {
            self.store(new);
        }
        Ok(out.into_iter().flatten().collect())
    }

    async fn get(&self, layer: &Layer, range: Range<u64>) -> Result<Bytes> {
        let len = range.end - range.start;
        let got = self.objects.get_range(&layer.meta.key, range).await?;
        got.filter(|b| b.len() as u64 == len).ok_or_else(|| Error::Corrupt(format!("{} is missing or short", layer.meta.key)))
    }

    /// Put values in the disk cache, in the background.
    pub fn store(&self, values: Vec<(u128, Bytes)>) {
        if let (Some(disk), false) = (self.disk.clone(), values.is_empty()) {
            tokio::task::spawn_blocking(move || values.iter().for_each(|(k, v)| disk.put(*k, v)));
        }
    }

    /// The layer's index, read once. `inner`: with it the b-trees' inner pages, for the reads that follow.
    pub async fn index<'a>(&self, layer: &'a Arc<Layer>, inner: bool) -> Result<&'a Index> {
        let load = || async {
            let meta = &layer.meta;
            if let Some((0, held)) = layer.held.get() {
                return Index::decode(held.get(meta.index as usize..).unwrap_or_default(), meta);
            }
            let from = match inner {
                _ if meta.size <= WHOLE => 0,
                true => meta.inner,
                false => meta.index,
            };
            let key = at(layer.hash, meta.index);
            if let Some(disk) = self.disk.clone() {
                let len = (meta.size - meta.index) as usize;
                if let Some(b) = blocking(move || disk.get(key, len)).await? {
                    return Index::decode(&b, meta);
                }
            }
            let bytes = self.get(layer, from..meta.size).await?;
            let index_bytes = bytes.slice((meta.index - from) as usize..);
            let index = Index::decode(&index_bytes, meta)?;
            match self.disk.clone() {
                Some(disk) => {
                    let blocks = (0..index.blocks()).map(|b| index.extent(b)).filter(|e| e.start >= from);
                    let values: Vec<_> = blocks.map(|e| (at(layer.hash, e.start), bytes.slice((e.start - from) as usize..(e.end - from) as usize))).collect();
                    // Waited for: whoever waits for the index reads these next.
                    blocking(move || {
                        disk.put(key, &index_bytes);
                        values.iter().for_each(|(k, v)| disk.put(*k, v));
                    })
                    .await?;
                }
                None => _ = layer.held.set((from, bytes)),
            }
            Ok(index)
        };
        layer.index.get_or_try_init(load).await
    }
}

/// The disk cache's key for what is at `offset` of an object.
pub(crate) fn at(hash: u128, offset: u64) -> u128 {
    hash.wrapping_add(u128::from(offset) << 32)
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::Storage(Arc::new(e.into())))
}
