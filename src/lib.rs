//! `carbon`: the open-source command-line client for Carbon SCM.
//!
//! The commit is a call. The record is the store. Git is a phenotype.
//!
//! Every command is one call, or a short fixed sequence of calls, against a
//! Carbon SCM server's MCP surface (ADR-0002). Nothing this crate writes to
//! disk is ever read back as a source of changes: there is no working copy.

pub mod auth;
pub mod catalog;
pub mod cli;
pub mod config;
pub mod deploy;
pub mod git;
pub mod marker;
pub mod materialize;
pub mod mcp;
pub mod oauth;
pub mod output;
pub mod patch;
pub mod reference;
pub mod review;
pub mod seal;
pub mod session;
pub mod verify;
