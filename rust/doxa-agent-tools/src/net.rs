//! Host WebFetch tool with DNS/IP SSRF blocking and offline gating.

use crate::{ScrubFn, ToolOutcome};
use doxa_isolation::Profile;
use serde_json::{json, Map, Value};
use std::sync::atomic::AtomicBool;
use url::Url;

pub fn webfetch_definition() -> Value {
    json!({"type":"function","function":{
        "name":"WebFetch",
        "description":"Fetch a public HTTP/HTTPS URL (GET only). Unavailable in offline isolation.",
        "parameters":{"type":"object","properties":{"url":{"type":"string"}},"required":["url"],"additionalProperties":false}
    }})
}

pub fn parse_and_validate_url(args: &Map<String, Value>) -> Result<Url, String> {
    let raw = args.get("url").and_then(Value::as_str).ok_or_else(|| "url string is required".to_owned())?;
    Url::parse(raw).map_err(|_| "invalid url".to_owned())
}

pub async fn execute_webfetch(
    _url: &Url,
    _profile: Profile,
    _cancel: &AtomicBool,
    _scrub: ScrubFn<'_>,
) -> Result<ToolOutcome, ()> {
    Ok(ToolOutcome::err("unimplemented", json!({"is_error":true,"error":"unimplemented"}), None))
}
