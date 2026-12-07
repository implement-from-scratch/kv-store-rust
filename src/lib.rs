//! A key-value server that speaks RESP and keeps an append-only log,
//! ported from kv-store-c.

pub mod aof;
pub mod commands;
pub mod resp;
pub mod server;
pub mod sys;
pub mod table;
