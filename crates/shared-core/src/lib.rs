pub mod device_auth;
pub mod download_cancel;
pub mod failure_budget;
pub mod integrity;
pub mod p2p;
pub mod protocol;
mod resume_cache;
pub use resume_cache::prune_resume_cache;
pub mod sandbox;
pub mod sync_journal;

pub use protocol::{
    DownloadRoute, FileEntry, LanQrPayload, PeerReachability, PeerStatus, QuotaStatus, UploadTarget,
};
pub use sandbox::{SandboxError, SharedSandbox};

pub mod trusted_p2p;

// Keep the app-level NodeId name and persisted 32-byte Ed25519 identity.
pub use iroh::EndpointId as NodeId;

