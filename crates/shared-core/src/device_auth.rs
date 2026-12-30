//! Trusted-device pairing and authorization primitives (M1-03).
//!
//! This module is deliberately transport-independent. Callers must supply
//! the authenticated QUIC peer NodeId, never an ID from a request payload.
//! Owner-only controls must be invoked locally/through authenticated admin
//! UI. Persist the registry atomically before exposing a granted credential.
use crate::protocol::is_valid_access_token;
use iroh::NodeId;
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

const INVITE_TTL: Duration = Duration::from_secs(120);
const APPROVAL_TTL: Duration = Duration::from_secs(120);
const MAX_DEVICES: usize = 32;
const MAX_LABEL_CHARS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevicePermissions {
    pub list: bool,
    pub download: bool,
    pub upload: bool,
}

impl DevicePermissions {
    pub const READ_ONLY: Self = Self {
        list: true,
        download: true,
        upload: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOperation {
    List,
    Download,
    Upload,
}

impl DevicePermissions {
    fn permits(self, op: FileOperation) -> bool {
        match op {
            FileOperation::List => self.list,
            FileOperation::Download => self.download,
            FileOperation::Upload => self.upload,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceInfo {
    pub node_id: NodeId,
    pub label: String,
    pub permissions: DevicePermissions,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredDevice {
    info: DeviceInfo,
    token_digest: [u8; 32],
}

/// A local ACL. The persistable representation contains token digests only.
/// The transport must read current permissions for each operation.
#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "StoredRegistry")]
pub struct DeviceRegistry {
    version: u8,
    devices: Vec<StoredDevice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRegistry {
    version: u8,
    devices: Vec<StoredDevice>,
}

impl Default for DeviceRegistry {
    fn default() -> Self {
        Self {
            version: 1,
            devices: Vec::new(),
        }
    }
}

impl TryFrom<StoredRegistry> for DeviceRegistry {
    type Error = &'static str;
    fn try_from(value: StoredRegistry) -> Result<Self, Self::Error> {
        if value.version != 1 || value.devices.len() > MAX_DEVICES {
            return Err("Unsupported or oversized device registry");
        }
        let mut seen = std::collections::HashSet::new();
        for stored in &value.devices {
            let label = &stored.info.label;
            if label.trim() != label
                || label.is_empty()
                || label.chars().count() > MAX_LABEL_CHARS
                || label.chars().any(char::is_control)
                || !seen.insert(stored.info.node_id)
                || stored.token_digest == [0; 32]
            {
                return Err("Invalid device registry");
            }
        }
        Ok(Self {
            version: value.version,
            devices: value.devices,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PairError {
    #[error("random source unavailable")]
    RandomUnavailable,
    #[error("pairing invitation invalid or expired")]
    InvalidInvite,
    #[error("pairing request invalid, denied or expired")]
    InvalidRequest,
    #[error("pairing request is waiting for owner's approval")]
    ApprovalRequired,
    #[error("device already enrolled")]
    AlreadyEnrolled,
    #[error("device limit reached")]
    DeviceLimit,
    #[error("invalid device label")]
    InvalidLabel,
}

/// Never format this object into logs. It contains a one-time invitation.
pub struct PairInvite {
    pub code: String,
    pub expires_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairRequest {
    pub request_id: String,
    pub node_id: NodeId,
    pub label: String,
    pub expires_at: Instant,
}

/// Returned only through the authenticated connection of the approved node.
/// No Debug/Serialize implementations: callers must explicitly handle secrets.
pub struct DeviceGrant {
    pub device: DeviceInfo,
    pub token: String,
}

impl DeviceRegistry {
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.devices.iter().map(|d| d.info.clone()).collect()
    }

    /// Validate both peer identity and secret, then check explicit rights.
    pub fn authorize(&self, authenticated_node: NodeId, token: &str, op: FileOperation) -> bool {
        if !is_valid_access_token(token) {
            return false;
        }
        self.devices
            .iter()
            .find(|d| d.info.node_id == authenticated_node)
            .is_some_and(|d| {
                bool::from(d.token_digest.ct_eq(&digest(token))) && d.info.permissions.permits(op)
            })
    }

    /// Revocation takes effect immediately for new authorization decisions.
    pub fn revoke(&mut self, authenticated_node: NodeId) -> bool {
        let old = self.devices.len();
        self.devices
            .retain(|d| d.info.node_id != authenticated_node);
        old != self.devices.len()
    }

    fn enroll(
        &mut self,
        request: &PairRequest,
        permissions: DevicePermissions,
    ) -> Result<DeviceGrant, PairError> {
        if self
            .devices
            .iter()
            .any(|d| d.info.node_id == request.node_id)
        {
            return Err(PairError::AlreadyEnrolled);
        }
        if self.devices.len() >= MAX_DEVICES {
            return Err(PairError::DeviceLimit);
        }
        let token = random_token()?;
        let device = DeviceInfo {
            node_id: request.node_id,
            label: request.label.clone(),
            permissions,
        };
        self.devices.push(StoredDevice {
            info: device.clone(),
            token_digest: digest(&token),
        });
        Ok(DeviceGrant { device, token })
    }
}

struct InviteState {
    digest: [u8; 32],
    expires_at: Instant,
}

struct PendingPair {
    request: PairRequest,
    approved: Option<DevicePermissions>,
}

/// At most one live invite or pending request per PC. Both are ephemeral,
/// bounded and invalid after process restart. Only a local owner can call
/// issue/approve/deny. Methods use caller-provided monotonic time for testing.
#[derive(Default)]
pub struct PairingManager {
    invite: Option<InviteState>,
    pending: Option<PendingPair>,
}

impl PairingManager {
    pub fn issue(&mut self, now: Instant) -> Result<PairInvite, PairError> {
        let code = random_token()?;
        let expires_at = now + INVITE_TTL;
        self.pending = None;
        self.invite = Some(InviteState {
            digest: digest(&code),
            expires_at,
        });
        Ok(PairInvite { code, expires_at })
    }

    pub fn request(
        &mut self,
        code: &str,
        authenticated_node: NodeId,
        label: &str,
        now: Instant,
    ) -> Result<PairRequest, PairError> {
        let invite = self.invite.as_ref().ok_or(PairError::InvalidInvite)?;
        if now >= invite.expires_at
            || !is_valid_access_token(code)
            || !bool::from(invite.digest.ct_eq(&digest(code)))
        {
            return Err(PairError::InvalidInvite);
        }

        let label = label.trim();
        if label.is_empty()
            || label.chars().count() > MAX_LABEL_CHARS
            || label.chars().any(char::is_control)
        {
            return Err(PairError::InvalidLabel);
        }
        let request = PairRequest {
            request_id: random_token()?,
            node_id: authenticated_node,
            label: label.to_string(),
            expires_at: now + APPROVAL_TTL,
        };
        // Consume the invitation before exposing the pending request.
        self.invite = None;
        self.pending = Some(PendingPair {
            request: request.clone(),
            approved: None,
        });
        Ok(request)
    }

    pub fn pending(&self, now: Instant) -> Option<PairRequest> {
        self.pending
            .as_ref()
            .filter(|p| now < p.request.expires_at)
            .map(|p| p.request.clone())
    }

    pub fn approve(
        &mut self,
        request_id: &str,
        permissions: DevicePermissions,
        now: Instant,
    ) -> Result<(), PairError> {
        let pending = self.pending.as_mut().ok_or(PairError::InvalidRequest)?;
        if now >= pending.request.expires_at || pending.request.request_id != request_id {
            return Err(PairError::InvalidRequest);
        }
        pending.approved = Some(permissions);
        Ok(())
    }

    pub fn deny(&mut self, request_id: &str) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.request.request_id == request_id)
        {
            self.pending = None;
            true
        } else {
            false
        }
    }

    /// Claim exactly once, only from the same cryptographically authenticated
    /// node that used the invitation and after local owner approval.
    pub fn claim(
        &mut self,
        request_id: &str,
        authenticated_node: NodeId,
        registry: &mut DeviceRegistry,
        now: Instant,
    ) -> Result<DeviceGrant, PairError> {
        let pending = self.pending.as_ref().ok_or(PairError::InvalidRequest)?;
        if now >= pending.request.expires_at
            || pending.request.request_id != request_id
            || pending.request.node_id != authenticated_node
        {
            return Err(PairError::InvalidRequest);
        }
        let permissions = pending.approved.ok_or(PairError::ApprovalRequired)?;
        let grant = registry.enroll(&pending.request, permissions)?;
        self.pending = None;
        Ok(grant)
    }
}

fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

fn random_token() -> Result<String, PairError> {
    use std::fmt::Write as _;
    // A rare randomly generated token can fail the low-diversity syntax
    // filter; never emit a token that the receiver will reject.
    for _ in 0..4 {
        let mut data = [0u8; 32];
        OsRng
            .try_fill_bytes(&mut data)
            .map_err(|_| PairError::RandomUnavailable)?;
        let mut token = String::with_capacity(64);
        for b in data {
            write!(&mut token, "{b:02x}").expect("writing into String cannot fail");
        }
        if is_valid_access_token(&token) {
            return Ok(token);
        }
    }
    Err(PairError::RandomUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    fn peer(value: u8) -> NodeId {
        SecretKey::from_bytes(&[value; 32]).public()
    }

    fn grant(
        manager: &mut PairingManager,
        registry: &mut DeviceRegistry,
        id: NodeId,
        now: Instant,
    ) -> DeviceGrant {
        let invite = manager.issue(now).unwrap();
        let request = manager.request(&invite.code, id, "Phone", now).unwrap();
        manager
            .approve(&request.request_id, DevicePermissions::READ_ONLY, now)
            .unwrap();
        manager
            .claim(&request.request_id, id, registry, now)
            .unwrap()
    }

    #[test]
    fn invite_is_single_use_and_claim_requires_exact_approved_peer() {
        let mut manager = PairingManager::default();
        let mut registry = DeviceRegistry::default();
        let now = Instant::now();
        let first = peer(1);
        let other = peer(2);
        let invite = manager.issue(now).unwrap();
        assert!(manager.request("wrong", first, "Phone", now).is_err());
        let request = manager.request(&invite.code, first, "Phone", now).unwrap();
        assert_eq!(
            manager.request(&invite.code, other, "Other phone", now),
            Err(PairError::InvalidInvite)
        );
        assert!(matches!(
            manager.claim(&request.request_id, first, &mut registry, now),
            Err(PairError::ApprovalRequired)
        ));
        manager
            .approve(&request.request_id, DevicePermissions::READ_ONLY, now)
            .unwrap();
        assert!(matches!(
            manager.claim(&request.request_id, other, &mut registry, now),
            Err(PairError::InvalidRequest)
        ));
        let grant = manager
            .claim(&request.request_id, first, &mut registry, now)
            .unwrap();
        assert!(registry.authorize(first, &grant.token, FileOperation::Download));
        assert!(!registry.authorize(first, &grant.token, FileOperation::Upload));
        assert!(!registry.authorize(other, &grant.token, FileOperation::Download));
        assert!(manager
            .claim(&request.request_id, first, &mut registry, now)
            .is_err());
    }

    #[test]
    fn expiry_denial_and_reissue_close_previous_pairing() {
        let mut manager = PairingManager::default();
        let mut registry = DeviceRegistry::default();
        let now = Instant::now();
        let invite = manager.issue(now).unwrap();
        assert!(manager
            .request(&invite.code, peer(1), "Phone", invite.expires_at)
            .is_err());
        let replacement = manager.issue(now).unwrap();
        assert!(manager
            .request(&invite.code, peer(1), "Phone", now)
            .is_err());
        let request = manager
            .request(&replacement.code, peer(1), "Phone", now)
            .unwrap();
        assert!(manager
            .approve(
                &request.request_id,
                DevicePermissions::READ_ONLY,
                request.expires_at
            )
            .is_err());
        assert!(manager.deny(&request.request_id));
        assert!(manager
            .claim(&request.request_id, peer(1), &mut registry, now)
            .is_err());
        let fresh = manager.issue(now).unwrap();
        let request = manager.request(&fresh.code, peer(2), "Phone", now).unwrap();
        manager.issue(now).unwrap();
        assert!(manager
            .approve(&request.request_id, DevicePermissions::READ_ONLY, now)
            .is_err());
    }

    #[test]
    fn separate_credentials_and_digest_only_persistence_with_revocation() {
        let mut manager = PairingManager::default();
        let mut registry = DeviceRegistry::default();
        let now = Instant::now();
        let a = grant(&mut manager, &mut registry, peer(1), now);
        let b = grant(&mut manager, &mut registry, peer(2), now);
        assert_ne!(a.token, b.token);
        assert!(!registry.authorize(peer(2), &a.token, FileOperation::List));
        let json = serde_json::to_string(&registry).unwrap();
        assert!(!json.contains(&a.token));
        assert!(!json.contains(&b.token));
        let mut restored: DeviceRegistry = serde_json::from_str(&json).unwrap();
        assert!(restored.authorize(peer(1), &a.token, FileOperation::List));
        assert!(restored.revoke(peer(1)));
        assert!(!restored.authorize(peer(1), &a.token, FileOperation::List));
        assert!(restored.authorize(peer(2), &b.token, FileOperation::List));
    }

    #[test]
    fn corrupt_or_duplicate_registry_is_rejected_on_load() {
        let mut manager = PairingManager::default();
        let mut registry = DeviceRegistry::default();
        let now = Instant::now();
        let _grant = grant(&mut manager, &mut registry, peer(1), now);
        let mut json = serde_json::to_value(&registry).unwrap();
        json["version"] = serde_json::json!(2);
        assert!(serde_json::from_value::<DeviceRegistry>(json).is_err());
        let mut json = serde_json::to_value(&registry).unwrap();
        let duplicate = json["devices"][0].clone();
        json["devices"].as_array_mut().unwrap().push(duplicate);
        assert!(serde_json::from_value::<DeviceRegistry>(json).is_err());
    }

    #[test]
    fn upload_requires_explicit_permission_and_capacity_is_bounded() {
        let mut manager = PairingManager::default();
        let mut registry = DeviceRegistry::default();
        let now = Instant::now();
        for i in 1..=MAX_DEVICES {
            let invite = manager.issue(now).unwrap();
            let request = manager
                .request(&invite.code, peer(i as u8), "Device", now)
                .unwrap();
            manager
                .approve(
                    &request.request_id,
                    DevicePermissions {
                        list: true,
                        download: true,
                        upload: true,
                    },
                    now,
                )
                .unwrap();
            let grant = manager
                .claim(&request.request_id, peer(i as u8), &mut registry, now)
                .unwrap();
            assert!(registry.authorize(grant.device.node_id, &grant.token, FileOperation::Upload));
        }
        let invite = manager.issue(now).unwrap();
        let request = manager
            .request(&invite.code, peer(100), "Too many", now)
            .unwrap();
        manager
            .approve(&request.request_id, DevicePermissions::READ_ONLY, now)
            .unwrap();
        assert!(matches!(
            manager.claim(&request.request_id, peer(100), &mut registry, now),
            Err(PairError::DeviceLimit)
        ));
        assert_eq!(registry.devices().len(), MAX_DEVICES);
    }

    #[test]
    fn duplicate_enrollment_does_not_replace_existing_credentials() {
        let mut manager = PairingManager::default();
        let mut registry = DeviceRegistry::default();
        let now = Instant::now();
        let grant = grant(&mut manager, &mut registry, peer(1), now);
        let invite = manager.issue(now).unwrap();
        let request = manager
            .request(&invite.code, peer(1), "Duplicate", now)
            .unwrap();
        manager
            .approve(&request.request_id, DevicePermissions::READ_ONLY, now)
            .unwrap();
        assert!(matches!(
            manager.claim(&request.request_id, peer(1), &mut registry, now),
            Err(PairError::AlreadyEnrolled)
        ));
        assert!(registry.authorize(peer(1), &grant.token, FileOperation::Download));
    }
}
