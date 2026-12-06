//! Future-proof stub for enterprise & organization features:
//! work email OIDC login, `org-pack.toml` policy bundles, and offline
//! `ed25519-dalek` seat license verification.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgPolicyBundle {
    pub org_id: String,
    pub allowed_providers: Vec<String>,
    pub allow_telemetry: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedSeatLicense {
    pub subject_email: String,
    pub org_id: String,
    pub expires_unix: u64,
    pub signature_hex: String,
}

/// Verifier contract for offline Ed25519 seat licenses.
pub trait SeatLicenseVerifier {
    fn verify(&self, license: &SignedSeatLicense, now_unix: u64) -> Result<(), String>;
}
