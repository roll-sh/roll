//! Clearing what no restore within the history needs.

use crate::image::{At, Op};
use crate::restore::{fetch, numbered};
use futures::TryStreamExt;
use pg_storage::Objects;
use std::collections::HashSet;
use std::time::Duration;

/// How long a claim's number stays taken after it. A server that lost the directory and was
/// frozen meanwhile finds it there; one frozen for longer has long lost its lease and its
/// connections.
pub const CLAIMS: Duration = Duration::from_secs(7 * 86_400);

/// How long before the checkpoint that names it an object may have been uploaded.
const UPLOAD: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    pub records: usize,
    pub checkpoints: usize,
    pub objects: usize,
}

/// Delete what only states older than `history` need: those before the newest checkpoint that is
/// at least that old.
pub async fn collect(objects: &Objects, prefix: &str, history: Duration, now: i64) -> anyhow::Result<Cleared> {
    let (cleared, steps) = old(objects, prefix, history, now).await?;
    for keys in steps {
        futures::stream::iter(keys.into_iter().map(anyhow::Ok)).try_for_each_concurrent(16, |k| async move { objects.delete(&k).await }).await?;
    }
    Ok(cleared)
}

/// What [`collect`] deletes, each step after all of the one before.
async fn old(objects: &Objects, prefix: &str, history: Duration, now: i64) -> anyhow::Result<(Cleared, Vec<Vec<String>>)> {
    let cutoff = now - history.as_millis() as i64;
    let checkpoints = numbered(objects, prefix, "ckpt").await?;
    let log = numbered(objects, prefix, "log").await?;
    let mut base = None;
    'found: for (seq, key) in checkpoints.iter().rev() {
        if !made(key).is_some_and(|at| at <= cutoff) {
            continue;
        }
        // Whether it counts: the record that says so comes soon after it.
        let until = checkpoints.iter().map(|(n, _)| *n).find(|n| n > seq).unwrap_or(u64::MAX);
        for (n, record) in log.iter().filter(|(n, _)| n > seq) {
            let r = fetch(objects, record).await?;
            if r.header.checkpoint == Some(*seq) && r.header.at <= cutoff {
                base = Some((*seq, key));
                break 'found;
            }
            if *n > until && r.header.checkpoint.is_some() {
                break;
            }
        }
    }
    let Some((base, key)) = base else { return Ok(Default::default()) };
    let kept = fetch(objects, key).await?.header;
    let named: HashSet<&str> = kept
        .ops
        .iter()
        .filter_map(|o| match o {
            Op::Data { at: At::Object { key, .. }, .. } => Some(key.as_str()),
            _ => None,
        })
        .collect();
    let claims: HashSet<u64> = kept.claims.iter().map(|(n, _)| *n).collect();

    let mut records = log.into_iter().filter(|(n, _)| *n <= base && !claims.contains(n)).peekable();
    let mut cleared = Cleared::default();
    // The oldest first: the records up to a checkpoint, then it. Wherever this is cut off, a
    // checkpoint that is there has all that follows it, and one that is gone has nothing left
    // before it that a restore could go on from without it.
    let mut steps = Vec::new();
    for (seq, key) in checkpoints.iter().filter(|(n, _)| *n < base).chain([&(base, String::new())]) {
        let upto: Vec<String> = std::iter::from_fn(|| records.next_if(|(n, _)| n <= seq)).map(|(_, k)| k).collect();
        cleared.records += upto.len();
        steps.push(upto);
        if *seq < base {
            cleared.checkpoints += 1;
            steps.push(vec![key.clone()]);
        }
    }
    // An object newer than the checkpoint may be named after it; one older that it doesn't name
    // never will be again.
    let old_objects: Vec<String> = objects
        .list(&format!("{prefix}/data"))
        .await?
        .into_iter()
        .map(|(k, _)| k)
        .filter(|k| !named.contains(k.as_str()) && uploaded(k).is_some_and(|at| at < kept.at - UPLOAD))
        .collect();
    cleared.objects = old_objects.len();
    steps.push(old_objects);
    Ok((cleared, steps))
}

/// When a checkpoint was made, by its name.
pub(crate) fn made(checkpoint: &str) -> Option<i64> {
    checkpoint.rsplit_once('-')?.1.parse().ok()
}

fn uploaded(object: &str) -> Option<i64> {
    object.rsplit('/').next()?.split_once('-')?.0.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Loaded;
    use crate::restore::tests::{all, made_up};
    use rand::rngs::StdRng;
    use rand::seq::SliceRandom;
    use rand::{Rng, SeedableRng};
    use std::sync::Arc;

    /// Cut off anywhere, a clearing leaves what is read as it was: a moment within the history is
    /// given, and an older one given or refused for records that are missing, not for a checkpoint
    /// that another server went on from. The next clearing ends what this one began.
    #[tokio::test]
    async fn a_clearing_cut_off_leaves_no_gap() {
        let objects = Objects::over(Arc::new(object_store::memory::InMemory::new()), "test");
        let (mut given, mut refused) = (0, 0);
        // (SEEDS=<from>-<to>: others, or more.)
        let seeds = std::env::var("SEEDS").ok().and_then(|s| s.split_once('-').map(|(a, b)| a.parse().unwrap()..b.parse().unwrap())).unwrap_or(0..16u64);
        for seed in seeds {
            let (rng, prefix) = (&mut StdRng::seed_from_u64(seed), format!("pg/{seed}"));
            let times = made_up(&objects, &prefix, rng, crate::now_ms() - 5 * 86_400_000).await;
            let (hour, now) = (Duration::from_secs(3600), times[rng.gen_range(0..times.len())] + 3_600_000);
            let (cleared, steps) = old(&objects, &prefix, hour, now).await.unwrap();
            if cleared == Cleared::default() {
                continue;
            }
            let mut before = Vec::new();
            for until in [None].into_iter().chain((0..12).map(|_| Some(times[rng.gen_range(0..times.len())] + rng.gen_range(-2..3)))) {
                before.extend(Loaded::read(&objects, &prefix, until).await.ok().map(|l| (until, l.checkpoint, all(&l))));
            }
            let base = numbered(&objects, &prefix, "ckpt").await.unwrap()[cleared.checkpoints].0;
            let mut keys: Vec<String> = Vec::new();
            for mut step in steps {
                step.shuffle(rng);
                keys.extend(step);
            }
            let mut done = 0;
            for cut in 0..6 {
                // (After the first few, where the history is whole but for them; then anywhere.)
                let upto = if cut < 3 { (done + rng.gen_range(1..3)).min(keys.len()) } else { rng.gen_range(done..=keys.len()) };
                for key in &keys[done..upto] {
                    objects.delete(key).await.unwrap();
                }
                done = upto;
                for (until, from, was) in &before {
                    let what = format!("seed {seed}, {until:?}, {done} of {} deleted", keys.len());
                    match Loaded::read(&objects, &prefix, *until).await {
                        Ok(l) => {
                            assert_eq!(all(&l), *was, "{what}");
                            given += 1;
                        }
                        Err(e) => {
                            assert!(*from < base && !e.to_string().contains("is gone"), "{what}: {e}");
                            refused += 1;
                        }
                    }
                }
            }
            let (rest, _) = old(&objects, &prefix, hour, now).await.unwrap();
            assert_eq!((rest.records + rest.checkpoints + rest.objects, done), (keys.len() - done, done), "seed {seed}");
            collect(&objects, &prefix, hour, now).await.unwrap();
            assert_eq!(collect(&objects, &prefix, hour, now).await.unwrap(), Cleared::default(), "seed {seed}");
        }
        assert!(given > 0 && refused > 0, "{given} given, {refused} refused");
        println!("{given} given, {refused} refused");
    }
}
