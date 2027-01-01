//! Following another cluster's shards in the same object store (cross-cluster replication,
//! docs/search/cross-cluster-replication.md section 8): what a follower may trust of its leader,
//! how it reads the tail, and what garbage collection keeps for it. Every race is built from
//! objects in the order it would produce them; nothing here waits on time.

mod common;

use bytes::Bytes;
use common::*;
use search_store::{
    ClusterState, FOLLOW_HOLD_MS, Follow, FollowState, LeaderShard, SegmentId, SegmentRef, ShardId, ShardManifest, Store, TailProgress, Version, keys, test_objects,
};
use std::time::Duration;

async fn make_segment(store: &Store, len: usize) -> SegmentId {
    let id = SegmentId::random();
    let path = store.segment_path(&id);
    std::fs::write(&path, vec![7u8; len]).unwrap();
    store.upload_segment(&path).await.unwrap()
}

fn seg_ref(id: SegmentId, bytes: usize) -> SegmentRef {
    SegmentRef { id, bytes: bytes as u64, max_doc: 10, del_count: 0, live: None }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

/// A node takes `cluster` as a fleet node does: claims the next epoch, reads the state, reads
/// every shard's newest commit point. Returns the shards' recoveries.
async fn take_over(store: &Store, cluster: &str) -> Vec<search_store::ShardRecovery> {
    store.claim_next(cluster).await.unwrap();
    store.load_cluster(cluster).await.unwrap();
    store.recover_shards(cluster).await.unwrap()
}

/// A follower shard's commit point on leader commit point `m` at `v`.
fn following(m: &ShardManifest, v: Version, leader_shard: &ShardId, held_at: u64) -> ShardManifest {
    ShardManifest {
        segments: m.segments.clone(),
        max_seq_no: m.max_seq_no,
        local_checkpoint: m.local_checkpoint,
        wal: m.wal.clone(),
        follow: Some(Follow { leader: "lead".into(), shard: leader_shard.clone(), history: None, base: v, cursor: vec![None; m.wal.len()], held_at, state: FollowState::Following, reached: Vec::new() }),
        ..ShardManifest::default()
    }
}

/// The follower's look at leader shard 0: its trusted commit point's version and the commit
/// point, or what it found instead.
async fn trusted(f: &Store, uuid: &str) -> Result<(search_store::LeaderView, Version, ShardManifest), LeaderShard> {
    let view = f.look_at_leader("lead", uuid).await.unwrap();
    match view.shard(0) {
        LeaderShard::At(v) => {
            let m = f.leader_manifest(&view, 0, v).await.unwrap().unwrap();
            Ok((view, v, m))
        }
        other => Err(other),
    }
}

fn seqs(batch: &search_store::FollowBatch) -> Vec<i64> {
    batch.files.iter().flat_map(|(_, _, ops)| ops.iter().map(|o| o.seq_no)).collect()
}

/// A deposed owner's WAL object and commit point that land after the new owner's marker are
/// never applied or rebased on; an idle shard's commit point of an older epoch is trusted only
/// when the current tenure's adoption record names it, and the record names what the tenure
/// read at its claim, never what a listing made later would show.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_leaders_history_is_applied() {
    let objects = test_objects("follow-trust");
    let a = open(&objects, &temp_dir("ft-a"), fast_config("na")).await;
    let b = open(&objects, &temp_dir("ft-b"), fast_config("nb")).await;
    let f = open(&objects, &temp_dir("ft-f"), fast_config("nf")).await;
    let s = shard("leadIDX", 0);

    // Tenure 1 on node a: four operations in object storage, and its adoption record.
    assert!(take_over(&a, "lead").await.is_empty());
    a.write_cluster("lead", &ClusterState::new("{\"v\":1}")).await.unwrap();
    let (wa, m1, _) = recover(&a, "lead", &s).await;
    let mut lsn = 0;
    for seq in 0..4 {
        lsn = wa.append(seq, &payload("lead", seq)).unwrap();
    }
    a.wal().durable_remote(lsn).await.unwrap();
    assert!(a.write_adoption("lead").await.unwrap());

    // The follower: tenure 1's commit point, and its open range read as a prefix.
    let (view, v1, m) = trusted(&f, "leadIDX").await.unwrap();
    assert_eq!((view.epoch, v1.epoch, v1.generation), (Some(1), 1, m1.generation));
    let batch = f.read_follow_tail(Some(&view), &s, &m.wal, m.local_checkpoint, &TailProgress::new(m.wal.len()), None, 1 << 20).await.unwrap();
    assert!(f.confirm_leader(&view).await.unwrap());
    assert_eq!(seqs(&batch), [0, 1, 2, 3]);
    assert!(!batch.stale_tenure);
    let cursor = batch.after.clone();

    // Node b claims the cluster (tenure 2). Until it says what it adopted, nothing of tenure 1
    // is trusted: not the state, not the shard, and the old range past the cursor is not read.
    b.claim_next("lead").await.unwrap();
    assert!(!f.confirm_leader(&view).await.unwrap(), "a look that began under tenure 1 no longer stands");
    let view2 = f.look_at_leader("lead", "leadIDX").await.unwrap();
    assert_eq!((view2.epoch, view2.has_adoption(), view2.state_version(), view2.shard(0)), (Some(2), false, None, LeaderShard::Untrusted));
    // The deposed owner still ships an operation: it lands after the new marker.
    let late = wa.append(4, b"deposed").unwrap();
    a.wal().durable_remote(late).await.unwrap();
    let batch = f.read_follow_tail(Some(&view2), &s, &m.wal, m.local_checkpoint, &cursor, Some(&cursor), 1 << 20).await.unwrap();
    assert!(batch.files.is_empty() && batch.stale_tenure, "{batch:?}");
    // A follower's new owner may read again what its commit point says it trusted before.
    let again = f.read_follow_tail(Some(&view2), &s, &m.wal, m.local_checkpoint, &TailProgress::new(m.wal.len()), Some(&cursor), 1 << 20).await.unwrap();
    assert_eq!(seqs(&again), [0, 1, 2, 3], "and nothing past it");

    // b reads the cluster (its load). Then the deposed owner's commit point lands: it passed
    // its fence check before b's marker. It is the newest key of the shard from here on.
    b.load_cluster("lead").await.unwrap();
    let mut recs = b.recover_shards("lead").await.unwrap();
    let stray = Version::new(1, m1.generation + 1, 0xdead);
    let stray_manifest = ShardManifest { epoch: 1, generation: stray.generation, max_seq_no: 4, local_checkpoint: 4, ..Default::default() };
    objects.put(&keys::manifest_key("lead", &s, stray), Bytes::from(stray_manifest.to_json())).await.unwrap();
    // The follow arrives now, on a leader already serving: the record is what b read at its
    // claim, not a new listing (which would name the stray).
    assert!(b.write_adoption("lead").await.unwrap());
    let (view3, v, m) = trusted(&f, "leadIDX").await.unwrap();
    assert_eq!(v, v1, "the commit point tenure 2 adopted, not the newest key");
    assert!(view3.has_adoption() && view3.state_version().is_some());
    assert!(f.confirm_leader(&view3).await.unwrap());
    // Tenure 1's range is still open in it: its end isn't known until tenure 2 freezes it.
    let batch = f.read_follow_tail(Some(&view3), &s, &m.wal, m.local_checkpoint, &cursor, Some(&cursor), 1 << 20).await.unwrap();
    assert!(batch.files.is_empty() && batch.stale_tenure);

    // b replays and attaches the shard: its commit point freezes tenure 1's range at what b's
    // listing showed (the late object is in it: b kept it) and opens its own.
    let mut rec = recs.remove(0);
    let mut replayed = Vec::new();
    b.replay(&mut rec, &mut |r| {
        replayed.push(r.seq_no);
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(replayed, [0, 1, 2, 3, 4], "what the new owner found in object storage is its history");
    let (wb, m2) = b.attach_shard(rec).await.unwrap();
    // Another operation from the deposed owner, after the freeze: outside the history for good.
    let later = wa.append(5, b"deposed again").unwrap();
    a.wal().durable_remote(later).await.unwrap();
    let lsn = wb.append(5, &payload("lead", 5)).unwrap();
    b.wal().durable_remote(lsn).await.unwrap();

    // The follower rebases on tenure 2's commit point: the frozen range, then b's own.
    let (view4, v2, m) = trusted(&f, "leadIDX").await.unwrap();
    assert_eq!((v2.epoch, v2.generation), (2, m2.generation));
    assert_eq!(m.wal.len(), 2);
    let batch = f.read_follow_tail(Some(&view4), &s, &m.wal, m.local_checkpoint, &TailProgress::new(2), None, 1 << 20).await.unwrap();
    assert!(f.confirm_leader(&view4).await.unwrap());
    let ops: Vec<(i64, Vec<u8>)> = batch.files.iter().flat_map(|(_, _, ops)| ops.iter().map(|o| (o.seq_no, o.payload.clone()))).collect();
    assert_eq!(ops.iter().map(|(s, _)| *s).collect::<Vec<_>>(), [0, 1, 2, 3, 4, 5]);
    assert_eq!(ops[5].1, payload("lead", 5), "seq_no 5 is the new owner's, never the deposed owner's");
    // The leader filled its seq_no holes between the frozen range and its own: so does the
    // follower, before the first file of the open range.
    let first_open = batch.files.iter().position(|(range, _, _)| *range == 1).unwrap();
    assert_eq!(batch.boundary, Some(first_open));
    drop((wa, wb));
    for s in [a, b, f] {
        s.close().await.unwrap();
    }
}

/// The tail is a prefix: a file that isn't in object storage yet holds everything after it
/// back, a record carries the mapping version it needs, and a leader on the follower's own node
/// keeps its range (the follower's commit points never move, close or trim it).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tail_is_a_prefix_and_shares_a_node_with_its_leader() {
    let dir = temp_dir("ftail-objects");
    let objects = local_objects(&dir);
    let mut cfg = fast_config("n1");
    cfg.wal.mapping_versions = true;
    // Leader and follower are clusters of one node.
    let store = open(&objects, &temp_dir("ftail"), cfg).await;
    let s = shard("leadIDX", 0);
    let fs = shard("follIDX", 0);
    store.write_cluster("lead", &ClusterState::new("{}")).await.unwrap();
    let (w, m1, _) = recover(&store, "lead", &s).await;
    let from = m1.wal[0].from;
    // Three files: one operation each (a sync seals the file).
    for seq in 0..3i64 {
        w.append_parts_versioned(seq, 7 + seq as u64, &[b"op", seq.to_string().as_bytes()]).unwrap();
        store.wal().sync_remote().await.unwrap();
    }
    let (view, v, m) = trusted(&store, "leadIDX").await.unwrap();
    assert_eq!(view.epoch, None, "no leases: one writer, everything it wrote is trusted");
    // The follower's commit point names the leader's open range on this very node.
    let written = store.write_follow_manifest("foll", &fs, &following(&m, v, &s, now_ms())).await.unwrap();
    assert_eq!(written.wal, m.wal, "the leader's range as the leader wrote it");
    let again = store.write_follow_manifest("foll", &fs, &written).await.unwrap();
    assert_eq!((again.wal[0].from, again.wal[0].to), (from, None), "never moved to this node's current file, never closed");
    // The middle file isn't there yet (uploads complete out of order).
    let key = keys::wal_key("n1", from + 1);
    let held = objects.get(&key).await.unwrap().unwrap();
    objects.delete(&key).await.unwrap();
    let start = TailProgress::new(1);
    let batch = store.read_follow_tail(Some(&view), &s, &m.wal, m.local_checkpoint, &start, None, 1 << 20).await.unwrap();
    assert_eq!(seqs(&batch), [0], "nothing past the gap");
    assert_eq!(batch.after.cursor, [Some(from)]);
    objects.put(&key, held).await.unwrap();
    // One look lists a node once: the file that arrived is seen by the next look.
    let again = store.read_follow_tail(Some(&view), &s, &m.wal, m.local_checkpoint, &batch.after, None, 1 << 20).await.unwrap();
    assert!(seqs(&again).is_empty());
    let (view, _, _) = trusted(&store, "leadIDX").await.unwrap();
    let batch = store.read_follow_tail(Some(&view), &s, &m.wal, m.local_checkpoint, &batch.after, None, 1 << 20).await.unwrap();
    assert_eq!(seqs(&batch), [1, 2]);
    assert_eq!(batch.files[0].2[0].mapping_version, 8, "the mapping version the operation needs travels with it");
    assert_eq!(batch.after.cursor, [Some(from + 2)]);
    // A pause closes the range at exactly what was applied.
    let closed = search_store::close_at_cursor(&m.wal, &batch.after);
    assert_eq!((closed.len(), closed[0].from, closed[0].to), (1, from, Some(from + 2)));
    // The leader's states are listed again after the tail was read: a state saved meanwhile
    // (a mapping an operation just read may need) shows, and the pass applies nothing.
    assert_eq!(store.leader_state_version(&view).await.unwrap(), view.state_version());
    store.write_cluster("lead", &ClusterState::new("{\"mapping\":2}")).await.unwrap();
    assert_ne!(store.leader_state_version(&view).await.unwrap(), view.state_version());
    // The leader still appends, and its own commit point still trims its own range.
    let lsn = w.append(3, b"op3").unwrap();
    store.wal().durable_remote(lsn).await.unwrap();
    // A lost leader's open range is finished to its end only when it is the range of the
    // tenure that the look which found the leader gone saw as its last (here: no leases, one
    // writer). A range of any other tenure is closed at what the follower applied: its owner
    // was deposed, and what it shipped since isn't the leader's history.
    let drained = store.drain_ranges(&m.wal, &batch.after, None).await.unwrap();
    assert_eq!((drained.len(), drained[0].to.is_some_and(|to| to > from + 2), drained[0].exact), (1, true, true), "{drained:?}");
    let other_tenure = store.drain_ranges(&m.wal, &batch.after, Some(7)).await.unwrap();
    assert_eq!((other_tenure.len(), other_tenure[0].to), (1, Some(from + 2)));
    let flushed = store.write_manifest("lead", &s, &ShardManifest { max_seq_no: 3, local_checkpoint: 3, ..m1 }).await.unwrap();
    assert!(flushed.wal[0].to.is_none() && flushed.wal[0].from > from);
    drop(w);
    store.close().await.unwrap();
}

/// A leader merge leaves the old segments and WAL alive while a follower's commit point names
/// them; once the follower rebased, they go. A follower that stopped making progress holds its
/// leader's WAL for an hour at most, with no owner and no wake.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn garbage_collection_keeps_what_a_follower_names_and_lets_go_of_a_stale_hold() {
    let objects = test_objects("follow-gc");
    let leader = open(&objects, &temp_dir("fgc-l"), fast_config("nl")).await;
    let mut cfg = fast_config("nf");
    cfg.manifest_retain = 1;
    let follower = open(&objects, &temp_dir("fgc-f"), cfg).await;
    let s = shard("leadIDX", 0);
    let fs = shard("follIDX", 0);
    leader.write_cluster("lead", &ClusterState::new("{}")).await.unwrap();
    let (w, m, _) = recover(&leader, "lead", &s).await;
    let seg1 = make_segment(&leader, 500).await;
    let mut lsn = 0;
    for seq in 0..10 {
        lsn = w.append(seq, &payload("lead", seq)).unwrap();
    }
    leader.wal().sync_remote().await.unwrap();
    let m1 = leader.write_manifest("lead", &s, &ShardManifest { segments: vec![seg_ref(seg1, 500)], max_seq_no: 4, local_checkpoint: 4, ..m }).await.unwrap();
    let first_file = m1.wal[0].from;
    assert!(lsn > 0);

    // The follower names seg1 and the leader's range from its first file.
    let (_, v1, lm) = trusted(&follower, "leadIDX").await.unwrap();
    follower.write_follow_manifest("foll", &fs, &following(&lm, v1, &s, now_ms())).await.unwrap();

    // The leader merges and flushes: its own commit points no longer name seg1 or the old files
    // (four more generations push the old ones out of its retention).
    let seg2 = make_segment(&leader, 500).await;
    let mut lm2 = leader.write_manifest("lead", &s, &ShardManifest { segments: vec![seg_ref(seg2, 500)], max_seq_no: 9, local_checkpoint: 9, ..m1 }).await.unwrap();
    for _ in 0..4 {
        lm2 = leader.write_manifest("lead", &s, &lm2).await.unwrap();
    }
    assert!(lm2.wal[0].from > first_file, "the leader moved past its old files");
    for _ in 0..2 {
        let gc = leader.collect_garbage(Duration::ZERO).await.unwrap();
        assert_eq!(gc.follow_holds_lapsed, 0);
    }
    assert!(objects.exists(&seg1.key()).await.unwrap(), "a follower's commit point is a reference, as a branch's is");
    assert!(objects.exists(&keys::wal_key("nl", first_file)).await.unwrap(), "and so are the leader's ranges it names");
    // A branch of the follower's cluster is the leader commit point it was based on and nothing
    // of the leader's WAL (which a branch that waits for days to be loaded couldn't count on):
    // its shard has stopped following.
    follower.write_cluster("foll", &ClusterState::new("{}")).await.unwrap();
    follower.branch("foll", "foll-branch", None).await.unwrap();
    let b = follower.read_manifest("foll-branch", &fs).await.unwrap().unwrap();
    assert_eq!((b.segments.len(), b.wal.len(), b.follow.as_ref().map(|f| f.state)), (1, 0, Some(FollowState::Stopped)));
    follower.delete_cluster("foll-branch").await.unwrap();

    // A follower that stopped (its ranges closed at its cursor) and hasn't flushed yet keeps
    // them however old: what it applied lives only there until its cluster is loaded again.
    let mut stopping = following(&lm, v1, &s, now_ms() - FOLLOW_HOLD_MS - 1);
    stopping.wal = search_store::close_at_cursor(&lm.wal, &TailProgress { cursor: vec![Some(first_file)] });
    stopping.follow.as_mut().unwrap().state = FollowState::Stopping;
    follower.write_follow_manifest("foll", &fs, &stopping).await.unwrap();
    for _ in 0..2 {
        let gc = leader.collect_garbage(Duration::ZERO).await.unwrap();
        assert_eq!((gc.follow_holds_lapsed, gc.follow_stops_pending), (0, 1), "kept, and counted as a stop nobody finished: {gc:?}");
    }
    assert!(objects.exists(&keys::wal_key("nl", first_file)).await.unwrap(), "a stop's closed range is kept until its flush");
    // A follower that still follows and hasn't moved for over an hour: its ranges count for
    // nothing any more (its segments still do), whether or not its cluster is loaded anywhere.
    let stale = following(&lm, v1, &s, now_ms() - FOLLOW_HOLD_MS - 1);
    follower.write_follow_manifest("foll", &fs, &stale).await.unwrap();
    let gc = leader.collect_garbage(Duration::ZERO).await.unwrap();
    assert_eq!(gc.follow_holds_lapsed, 1);
    leader.collect_garbage(Duration::ZERO).await.unwrap();
    assert!(!objects.exists(&keys::wal_key("nl", first_file)).await.unwrap(), "the lapsed hold kept no WAL");
    assert!(objects.exists(&seg1.key()).await.unwrap(), "the segments a commit point names stay");
    // The follower finds its file gone and its leader's commit point moved: it rebases there.
    let (_, v2, lm) = trusted(&follower, "leadIDX").await.unwrap();
    assert_ne!(v2, v1);
    follower.write_follow_manifest("foll", &fs, &following(&lm, v2, &s, now_ms())).await.unwrap();
    for _ in 0..2 {
        leader.collect_garbage(Duration::ZERO).await.unwrap();
    }
    assert!(!objects.exists(&seg1.key()).await.unwrap(), "after the rebase nobody names the merged-away segment");
    assert!(objects.exists(&seg2.key()).await.unwrap());

    // Every retained generation is tested, not only the newest: with a point-in-time window an
    // older commit point's open range counts while its successor is inside the window, and a
    // follower's successor says nothing about the leader's node. A second follower keeps two
    // generations: an old one that hasn't moved for over an hour, and a fresh one on a newer
    // base. The old one's range holds nothing.
    follower.delete_cluster("foll").await.unwrap();
    let mut cfg = fast_config("nf2");
    cfg.manifest_retain = 4;
    let keeper = open(&objects, &temp_dir("fgc-f2"), cfg).await;
    let mut cfg = fast_config("ngc");
    cfg.manifest_retain_ms = 3_600_000;
    let collector = open(&objects, &temp_dir("fgc-gc"), cfg).await;
    let fs2 = shard("follIDX2", 0);
    let (_, v_old, lm_old) = trusted(&keeper, "leadIDX").await.unwrap();
    let held_file = lm_old.wal[0].from;
    keeper.write_follow_manifest("foll2", &fs2, &following(&lm_old, v_old, &s, now_ms() - FOLLOW_HOLD_MS - 1)).await.unwrap();
    // The leader moves past that file (its own retained commit points too).
    let mut next = lm_old.clone();
    for seq in 10..15 {
        let lsn = w.append(seq, &payload("lead", seq)).unwrap();
        leader.wal().durable_remote(lsn).await.unwrap();
        leader.wal().sync_remote().await.unwrap();
        next = leader.write_manifest("lead", &s, &ShardManifest { max_seq_no: seq, local_checkpoint: seq, ..next }).await.unwrap();
    }
    assert!(next.wal[0].from > held_file);
    let (_, v_new, lm_new) = trusted(&keeper, "leadIDX").await.unwrap();
    keeper.write_follow_manifest("foll2", &fs2, &following(&lm_new, v_new, &s, now_ms())).await.unwrap();
    assert_eq!(keeper.read_manifests("foll2", &fs2).await.unwrap().len(), 2, "both generations are retained");
    // The leader moves past the fresh generation's file too: only the follower names it now.
    let fresh_file = lm_new.wal[0].from;
    for seq in 15..20 {
        let lsn = w.append(seq, &payload("lead", seq)).unwrap();
        leader.wal().durable_remote(lsn).await.unwrap();
        leader.wal().sync_remote().await.unwrap();
        next = leader.write_manifest("lead", &s, &ShardManifest { max_seq_no: seq, local_checkpoint: seq, ..next }).await.unwrap();
    }
    assert!(next.wal[0].from > fresh_file);
    for file in [held_file, fresh_file] {
        assert!(objects.exists(&keys::wal_key("nl", file)).await.unwrap(), "both files are there before the collector runs");
    }
    let gc = collector.collect_garbage(Duration::ZERO).await.unwrap();
    assert!(gc.follow_holds_lapsed >= 1, "{gc:?}");
    collector.collect_garbage(Duration::ZERO).await.unwrap();
    assert!(!objects.exists(&keys::wal_key("nl", held_file)).await.unwrap(), "an older generation's lapsed hold kept no WAL, though its successor is inside the window");
    assert!(objects.exists(&keys::wal_key("nl", fresh_file)).await.unwrap(), "the fresh generation's range is kept");
    keeper.close().await.unwrap();
    collector.close().await.unwrap();
    drop(w);
    leader.close().await.unwrap();
    follower.close().await.unwrap();
}

/// A reset, and a delete and restore under the same name with the same index uuids (epochs
/// start again at 1), each give the leader another history id: its state and every commit point
/// carry it, so a follower never takes the new history for a newer write of the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reset_and_a_restore_are_another_history() {
    let objects = test_objects("follow-history");
    let a = open(&objects, &temp_dir("fh-a"), fast_config("na")).await;
    let f = open(&objects, &temp_dir("fh-f"), fast_config("nf")).await;
    let s = shard("leadIDX", 0);
    assert!(take_over(&a, "lead").await.is_empty());
    // Its first follower: a cluster from before history ids gets one, with its next state.
    assert_eq!(a.history("lead"), None);
    let h1 = a.roll_history("lead");
    a.write_cluster("lead", &ClusterState::new("{\"indices\":1}")).await.unwrap();
    let (w, m, _) = recover(&a, "lead", &s).await;
    assert_eq!(m.history.as_deref(), Some(h1.as_str()));
    let lsn = w.append(0, b"one").unwrap();
    a.wal().durable_remote(lsn).await.unwrap();
    a.write_manifest("lead", &s, &ShardManifest { max_seq_no: 0, local_checkpoint: 0, ..m }).await.unwrap();
    drop(w);
    let history_of = |view: &search_store::LeaderView| view.state_version();
    let view = f.look_at_leader("lead", "leadIDX").await.unwrap();
    let state = f.leader_state(&view, history_of(&view).unwrap()).await.unwrap().unwrap();
    assert_eq!(state.history.as_deref(), Some(h1.as_str()));

    // The kept copy of a deleted cluster is the same history; the restore is another.
    a.branch("lead", "kept", None).await.unwrap();
    assert_eq!(a.read_cluster("kept").await.unwrap().unwrap().history.as_deref(), Some(h1.as_str()));
    a.delete_cluster("lead").await.unwrap();
    let gone = f.look_at_leader("lead", "leadIDX").await.unwrap();
    assert!(gone.gone(), "no state, no marker: the leader is deleted");
    a.branch_with("kept", "lead", None, true).await.unwrap();
    let view = f.look_at_leader("lead", "leadIDX").await.unwrap();
    assert_eq!(view.epoch, None, "nobody claimed the restored cluster yet");
    let state = f.leader_state(&view, view.state_version().unwrap()).await.unwrap().unwrap();
    let h2 = state.history.clone().unwrap();
    assert_ne!(h2, h1);
    let LeaderShard::At(v) = view.shard(0) else { panic!("{:?}", view.shard(0)) };
    assert_eq!(f.leader_manifest(&view, 0, v).await.unwrap().unwrap().history.as_deref(), Some(h2.as_str()));
    // Its first owner claims epoch 1 again: the same epoch number as the history before.
    assert_eq!(a.claim_next("lead").await.unwrap(), 1);
    assert_eq!(a.load_cluster("lead").await.unwrap().unwrap().history.as_deref(), Some(h2.as_str()));
    assert_eq!(a.history("lead").as_deref(), Some(h2.as_str()));
    a.release_cluster("lead");

    // A reset to another cluster's indices: the commit points it writes and its state carry a
    // third id, the same one on every shard.
    a.write_cluster("other", &ClusterState::new("{\"indices\":2}")).await.unwrap();
    let (w, m, _) = recover(&a, "other", &s).await;
    a.write_manifest("other", &s, &ShardManifest { max_seq_no: 3, local_checkpoint: 3, ..m }).await.unwrap();
    drop(w);
    a.begin_reset("lead", "other", None, true, |_, from| Ok(from.unwrap().to_vec())).await.unwrap();
    let loaded = a.load_cluster("lead").await.unwrap().unwrap();
    let h3 = loaded.history.clone().unwrap();
    assert!(h3 != h1 && h3 != h2);
    assert_eq!(a.read_manifest("lead", &s).await.unwrap().unwrap().history.as_deref(), Some(h3.as_str()));
    a.close().await.unwrap();
    f.close().await.unwrap();
}

/// However much the leader's node has logged, a look lists its log from where the follower stands. It
/// still ends a range at the node's next run, and shards of one look that stand elsewhere find theirs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_look_lists_the_log_from_where_it_stands() {
    let (objects, asked) = pg_storage::pages::counted();
    for seq in 1..=50_000u64 {
        objects.put(&keys::wal_key("na", seq), Default::default()).await.unwrap();
    }
    let a = open(&objects, &temp_dir("fl-a"), fast_config("na")).await;
    let f = open(&objects, &temp_dir("fl-f"), fast_config("nf")).await;
    let s = shard("leadIDX", 0);
    take_over(&a, "lead").await;
    a.write_cluster("lead", &ClusterState::new("{\"v\":1}")).await.unwrap();
    let (wa, _, _) = recover(&a, "lead", &s).await;
    for seq in 0..4 {
        let lsn = wa.append(seq, &payload("lead", seq)).unwrap();
        a.wal().durable_remote(lsn).await.unwrap();
    }
    assert!(a.write_adoption("lead").await.unwrap());
    let (view, _, m) = trusted(&f, "leadIDX").await.unwrap();
    let read = async |wal: &[search_store::WalSource], cursor: Option<u64>| {
        let mut at = TailProgress::new(wal.len());
        at.cursor[0] = cursor;
        asked.store(0, std::sync::atomic::Ordering::SeqCst);
        let batch = f.read_follow_tail(Some(&view), &s, wal, -1, &at, None, 1 << 20).await.unwrap();
        (batch, asked.load(std::sync::atomic::Ordering::SeqCst))
    };
    // All of this run's.
    let (batch, pages) = read(&m.wal, None).await;
    assert_eq!((seqs(&batch), pages), (vec![0, 1, 2, 3], 1));
    // A range the run before opened and never closed, read to its last file: nothing of this run's.
    let old = vec![search_store::WalSource { from: 1, ..m.wal[0].clone() }];
    let (batch, pages) = read(&old, Some(50_000)).await;
    assert!(batch.files.is_empty() && pages <= 1, "{pages} pages: {batch:?}");
    // The same look again, from further on and from further back.
    let (all, _) = read(&m.wal, None).await;
    let first = all.files[0].1;
    let (rest, pages) = read(&m.wal, Some(first)).await;
    assert_eq!(seqs(&rest), seqs(&all)[all.files[0].2.len()..]);
    assert_eq!(pages, 0, "the look's listing goes back further");
    let back = vec![search_store::WalSource { from: 49_001, to: Some(50_000), skip: vec![[49_501, 50_000]], ..m.wal[0].clone() }];
    let (batch, pages) = read(&back, Some(49_500)).await;
    assert_eq!((batch.files.len(), batch.after.cursor[0], pages), (0, Some(50_000), 1));
}
