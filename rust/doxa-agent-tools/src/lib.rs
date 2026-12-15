//! Isolation-aware tools for native DOXA API engines (DeepSeek & GLM).
//!
//! Filesystem access stays confined under a workspace directory fd, shell
//! execution uses sanitized host or container isolation, and network tools
//! obey `Profile` and SSRF boundaries.

pub mod fs;
pub mod github;
pub mod net;
pub mod output;
pub mod shell;

use doxa_isolation::Profile;
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

pub type ScrubFn<'a> = &'a (dyn Fn(&str) -> Result<String, ()> + Sync);

/// Configured tool preset resolved once from `DOXA_VENDOR_TOOLS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VendorToolset {
    Default,
    LegacyWorkspaceRead,
    None,
}

impl VendorToolset {
    pub fn parse_env(value: Option<&str>) -> Result<Self, &'static str> {
        match value {
            None | Some("") => Ok(Self::Default),
            Some("none") => Ok(Self::None),
            Some("workspace-read") => Ok(Self::LegacyWorkspaceRead),
            Some(_) => Err("DOXA_VENDOR_TOOLS must be unset, none, or workspace-read"),
        }
    }
}

/// Native vendor permission mode for DeepSeek and GLM sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionMode {
    Default,
    Auto,
}

impl PermissionMode {
    pub fn parse(mode: &str) -> Option<Self> {
        match mode {
            "default" => Some(Self::Default),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Auto => "auto",
        }
    }
}

/// Security classification of a tool request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolClass {
    WorkspaceReadOnly,
    FileWrite,
    Shell,
    WebFetch,
    GitHubRead,
    GitHubWrite,
    Peer,
    Lore,
    Spawn,
    ExternalMcp,
}

/// Gate decision produced by policy evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Run,
    Ask {
        title: String,
        grant_key: Option<String>,
        summary: String,
    },
    Deny {
        reason: String,
    },
}

/// Per-turn immutable snapshot of the active isolation context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolationSnapshot {
    pub profile: Profile,
    pub generation: u64,
    pub workspace: PathBuf,
    pub logical_cwd: PathBuf,
    pub pinned_github_repo: Option<String>,
}

/// Normalized tool execution result ready for provider continuation and events.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolOutcome {
    pub is_error: bool,
    pub summary: String,
    pub body: Value,
    pub detail: Option<String>,
    pub failure_category: Option<&'static str>,
}

impl ToolOutcome {
    pub fn err(summary: impl Into<String>, body: Value, failure_category: Option<&'static str>) -> Self {
        Self {
            is_error: true,
            summary: summary.into(),
            body,
            detail: None,
            failure_category,
        }
    }
}

/// Unscrubbed shell command output returned by a host or container runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawShellOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
}

/// Shell command invocation request.
#[derive(Clone, Debug)]
pub struct ShellRequest {
    pub command: String,
    pub timeout_ms: Option<u64>,
    pub cancel: Arc<AtomicBool>,
}

/// Execution backend for `Bash` (native sanitized host or container worker).
pub trait ShellRunner: Send + Sync {
    fn run<'a>(&'a self, request: &'a ShellRequest) -> BoxFuture<'a, Result<RawShellOutput, String>>;
}

/// Parse an integer timeout or cap from OpenAI-style arguments.
pub fn as_opt_usize(args: &Map<String, Value>, key: &str) -> Option<usize> {
    args.get(key).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok())
}

/// Build the OpenAI-compatible coding tool definitions permitted by `profile` and `toolset`.
pub fn definitions(profile: Profile, toolset: VendorToolset) -> Vec<Value> {
    match toolset {
        VendorToolset::None => Vec::new(),
        VendorToolset::LegacyWorkspaceRead => fs::legacy_definitions(),
        VendorToolset::Default => match profile {
            Profile::DockerHardened => Vec::new(),
            Profile::DockerOffline => {
                let mut rows = fs::coding_definitions();
                rows.push(shell::bash_definition());
                rows
            }
            Profile::Native | Profile::DockerOpen => {
                let mut rows = fs::coding_definitions();
                rows.push(shell::bash_definition());
                rows.push(net::webfetch_definition());
                rows.push(github::github_definition());
                rows
            }
        },
    }
}
