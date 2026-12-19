//! Shared foundation of Navak: domain events, errors, configuration, paths and logging.
//!
//! This crate knows nothing about processes, networking or any specific agent CLI.
//! Everything here is small, synchronous and safe to use from any other crate.

pub mod agent_home;
pub mod appearance;
pub mod config;
pub mod desktop;
pub mod devices;
pub mod error;
pub mod event;
pub mod limits;
pub mod logging;
pub mod mcp;
pub mod model;
pub mod outbox;
pub mod paths;
pub mod preview;
pub mod provider;
pub mod request;
pub mod review;
pub mod review_run;
pub mod schedule;
pub mod tray;

pub use error::{Error, Result};
