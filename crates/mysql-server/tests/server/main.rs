//! mysql-server against a made-up engine. (Memory while asleep: `tests/idle.rs`.)

#[path = "../common/mod.rs"]
mod common;

mod asleep;
mod clients;
mod commands;
mod compressed;
mod halfway;
mod hostile;
mod login;
mod real;
mod stopped;
