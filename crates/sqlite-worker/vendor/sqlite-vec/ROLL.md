# What roll changed in sqlite-vec 0.1.9

All of it is for a database without memory to spare, where any allocation may fail: as it was, the worker's process crashed then, and some
pointers that were never set were read and freed. `tests/memory.rs`, `any_allocation_may_find_no_memory`, lets each of them fail. An update of these
files has to keep this, or show that it isn't needed any more.

- Every local `char *` begins as `NULL`, but the one in the `switch` of `vec0_metadata_filter_text`, where nothing would run that. (`fvec_from_value` and others return `SQLITE_NOMEM` without an error text, and their callers used it.)
- `vec_result_error` instead of `sqlite3_result_error` for such a text: without one it's `sqlite3_result_error_nomem`.
- `vec0_get_chunk_position` doesn't reset a statement that couldn't be prepared.
- `vec0Filter_knn_chunks_iter` sets `metadataBlobs` to nothing before its first `goto cleanup`, which closes them.
- `vec0Update_InsertNextAvailableStep` looks whether the chunk's validity has memory before it's read there.
- `vec0BestIndex` returns `SQLITE_NOMEM` if its plan's text has no memory, not `SQLITE_OK`: `vec0Filter` read it.
