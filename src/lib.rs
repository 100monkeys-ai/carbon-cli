//! `carbon`: the open-source command-line client for Carbon SCM.
//!
//! The commit is a call. The record is the store. Git is a phenotype.
//!
//! Every command is one call, or a short fixed sequence of calls, against a
//! Carbon SCM server's MCP surface (ADR-0002). Nothing this crate writes to
//! disk is ever read back as a source of changes: there is no working copy.

/// The Carbon MCP API version this client speaks, as a literal for `concat!`.
/// It is not the CLI's own version: the CLI is released on its own semantic
/// version, and moves this only when it speaks a new Carbon MCP API version.
/// `api/catalog.json`'s `api_version` must equal it.
#[macro_export]
macro_rules! mcp_api_version {
    () => {
        "4.2.0"
    };
}

pub mod agents;
pub mod auth;
pub mod broker;
pub mod call_owner;
pub mod call_tickets;
pub mod carried;
pub mod catalog;
pub mod cli;
pub mod config;
pub mod copies;
pub mod deploy;
pub mod extension;
pub mod git;
pub mod ground_first;
pub mod in_parts;
pub mod kept;
pub mod list_age;
pub mod marker;
pub mod materialize;
pub mod mcp;
pub mod oauth;
pub mod orders;
pub mod output;
pub mod own_run;
pub mod own_tools;
pub mod patch;
pub mod reference;
pub mod release;
pub mod review;
pub mod rules;
pub mod seal;
pub mod session;
pub mod short_answers;
pub mod starts;
pub mod surface;
pub mod too_long;
pub mod tree_release;
pub mod verify;
