//! Standalone, test-only proof of the Windows DNS-SD API adapter.
//! No executable, no startup, no IPC or live network test. Real Windows capture
//! and a trusted OS private-interface provider are required before integration.
extern crate self as shared_core;
pub use iroh_base::EndpointId as NodeId;
#[allow(dead_code)]
mod lifecycle;
#[allow(dead_code)]
mod policy;
