//! Organization Pack & Offline Seat Licensing for GoDeep (`v0.5`).
//!
//! Supports:
//! - Workspace/user `org-pack.toml` (and `org-pack.json`) policy bundles
//! - LLM provider allowlists and telemetry/domain guardrails
//! - Offline constant-time seat license verification (`blake3::keyed_hash` + extensible trait)
//! - OIDC Authorization Code + PKCE login URL builder for work email SSO

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors produced while loading organization policies or verifying seat licenses.
#[derive(Debug, Error)]
pub enum OrgPackError {
    #[error("invalid org-pack config: {0}")]
    InvalidConfig(String),
    #[error("seat license expired at unix timestamp {0}")]
    LicenseExpired(u64),
    #[error("seat license organization mismatch (expected `{expected}`, got `{actual}`)")]
    OrgMismatch { expected: String, actual: String },
    #[error("email `{0}` is not in allowed organization domains")]
    DomainNotAllowed(String),
    #[error("invalid seat license signature")]
    InvalidSignature,
    #[error("provider `{0}` is blocked by organization policy")]
    ProviderBlocked(String),
}

/// Organization policy bundle loaded from `org-pack.toml` or `org-pack.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgPolicyBundle {
    pub org_id: String,
    #[serde(default)]
    pub org_name: String,
    #[serde(default)]
    pub allowed_providers: Vec<String>,
    #[serde(default)]
    pub allow_telemetry: bool,
    #[serde(default)]
    pub require_license: bool,
    #[serde(default)]
    pub oidc_issuer: Option<String>,
    #[serde(default)]
    pub oidc_client_id: Option<String>,
    #[serde(default)]
    pub allowed_email_domains: Vec<String>,
}

impl OrgPolicyBundle {
    /// Returns `true` if `provider` (e.g. `ollama`, `openai`) is permitted by this policy.
    /// An empty `allowed_providers` list permits all providers.
    pub fn is_provider_allowed(&self, provider: &str) -> bool {
        if self.allowed_providers.is_empty() {
            return true;
        }
        let needle = provider.trim().to_ascii_lowercase();
        self.allowed_providers
            .iter()
            .any(|p| p.trim().eq_ignore_ascii_case(&needle))
    }

    /// Returns `true` if `email` belongs to one of `allowed_email_domains` (or list is empty).
    pub fn is_email_domain_allowed(&self, email: &str) -> bool {
        if self.allowed_email_domains.is_empty() {
            return true;
        }
        let Some((_, domain)) = email.trim().rsplit_once('@') else {
            return false;
        };
        self.allowed_email_domains
            .iter()
            .any(|d| d.trim().eq_ignore_ascii_case(domain))
    }
}

/// Signed offline seat license stored in `.godeep/seat-license.json` or `~/.godeep/seat-license.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedSeatLicense {
    pub subject_email: String,
    pub org_id: String,
    #[serde(default = "default_tier")]
    pub tier: String,
    pub expires_unix: u64,
    pub signature_hex: String,
}

fn default_tier() -> String {
    "team".to_string()
}

impl SignedSeatLicense {
    /// Canonical signing payload bytes used for deterministic offline verification.
    pub fn canonical_payload(&self) -> String {
        format!(
            "godeep-seat-v1|{}|{}|{}|{}",
            self.org_id.trim(),
            self.subject_email.trim().to_ascii_lowercase(),
            self.tier.trim(),
            self.expires_unix
        )
    }
}

/// Verifier contract for offline seat licenses (BLAKE3 MAC built-in; extensible for Ed25519).
pub trait SeatLicenseVerifier {
    fn verify(&self, license: &SignedSeatLicense, now_unix: u64) -> Result<(), OrgPackError>;
}

/// Offline constant-time seat license verifier backed by `blake3::keyed_hash`.
#[derive(Debug, Clone)]
pub struct Blake3SeatVerifier {
    key: [u8; 32],
    expected_org_id: Option<String>,
}

impl Blake3SeatVerifier {
    /// Derive a 32-byte verification key from an organization signing secret.
    pub fn from_secret(secret: &str, expected_org_id: Option<String>) -> Self {
        let key = blake3::derive_key("godeep.org-pack.seat-license.v1", secret.as_bytes());
        Self {
            key,
            expected_org_id,
        }
    }

    /// Sign a seat license deterministically and return its hex MAC tag.
    pub fn sign(&self, license: &SignedSeatLicense) -> String {
        blake3::keyed_hash(&self.key, license.canonical_payload().as_bytes())
            .to_hex()
            .to_string()
    }
}

impl SeatLicenseVerifier for Blake3SeatVerifier {
    fn verify(&self, license: &SignedSeatLicense, now_unix: u64) -> Result<(), OrgPackError> {
        if license.expires_unix <= now_unix {
            return Err(OrgPackError::LicenseExpired(license.expires_unix));
        }
        if let Some(expected) = &self.expected_org_id {
            if license.org_id != *expected {
                return Err(OrgPackError::OrgMismatch {
                    expected: expected.clone(),
                    actual: license.org_id.clone(),
                });
            }
        }
        let expected_hash = blake3::keyed_hash(&self.key, license.canonical_payload().as_bytes());
        let provided_hash = blake3::Hash::from_hex(license.signature_hex.trim())
            .map_err(|_| OrgPackError::InvalidSignature)?;
        if expected_hash != provided_hash {
            return Err(OrgPackError::InvalidSignature);
        }
        Ok(())
    }
}

/// OIDC Authorization Code + PKCE login request for work email SSO.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcLoginRequest {
    pub authorize_url: String,
    pub state: String,
    pub code_verifier: String,
}

/// Build an OIDC Authorization Code + PKCE login URL from an org policy bundle.
pub fn build_oidc_login_request(
    policy: &OrgPolicyBundle,
    redirect_uri: &str,
    nonce_seed: &str,
) -> Result<OidcLoginRequest, OrgPackError> {
    let issuer = policy
        .oidc_issuer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| OrgPackError::InvalidConfig("oidc_issuer is not configured".into()))?;
    let client_id = policy
        .oidc_client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| OrgPackError::InvalidConfig("oidc_client_id is not configured".into()))?;

    let state = blake3::hash(format!("state:{nonce_seed}").as_bytes()).to_hex()[..24].to_string();
    let code_verifier =
        blake3::hash(format!("pkce:{nonce_seed}").as_bytes()).to_hex()[..48].to_string();
    let code_challenge = blake3::hash(code_verifier.as_bytes()).to_hex()[..43].to_string();

    let base = issuer.trim_end_matches('/');
    let authorize_url = format!(
        "{base}/authorize?response_type=code&client_id={}&redirect_uri={}&scope=openid%20email%20profile&state={state}&code_challenge={code_challenge}&code_challenge_method=S256",
        url_encode_minimal(client_id),
        url_encode_minimal(redirect_uri),
    );

    Ok(OidcLoginRequest {
        authorize_url,
        state,
        code_verifier,
    })
}

/// Parse a flat `org-pack.toml` file (strings, booleans, and string arrays) without extra crates.
pub fn parse_org_pack_toml(raw: &str) -> Result<OrgPolicyBundle, OrgPackError> {
    let mut bundle = OrgPolicyBundle {
        org_id: String::new(),
        org_name: String::new(),
        allowed_providers: Vec::new(),
        allow_telemetry: false,
        require_license: false,
        oidc_issuer: None,
        oidc_client_id: None,
        allowed_email_domains: Vec::new(),
    };

    for line in raw.lines() {
        let stripped = line.split('#').next().unwrap_or("").trim();
        if stripped.is_empty() || stripped.starts_with('[') {
            continue;
        }
        let Some((key, val)) = stripped.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "org_id" => bundle.org_id = parse_toml_string(val),
            "org_name" => bundle.org_name = parse_toml_string(val),
            "allowed_providers" => bundle.allowed_providers = parse_toml_string_array(val),
            "allowed_email_domains" => bundle.allowed_email_domains = parse_toml_string_array(val),
            "allow_telemetry" => bundle.allow_telemetry = val.eq_ignore_ascii_case("true"),
            "require_license" => bundle.require_license = val.eq_ignore_ascii_case("true"),
            "oidc_issuer" => {
                let s = parse_toml_string(val);
                if !s.is_empty() {
                    bundle.oidc_issuer = Some(s);
                }
            }
            "oidc_client_id" => {
                let s = parse_toml_string(val);
                if !s.is_empty() {
                    bundle.oidc_client_id = Some(s);
                }
            }
            _ => {}
        }
    }

    if bundle.org_id.trim().is_empty() {
        return Err(OrgPackError::InvalidConfig(
            "`org_id` is required in org-pack.toml".into(),
        ));
    }
    if bundle.org_name.trim().is_empty() {
        bundle.org_name = bundle.org_id.clone();
    }
    Ok(bundle)
}

/// Active workspace organization state combining policy bundle + optional seat license.
#[derive(Debug, Clone, Default)]
pub struct OrgPackState {
    pub policy: Option<OrgPolicyBundle>,
    pub policy_source: Option<PathBuf>,
    pub license: Option<SignedSeatLicense>,
}

impl OrgPackState {
    /// Discover and load `org-pack.toml` / `org-pack.json` and `seat-license.json`.
    pub fn load(workspace_root: &Path) -> Self {
        let mut state = Self::default();
        let mut policy_candidates = vec![
            workspace_root.join("org-pack.toml"),
            workspace_root.join(".godeep").join("org-pack.toml"),
            workspace_root.join(".godeep").join("org-pack.json"),
        ];
        if let Some(home) = user_home_dir() {
            policy_candidates.push(home.join(".godeep").join("org-pack.toml"));
            policy_candidates.push(home.join(".godeep").join("org-pack.json"));
        }

        for path in policy_candidates {
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let parsed = if path.extension().and_then(|e| e.to_str()) == Some("json") {
                serde_json::from_str::<OrgPolicyBundle>(&raw)
                    .map_err(|e| OrgPackError::InvalidConfig(e.to_string()))
            } else {
                parse_org_pack_toml(&raw)
            };
            if let Ok(policy) = parsed {
                state.policy = Some(policy);
                state.policy_source = Some(path);
                break;
            }
        }

        let mut license_candidates = vec![workspace_root.join(".godeep").join("seat-license.json")];
        if let Some(home) = user_home_dir() {
            license_candidates.push(home.join(".godeep").join("seat-license.json"));
        }
        for path in license_candidates {
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            if let Ok(lic) = serde_json::from_str::<SignedSeatLicense>(&raw) {
                state.license = Some(lic);
                break;
            }
        }

        state
    }

    /// Enforce provider allowlist if an organization policy is active.
    pub fn check_provider(&self, provider: &str) -> Result<(), OrgPackError> {
        if let Some(policy) = &self.policy {
            if !policy.is_provider_allowed(provider) {
                return Err(OrgPackError::ProviderBlocked(provider.to_string()));
            }
        }
        Ok(())
    }

    /// Return a concise status label for CLI and UI status bars.
    pub fn summary_label(&self) -> String {
        match (&self.policy, &self.license) {
            (Some(p), Some(l)) => format!("{} ({})", p.org_name, l.subject_email),
            (Some(p), None) => format!("{} (unlicensed)", p.org_name),
            (None, _) => "Personal (no org-pack.toml)".to_string(),
        }
    }

    /// Check whether the loaded seat license is currently unexpired.
    pub fn is_license_unexpired(&self) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.license.as_ref().is_some_and(|l| l.expires_unix > now)
    }
}

/// Starter `org-pack.toml` template for teams adopting GoDeep.
pub const STARTER_ORG_PACK_TOML: &str = r#"# GoDeep Organization Policy Bundle (v0.5)
org_id = "acme-eng"
org_name = "Acme Engineering"
allowed_providers = ["ollama", "llama_cpp", "openai", "anthropic", "gemini"]
allowed_email_domains = ["acme.dev"]
allow_telemetry = false
require_license = false
oidc_issuer = "https://auth.acme.dev"
oidc_client_id = "godeep-desktop"
"#;

fn parse_toml_string(val: &str) -> String {
    val.trim().trim_matches('"').trim_matches('\'').to_string()
}

fn parse_toml_string_array(val: &str) -> Vec<String> {
    let inner = val.trim().trim_start_matches('[').trim_end_matches(']');
    inner
        .split(',')
        .map(parse_toml_string)
        .filter(|s| !s.is_empty())
        .collect()
}

fn url_encode_minimal(s: &str) -> String {
    s.replace('%', "%25")
        .replace(':', "%3A")
        .replace('/', "%2F")
        .replace(' ', "%20")
}

fn user_home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_org_pack_toml_and_enforces_provider_allowlist() {
        let policy = parse_org_pack_toml(STARTER_ORG_PACK_TOML).expect("starter toml parses");
        assert_eq!(policy.org_id, "acme-eng");
        assert_eq!(policy.org_name, "Acme Engineering");
        assert!(policy.is_provider_allowed("ollama"));
        assert!(!policy.is_provider_allowed("unknown-cloud"));
        assert!(policy.is_email_domain_allowed("dev@acme.dev"));
        assert!(!policy.is_email_domain_allowed("dev@gmail.com"));
        assert!(!policy.allow_telemetry);
    }

    #[test]
    fn verifies_signed_seat_license_and_rejects_tampering_or_expiry() {
        let verifier =
            Blake3SeatVerifier::from_secret("top-secret-org-key", Some("acme-eng".into()));
        let mut license = SignedSeatLicense {
            subject_email: "rahul@acme.dev".into(),
            org_id: "acme-eng".into(),
            tier: "enterprise".into(),
            expires_unix: 2_000_000_000,
            signature_hex: String::new(),
        };
        license.signature_hex = verifier.sign(&license);

        assert!(verifier.verify(&license, 1_900_000_000).is_ok());
        assert!(matches!(
            verifier.verify(&license, 2_000_000_001),
            Err(OrgPackError::LicenseExpired(_))
        ));

        let mut tampered = license.clone();
        tampered.subject_email = "attacker@acme.dev".into();
        assert!(matches!(
            verifier.verify(&tampered, 1_900_000_000),
            Err(OrgPackError::InvalidSignature)
        ));
    }

    #[test]
    fn builds_oidc_pkce_authorize_url() {
        let policy = parse_org_pack_toml(STARTER_ORG_PACK_TOML).unwrap();
        let req =
            build_oidc_login_request(&policy, "http://127.0.0.1:41920/callback", "seed-1").unwrap();
        assert!(req.authorize_url.starts_with("https://auth.acme.dev/authorize?"));
        assert!(req.authorize_url.contains("client_id=godeep-desktop"));
        assert!(req.authorize_url.contains("code_challenge_method=S256"));
    }
}
