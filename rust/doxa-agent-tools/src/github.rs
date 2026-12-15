//! Structured GitHub CLI broker with fixed argv mapping and Docker repo pinning.

use crate::{ScrubFn, ToolOutcome};
use doxa_isolation::Profile;
use futures_util::future::BoxFuture;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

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

pub fn resolve_origin_repo_slug(_repo_dir: &Path) -> Option<String> {
    None
}

pub fn parse_github_call(
    _args: &Map<String, Value>,
    _profile: Profile,
    _pinned_repo: Option<&str>,
) -> Result<ParsedGitHubCall, String> {
    Err("unimplemented".into())
}

pub fn execute_github<'a>(
    _parsed: &'a ParsedGitHubCall,
    _profile: Profile,
    _cancel: &'a AtomicBool,
    _scrub: ScrubFn<'a>,
) -> BoxFuture<'a, Result<ToolOutcome, ()>> {
    Box::pin(async move { Ok(ToolOutcome::err("unimplemented", json!({"is_error":true,"error":"unimplemented"}), None)) })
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
