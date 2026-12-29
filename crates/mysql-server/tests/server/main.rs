//! mysql-server against a made-up engine. (Memory while asleep: `tests/idle.rs`.)

#[path = "../common/mod.rs"]
mod common;

mod asked;
mod asleep;
mod clients;
mod commands;
mod compressed;
mod cores;
mod gone;
mod halfway;
mod hostile;
mod login;
mod real;
mod stopped;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);
