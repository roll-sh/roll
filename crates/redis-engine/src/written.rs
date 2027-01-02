//! What an engine keeps of writes until they are published: whoever has the engine has all of them go out as one, so they are there until
//! the script or the transaction is over, beside the keys and not counted by `maxmemory`. In a database with a plan they have a limit.

use crate::Config;
use crate::commands::Error;
use crate::engine::Effect;
use bytes::{Bytes, BytesMut};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// What those of one script or transaction may take: the plan's memory, and in any case so much at the least and at the most.
const LEAST: usize = 64 << 20;
const MOST: usize = 128 << 20;
/// What one command that isn't part of a script or a transaction may write in other words than its client's.
const ONE: usize = 256 << 20;
/// All databases of a node together. Whoever keeps little goes on also when others have all of it.
const NODE_MOST: usize = 512 << 20;
const LITTLE: usize = 16 << 20;
/// With more of them a pipeline lets go of the engine before its next command.
const MUCH: usize = 16 << 20;
/// A command as it's kept ([`pack`]), and each of its arguments, beside their bytes.
const COMMAND: usize = 100;
const ARGUMENT: usize = 32;
/// And an argument that isn't packed yet.
const LOOSE: usize = 100;
/// Longer ones are shared with whoever has them, as they came.
const SHORT: usize = 1024;
/// So many arguments of a client's command are left as they are.
const FEW: usize = 8;

pub const TOO_MUCH: Error = Error::new("OOM command not allowed: this script or transaction writes too much at once. Do it in parts");
pub const TOO_LONG: Error = Error::new("OOM command not allowed: it would write too much at once. Do it in parts");

static NODE: AtomicUsize = AtomicUsize::new(0);

pub fn size(args: &[Bytes]) -> usize {
    COMMAND + args.iter().map(|a| ARGUMENT + a.len()).sum::<usize>()
}

/// What they take while a command makes them, each by itself.
pub fn loose(args: &[Bytes]) -> usize {
    args.iter().map(|a| LOOSE + a.len()).sum()
}

/// The short ones in one piece of memory, and not each in its own, which takes more than many of them are long.
fn pack(args: &mut [Bytes]) {
    let all = args.iter().filter(|a| a.len() < SHORT).map(Bytes::len).sum();
    let mut one = BytesMut::with_capacity(all);
    args.iter().filter(|a| a.len() < SHORT).for_each(|a| one.extend_from_slice(a));
    let mut one = one.freeze();
    args.iter_mut().filter(|a| a.len() < SHORT).for_each(|a| *a = one.split_to(a.len()));
}

/// Those of one engine.
#[derive(Default)]
pub struct Written {
    bytes: usize,
    /// So many effects are counted, or are a client's own arguments.
    upto: usize,
}

impl Written {
    /// Count what was written since the last time. What a client sent is held for it anyway: with its command as it was `sent` only what
    /// goes beyond that counts, and nothing for an effect that's `its_own` (the last one, whose arguments may come later).
    pub fn count(&mut self, effects: &mut [Effect], sent: Option<&[Bytes]>, its_own: bool, cfg: &Config) {
        let all = effects.len();
        let new = effects.get_mut(self.upto..all - usize::from(its_own)).unwrap_or_default();
        if cfg.maxmemory_cap > 0 && !new.is_empty() {
            let mut bytes = 0;
            for e in new {
                // (The few of a client's command in other words are its own, as a rule.)
                if sent.is_none() || e.args.len() > FEW {
                    pack(&mut e.args);
                }
                bytes += size(&e.args);
            }
            if let Some(args) = sent.filter(|_| !its_own) {
                bytes = bytes.saturating_sub(size(args));
            }
            self.bytes += bytes;
            NODE.fetch_add(bytes, Relaxed);
        }
        self.upto = all;
    }

    /// The effects are others by now, and none of them is new.
    pub fn seen(&mut self, effects: usize) {
        self.upto = effects;
    }

    /// Another one was put in at `start`.
    pub fn moved(&mut self, start: usize) {
        self.upto += usize::from(self.upto > start);
    }

    /// What there is room for: in a script or a transaction, or for a command by itself.
    pub fn room(&self, alone: bool, cfg: &Config) -> usize {
        if cfg.maxmemory_cap == 0 {
            return usize::MAX;
        }
        let own = if alone { ONE } else { (cfg.maxmemory_cap as usize).clamp(LEAST, MOST).saturating_sub(self.bytes) };
        own.min(NODE_MOST.saturating_sub(NODE.load(Relaxed)).max(LITTLE.saturating_sub(self.bytes)))
    }

    pub fn much(&self) -> bool {
        self.bytes > MUCH
    }

    /// They are published, or gone.
    pub fn over(&mut self) {
        NODE.fetch_sub(std::mem::take(&mut self.bytes), Relaxed);
        self.upto = 0;
    }
}

impl Drop for Written {
    fn drop(&mut self) {
        self.over();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_arguments_are_packed_and_stay_what_they_are() {
        let args: Vec<Bytes> = [&b"SET"[..], b"", b"key", &[b'v'; 5000], b"PX", b"1"].map(Bytes::copy_from_slice).to_vec();
        let mut packed = args.clone();
        pack(&mut packed);
        assert!(packed == args && packed[3].as_ptr() == args[3].as_ptr() && packed[2].as_ptr() == packed[0][3..].as_ptr());
        // The key of a clean-up script.
        assert!((190..210).contains(&size(&[Bytes::from_static(b"del"), Bytes::from(vec![b'k'; 30])])));
    }

    #[test]
    fn all_of_a_node_have_room_together_and_give_it_back() {
        let cfg = Config { maxmemory_cap: 1 << 30, ..Config::default() };
        let mut all: Vec<Written> = Vec::new();
        for _ in 0..5 {
            let mut w = Written::default();
            assert_eq!(w.room(false, &cfg), MOST.min(NODE_MOST - NODE.load(Relaxed)));
            w.count(&mut [Effect { db: 0, args: vec![Bytes::from(vec![0; 100 << 20])] }], None, false, &cfg);
            assert!(w.much() && w.room(false, &cfg) < 28 << 20);
            all.push(w);
        }
        // 500 MB: whoever has much gets no more than what's left, and whoever has little goes on.
        let last = NODE_MOST - NODE.load(Relaxed);
        assert!(all[0].room(false, &cfg) == last && last < 12 << 20);
        assert!([true, false].iter().all(|alone| Written::default().room(*alone, &cfg) == LITTLE));
        // Whoever goes gives back theirs, by whichever way.
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _goes = all.pop();
            panic!("in the middle of it")
        }))
        .is_err());
        assert!(Written::default().room(false, &cfg) > 100 << 20);
        all.iter_mut().for_each(Written::over);
        assert_eq!(NODE.load(Relaxed), 0);
    }
}
