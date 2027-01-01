//! Review rv-log (2dac034be5): what `Log::weigh` says is what is stored once the rest of the history is gone, and it changes
//! nothing. Time is virtual.

mod common;

use common::*;
use std::time::Duration;
use tenant_log::*;

const HOUR: Duration = Duration::from_secs(3600);

#[tokio::test(start_paused = true)]
async fn what_weigh_says_is_what_is_stored_then() {
    Tuning { clock: virtual_ms, base_gap: 1, replay: 1, ..Tuning::DEFAULT }.set();
    let b = Bucket::new(1, Faults::default());
    let log = Log::start("n1", b.objects(), LogConfig { quarantine: HOUR, ..quick() }).await.unwrap();
    let keeps: Vec<Duration> = [0, 1, 3, 7, 12, 100].map(|h| HOUR * h).to_vec();
    for (i, _) in keeps.iter().enumerate() {
        let id = format!("kv/{i}");
        log.create(&id, state(0, &[]), HOUR * 1000).await.unwrap();
    }
    let mut open = Vec::new();
    for i in 0..keeps.len() {
        open.push(log.open(&format!("kv/{i}")).await.unwrap().tenant);
    }
    // A state an hour: an object that stays for two states, and frames too large for the manifest.
    let mut last: Vec<Option<String>> = vec![None; keeps.len()];
    for step in 0..20u32 {
        tokio::time::sleep(HOUR).await;
        for (i, t) in open.iter().enumerate() {
            let noise = |n: usize, salt: u32| -> Vec<u8> { (0..n as u32).map(|x| (x.wrapping_mul(2654435761).wrapping_add(step * 7919 + i as u32 * 104729 + salt)).wrapping_mul(2246822519).to_le_bytes()[3]).collect() };
            let lsn = t.append(&[&noise(60_000, 1)]).unwrap();
            t.durable(lsn).await.unwrap();
            let key = t.new_key("layer");
            log.objects().put(&key, noise(50_000 + 1_000 * step as usize, 2).into()).await.unwrap();
            let refs: Vec<&str> = last[i].iter().map(String::as_str).chain([key.as_str()]).collect();
            t.advance(state(lsn, &refs)).await.unwrap();
            last[i] = Some(key);
        }
    }
    for t in open {
        t.close().await.unwrap();
    }
    let mut said = Vec::new();
    for (i, keep) in keeps.iter().enumerate() {
        let id = format!("kv/{i}");
        let key = format!("dblog/t/{id}/manifest.json");
        let before = b.objects().get(&key).await.unwrap();
        let (has, all) = log.weigh(&id, &keeps).await.unwrap();
        assert_eq!(has, HOUR * 1000);
        assert!(all.is_sorted(), "{all:?}");
        assert_eq!(b.objects().get(&key).await.unwrap(), before, "it writes nothing");
        // (But for the digits of the retention, which is in the manifest.)
        assert!(all.last().unwrap().abs_diff(log.stored_bytes(&id).await.unwrap().0) < 10);
        said.push(all[i]);
        log.set_retention(&id, *keep).await.unwrap();
        assert_eq!(log.weigh(&id, &[]).await.unwrap(), (*keep, vec![]));
    }
    log.flush().await.unwrap();
    assert_eq!(log.collect_garbage().await.unwrap().held, Vec::<String>::new());
    let mut found = Vec::new();
    for i in 0..keeps.len() {
        found.push(log.stored_bytes(&format!("kv/{i}")).await.unwrap().0);
    }
    println!("weighed {said:?}\nstored  {found:?}");
    // (The manifest is in it, whose numbers have more digits or fewer.)
    assert!(said.iter().zip(&found).all(|(s, f)| s.abs_diff(*f) < 200), "{said:?} {found:?}");
}
