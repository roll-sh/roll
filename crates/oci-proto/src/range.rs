//! `Range` on blob reads (one range only) and `Content-Range` on upload chunks.

/// What a `Range: bytes=…` asks of a blob of `size` bytes: `Ok(None)` the whole blob (no header,
/// or one roll doesn't read: several ranges, another unit), `Ok(Some((first, last)))` inclusive,
/// `Err(Unsatisfiable)` a range outside the blob (416).
pub fn blob_range(header: Option<&str>, size: u64) -> Result<Option<(u64, u64)>, Unsatisfiable> {
    let Some(h) = header else { return Ok(None) };
    let Some(spec) = h.trim().strip_prefix("bytes=") else { return Ok(None) };
    if spec.contains(',') {
        return Ok(None);
    }
    let (a, b) = spec.trim().split_once('-').ok_or(Unsatisfiable)?;
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        // A suffix: the last `b` bytes.
        let n: u64 = b.parse().map_err(|_| Unsatisfiable)?;
        if n == 0 || size == 0 {
            return Err(Unsatisfiable);
        }
        return Ok(Some((size.saturating_sub(n), size - 1)));
    }
    let first: u64 = a.parse().map_err(|_| Unsatisfiable)?;
    if first >= size {
        return Err(Unsatisfiable);
    }
    let last = if b.is_empty() { size - 1 } else { b.parse::<u64>().map_err(|_| Unsatisfiable)?.min(size - 1) };
    if last < first {
        return Err(Unsatisfiable);
    }
    Ok(Some((first, last)))
}

/// A `Range` the blob can't satisfy (`416`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsatisfiable;

/// A chunk's `Content-Range: <start>-<end>` (inclusive; `bytes ` or `bytes=` before it taken too).
pub fn chunk_range(header: &str) -> Option<(u64, u64)> {
    let h = header.trim();
    let h = h.strip_prefix("bytes=").or_else(|| h.strip_prefix("bytes ")).unwrap_or(h);
    let h = h.split('/').next()?;
    let (a, b) = h.split_once('-')?;
    let (a, b): (u64, u64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (b >= a).then_some((a, b))
}

/// An upload's `Range` answer: `0-<offset-1>`, or `0-0` before any byte.
pub fn upload_range(offset: u64) -> String {
    format!("0-{}", offset.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_ranges() {
        assert_eq!(blob_range(None, 10), Ok(None));
        assert_eq!(blob_range(Some("bytes=0-4"), 10), Ok(Some((0, 4))));
        assert_eq!(blob_range(Some("bytes=5-"), 10), Ok(Some((5, 9))));
        assert_eq!(blob_range(Some("bytes=5-100"), 10), Ok(Some((5, 9))));
        assert_eq!(blob_range(Some("bytes=-3"), 10), Ok(Some((7, 9))));
        assert_eq!(blob_range(Some("bytes=10-"), 10), Err(Unsatisfiable));
        assert_eq!(blob_range(Some("bytes=5-4"), 10), Err(Unsatisfiable));
        assert_eq!(blob_range(Some("bytes=x-4"), 10), Err(Unsatisfiable));
        assert_eq!(blob_range(Some("bytes=-0"), 10), Err(Unsatisfiable));
        assert_eq!(blob_range(Some("bytes=0-1,3-4"), 10), Ok(None));
        assert_eq!(blob_range(Some("items=0-1"), 10), Ok(None));
    }

    #[test]
    fn chunk_ranges() {
        assert_eq!(chunk_range("0-99"), Some((0, 99)));
        assert_eq!(chunk_range("bytes=100-199"), Some((100, 199)));
        assert_eq!(chunk_range("bytes 100-199/*"), Some((100, 199)));
        assert_eq!(chunk_range("5-4"), None);
        assert_eq!(chunk_range("x"), None);
        assert_eq!(upload_range(0), "0-0");
        assert_eq!(upload_range(10), "0-9");
    }
}
