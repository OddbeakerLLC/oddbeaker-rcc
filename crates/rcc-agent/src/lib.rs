//! rcc-agent library: platform backends, RPC dispatch, audit log and consent
//! indicator, plus the in-process server entry point (`server`) used by the
//! `rcc-agent` binary and the `rcc-app` GUI.

pub mod audit;
pub mod backend;
pub mod consent;
pub mod rest;
pub mod rpc;
pub mod server;
