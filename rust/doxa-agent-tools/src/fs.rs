//! Confined workspace filesystem tools (Read, Write, Edit, Glob, Grep, legacy workspace_read).

use crate::{ScrubFn, ToolOutcome};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct WorkspaceFs {
    root: PathBuf,
    logical_root: PathBuf,
    read_inodes: Mutex<HashSet<(PathBuf, u64, u64)>>,
}

impl WorkspaceFs {
    pub fn new(root: impl Into<PathBuf>, logical_root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            logical_root: logical_root.into(),
            read_inodes: Mutex::new(HashSet::new()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn read_inodes_len(&self) -> usize {
        self.read_inodes.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn legacy_read(&self, _args: &Map<String, Value>, _scrub: ScrubFn<'_>) -> Result<Value, ()> {
        Ok(json!({"is_error":true,"error":"unimplemented"}))
    }

    pub fn read(&self, _args: &Map<String, Value>, _scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
        Ok(ToolOutcome::err("unimplemented", json!({"is_error":true,"error":"unimplemented"}), None))
    }

    pub fn write(&self, _args: &Map<String, Value>, _scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
        Ok(ToolOutcome::err("unimplemented", json!({"is_error":true,"error":"unimplemented"}), None))
    }

    pub fn edit(&self, _args: &Map<String, Value>, _scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
        Ok(ToolOutcome::err("unimplemented", json!({"is_error":true,"error":"unimplemented"}), None))
    }

    pub fn glob(&self, _args: &Map<String, Value>, _scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
        Ok(ToolOutcome::err("unimplemented", json!({"is_error":true,"error":"unimplemented"}), None))
    }

    pub fn grep(&self, _args: &Map<String, Value>, _scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
        Ok(ToolOutcome::err("unimplemented", json!({"is_error":true,"error":"unimplemented"}), None))
    }

    pub fn is_valid_write_target(&self, _args: &Map<String, Value>) -> Option<PathBuf> {
        let _ = (&self.root, &self.logical_root);
        None
    }
}

pub fn legacy_definitions() -> Vec<Value> {
    vec![json!({"type":"function","function":{
        "name":"workspace_read",
        "description":"Read one UTF-8 regular file below the session workspace. Hidden paths and symlinks are unavailable; maximum 64 KiB. The file content is sent to the model provider.",
        "parameters":{"type":"object","properties":{"path":{"type":"string","description":"Relative path below the workspace"}},"required":["path"],"additionalProperties":false}
    }})]
}

pub fn coding_definitions() -> Vec<Value> {
    vec![
        json!({"type":"function","function":{
            "name":"Read",
            "description":"Read lines from a regular UTF-8 file inside the workspace. Secrets and .git internals are excluded.",
            "parameters":{"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer","minimum":1},"limit":{"type":"integer","minimum":1,"maximum":2000}},"required":["path"],"additionalProperties":false}
        }}),
        json!({"type":"function","function":{
            "name":"Write",
            "description":"Create or overwrite a file inside the workspace atomically without following symlinks.",
            "parameters":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false}
        }}),
        json!({"type":"function","function":{
            "name":"Edit",
            "description":"Replace an exact string in a workspace file already read during this turn.",
            "parameters":{"type":"object","properties":{"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"},"replace_all":{"type":"boolean"}},"required":["path","old_string","new_string"],"additionalProperties":false}
        }}),
        json!({"type":"function","function":{
            "name":"Glob",
            "description":"List workspace files matching a glob pattern without leaving the workspace root.",
            "parameters":{"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"}},"required":["pattern"],"additionalProperties":false}
        }}),
        json!({"type":"function","function":{
            "name":"Grep",
            "description":"Search regular UTF-8 workspace files with a regular expression.",
            "parameters":{"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"},"glob":{"type":"string"},"max_results":{"type":"integer","minimum":1,"maximum":200}},"required":["pattern"],"additionalProperties":false}
        }}),
    ]
}
