//! Platform-independent logic of UniRay.
//!
//! Nothing here touches the network, the filesystem or Tauri: the crate turns
//! share links and subscription responses into [`model::Server`]s and servers
//! plus settings into an Xray JSON config - or, for WireGuard and AmneziaWG,
//! into the [`wireguard`] engine's configuration.

pub mod config;
pub mod corp;
pub mod engine;
pub mod error;
pub mod failover;
pub mod hwid;
pub mod links;
pub mod model;
pub mod naive;
pub mod nodes;
pub mod otp;
pub mod routes;
pub mod routing;
pub mod services;
pub mod sniffed;
pub mod subscription;
pub mod wireguard;

pub use error::{Error, Result};
