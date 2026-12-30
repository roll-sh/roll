//! rv-wire: what somebody with a little beyond the rest is told they may have, over all small shares.
//! A promise is kept if one who is alone on the node gets it: whoever waits for more than that waits for nothing.

use budget::{Budget, Share, Who};

/// Of every node to 24 with the owner's and the database's share within it: (told, had alone).
fn each(beyond: usize, percent: u8, mut f: impl FnMut(Share, usize, usize)) {
    for node in 1..=24 {
        for owner in 1..=node {
            for database in 1..=owner {
                let share = || Share { node, owner, database };
                let who = Who::new("o", "d").with_percent(percent).with_beyond(beyond);
                let b = Budget::for_plans(share(), 3);
                let told = b.nothing(&who).of_database().0;
                let had = (0..=told).rev().find(|n| b.take(&who, *n).is_ok()).unwrap();
                f(share(), told, had);
            }
        }
    }
}

/// For everybody else nothing is changed, and it's kept.
#[test]
fn without_it_the_shares_are_what_they_were() {
    for percent in [25, 50, 100] {
        let mut n = 0;
        each(0, percent, |s, told, had| {
            // (No database has less than `least`: 3 of these.)
            let its = (s.database * percent as usize / 100).max(3.min(s.database));
            assert_eq!(told, its, "{} {} {}", s.node, s.owner, s.database);
            assert_eq!(told, had);
            n += 1;
        });
        println!("BOUNDS without, {percent}%: {n} shares as before and kept");
    }
}

/// Never less than without, never more than so much more, never more than the node.
#[test]
fn with_it_there_is_more_but_not_more_than_the_node() {
    for percent in [25, 50, 100] {
        let mut plain = vec![];
        each(0, percent, |_, told, _| plain.push(told));
        for beyond in [1, 3, 8, usize::MAX] {
            let mut i = 0;
            each(beyond, percent, |s, told, had| {
                assert!(told >= plain[i] && told <= plain[i].saturating_add(beyond) && told <= s.node && had >= plain[i]);
                i += 1;
            });
        }
    }
}

/// What they are told they get, when they are alone.
#[test]
fn with_it_what_is_promised_is_there() {
    let (mut n, mut not, mut first) = (0, 0, vec![]);
    each(8, 100, |s, told, had| {
        n += 1;
        if told != had {
            not += 1;
            if first.len() < 6 || (s.node, s.owner, s.database) == (24, 12, 12) {
                first.push(format!("node {} owner {} database {}: told {told}, had {had}", s.node, s.owner, s.database));
            }
        }
    });
    println!("BOUNDS with 8: {not} of {n} not kept: {first:#?}");
    assert_eq!(not, 0);
}

/// A node as rolld makes them (databases.rs, `Room::of`), in MB.
#[test]
fn on_a_real_node_it_is_there() {
    let mut not = vec![];
    for mb in (1000..70_000).step_by(100) {
        let node = (mb / 16usize).clamp(192, 2048);
        let database = (node / 8).clamp(96, 192);
        let share = Share { node: node << 20, owner: (node / 4).max(database) << 20, database: database << 20 };
        let (who, b) = (Who::new("o", "d"), Budget::for_plans(share, 32 << 20));
        let _full = b.take(&who, database << 20).unwrap();
        if b.take(&who.with_beyond(8 << 20), 8 << 20).is_err() {
            not.push(mb);
        }
    }
    println!("BOUNDS nodes without the 8 MB: {:?} to {:?} MB", not.first(), not.last());
    assert!(not.iter().all(|mb| *mb < 7000), "{not:?}");
}
