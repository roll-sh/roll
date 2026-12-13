//! Only the current default branch pack is downloadable. Check its ancestry
//! again on every range, including a conditional request from the edge.
use crate::{
    Code, Error,
    model::{RepoRow, Visibility},
};
use axum::{
    body::Body,
    http::{Method, StatusCode, header, request::Parts},
    response::Response,
};
impl Code {
    pub(crate) async fn clone_file(&self, repo: &RepoRow, generation: &str, file: &str, parts: Parts) -> crate::Result<Response> {
        let missing = || Error::NotFound("clone snapshot".into());
        let live = self.head(repo)?.ok_or_else(missing)?;
        let (key, _, _, bytes, download) = self
            .indexed_default(repo, &live)
            .await?
            .filter(|(_, id, ..)| id == generation)
            .ok_or_else(missing)?;
        let (size, digest) = match file {
            "pack" => (bytes, download.sha256),
            "idx" => (download.idx_bytes, download.idx_sha256),
            _ => return Err(missing()),
        };
        let etag = format!("\"{digest}\"");
        let mut response = Response::builder()
            .header(header::CACHE_CONTROL, "private, no-store")
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::ETAG, &etag);
        // Only the Worker's isolated cache can reuse a public response. A
        // change to private forces a fresh read even for an authorized caller.
        let get = |name| parts.headers.get(name).and_then(|v| v.to_str().ok());
        if repo.visibility == Visibility::Public {
            response = response.header("x-roll-clone-public", "1");
            if get(header::IF_NONE_MATCH) == Some(&etag) {
                return Ok(response
                    .status(StatusCode::NOT_MODIFIED)
                    .body(Body::empty())
                    .map_err(anyhow::Error::from)?);
            }
        }
        let range = match get(header::IF_RANGE) {
            Some(tag) if tag != etag => None,
            _ => crate::releases::byte_range(get(header::RANGE), size),
        };
        let range = match range {
            Some(Ok(r)) => {
                response = response
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_RANGE, format!("bytes {}-{}/{size}", r.start, r.end - 1));
                r
            }
            Some(Err(())) => {
                return Ok(response
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                    .body(Body::empty())
                    .map_err(anyhow::Error::from)?);
            }
            None => 0..size,
        };
        let len = range.end - range.start;
        let body = if parts.method == Method::HEAD {
            Body::empty()
        } else {
            let key = format!("{key}.{file}");
            let (stream, _) = self
                .objects
                .get_stream(&key, Some(range))
                .await?
                .filter(|(_, total)| *total == size)
                .ok_or_else(missing)?;
            Body::from_stream(stream)
        };
        Ok(response
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, len)
            .body(body)
            .map_err(anyhow::Error::from)?)
    }
}
