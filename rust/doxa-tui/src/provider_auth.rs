//! Provider login hints. Claude status comes from its CLI. Codex hints are local.
use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthState {
    Missing,
    Authenticated, // CLI status only; never server verification.
    Unauthenticated,
    TimedOut,
    Unknown,
    Present,
    ApiKey,
    Expired,
    RefreshRequired,
}
impl AuthState {
    pub fn text(self) -> &'static str {
        match self {
            Self::Missing => "CLI not installed",
            Self::Authenticated | Self::Present => {
                "credentials present; server validity unverified"
            }
            Self::Unauthenticated => "not authenticated; sign in via /login",
            Self::TimedOut => "auth status timed out; /setup to retry",
            Self::Unknown => "login unknown or missing; /setup to check",
            Self::ApiKey => "API key configured; validity unverified",
            Self::Expired => "login expired; sign in again via /login",
            Self::RefreshRequired => {
                "access token expired; refresh credential present, recovery unverified"
            }
        }
    }
    pub fn warning(self) -> bool {
        !matches!(self, Self::Present | Self::ApiKey | Self::Authenticated)
    }
}

// Native providers currently emit scrubbed terminal diagnostics rather than
// a common typed auth code. Only recognized failures become static UI hints.
pub(crate) fn rejected(error: &str) -> bool {
    if error.len() > 16 * 1024 {
        return false;
    }
    let error = error.to_ascii_lowercase();
    ["authentication expired", "authentication failed", "authentication unavailable",
        "failed to authenticate", "not authenticated", "not logged in", "invalid api key",
        "invalid authentication", "authentication token is invalid", "401 unauthorized",
        "access token has expired", "access token expired", "oauth session expired", "login expired",
        "refresh token has expired", "refresh token was already used", "refresh token has already been used",
        "refresh token was revoked", "access token could not be refreshed. please log out and sign in again",
        "access token could not be refreshed because you have since logged out or signed in to another account"]
        .iter().any(|reason|error.contains(reason))
}

/// Existing Codex history records prove a previous rejection, not that it is
/// still current. Successful terminal events are not durably recorded there.
/// Claude assistant prose has no retained auth-error type and is never used.
pub(crate) fn historical_rejection(
    snapshot: &crate::transport::TranscriptSnapshot,
    provider: &str,
) -> bool {
    let Some(id) = snapshot
        .session_id
        .as_deref()
        .filter(|id| doxa_transcript::valid_session_id(id))
    else {
        return false;
    };
    if provider != "codex" || snapshot.bytes.len() > 8 * 1024 * 1024 {
        return false;
    }
    snapshot
        .bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| line.len() <= 64 * 1024)
        .any(|line| {
            let Ok(row) = serde_json::from_slice::<Value>(line) else {
                return false;
            };
            row["type"] == "doxa_provider_error"
                && row["sessionId"].as_str() == Some(id)
                && row["data"]["is_error"] == true
                && row["data"]["error"].as_str().is_some_and(rejected)
        })
}

fn owned(path: &Path) -> Option<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } || meta.len() > 64 * 1024 {
        return None;
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= 64 * 1024).then_some(bytes)
}
fn nonempty(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.trim().is_empty())
}

// The unverified JWT payload supplies an expiry hint only, never authentication proof.
fn jwt_expiry(token: &str) -> Option<u64> {
    if token.len() > 16384 {
        return None;
    }
    let mut parts = token.split('.');
    parts.next()?;
    let payload = parts.next()?;
    parts.next()?;
    if parts.next().is_some() || payload.len() > 8192 {
        return None;
    }
    let mut decoded = Vec::new();
    let (mut bits, mut count) = (0u32, 0u32);
    for byte in payload.bytes() {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(digit);
        count += 6;
        if count >= 8 {
            count -= 8;
            decoded.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    serde_json::from_slice::<Value>(&decoded).ok()?["exp"].as_u64()
}
fn token_state(access: bool, refresh: bool, expiry: Option<u64>, now: u64) -> AuthState {
    if !access {
        return AuthState::Unknown;
    }
    match expiry {
        Some(expiry) if expiry <= now => {
            if refresh {
                AuthState::RefreshRequired
            } else {
                AuthState::Expired
            }
        }
        Some(_) if access => AuthState::Present,
        _ => AuthState::Unknown,
    }
}
fn codex_metadata(value: &Value, now: u64) -> AuthState {
    let mode = value["auth_mode"].as_str();
    if nonempty(&value["OPENAI_API_KEY"])
        && (mode.is_none() || matches!(mode, Some("apikey" | "api_key")))
    {
        return AuthState::ApiKey;
    }
    if mode.is_some_and(|mode| {
        !matches!(
            mode,
            "chatgpt" | "chatgptAuthTokens" | "chatgpt_auth_tokens"
        )
    }) {
        return AuthState::Unknown;
    }
    let tokens = &value["tokens"];
    token_state(
        nonempty(&tokens["access_token"]),
        nonempty(&tokens["refresh_token"]),
        tokens["access_token"].as_str().and_then(jwt_expiry),
        now,
    )
}

pub fn local_codex() -> AuthState {
    // Native app-server and `login status` ignore CODEX_API_KEY. An exported
    // OPENAI_API_KEY also does not override the selected ChatGPT login.
    if ["CODEX_ACCESS_TOKEN", "OPENAI_WORKLOAD_IDENTITY_CONTEXT"]
        .into_iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
    {
        return AuthState::Unknown;
    }
    let Some(base) = std::env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex")))
    else { return AuthState::Unknown };
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return AuthState::Unknown;
    };
    local_files(&base.join("auth.json"), &base.join("config.toml"), now.as_secs())
}

fn local_files(path: &Path, config: &Path, now: u64) -> AuthState {
    let mut forced = None;
    if let Some(raw) = owned(config) {
        let Some(parsed) = std::str::from_utf8(&raw)
            .ok()
            .and_then(|raw| raw.parse::<toml::Table>().ok())
        else {
            return AuthState::Unknown;
        };
        // A file may be stale and ignored by an explicitly selected
        // keyring, helper or future store. Never infer that it is active.
        if parsed
            .get("cli_auth_credentials_store")
            .is_some_and(|store| store.as_str() != Some("file"))
        {
            return AuthState::Unknown;
        }
        if parsed.contains_key("profile")
            || parsed
                .get("model_provider")
                .is_some_and(|provider| provider.as_str() != Some("openai"))
            || parsed
                .get("model_providers")
                .and_then(toml::Value::as_table)
                .is_some_and(|providers| providers.contains_key("openai"))
        {
            return AuthState::Unknown;
        }
        if let Some(method) = parsed.get("forced_login_method") {
            forced = match method.as_str() {
                Some("api") => Some(false),
                Some("chatgpt") => Some(true),
                _ => return AuthState::Unknown,
            };
        }
    } else if !matches!(std::fs::symlink_metadata(config),Err(error) if error.kind()==std::io::ErrorKind::NotFound)
    {
        return AuthState::Unknown;
    }
    let Some(raw) = owned(path) else {
        return AuthState::Unknown;
    };
    let Some(value) = serde_json::from_slice::<Value>(&raw).ok() else {
        return AuthState::Unknown;
    };
    let state = codex_metadata(&value, now);
    if matches!(forced, Some(true)) && state == AuthState::ApiKey
        || matches!(forced, Some(false)) && state != AuthState::ApiKey
    {
        AuthState::Unknown
    } else {
        state
    }
}

pub fn snapshot(cached_claude: Option<AuthState>) -> [(&'static str, AuthState); 2] {
    let codex = if crate::launch::executable(Path::new("codex")).is_ok() {
        local_codex()
    } else {
        AuthState::Missing
    };
    [
        ("claude", cached_claude.unwrap_or_else(|| {
            crate::operations::claude_status(std::time::Duration::from_secs(1))
        })),
        ("codex", codex),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn native_refresh_rejections_and_wrapped_claude_login_failures_are_recognized() {
        for error in [
            "Claude session unavailable: Claude authentication expired or was rejected. Open /setup and log in to Claude, or run `doxa auth login claude`, then retry.",
            "Claude provider error: Login expired · Please run /login",
            "Your access token could not be refreshed because your refresh token has expired. Please log out and sign in again.",
            "Your access token could not be refreshed because your refresh token was already used. Please log out and sign in again.",
            "Your refresh token has already been used to generate a new access token. Please try signing in again.",
            "Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again.",
        ] {assert!(rejected(error),"{error}");}
    }
    #[test]
    fn history_rejection_uses_only_bound_native_error_records_not_assistant_prose() {
        let row = json!({"type":"doxa_provider_error","sessionId":"retained","data":{"is_error":true,"error":"Your access token has expired"}});
        let snapshot = |row: &Value| crate::transport::TranscriptSnapshot {
            session_id: Some("retained".into()),
            bytes: serde_json::to_vec(row).unwrap(),
            ..Default::default()
        };
        assert!(historical_rejection(&snapshot(&row), "codex"));
        assert!(!historical_rejection(&snapshot(&row), "claude"));
        let mut foreign = row.clone();
        foreign["sessionId"] = json!("other");
        assert!(!historical_rejection(&snapshot(&foreign), "codex"));
        let mut archive = snapshot(&row);
        archive.session_id = None;
        assert!(!historical_rejection(&archive, "codex"));
        let mut prose = row.clone();
        prose["type"] = json!("assistant");
        assert!(!historical_rejection(&snapshot(&prose), "codex"));
        let mut unrelated = row;
        unrelated["data"]["error"] = json!("Quota exhausted");
        assert!(!historical_rejection(&snapshot(&unrelated), "codex"));
    }
    #[test]
    fn codex_access_expiry_and_api_keys_are_separate() {
        // eyJleHAiOjEwMH0 is {"exp":100}; no signature or server validation implied.
        let value = json!({"auth_mode":"chatgpt","tokens":{"access_token":"a.eyJleHAiOjEwMH0.c","refresh_token":"r"}});
        assert_eq!(codex_metadata(&value, 101), AuthState::RefreshRequired);
        assert_eq!(codex_metadata(&value, 99), AuthState::Present);
        assert_eq!(
            codex_metadata(
                &json!({"auth_mode":"apikey","OPENAI_API_KEY":"private"}),
                101
            ),
            AuthState::ApiKey
        );
        assert_eq!(
            codex_metadata(&json!({"tokens":{"access_token":"opaque"}}), 101),
            AuthState::Unknown
        );
    }
    #[test]
    fn metadata_read_never_blocks_on_fifo_or_follows_secret_symlink() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials");
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(owned(&path).is_none());
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("/not-a-credential", &path).unwrap();
        assert!(owned(&path).is_none());
    }
    #[test]
    fn missing_malformed_or_non_file_store_cannot_look_authenticated_from_stale_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("auth.json");
        let config = dir.path().join("config.toml");
        assert_eq!(
            local_files(&auth, &config, 99),
            AuthState::Unknown
        );
        std::fs::write(
            &auth,
            br#"{"tokens":{"access_token":"a.eyJleHAiOjEwMH0.c"}}"#,
        )
        .unwrap();
        assert_eq!(
            local_files(&auth, &config, 99),
            AuthState::Present
        );
        for setting in [
            "cli_auth_credentials_store = 'keyring'",
            "cli_auth_credentials_store = 'auto'",
            "cli_auth_credentials_store = 7",
            "invalid = [",
        ] {
            std::fs::write(&config, setting).unwrap();
            assert_eq!(
                local_files(&auth, &config, 99),
                AuthState::Unknown,
                "{setting}"
            );
        }
        std::fs::write(&config, "cli_auth_credentials_store = 'file'").unwrap();
        assert_eq!(
            local_files(&auth, &config, 99),
            AuthState::Present
        );
    }
    #[test]
    fn codex_forced_api_mode_ignores_expired_subscription_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("auth.json");
        let config = dir.path().join("config.toml");
        std::fs::write(&auth,br#"{"auth_mode":"chatgpt","tokens":{"access_token":"a.eyJleHAiOjEwMH0.c","refresh_token":"r"}}"#).unwrap();
        std::fs::write(&config, "forced_login_method = 'chatgpt'").unwrap();
        assert_eq!(local_files(&auth, &config, 101), AuthState::RefreshRequired);
        std::fs::write(&config, "forced_login_method = 'api'").unwrap();
        assert_eq!(local_files(&auth, &config, 101), AuthState::Unknown);
    }
}
