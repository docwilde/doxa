//! Native host ShellRunner with clean env and process-group termination.

use crate::{RawShellOutput, ShellRequest, ShellRunner};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::path::PathBuf;

pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub const MAX_TIMEOUT_MS: u64 = 600_000;

pub struct NativeShellRunner {
    cwd: PathBuf,
}

impl NativeShellRunner {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self { cwd: cwd.into() }
    }

    pub fn cwd(&self) -> &PathBuf {
        &self.cwd
    }
}

impl ShellRunner for NativeShellRunner {
    fn run<'a>(&'a self, _request: &'a ShellRequest) -> BoxFuture<'a, Result<RawShellOutput, String>> {
        let _ = &self.cwd;
        Box::pin(async move { Err("unimplemented".into()) })
    }
}

pub fn bash_definition() -> Value {
    json!({"type":"function","function":{
        "name":"Bash",
        "description":"Execute a shell command in the session workspace using bash.",
        "parameters":{"type":"object","properties":{"command":{"type":"string"},"timeout_ms":{"type":"integer","minimum":100,"maximum":600000}},"required":["command"],"additionalProperties":false}
    }})
}
