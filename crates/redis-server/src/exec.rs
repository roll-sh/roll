//! Running commands for a caller that has no RESP connection (the HTTP API, internal tools):
//! a throwaway client that can still block (BLPOP over HTTP waits like over TCP) and receive
//! pub/sub pushes.

use crate::conn::{ConnSink, Msg, next_client_id};
use crate::database::Database;
use crate::directory::Session;
use bytes::Bytes;
use redis_engine::commands::replication::ServerAction;
use redis_engine::commands::scripting::is_kill;
use redis_engine::{Client, Outcome, Reply, Sink};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use tokio::sync::mpsc;

pub struct Detached {
    pub client: Client,
    /// Its id: a command that runs long has the client meanwhile, and whoever asked for it may go before that's over.
    id: u64,
    pub db: Arc<Database>,
    rx: mpsc::UnboundedReceiver<Msg>,
    /// The place its commands take on the node, until they have run ([`Self::run`]).
    pub place: Option<budget::Hold>,
}

/// What was written may be stored or not: its database left its node before that was known.
#[derive(Clone, Copy, Debug)]
pub struct Unsure;

impl std::fmt::Display for Unsure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ERR the database left its node before this was known to be stored, so it may be stored or not: look before you send it again")
    }
}

impl std::error::Error for Unsure {}

impl Detached {
    pub fn new(session: &Session, addr: &str) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let sink: Arc<dyn Sink> = Arc::new(ConnSink::new(tx));
        let mut client = Client::with_sink(next_client_id(), sink);
        client.user = session.user.clone();
        client.authenticated = true;
        client.addr = addr.to_string();
        Self { id: client.id, client, db: session.db.clone(), rx, place: None }
    }

    /// Run `cmds` in order, waiting out any that block. Replies of blocked commands come back
    /// as `Reply::Raw` (already RESP-encoded for the client's protocol).
    ///
    /// If one wrote and the database keeps its writes before it answers (`sync_writes`), the replies are only there once that is stored, as on
    /// a connection. If it never is, nothing of them may be told.
    pub async fn run(&mut self, cmds: Vec<Vec<Bytes>>) -> Result<Vec<Reply>, Unsure> {
        let (out, wrote) = self.run_all(cmds).await;
        drop(self.place.take());
        match wrote {
            Some(until) if !self.db.kept(until).await => Err(Unsure),
            _ => Ok(out),
        }
    }

    /// The replies, and up to where the write stream has what was written, if anything was.
    async fn run_all(&mut self, cmds: Vec<Vec<Bytes>>) -> (Vec<Reply>, Option<u64>) {
        let mut wrote = None;
        let mut out = Vec::with_capacity(cmds.len());
        let mut it = cmds.into_iter().peekable();
        while it.peek().is_some() {
            let mut blocked = None;
            let mut actions = Vec::new();
            if self.client.multi.is_none() && it.peek().is_some_and(|args| is_kill(args)) && self.db.can_end(0).await {
                out.push(self.db.kill(&self.client, &it.next().unwrap()).await);
                continue;
            }
            if it.peek().is_some_and(|args| crate::conn::is_long(args, &self.client)) {
                // (Beside the threads that all of the node's requests share, and in the same line as everybody.)
                let client = std::mem::replace(&mut self.client, Client::new(0));
                let (client, args, ran) = crate::long::command(&self.db, client, it.next().unwrap()).await;
                self.client = client;
                match ran {
                    Ok(ran) => {
                        actions = ran.actions;
                        // (It's published as the engine is let go of, which has happened by now.)
                        wrote = ran.wrote.then(|| self.db.stream_offset()).or(wrote);
                        match ran.out {
                            Outcome::Reply(r) => out.push(r),
                            Outcome::Blocked => blocked = Some(ran.deadline.unwrap_or(0)),
                        }
                    }
                    Err(why) => {
                        out.push(crate::long::refusal(&self.db, why, &self.client, &args));
                        continue;
                    }
                }
            } else {
                let Some(mut eng) = self.db.engine_unless_busy_async(0).await else {
                    let args = it.next().unwrap();
                    out.push(self.db.kill(&self.client, &args).await);
                    continue;
                };
                while let Some(args) = it.next_if(|args| !crate::conn::is_long(args, &self.client)) {
                    let outcome = eng.call(&mut self.client, &args);
                    actions = eng.take_server_actions();
                    match outcome {
                        Outcome::Reply(r) => out.push(r),
                        Outcome::Blocked => {
                            blocked = Some(eng.block_deadline(self.client.id).unwrap_or(0));
                            break;
                        }
                    }
                    // What comes next finds it done, and so does whoever gets the answer.
                    if !actions.is_empty() || eng.keeps_much() {
                        break;
                    }
                }
                let writes = eng.wrote();
                drop(eng);
                wrote = writes.then(|| self.db.stream_offset()).or(wrote);
            }
            if actions.iter().any(|a| matches!(a, ServerAction::Restart { .. } | ServerAction::LdbFork { .. }))
                && let Some(r) = out.last_mut()
            {
                *r = Reply::error("ERR this needs a connection of its own");
            }
            let (before, acts) = (self.db.stream_offset(), !actions.is_empty());
            if let Err(e) = crate::conn::carry_out(&self.db, actions, crate::repl::psync::DEFAULT_PORT).await
                && let Some(r) = out.last_mut()
            {
                *r = e;
            }
            let after = self.db.stream_offset();
            wrote = (acts && after > before).then_some(after).or(wrote);
            self.db.touch(1);
            if let Some(deadline) = blocked {
                out.push(self.wait_unblock(deadline).await);
                // (Whoever woke it took something for it, or a timeout did nothing. That is told before it's published: the engine is theirs until
                // then.)
                if self.db.sync_writes.load(Relaxed) {
                    drop(self.db.engine_async(0).await);
                    wrote = Some(self.db.stream_offset());
                }
            }
        }
        (out, wrote)
    }

    async fn wait_unblock(&mut self, mut deadline: i64) -> Reply {
        loop {
            let timer = async {
                let now = redis_engine::util::now_ms();
                if deadline > now {
                    tokio::time::sleep(std::time::Duration::from_millis((deadline - now) as u64)).await;
                }
            };
            tokio::select! {
                msg = self.rx.recv() => match msg {
                    Some(Msg::Unblock(b, _)) => return Reply::Raw(b),
                    Some(Msg::Push(_) | Msg::AclChanged | Msg::Kill | Msg::Trim) => {}
                    None => return Reply::Nil,
                },
                _ = timer, if deadline > 0 => {
                    let mut eng = self.db.engine_async(0).await;
                    if let Some(r) = eng.block_timeout(self.client.id) {
                        return r;
                    }
                    // Re-run and still blocked until the next deadline, or served concurrently
                    // (the reply is already in the channel).
                    deadline = eng.block_deadline(self.client.id).unwrap_or(0);
                }
            }
        }
    }

    /// The next pub/sub or MONITOR message (RESP-encoded).
    pub async fn recv_push(&mut self) -> Option<Bytes> {
        loop {
            match self.rx.recv().await? {
                Msg::Push(b) => return Some(b),
                Msg::Unblock(..) | Msg::Trim => {}
                Msg::Kill => return None,
                // A subscriber whose channel permissions were revoked: end the stream.
                Msg::AclChanged => {
                    if redis_engine::acl::must_disconnect(&self.client) {
                        return None;
                    }
                }
            }
        }
    }
}

impl Drop for Detached {
    fn drop(&mut self) {
        self.db.hub.remove_client(self.id);
        self.db.client_left(self.id);
    }
}
