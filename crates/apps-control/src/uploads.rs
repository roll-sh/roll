//! What a request uploads (a tree, an image, files for an instance), counted while it arrives.
//!
//! An upload is in this node's memory until it's stored. So all of them together have a bound, and one project's less, that they
//! are counted against byte by byte as they come, for as long as the bytes are there. One that finds no room is asked to come
//! again, and nothing of it is kept.

use crate::{Apps, Error, Result};
use axum::body::{Body, HttpBody as _};
use budget::{Budget, Hold, Share, Who};
use bytes::{Bytes, BytesMut};
use http_body_util::BodyExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// So long an upload waits for room.
const WAITS: Duration = Duration::from_secs(20);
/// When one that found no room may come again, in seconds.
const AGAIN: u64 = 5;
/// It has arrived so long after it began, and a second later for each [`SLOWLY`] of it: a slow line takes its time, one that only
/// drips doesn't keep its place.
const ARRIVES: Duration = Duration::from_secs(60);
const SLOWLY: usize = 32 << 10;
/// And it never stops for so long.
const QUIET: Duration = Duration::from_secs(20);
/// Whoever holds no more than this may fill the node: about one upload.
const ONE: usize = 128 << 20;

pub(crate) fn budget(room: Share) -> Arc<Budget> {
    Budget::of_parts(room, ONE)
}

/// An upload's bytes, and their place for as long as anybody has them.
struct Held(Bytes, #[allow(dead_code)] Hold);

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// The body of an upload that nothing was read of yet. Whoever is refused first may still be sending: they get their answer.
pub(crate) struct Sent(Body);

impl Sent {
    pub(crate) fn new(body: Body) -> Self {
        Sent(body)
    }
}

impl Drop for Sent {
    fn drop(&mut self) {
        roll_cluster::read_off(std::mem::take(&mut self.0));
    }
}

fn busy() -> Error {
    Error::Full(AGAIN, "too much is being uploaded at once: try again in a moment".into())
}

impl Apps {
    /// The bytes of `body`, `most` at most, that somebody uploads to `service`. They count for its project, and with whoever owns
    /// that, until the last copy of them is dropped. Whoever calls this has asked before whether they may.
    pub(crate) async fn upload(self: &Arc<Self>, service: &str, mut sent: Sent, most: usize) -> Result<Bytes> {
        let sid = service.to_string();
        let project = self.db(move |s| s.service(&sid)).await?.project;
        let owner = self.project_owner(&project).await;
        let body = &mut sent.0;
        let too_large = || Error::TooLarge(format!("an upload here is at most {} MiB", most >> 20));
        // What it says it has. (It may say nothing.)
        let says = body.size_hint().lower() as usize;
        if says > most {
            return Err(too_large());
        }
        // Room for all of that at once: uploads that each had some of theirs would wait for one another.
        let who = Who::new(owner.as_deref().unwrap_or(&project), &project);
        let mut place = self.uploads.wait(&who, says, Instant::now() + WAITS).await.map_err(|_| busy())?;
        let mut read = BytesMut::with_capacity(says);
        let mut began = Instant::now();
        loop {
            let slowest = began + ARRIVES + Duration::from_secs((read.len() / SLOWLY) as u64);
            let frame = tokio::time::timeout_at(slowest.min(Instant::now() + QUIET), body.frame()).await.map_err(|_| Error::BadRequest("the upload took too long to arrive".into()))?;
            let Some(frame) = frame else { break };
            let Ok(data) = frame.map_err(|_| Error::BadRequest("the upload didn't arrive whole".into()))?.into_data() else { continue };
            let all = read.len() + data.len();
            if all > most {
                return Err(too_large());
            }
            // One that didn't say has more as it needs it.
            if all > place.size() {
                let room = all.next_power_of_two().max(64 << 10).min(most);
                let waits = Instant::now();
                place.join(place.wait_more(room - place.size(), waits + WAITS).await.map_err(|_| busy())?);
                // (That isn't the line's fault.)
                began += waits.elapsed();
                read.reserve(room - read.len());
            }
            read.extend_from_slice(&data);
        }
        Ok(Bytes::from_owner(Held(read.freeze(), place)))
    }
}
