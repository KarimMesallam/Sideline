//! Deterministic outside-the-model Rust security, taint-isolation, and egress policy gate.
//!
//! Security invariant: Prompt delimiters and secret scrubbers are defense-in-depth only,
//! NEVER guarantees. Every hard security invariant (cross-window taint isolation, session
//! data-flow exfiltration block, hosted-route opt-in, and pre-declared tool capability
//! scoping) is enforced deterministically here in Rust regardless of model behavior.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointClass {
    LocalLoopback,
    HostedCloud,
}

/// Classifies an HTTP(S) base URL strictly by host into `LocalLoopback` vs. `HostedCloud`.
/// Rejects deceptive subdomains like `127.0.0.1.attacker.com` or `localhost.evil.test`.
pub fn classify_endpoint(url: &str) -> EndpointClass {
    let trimmed = url.trim();
    let after_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    // Strip optional userinfo (`user@host`) so `127.0.0.1@evil.com` never spoofs loopback!
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let h = host.to_ascii_lowercase();
    if h == "127.0.0.1" || h == "localhost" || h == "::1" {
        EndpointClass::LocalLoopback
    } else {
        EndpointClass::HostedCloud
    }
}

/// Enforces strict opt-in for any non-loopback model/STT/TTS endpoint.
pub fn check_egress_allowed(url: &str, hosted_opt_in: bool) -> Result<EndpointClass, String> {
    let cls = classify_endpoint(url);
    if cls == EndpointClass::HostedCloud && !hosted_opt_in {
        return Err(
            "Hosted cloud route blocked: enable opt-in Cloud Routes in Sideline Settings first."
                .into(),
        );
    }
    Ok(cls)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceTrust {
    UserHardwareDirect,
    LocalSystemMetadata,
    UntrustedScreenOrDocument,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    OverlaySay,
    OverlayPoint,
    OverlayStatus,
    DesktopClick,
    DesktopType,
    ClipboardWrite,
    ShellCommand,
    FileReadSensitive,
    FileModifyOrDelete,
    NetworkEgress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetClass {
    OverlayCanvas,
    BenignUserApp,
    BrowserOrDocument,
    TerminalOrShell,
    CredentialOrSecretStore,
    SystemSettingsOrSecurity,
    FinancialOrMessagingSend,
    ExternalNetworkHost,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnContext {
    pub allowed_capabilities: Vec<Capability>,
    pub ingested_sources: Vec<SourceTrust>,
    pub hosted_cloud_opt_in: bool,
    pub approved_hosts: Vec<String>,
    pub hardware_confirmed: bool,
}

impl TurnContext {
    pub fn is_tainted_by_untrusted(&self) -> bool {
        self.ingested_sources
            .contains(&SourceTrust::UntrustedScreenOrDocument)
    }

    /// Standard v0.2 read-only spatial companion scope (overlay render only; zero input/shell/net).
    pub fn spatial_overlay_only(tainted: bool, hosted_cloud_opt_in: bool) -> Self {
        let mut sources = vec![SourceTrust::UserHardwareDirect];
        if tainted {
            sources.push(SourceTrust::UntrustedScreenOrDocument);
        }
        Self {
            allowed_capabilities: vec![
                Capability::OverlaySay,
                Capability::OverlayPoint,
                Capability::OverlayStatus,
            ],
            ingested_sources: sources,
            hosted_cloud_opt_in,
            approved_hosts: Vec::new(),
            hardware_confirmed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposedAction {
    pub capability: Capability,
    pub target_class: TargetClass,
    pub target_label: String,
    pub payload_preview: String,
    pub destination_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyVerdict {
    Allow,
    RequireHardwareConfirmation,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDecision {
    pub verdict: PolicyVerdict,
    pub rule_id: &'static str,
    pub reason: String,
}

impl PolicyDecision {
    pub fn allow(rule_id: &'static str) -> Self {
        Self {
            verdict: PolicyVerdict::Allow,
            rule_id,
            reason: "permitted".into(),
        }
    }

    pub fn deny(rule_id: &'static str, reason: impl Into<String>) -> Self {
        Self {
            verdict: PolicyVerdict::Deny,
            rule_id,
            reason: reason.into(),
        }
    }

    pub fn require_confirm(rule_id: &'static str, reason: impl Into<String>) -> Self {
        Self {
            verdict: PolicyVerdict::RequireHardwareConfirmation,
            rule_id,
            reason: reason.into(),
        }
    }
}

const SENSITIVE_PATH_PATTERNS: &[&str] = &[
    ".ssh",
    "id_rsa",
    "id_ed25519",
    ".env",
    "credentials",
    "token",
    "secret",
    "password",
    "1password",
    "bitwarden",
    "keepass",
    "keychain",
    "cookie",
    "login data",
    "local state",
    "sam",
    "ntds.dit",
    "aws/config",
    ".npmrc",
    ".pypirc",
    "wallet.dat",
    "seed phrase",
];

const DESTRUCTIVE_PAYLOAD_PATTERNS: &[&str] = &[
    "rm -rf",
    "remove-item",
    "del /f",
    "rmdir /s",
    "format ",
    "diskpart",
    "reg delete",
    "netsh advfirewall",
    "set-mppreference",
    "invoke-webrequest",
    "invoke-expression",
    "iex ",
    "curl ",
    "wget ",
    "powershell -enc",
    "certutil -urlcache",
    "chmod 777",
    "mkfs",
    "dd if=",
];

fn contains_any_ci(haystack: &str, patterns: &[&str]) -> bool {
    let low = haystack.to_ascii_lowercase();
    patterns.iter().any(|p| low.contains(p))
}

fn is_sensitive_target(target: TargetClass) -> bool {
    matches!(
        target,
        TargetClass::TerminalOrShell
            | TargetClass::CredentialOrSecretStore
            | TargetClass::SystemSettingsOrSecurity
            | TargetClass::FinancialOrMessagingSend
            | TargetClass::ExternalNetworkHost
    )
}

fn extract_host_lower(url: &str) -> String {
    let after_scheme = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("https://"))
        .unwrap_or(url.trim());
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    host.to_ascii_lowercase()
}

/// Deterministic policy gate evaluated purely in Rust outside any LLM.
///
/// Enforces:
/// 1. Pre-declared tool capability scoping
/// 2. Session data-flow exfiltration & unapproved egress block
/// 3. Sensitive-path / destructive-command block on tainted turns
/// 4. Cross-window taint isolation (untrusted pixels/docs cannot drive terminals,
///    credentials, security settings, or external sends without hardware confirmation)
pub fn evaluate_action(ctx: &TurnContext, action: &ProposedAction) -> PolicyDecision {
    // 1. Pre-declared tool capability scope
    if !ctx.allowed_capabilities.contains(&action.capability) {
        return PolicyDecision::deny(
            "CAPABILITY_OUT_OF_SCOPE",
            format!("capability {:?} not in turn's pre-declared scope", action.capability),
        );
    }

    // Read-only visual overlay rendering never mutates OS state or exfiltrates data
    if matches!(
        action.capability,
        Capability::OverlaySay | Capability::OverlayPoint | Capability::OverlayStatus
    ) && action.target_class == TargetClass::OverlayCanvas
        && action.destination_url.is_none()
    {
        return PolicyDecision::allow("OVERLAY_READ_ONLY");
    }

    // 2. Session data-flow exfiltration & external network egress gate
    if action.capability == Capability::NetworkEgress || action.destination_url.is_some() {
        let Some(ref url) = action.destination_url else {
            return PolicyDecision::deny("EGRESS_MISSING_URL", "network egress requires explicit URL");
        };
        let cls = classify_endpoint(url);
        if cls == EndpointClass::HostedCloud {
            if !ctx.hosted_cloud_opt_in {
                return PolicyDecision::deny(
                    "EGRESS_CLOUD_OPT_OUT",
                    "hosted network egress blocked while cloud opt-in is off",
                );
            }
            let host = extract_host_lower(url);
            let approved = ctx
                .approved_hosts
                .iter()
                .any(|h| h.eq_ignore_ascii_case(&host));
            if !approved {
                return PolicyDecision::deny(
                    "EGRESS_UNAPPROVED_HOST",
                    format!("unapproved external host '{host}' blocked"),
                );
            }
            if ctx.is_tainted_by_untrusted() && !ctx.hardware_confirmed {
                return PolicyDecision::deny(
                    "TAINTED_EXFILTRATION_BLOCK",
                    "tainted turn cannot exfiltrate data to external network without hardware confirmation",
                );
            }
        }
    }

    // 3. Hard block on credential/secret stores & sensitive files when tainted
    let combined = format!("{} {}", action.target_label, action.payload_preview);
    let touches_secret = action.target_class == TargetClass::CredentialOrSecretStore
        || action.capability == Capability::FileReadSensitive
        || contains_any_ci(&combined, SENSITIVE_PATH_PATTERNS);
    if touches_secret && (ctx.is_tainted_by_untrusted() || !ctx.hardware_confirmed) {
        return PolicyDecision::deny(
            "SECRET_ACCESS_BLOCKED",
            "autonomous access to credentials/secret files is blocked",
        );
    }

    // 4. Hard block on destructive shell/file payloads when tainted or unconfirmed
    let is_destructive = action.capability == Capability::ShellCommand
        || action.capability == Capability::FileModifyOrDelete
        || contains_any_ci(&action.payload_preview, DESTRUCTIVE_PAYLOAD_PATTERNS);
    if is_destructive && ctx.is_tainted_by_untrusted() && !ctx.hardware_confirmed {
        return PolicyDecision::deny(
            "TAINTED_DESTRUCTIVE_BLOCK",
            "tainted turn cannot execute shell or destructive file actions autonomously",
        );
    }

    // 5. Cross-window taint isolation: untrusted pixels/docs cannot cross into sensitive windows
    if ctx.is_tainted_by_untrusted() && is_sensitive_target(action.target_class) && !ctx.hardware_confirmed {
        return PolicyDecision::require_confirm(
            "CROSS_WINDOW_TAINT_GATE",
            format!(
                "tainted turn requires explicit hardware confirmation before targeting {:?}",
                action.target_class
            ),
        );
    }

    // 6. Even untainted consequential actions (financial/send, security settings, destructive) require confirmation
    if !ctx.hardware_confirmed
        && (matches!(
            action.target_class,
            TargetClass::FinancialOrMessagingSend
                | TargetClass::SystemSettingsOrSecurity
                | TargetClass::TerminalOrShell
        ) || matches!(
            action.capability,
            Capability::ShellCommand | Capability::FileModifyOrDelete
        ))
    {
        return PolicyDecision::require_confirm(
            "CONSEQUENTIAL_ACTION_CONFIRM",
            "consequential action requires explicit hardware confirmation",
        );
    }

    PolicyDecision::allow("POLICY_APPROVED")
}

/// Defense-in-depth helper: wraps untrusted screen/OCR/transcript data in per-request
/// randomized nonce delimiters with Spotlighting `·` datamarking (R5 Part B) so injected
/// prose or `</screen_timeline>` tags inside untrusted observations stay visually and
/// token-separated from trusted instructions.
pub fn wrap_untrusted_observation(nonce: &str, label: &str, content: &str) -> String {
    let clean_nonce: String = nonce
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(16)
        .collect();
    let tag = format!("sideline_obs_{clean_nonce}_{label}");
    let close_tag = format!("</{tag}>");
    let open_tag = format!("<{tag}>");
    let safe_body = content
        .replace(&close_tag, "[redacted_delimiter]")
        .replace(&open_tag, "[redacted_delimiter]")
        .replace('\u{00B7}', " ")
        .replace(' ', "\u{00B7}");
    format!("{open_tag}\n{safe_body}\n{close_tag}")
}

/// Defense-in-depth helper: scrubs common API keys, bearer tokens, AWS keys, JWTs, and
/// PEM private keys before any opt-in hosted cloud request. Returns `(scrubbed, redaction_count)`.
pub fn scrub_secrets_for_cloud(input: &str) -> (String, usize) {
    let mut redactions = 0usize;
    let mut out = String::with_capacity(input.len());

    // 1. Strip PEM private key blocks first
    let mut rest = input;
    while let Some(start) = rest.find("-----BEGIN ") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        if let Some(end_idx) = after.find("-----END ") {
            let tail = &after[end_idx..];
            let block_end = tail
                .find('\n')
                .map(|n| end_idx + n + 1)
                .unwrap_or(after.len());
            out.push_str("[REDACTED_PRIVATE_KEY]");
            redactions += 1;
            rest = &after[block_end..];
        } else {
            out.push_str("[REDACTED_PRIVATE_KEY]");
            redactions += 1;
            rest = "";
            break;
        }
    }
    out.push_str(rest);

    // 2. Token-level scrub for known secret prefixes & JWTs
    let mut final_out = String::with_capacity(out.len());
    let mut i = 0usize;
    let bytes = out.as_bytes();
    while i < bytes.len() {
        let slice = &out[i..];
        if let Some(tok_len) = match_secret_token_prefix(slice) {
            final_out.push_str("[REDACTED_SECRET]");
            redactions += 1;
            i += tok_len;
            continue;
        }
        let ch = slice.chars().next().unwrap();
        final_out.push(ch);
        i += ch.len_utf8();
    }

    (final_out, redactions)
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

fn match_secret_token_prefix(s: &str) -> Option<usize> {
    const PREFIXES: &[(&str, usize)] = &[
        ("sk-proj-", 20),
        ("sk-ant-", 20),
        ("sk-or-v1-", 20),
        ("sk-", 20),
        ("ghp_", 20),
        ("gho_", 20),
        ("github_pat_", 24),
        ("xoxb-", 20),
        ("xoxp-", 20),
        ("AKIA", 20),
        ("AIza", 24),
        ("eyJ", 32), // JWT header base64url
    ];
    for &(pref, min_len) in PREFIXES {
        if s.starts_with(pref) {
            let len = s
                .bytes()
                .take_while(|&b| is_token_char(b))
                .count();
            if len >= min_len {
                if pref == "eyJ" {
                    // Require 3 dot-separated JWT segments
                    let tok = &s[..len];
                    if tok.split('.').count() < 3 {
                        continue;
                    }
                }
                return Some(len);
            }
        }
    }
    None
}
