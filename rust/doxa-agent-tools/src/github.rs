//! Structured GitHub CLI broker with fixed argv mapping and Docker repo pinning.

use crate::{ScrubFn, ToolOutcome};
use doxa_isolation::Profile;
use futures_util::future::BoxFuture;
use serde_json::{json, Map, Value};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command as TokioCommand};
use url::Url;

const GH_TIMEOUT: Duration = Duration::from_secs(60);
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(25);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_CAPTURE_BYTES: usize = 2 * 1024 * 1024;
const MAX_REPO_LEN: usize = 200;
const MAX_TITLE_LEN: usize = 512;
const MAX_BODY_LEN: usize = 64 * 1024;
const MAX_REF_LEN: usize = 256;
const MAX_STATE_LEN: usize = 32;

const SAFE_ENV_ALLOWLIST: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR", "TZ",
];
const GH_AUTH_ENV_ALLOWLIST: &[&str] = &["GH_TOKEN", "GITHUB_TOKEN", "GH_HOST", "GH_CONFIG_DIR"];

const PR_VIEW_JSON_FIELDS: &str = "number,title,state,author,url,baseRefName,headRefName,body,comments,reviews,statusCheckRollup,mergeable,isDraft,createdAt,updatedAt";
const PR_LIST_JSON_FIELDS: &str = "number,title,state,author,url,baseRefName,headRefName,isDraft,createdAt,updatedAt";
const ISSUE_VIEW_JSON_FIELDS: &str = "number,title,state,author,url,body,comments,labels,createdAt,updatedAt";
const ISSUE_LIST_JSON_FIELDS: &str = "number,title,state,author,url,labels,createdAt,updatedAt";
const RUN_VIEW_JSON_FIELDS: &str = "databaseId,displayTitle,name,workflowName,status,conclusion,event,headBranch,headSha,url,createdAt,updatedAt,jobs";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitHubOp {
    PrView,
    PrList,
    PrDiff,
    IssueView,
    IssueList,
    RunView,
    RunLog,
    PrCreate,
    PrComment,
    IssueComment,
}

impl GitHubOp {
    pub fn is_write(self) -> bool {
        matches!(self, Self::PrCreate | Self::PrComment | Self::IssueComment)
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pr_view" => Some(Self::PrView),
            "pr_list" => Some(Self::PrList),
            "pr_diff" => Some(Self::PrDiff),
            "issue_view" => Some(Self::IssueView),
            "issue_list" => Some(Self::IssueList),
            "run_view" => Some(Self::RunView),
            "run_log" => Some(Self::RunLog),
            "pr_create" => Some(Self::PrCreate),
            "pr_comment" => Some(Self::PrComment),
            "issue_comment" => Some(Self::IssueComment),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::PrView => "pr_view",
            Self::PrList => "pr_list",
            Self::PrDiff => "pr_diff",
            Self::IssueView => "issue_view",
            Self::IssueList => "issue_list",
            Self::RunView => "run_view",
            Self::RunLog => "run_log",
            Self::PrCreate => "pr_create",
            Self::PrComment => "pr_comment",
            Self::IssueComment => "issue_comment",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedGitHubCall {
    pub op: GitHubOp,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub base: Option<String>,
    pub head: Option<String>,
    pub state: Option<String>,
    pub limit: Option<u16>,
    pub executable: PathBuf,
}

/// Resolve the GitHub `owner/repo` slug from `git -C <repo_dir> remote get-url origin`.
pub fn resolve_origin_repo_slug(repo_dir: &Path) -> Option<String> {
    if !repo_dir.is_dir() {
        return None;
    }
    let mut cmd = StdCommand::new("git");
    cmd.arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-C")
        .arg(repo_dir)
        .args(["remote", "get-url", "origin"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .env("GIT_TERMINAL_PROMPT", "0");
    for key in SAFE_ENV_ALLOWLIST {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = std::str::from_utf8(&output.stdout).ok()?.trim();
    parse_github_remote_url(raw)
}

fn parse_github_remote_url(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    let path = if raw
        .get(..15)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("git@github.com:"))
    {
        raw[15..].to_owned()
    } else {
        let parsed = Url::parse(raw).ok()?;
        let host = parsed.host_str()?;
        if !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return None;
        }
        match parsed.scheme() {
            "https" => {}
            "ssh" if parsed.username().is_empty() || parsed.username() == "git" => {}
            _ => return None,
        }
        parsed.path().trim_start_matches('/').to_owned()
    };
    let trimmed = path.strip_suffix('/').unwrap_or(&path);
    let slug = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    validate_repo_slug(slug).ok()?;
    Some(slug.to_owned())
}

fn validate_repo_slug(slug: &str) -> Result<(), String> {
    if slug.is_empty() || slug.len() > MAX_REPO_LEN || slug.chars().any(char::is_control) {
        return Err("invalid GitHub repository slug".to_owned());
    }
    let (owner, repo) = slug
        .split_once('/')
        .ok_or_else(|| "GitHub repository must be formatted as owner/repo".to_owned())?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return Err("GitHub repository must be formatted as owner/repo".to_owned());
    }
    if owner == "." || owner == ".." || repo == "." || repo == ".." {
        return Err("GitHub repository slug cannot contain dot segments".to_owned());
    }
    if owner.starts_with('-') || repo.starts_with('-') {
        return Err("GitHub repository slug cannot start with '-'".to_owned());
    }
    let is_slug_byte = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    if !owner.bytes().all(is_slug_byte) || !repo.bytes().all(is_slug_byte) {
        return Err("GitHub repository slug contains unsupported characters".to_owned());
    }
    Ok(())
}

/// Validate and normalize GitHub CLI tool arguments against isolation policy.
pub fn parse_github_call(
    args: &Map<String, Value>,
    profile: Profile,
    pinned_repo: Option<&str>,
) -> Result<ParsedGitHubCall, String> {
    if !matches!(profile, Profile::Native | Profile::DockerOpen) {
        return Err("GitHub tool is unavailable in offline or hardened isolation".to_owned());
    }
    for key in args.keys() {
        if !matches!(
            key.as_str(),
            "op" | "repo" | "number" | "title" | "body" | "base" | "head" | "state" | "limit"
        ) {
            return Err(format!("unexpected GitHub argument: {key}"));
        }
    }

    let op_raw = args
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| "op string is required".to_owned())?;
    let op = GitHubOp::parse(op_raw)
        .ok_or_else(|| format!("unsupported GitHub op: {op_raw}"))?;

    let args_repo = parse_opt_string(args, "repo")?;
    if let Some(repo) = &args_repo {
        validate_repo_slug(repo)?;
    }

    let number = parse_opt_number(args)?;
    let limit = parse_opt_limit(args)?;
    let title = parse_opt_bounded_string(args, "title", MAX_TITLE_LEN, false, false)?;
    let body = parse_opt_bounded_string(args, "body", MAX_BODY_LEN, true, false)?;
    let base = parse_opt_bounded_string(args, "base", MAX_REF_LEN, false, true)?;
    let head = parse_opt_bounded_string(args, "head", MAX_REF_LEN, false, true)?;
    let state = parse_opt_state(args, op)?;

    if let Some(ref b) = base {
        if b.contains("..") {
            return Err("base branch ref cannot contain '..'".to_owned());
        }
    }
    if let Some(ref h) = head {
        if h.contains("..") {
            return Err("head branch ref cannot contain '..'".to_owned());
        }
    }

    validate_required_params(op, number, title.as_deref(), body.as_deref())?;

    let repo = resolve_bound_repo(profile, args_repo, pinned_repo)?;

    Ok(ParsedGitHubCall {
        op,
        repo: Some(repo),
        number,
        title,
        body,
        base,
        head,
        state,
        limit,
        executable: PathBuf::from("gh"),
    })
}

fn parse_opt_string(args: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    let s = value
        .as_str()
        .ok_or_else(|| format!("{key} must be a string"))?;
    Ok(Some(s.to_owned()))
}

fn parse_opt_bounded_string(
    args: &Map<String, Value>,
    key: &str,
    max_len: usize,
    allow_multiline: bool,
    reject_whitespace: bool,
) -> Result<Option<String>, String> {
    let Some(s) = parse_opt_string(args, key)? else {
        return Ok(None);
    };
    if s.trim().is_empty() || s.len() > max_len {
        return Err(format!("{key} must be non-empty and at most {max_len} bytes"));
    }
    if s.starts_with('-') {
        return Err(format!("{key} must not start with '-'"));
    }
    let bad_control = if allow_multiline {
        s.chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    } else {
        s.chars().any(char::is_control)
    };
    if bad_control {
        return Err(format!("{key} must not contain control characters"));
    }
    if reject_whitespace && s.chars().any(char::is_whitespace) {
        return Err(format!("{key} must not contain whitespace"));
    }
    Ok(Some(s))
}

fn parse_opt_state(args: &Map<String, Value>, op: GitHubOp) -> Result<Option<String>, String> {
    let Some(state) = parse_opt_bounded_string(args, "state", MAX_STATE_LEN, false, true)? else {
        return Ok(None);
    };
    let valid = match op {
        GitHubOp::IssueList => matches!(state.as_str(), "open" | "closed" | "all"),
        _ => matches!(state.as_str(), "open" | "closed" | "merged" | "all"),
    };
    if !valid {
        return Err(format!("invalid GitHub state filter: {state}"));
    }
    Ok(Some(state))
}

fn parse_opt_number(args: &Map<String, Value>) -> Result<Option<u64>, String> {
    let Some(value) = args.get("number") else {
        return Ok(None);
    };
    let n = value
        .as_u64()
        .filter(|&n| n >= 1)
        .ok_or_else(|| "number must be a positive integer >= 1".to_owned())?;
    Ok(Some(n))
}

fn parse_opt_limit(args: &Map<String, Value>) -> Result<Option<u16>, String> {
    let Some(value) = args.get("limit") else {
        return Ok(None);
    };
    let n = value
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|&n| (1..=100).contains(&n))
        .ok_or_else(|| "limit must be an integer between 1 and 100".to_owned())?;
    Ok(Some(n))
}

fn validate_required_params(
    op: GitHubOp,
    number: Option<u64>,
    title: Option<&str>,
    body: Option<&str>,
) -> Result<(), String> {
    match op {
        GitHubOp::PrView
        | GitHubOp::PrDiff
        | GitHubOp::IssueView
        | GitHubOp::RunView
        | GitHubOp::RunLog => {
            if number.is_none() {
                return Err(format!("{} requires number", op.as_str()));
            }
        }
        GitHubOp::PrCreate => {
            if title.is_none() || body.is_none() {
                return Err("pr_create requires title and body".to_owned());
            }
        }
        GitHubOp::PrComment | GitHubOp::IssueComment => {
            if number.is_none() || body.is_none() {
                return Err(format!("{} requires number and body", op.as_str()));
            }
        }
        GitHubOp::PrList | GitHubOp::IssueList => {}
    }
    Ok(())
}

fn resolve_bound_repo(
    profile: Profile,
    args_repo: Option<String>,
    pinned_repo: Option<&str>,
) -> Result<String, String> {
    if let Some(pinned) = pinned_repo {
        validate_repo_slug(pinned)?;
    }
    match profile {
        Profile::DockerOpen => {
            let pinned = pinned_repo.ok_or_else(|| {
                "docker-open isolation requires a pinned GitHub repository".to_owned()
            })?;
            if let Some(ref provided) = args_repo {
                if !provided.eq_ignore_ascii_case(pinned) {
                    return Err(format!(
                        "repo {provided} does not match pinned session repository {pinned}"
                    ));
                }
            }
            Ok(pinned.to_owned())
        }
        Profile::Native => args_repo
            .or_else(|| pinned_repo.map(str::to_owned))
            .ok_or_else(|| "repository slug is required".to_owned()),
        Profile::DockerOffline | Profile::DockerHardened => {
            Err("GitHub tool is unavailable in offline or hardened isolation".to_owned())
        }
    }
}

/// Build the fixed `gh` CLI argument vector for a validated `ParsedGitHubCall`.
pub fn build_gh_argv(parsed: &ParsedGitHubCall) -> Vec<String> {
    let mut argv = Vec::new();
    match parsed.op {
        GitHubOp::PrView => {
            argv.extend(["pr".into(), "view".into()]);
            if let Some(num) = parsed.number {
                argv.push(num.to_string());
            }
            push_repo(&mut argv, parsed.repo.as_deref());
            argv.extend(["--json".into(), PR_VIEW_JSON_FIELDS.into()]);
        }
        GitHubOp::PrList => {
            argv.extend(["pr".into(), "list".into()]);
            push_repo(&mut argv, parsed.repo.as_deref());
            if let Some(ref state) = parsed.state {
                argv.extend(["--state".into(), state.clone()]);
            }
            if let Some(limit) = parsed.limit {
                argv.extend(["--limit".into(), limit.to_string()]);
            }
            argv.extend(["--json".into(), PR_LIST_JSON_FIELDS.into()]);
        }
        GitHubOp::PrDiff => {
            argv.extend(["pr".into(), "diff".into()]);
            if let Some(num) = parsed.number {
                argv.push(num.to_string());
            }
            push_repo(&mut argv, parsed.repo.as_deref());
            argv.extend(["--color".into(), "never".into()]);
        }
        GitHubOp::IssueView => {
            argv.extend(["issue".into(), "view".into()]);
            if let Some(num) = parsed.number {
                argv.push(num.to_string());
            }
            push_repo(&mut argv, parsed.repo.as_deref());
            argv.extend(["--json".into(), ISSUE_VIEW_JSON_FIELDS.into()]);
        }
        GitHubOp::IssueList => {
            argv.extend(["issue".into(), "list".into()]);
            push_repo(&mut argv, parsed.repo.as_deref());
            if let Some(ref state) = parsed.state {
                argv.extend(["--state".into(), state.clone()]);
            }
            if let Some(limit) = parsed.limit {
                argv.extend(["--limit".into(), limit.to_string()]);
            }
            argv.extend(["--json".into(), ISSUE_LIST_JSON_FIELDS.into()]);
        }
        GitHubOp::RunView => {
            argv.extend(["run".into(), "view".into()]);
            if let Some(num) = parsed.number {
                argv.push(num.to_string());
            }
            push_repo(&mut argv, parsed.repo.as_deref());
            argv.extend(["--json".into(), RUN_VIEW_JSON_FIELDS.into()]);
        }
        GitHubOp::RunLog => {
            argv.extend(["run".into(), "view".into()]);
            if let Some(num) = parsed.number {
                argv.push(num.to_string());
            }
            push_repo(&mut argv, parsed.repo.as_deref());
            argv.push("--log".into());
        }
        GitHubOp::PrCreate => {
            argv.extend(["pr".into(), "create".into()]);
            push_repo(&mut argv, parsed.repo.as_deref());
            if let Some(ref title) = parsed.title {
                argv.extend(["--title".into(), title.clone()]);
            }
            if let Some(ref body) = parsed.body {
                argv.extend(["--body".into(), body.clone()]);
            }
            if let Some(ref base) = parsed.base {
                argv.extend(["--base".into(), base.clone()]);
            }
            if let Some(ref head) = parsed.head {
                argv.extend(["--head".into(), head.clone()]);
            }
        }
        GitHubOp::PrComment => {
            argv.extend(["pr".into(), "comment".into()]);
            if let Some(num) = parsed.number {
                argv.push(num.to_string());
            }
            push_repo(&mut argv, parsed.repo.as_deref());
            if let Some(ref body) = parsed.body {
                argv.extend(["--body".into(), body.clone()]);
            }
        }
        GitHubOp::IssueComment => {
            argv.extend(["issue".into(), "comment".into()]);
            if let Some(num) = parsed.number {
                argv.push(num.to_string());
            }
            push_repo(&mut argv, parsed.repo.as_deref());
            if let Some(ref body) = parsed.body {
                argv.extend(["--body".into(), body.clone()]);
            }
        }
    }
    argv
}

fn push_repo(argv: &mut Vec<String>, repo: Option<&str>) {
    if let Some(repo) = repo {
        argv.extend(["--repo".into(), repo.to_owned()]);
    }
}

/// Execute a validated `ParsedGitHubCall` via the host `gh` CLI with strict env
/// filtering, pre-spawn argument scrub verification, bounded wait, and fail-closed output scrubbing.
pub fn execute_github<'a>(
    parsed: &'a ParsedGitHubCall,
    profile: Profile,
    cancel: &'a AtomicBool,
    scrub: ScrubFn<'a>,
) -> BoxFuture<'a, Result<ToolOutcome, ()>> {
    Box::pin(execute_github_with_timeout(
        parsed, profile, cancel, scrub, GH_TIMEOUT,
    ))
}

async fn execute_github_with_timeout(
    parsed: &ParsedGitHubCall,
    profile: Profile,
    cancel: &AtomicBool,
    scrub: ScrubFn<'_>,
    timeout: Duration,
) -> Result<ToolOutcome, ()> {
    let internet_allowed = matches!(profile, Profile::Native | Profile::DockerOpen)
        && doxa_isolation::task_internet_allowed().unwrap_or(false);
    if !internet_allowed {
        return Ok(ToolOutcome::err(
            "GitHub tool is unavailable in offline or hardened isolation",
            json!({"is_error": true, "error": "github_blocked_isolation"}),
            Some("github_blocked_isolation"),
        ));
    }

    if cancel.load(Ordering::Acquire) {
        return Ok(cancelled_outcome());
    }

    for field in [
        parsed.repo.as_deref(),
        parsed.title.as_deref(),
        parsed.body.as_deref(),
        parsed.base.as_deref(),
        parsed.head.as_deref(),
        parsed.state.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if scrub(field)? != field {
            return Ok(ToolOutcome::err(
                "GitHub arguments contain sensitive material",
                json!({"is_error": true, "error": "argument_scrub_blocked"}),
                Some("github_argument_scrub_blocked"),
            ));
        }
    }

    if let Err(err) = validate_parsed_safety(parsed) {
        let msg = scrub(&err)?;
        return Ok(ToolOutcome::err(
            msg.clone(),
            json!({"is_error": true, "error": msg}),
            Some("github_invalid_arguments"),
        ));
    }

    let argv = build_gh_argv(parsed);
    let mut cmd = TokioCommand::new(&parsed.executable);
    cmd.args(&argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .env_clear();

    for key in SAFE_ENV_ALLOWLIST.iter().chain(GH_AUTH_ENV_ALLOWLIST.iter()) {
        if let Some(val) = std::env::var_os(OsStr::new(key)) {
            cmd.env(key, val);
        }
    }
    cmd.env("GH_PROMPT_DISABLED", "1")
        .env("TERM", "dumb")
        .env("NO_COLOR", "1");

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let msg = scrub(&format!("failed to spawn gh CLI: {err}"))?;
            return Ok(ToolOutcome::err(
                msg.clone(),
                json!({"is_error": true, "error": msg}),
                Some("github_spawn_error"),
            ));
        }
    };

    run_child_bounded(parsed, &mut child, cancel, timeout, scrub).await
}

fn validate_parsed_safety(parsed: &ParsedGitHubCall) -> Result<(), String> {
    let repo = parsed
        .repo
        .as_deref()
        .ok_or_else(|| "repository slug is required".to_owned())?;
    validate_repo_slug(repo)?;
    for field in [
        parsed.title.as_deref(),
        parsed.body.as_deref(),
        parsed.base.as_deref(),
        parsed.head.as_deref(),
        parsed.state.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if field.starts_with('-') {
            return Err("GitHub string arguments must not start with '-'".to_owned());
        }
    }
    Ok(())
}

async fn run_child_bounded(
    parsed: &ParsedGitHubCall,
    child: &mut Child,
    cancel: &AtomicBool,
    timeout: Duration,
    scrub: ScrubFn<'_>,
) -> Result<ToolOutcome, ()> {
    let pgid = child.id().and_then(|pid| i32::try_from(pid).ok());
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let deadline = tokio::time::Instant::now() + timeout;

    let run_fut = async {
        let out_fut = read_stream_capped(stdout, MAX_CAPTURE_BYTES);
        let err_fut = read_stream_capped(stderr, MAX_CAPTURE_BYTES);
        let wait_fut = child.wait();
        tokio::join!(out_fut, err_fut, wait_fut)
    };

    enum OutcomeState {
        Completed {
            stdout: (Vec<u8>, bool),
            stderr: (Vec<u8>, bool),
            status: std::io::Result<std::process::ExitStatus>,
        },
        Cancelled,
        TimedOut,
    }

    let state = {
        tokio::pin!(run_fut);
        let mut interval = tokio::time::interval(CANCEL_POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if cancel.load(Ordering::Acquire) {
                break OutcomeState::Cancelled;
            }
            if tokio::time::Instant::now() >= deadline {
                break OutcomeState::TimedOut;
            }
            tokio::select! {
                biased;
                (out, err, status) = &mut run_fut => {
                    break OutcomeState::Completed { stdout: out, stderr: err, status };
                }
                _ = tokio::time::sleep_until(deadline) => {
                    break OutcomeState::TimedOut;
                }
                _ = interval.tick() => {}
            }
        }
    };

    match state {
        OutcomeState::Cancelled => {
            kill_process_group(child, pgid).await;
            Ok(cancelled_outcome())
        }
        OutcomeState::TimedOut => {
            kill_process_group(child, pgid).await;
            Ok(ToolOutcome::err(
                "GitHub CLI command timed out",
                json!({"is_error": true, "error": "timed_out"}),
                Some("github_timeout"),
            ))
        }
        OutcomeState::Completed {
            stdout: (stdout_bytes, out_trunc),
            stderr: (stderr_bytes, err_trunc),
            status,
        } => {
            let status = match status {
                Ok(s) => s,
                Err(err) => {
                    let msg = scrub(&format!("failed waiting for gh CLI: {err}"))?;
                    return Ok(ToolOutcome::err(
                        msg.clone(),
                        json!({"is_error": true, "error": msg}),
                        Some("github_spawn_error"),
                    ));
                }
            };
            build_completed_outcome(
                parsed,
                status,
                &stdout_bytes,
                &stderr_bytes,
                out_trunc || err_trunc,
                scrub,
            )
        }
    }
}

async fn read_stream_capped<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    limit: usize,
) -> (Vec<u8>, bool) {
    let Some(mut reader) = pipe else {
        return (Vec::new(), false);
    };
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = limit.saturating_sub(captured.len());
                if n > remaining {
                    captured.extend_from_slice(&buf[..remaining]);
                    truncated = true;
                } else if remaining > 0 {
                    captured.extend_from_slice(&buf[..n]);
                }
            }
        }
    }
    (captured, truncated)
}

async fn kill_process_group(child: &mut Child, pgid: Option<i32>) {
    if let Some(group) = pgid {
        // SAFETY: group is the live child PID anchored in its own process group.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(CLEANUP_TIMEOUT, child.wait()).await;
}

fn build_completed_outcome(
    parsed: &ParsedGitHubCall,
    status: std::process::ExitStatus,
    stdout: &[u8],
    stderr: &[u8],
    capture_truncated: bool,
    scrub: ScrubFn<'_>,
) -> Result<ToolOutcome, ()> {
    let mut combined = Vec::with_capacity(stdout.len() + stderr.len() + 16);
    combined.extend_from_slice(stdout);
    if !stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with(b"\n") {
            combined.push(b'\n');
        }
        if !stdout.is_empty() {
            combined.extend_from_slice(b"[stderr]\n");
        }
        combined.extend_from_slice(stderr);
    }

    let cleaned =
        crate::output::clean_bytes_and_scrub(&combined, crate::output::MAX_DETAIL_BYTES, scrub)?;
    let repo = parsed.repo.as_deref().unwrap_or("");
    let exit_code = status.code();
    let is_error = !status.success();
    let truncated = capture_truncated || cleaned.truncated;
    let summary = format!("gh {} ({repo})", parsed.op.as_str());
    let body = json!({
        "op": parsed.op.as_str(),
        "repo": repo,
        "exit_code": exit_code,
        "output": cleaned.text,
        "truncated": truncated,
        "binary": cleaned.binary,
    });
    Ok(ToolOutcome {
        is_error,
        summary,
        body,
        detail: Some(cleaned.text),
        failure_category: is_error.then_some("github_cli_error"),
    })
}

fn cancelled_outcome() -> ToolOutcome {
    ToolOutcome::err(
        "GitHub CLI command cancelled",
        json!({"is_error": true, "error": "cancelled"}),
        Some("github_cancelled"),
    )
}

pub fn github_definition() -> Value {
    json!({"type":"function","function":{
        "name":"GitHub",
        "description":"Run structured GitHub CLI operations (pr_view, pr_list, pr_diff, issue_view, issue_list, run_view, run_log, pr_create, pr_comment, issue_comment).",
        "parameters":{
            "type":"object",
            "properties":{
                "op":{"type":"string","enum":["pr_view","pr_list","pr_diff","issue_view","issue_list","run_view","run_log","pr_create","pr_comment","issue_comment"]},
                "repo":{"type":"string"},
                "number":{"type":"integer","minimum":1},
                "title":{"type":"string"},
                "body":{"type":"string"},
                "base":{"type":"string"},
                "head":{"type":"string"},
                "state":{"type":"string"},
                "limit":{"type":"integer","minimum":1,"maximum":100}
            },
            "required":["op"],
            "additionalProperties":false
        }
    }})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    struct EnvGuard {
        saved: Vec<(&'static str, Option<OsString>)>,
    }

    impl EnvGuard {
        fn set(pairs: &[(&'static str, Option<&str>)]) -> Self {
            let mut saved = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                saved.push((*k, std::env::var_os(k)));
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
            Self { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (k, v) in self.saved.drain(..) {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    fn map(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    fn identity_scrub(text: &str) -> Result<String, ()> {
        Ok(text.to_owned())
    }

    #[test]
    fn parse_github_remote_url_handles_https_ssh_and_rejects_invalid() {
        assert_eq!(
            parse_github_remote_url("https://github.com/docwilde/doxa.git").as_deref(),
            Some("docwilde/doxa")
        );
        assert_eq!(
            parse_github_remote_url("https://github.com/docwilde/doxa/").as_deref(),
            Some("docwilde/doxa")
        );
        assert_eq!(
            parse_github_remote_url("git@github.com:ampiric/finch-kg.git").as_deref(),
            Some("ampiric/finch-kg")
        );
        assert_eq!(
            parse_github_remote_url("ssh://git@github.com/owner_1/repo.name.git").as_deref(),
            Some("owner_1/repo.name")
        );
        assert_eq!(
            parse_github_remote_url("https://x-access-token:tok@github.com/a/b.git").as_deref(),
            Some("a/b")
        );

        for bad in [
            "https://gitlab.com/docwilde/doxa.git",
            "git@gitlab.com:docwilde/doxa.git",
            "https://github.com/docwilde/doxa/extra",
            "https://github.com/-bad/repo.git",
            "https://github.com/owner/../repo.git",
            "https://github.com/owner/repo?foo=bar",
            "/tmp/local/repo.git",
        ] {
            assert_eq!(parse_github_remote_url(bad), None, "expected None for {bad}");
        }
    }

    #[test]
    fn resolve_origin_repo_slug_reads_git_origin_in_sanitized_env() {
        let _guard = crate::net::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let init = StdCommand::new("git")
            .args(["init"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(init.status.success());
        let remote = StdCommand::new("git")
            .args(["remote", "add", "origin", "git@github.com:docwilde/doxa.git"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(remote.status.success());

        assert_eq!(
            resolve_origin_repo_slug(dir.path()).as_deref(),
            Some("docwilde/doxa")
        );

        let missing = dir.path().join("does-not-exist");
        assert_eq!(resolve_origin_repo_slug(&missing), None);
    }

    #[test]
    fn parse_github_call_enforces_profiles_pinning_types_and_flag_injection() {
        assert!(parse_github_call(
            &map(&[("op", json!("pr_list"))]),
            Profile::DockerOffline,
            Some("docwilde/doxa"),
        )
        .is_err());
        assert!(parse_github_call(
            &map(&[("op", json!("pr_list"))]),
            Profile::DockerHardened,
            Some("docwilde/doxa"),
        )
        .is_err());

        // DockerOpen requires pinned repo and rejects mismatched repo
        assert!(parse_github_call(
            &map(&[("op", json!("pr_list"))]),
            Profile::DockerOpen,
            None,
        )
        .is_err());
        assert!(parse_github_call(
            &map(&[("op", json!("pr_list")), ("repo", json!("evil/other"))]),
            Profile::DockerOpen,
            Some("docwilde/doxa"),
        )
        .is_err());

        // Case-insensitive match in DockerOpen pins to authoritative casing
        let pinned = parse_github_call(
            &map(&[
                ("op", json!("pr_view")),
                ("repo", json!("DocWilde/DOXA")),
                ("number", json!(42)),
            ]),
            Profile::DockerOpen,
            Some("docwilde/doxa"),
        )
        .unwrap();
        assert_eq!(pinned.repo.as_deref(), Some("docwilde/doxa"));

        // Native allows explicit repo or fallback to pinned
        let native_explicit = parse_github_call(
            &map(&[("op", json!("pr_list")), ("repo", json!("other/repo"))]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .unwrap();
        assert_eq!(native_explicit.repo.as_deref(), Some("other/repo"));

        let native_fallback = parse_github_call(
            &map(&[("op", json!("pr_list"))]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .unwrap();
        assert_eq!(native_fallback.repo.as_deref(), Some("docwilde/doxa"));

        assert!(parse_github_call(
            &map(&[("op", json!("pr_list"))]),
            Profile::Native,
            None,
        )
        .is_err());

        // Flag injection ('-') and control characters rejected across all string inputs
        for (field, value) in [
            ("repo", "-evil/repo"),
            ("title", "--help"),
            ("body", "-f"),
            ("base", "--exec=sh"),
            ("head", "-head"),
            ("state", "-all"),
            ("title", "bad\ntitle"),
            ("title", "bad\x1btitle"),
            ("body", "bad\0body"),
            ("body", "bad\x1bbody"),
            ("base", "main\x07"),
            ("head", "feat\n"),
        ] {
            let mut args = map(&[
                ("op", json!("pr_create")),
                ("title", json!("Valid title")),
                ("body", json!("Valid\nmultiline\tbody")),
            ]);
            args.insert(field.into(), json!(value));
            assert!(
                parse_github_call(&args, Profile::Native, Some("docwilde/doxa")).is_err(),
                "expected reject for {field}={value:?}"
            );
        }

        // Valid multiline body passes
        let valid_create = parse_github_call(
            &map(&[
                ("op", json!("pr_create")),
                ("title", json!("Add feature")),
                ("body", json!("Line 1\n\nLine 2\tindented")),
                ("base", json!("main")),
                ("head", json!("feat/test")),
            ]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .unwrap();
        assert_eq!(valid_create.op, GitHubOp::PrCreate);

        // Per-op required params and range checks
        assert!(parse_github_call(
            &map(&[("op", json!("pr_view"))]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .is_err());
        assert!(parse_github_call(
            &map(&[("op", json!("pr_comment")), ("number", json!(1))]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .is_err());
        assert!(parse_github_call(
            &map(&[("op", json!("pr_list")), ("limit", json!(101))]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .is_err());
        assert!(parse_github_call(
            &map(&[("op", json!("issue_list")), ("state", json!("merged"))]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .is_err());
    }

    #[test]
    fn build_gh_argv_produces_fixed_flag_argv_for_all_ops() {
        let base = ParsedGitHubCall {
            op: GitHubOp::PrView,
            repo: Some("docwilde/doxa".into()),
            number: Some(7),
            title: Some("Title".into()),
            body: Some("Body".into()),
            base: Some("main".into()),
            head: Some("feat/x".into()),
            state: Some("open".into()),
            limit: Some(25),
            executable: PathBuf::from("gh"),
        };

        assert_eq!(
            build_gh_argv(&base),
            vec!["pr", "view", "7", "--repo", "docwilde/doxa", "--json", PR_VIEW_JSON_FIELDS]
        );
        assert_eq!(
            build_gh_argv(&ParsedGitHubCall { op: GitHubOp::PrList, ..base.clone() }),
            vec!["pr", "list", "--repo", "docwilde/doxa", "--state", "open", "--limit", "25", "--json", PR_LIST_JSON_FIELDS]
        );
        assert_eq!(
            build_gh_argv(&ParsedGitHubCall { op: GitHubOp::PrDiff, ..base.clone() }),
            vec!["pr", "diff", "7", "--repo", "docwilde/doxa", "--color", "never"]
        );
        assert_eq!(
            build_gh_argv(&ParsedGitHubCall { op: GitHubOp::IssueView, ..base.clone() }),
            vec!["issue", "view", "7", "--repo", "docwilde/doxa", "--json", ISSUE_VIEW_JSON_FIELDS]
        );
        assert_eq!(
            build_gh_argv(&ParsedGitHubCall { op: GitHubOp::IssueList, ..base.clone() }),
            vec!["issue", "list", "--repo", "docwilde/doxa", "--state", "open", "--limit", "25", "--json", ISSUE_LIST_JSON_FIELDS]
        );
        assert_eq!(
            build_gh_argv(&ParsedGitHubCall { op: GitHubOp::RunView, ..base.clone() }),
            vec!["run", "view", "7", "--repo", "docwilde/doxa", "--json", RUN_VIEW_JSON_FIELDS]
        );
        assert_eq!(
            build_gh_argv(&ParsedGitHubCall { op: GitHubOp::RunLog, ..base.clone() }),
            vec!["run", "view", "7", "--repo", "docwilde/doxa", "--log"]
        );
        assert_eq!(
            build_gh_argv(&ParsedGitHubCall { op: GitHubOp::PrCreate, ..base.clone() }),
            vec!["pr", "create", "--repo", "docwilde/doxa", "--title", "Title", "--body", "Body", "--base", "main", "--head", "feat/x"]
        );
        assert_eq!(
            build_gh_argv(&ParsedGitHubCall { op: GitHubOp::PrComment, ..base.clone() }),
            vec!["pr", "comment", "7", "--repo", "docwilde/doxa", "--body", "Body"]
        );
        assert_eq!(
            build_gh_argv(&ParsedGitHubCall { op: GitHubOp::IssueComment, ..base }),
            vec!["issue", "comment", "7", "--repo", "docwilde/doxa", "--body", "Body"]
        );
    }

    fn write_fake_gh(dir: &Path, script: &str) -> PathBuf {
        let path = dir.join("fake-gh");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[tokio::test]
    async fn execute_github_clears_sensitive_env_and_scrubs_output() {
        let _guard = crate::net::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env = EnvGuard::set(&[
            ("DEEPSEEK_API_KEY", Some("sk-secret-deepseek")),
            ("GH_TOKEN", Some("ghp_test_token")),
        ]);

        let dir = tempfile::tempdir().unwrap();
        let exe = write_fake_gh(
            dir.path(),
            "#!/bin/sh\nprintf 'DEEP=%s|GH=%s|PROMPT=%s|ARGS=%s\\n' \"$DEEPSEEK_API_KEY\" \"$GH_TOKEN\" \"$GH_PROMPT_DISABLED\" \"$*\"\nprintf 'leaked=sk-secret-deepseek\\n'\n",
        );

        let mut parsed = parse_github_call(
            &map(&[("op", json!("run_log")), ("number", json!(99))]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .unwrap();
        parsed.executable = exe;

        let cancel = AtomicBool::new(false);
        let scrub = |s: &str| Ok(s.replace("sk-secret-deepseek", "***"));
        let outcome = execute_github(&parsed, Profile::Native, &cancel, &scrub)
            .await
            .unwrap();

        assert!(!outcome.is_error, "{outcome:?}");
        let output = outcome.body["output"].as_str().unwrap();
        assert!(output.contains("DEEP=|"), "{output}");
        assert!(output.contains("GH=ghp_test_token|"), "{output}");
        assert!(output.contains("PROMPT=1|"), "{output}");
        assert!(output.contains("run view 99 --repo docwilde/doxa --log"), "{output}");
        assert!(!output.contains("sk-secret-deepseek"), "{output}");
        assert!(output.contains("leaked=***"), "{output}");
    }

    #[tokio::test]
    async fn execute_github_enforces_argument_scrub_and_fail_closed_output_scrub() {
        let _guard = crate::net::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("invoked");
        let exe = write_fake_gh(
            dir.path(),
            &format!("#!/bin/sh\ntouch '{}'\necho ok\n", marker.display()),
        );

        let mut parsed = parse_github_call(
            &map(&[
                ("op", json!("pr_comment")),
                ("number", json!(5)),
                ("body", json!("hello SECRET")),
            ]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .unwrap();
        parsed.executable = exe;

        let cancel = AtomicBool::new(false);
        let redacting_scrub = |s: &str| Ok(s.replace("SECRET", "***"));
        let blocked = execute_github(&parsed, Profile::Native, &cancel, &redacting_scrub)
            .await
            .unwrap();
        assert!(blocked.is_error);
        assert_eq!(blocked.failure_category, Some("github_argument_scrub_blocked"));
        assert!(!marker.exists(), "gh must not run when argument scrub modifies input");

        // Argument scrub failure Err(()) aborts fail-closed before running gh
        let failing_scrub = |_: &str| Err(());
        let aborted = execute_github(&parsed, Profile::Native, &cancel, &failing_scrub)
            .await;
        assert!(aborted.is_err());
        assert!(!marker.exists());

        // Output scrub failure Err(()) aborts fail-closed
        parsed.body = Some("clean body".into());
        let out_calls = std::sync::atomic::AtomicUsize::new(0);
        let fail_on_output_scrub = |s: &str| {
            // 6 argument checks (repo, body) -> succeed for clean inputs, fail on output ("ok\n")
            if out_calls.fetch_add(1, Ordering::SeqCst) >= 2 || s.contains("ok") {
                Err(())
            } else {
                Ok(s.to_owned())
            }
        };
        let aborted_out =
            execute_github(&parsed, Profile::Native, &cancel, &fail_on_output_scrub).await;
        assert!(aborted_out.is_err());
        assert!(marker.exists());
    }

    #[tokio::test]
    async fn execute_github_blocks_offline_and_kills_process_group_on_cancel_or_timeout() {
        let _guard = crate::net::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut parsed = parse_github_call(
            &map(&[("op", json!("pr_list"))]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .unwrap();

        let cancel = AtomicBool::new(false);
        let offline = execute_github(&parsed, Profile::DockerOffline, &cancel, &identity_scrub)
            .await
            .unwrap();
        assert_eq!(offline.failure_category, Some("github_blocked_isolation"));

        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let exe = write_fake_gh(
            dir.path(),
            &format!(
                "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n",
                pid_file.display()
            ),
        );
        parsed.executable = exe;

        // Timeout test
        let timed_out = execute_github_with_timeout(
            &parsed,
            Profile::Native,
            &cancel,
            &identity_scrub,
            Duration::from_millis(120),
        )
        .await
        .unwrap();
        assert_eq!(timed_out.failure_category, Some("github_timeout"));
        assert_descendant_stopped(&pid_file).await;

        // Cancel test
        let _ = fs::remove_file(&pid_file);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel_flag);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            cancel_trigger.store(true, Ordering::Release);
        });
        let cancelled = execute_github_with_timeout(
            &parsed,
            Profile::Native,
            &cancel_flag,
            &identity_scrub,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(cancelled.failure_category, Some("github_cancelled"));
        assert_descendant_stopped(&pid_file).await;
    }

    async fn assert_descendant_stopped(pid_file: &Path) {
        let Ok(pid_str) = fs::read_to_string(pid_file) else {
            return;
        };
        let Ok(pid) = pid_str.trim().parse::<i32>() else {
            return;
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        loop {
            #[cfg(target_os = "linux")]
            match fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
                Ok(stat)
                    if stat
                        .rsplit_once(") ")
                        .is_some_and(|(_, rest)| rest.starts_with('Z')) =>
                {
                    return
                }
                _ => {}
            }
            #[cfg(not(target_os = "linux"))]
            if unsafe { libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "descendant {pid} still executing after process-group kill"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    #[tokio::test]
    async fn execute_github_handles_nonzero_exit_missing_exe_and_manifest_fail_closed() {
        let _guard = crate::net::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let exe = write_fake_gh(
            dir.path(),
            "#!/bin/sh\necho 'out SECRET'\necho 'err SECRET' >&2\nexit 3\n",
        );

        let mut parsed = parse_github_call(
            &map(&[("op", json!("pr_view")), ("number", json!(1))]),
            Profile::Native,
            Some("docwilde/doxa"),
        )
        .unwrap();
        parsed.executable = exe;

        let cancel = AtomicBool::new(false);
        let scrub = |s: &str| Ok(s.replace("SECRET", "***"));
        let failed = execute_github(&parsed, Profile::Native, &cancel, &scrub)
            .await
            .unwrap();
        assert!(failed.is_error);
        assert_eq!(failed.failure_category, Some("github_cli_error"));
        assert_eq!(failed.body["exit_code"], 3);
        let out = failed.body["output"].as_str().unwrap();
        assert!(out.contains("out ***"));
        assert!(out.contains("err ***"));
        assert!(!out.contains("SECRET"));

        parsed.executable = dir.path().join("nonexistent-gh-bin");
        let spawn_err = execute_github(&parsed, Profile::Native, &cancel, &identity_scrub)
            .await
            .unwrap();
        assert!(spawn_err.is_error);
        assert_eq!(spawn_err.failure_category, Some("github_spawn_error"));

        let _env = EnvGuard::set(&[(
            doxa_isolation::SESSION_MANIFEST,
            Some("/nonexistent/manifest.json"),
        )]);
        let blocked = execute_github(&parsed, Profile::Native, &cancel, &identity_scrub)
            .await
            .unwrap();
        assert!(blocked.is_error);
        assert_eq!(blocked.failure_category, Some("github_blocked_isolation"));
    }
}
