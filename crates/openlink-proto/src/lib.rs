//! Wire-level building blocks for the OpenLink server.
//!
//! This crate is pure and I/O-free: it parses and builds byte buffers and never
//! touches sockets, clocks, files or logs. Everything here is deterministic and
//! unit-testable without a headset. Each module names the protocol document it
//! follows; layouts are marked verified ([V]) or inferred ([I]) where relevant.
//!
//! The headset protocol is Disco (December 2026 firmware, `docs/protocol/08-disco.md`):
//! - [`disco`]: commlib messages over the TLS connection and the state and pairing topics.
//! - [`reflect`]: RuntimeReflect encoding (stream offers, frame metadata, tracking).
//! - [`disco_ripc`], [`disco_session`]: RUNTIMEIPC calls, events and the streaming session.
//! - [`disco_video`]: picture packets and stream-channel payloads.
//! - [`disco_input`]: controller input.
//! - [`mdns`]: the discovery advertisement. [`driver_link`]: the local SteamVR driver link.

pub mod disco;
pub mod disco_audio;
pub mod disco_haptics;
pub mod disco_input;
pub mod disco_ripc;
pub mod disco_session;
pub mod disco_video;
pub mod driver_link;
pub mod error;
pub mod mdns;
pub mod reflect;

pub use error::ProtoError;
