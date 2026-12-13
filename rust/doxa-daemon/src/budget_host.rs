//! A session-start spend ceiling for hosts that report actual USD costs.
use doxa_runtime::{Host, PeerTurnOrigin};
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub struct BudgetHost {
    inner: Arc<dyn Host>,
    ceiling: f64,
    pricing: Option<Pricing>,
    priced_model: Option<String>,
    request_limits: bool,
    state: Mutex<BudgetState>,
    journal: Option<Journal>,
}

/// Rates come from the exact-model registry. For tiered OpenAI models these
/// are upper rates, including possible cache writes, not picker display rates.
#[derive(Clone, Copy)]
pub(super) struct Pricing { pub(super) input: f64, pub(super) output: f64, pub(super) source: &'static str, pub(super) as_of: &'static str, pub(super) journal_date: &'static str }

pub(super) fn vendor_price(engine: &str, model: &str) -> Option<Pricing> {
    let (input, output, source, as_of) = doxa_engines::model_registry::lookup(engine, model).budget_bound_pair()?;
    // Existing non-Codex journals used this historical identity date. Keep
    // their exact identity while recording the real field date in new events.
    let journal_date = if engine == "codex" { as_of } else { "2026-09-21" };
    Some(Pricing { input, output, source, as_of, journal_date })
}

pub(super) fn priced_vendor_model(engine: &str, model: &str) -> bool {
    vendor_price(engine, model).is_some()
}

#[derive(Default)]
struct BudgetState {
    spent: f64,
    unknown: bool,
    input_total: u64,
    output_total: u64,
    /// The provider's own sum for a conversation, up to the last charged turn.
    /// It tells what a turn that was cut off had cost by then.
    provider_total: Option<(String, f64)>,
}

impl BudgetHost {
    pub fn new(inner: Arc<dyn Host>, ceiling: f64) -> Self {
        Self { inner, ceiling, pricing: None, priced_model: None, request_limits: false, state: Mutex::new(BudgetState::default()), journal: None }
    }

    pub fn new_priced(inner: Arc<dyn Host>, ceiling: f64, engine: &str, model: &str) -> Result<Self, String> {
        let pricing = vendor_price(engine, model)
            .ok_or_else(|| format!("no complete native budget rate bound for {engine}:{model}"))?;
        Ok(Self { inner, ceiling, pricing: Some(pricing), priced_model: Some(model.to_owned()), request_limits: matches!(engine,"deepseek"|"glm"), state: Mutex::new(BudgetState::default()), journal: None })
    }
}

/// Durable admission marker: a crash during a provider turn leaves accounting
/// unknown, so resume cannot grant a fresh allowance.
struct Journal { path: PathBuf, identity: Value }
impl Journal {
    fn write(&self, state: &BudgetState) -> io::Result<()> {
        let parent = self.path.parent().ok_or_else(|| io::Error::other("no budget directory"))?;
        let dir = fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(&parent)?;
        let meta = dir.metadata()?;
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            return Err(io::Error::other("budget directory must be private and owned"));
        }
        let mut temp = tempfile::Builder::new().prefix(".budget-").tempfile_in(parent)?;
        temp.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
        temp.write_all(&serde_json::to_vec(&json!({"version":1,"identity":self.identity,"spent":state.spent,"unknown":state.unknown,"input_total":state.input_total,"output_total":state.output_total,"provider_total":state.provider_total}))?)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path).map_err(|error| error.error)?;
        dir.sync_all()
    }
}
impl BudgetHost {
    pub fn durable(mut self, path: PathBuf, mut identity: Value, resume: bool) -> io::Result<Self> {
        let parent = path.parent().ok_or_else(|| io::Error::other("no budget directory"))?.to_path_buf();
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&parent)?;
        identity["accounting"] = match self.pricing {
            Some(price) => json!({"basis":"priced_conservative","model":self.priced_model,"input_rate":price.input,"output_rate":price.output,"source":price.source,"read_on":price.journal_date}),
            None => {
                // A billing-party reported dollar amount is model independent.
                // Model changes do not reset this session's spent allowance.
                identity["model"] = Value::Null;
                json!({"basis":"reported"})
            },
        };
        let journal = Journal { path, identity };
        // Validate the directory even before reading a potentially hostile file.
        let dir = fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(&parent)?;
        let meta = dir.metadata()?;
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 { return Err(io::Error::other("budget directory must be private and owned")); }
        let mut state = BudgetState::default();
        if resume {
            let mut file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&journal.path)?;
            let meta = file.metadata()?;
            if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 || meta.len() > 65536 { return Err(io::Error::other("untrusted budget journal")); }
            let mut bytes = Vec::new(); Read::by_ref(&mut file).take(65537).read_to_end(&mut bytes)?;
            let value: Value = serde_json::from_slice(&bytes)?;
            if value["version"] != 1 || value["identity"] != journal.identity { return Err(io::Error::other("budget resume identity changed")); }
            state.spent = value["spent"].as_f64().filter(|cost| cost.is_finite() && *cost >= 0.0).ok_or_else(|| io::Error::other("invalid durable spend"))?;
            state.input_total = value["input_total"].as_u64().ok_or_else(|| io::Error::other("invalid input accounting"))?;
            state.output_total = value["output_total"].as_u64().ok_or_else(|| io::Error::other("invalid output accounting"))?;
            state.unknown = value["unknown"].as_bool().ok_or_else(|| io::Error::other("invalid durable spend status"))?;
            state.provider_total = serde_json::from_value(value["provider_total"].clone()).map_err(|_| io::Error::other("invalid provider accounting"))?;
            // Charge what finished after the last counted turn. An answer that
            // was cut off is missing from it, so an unknown cost stays unknown.
            if let Some((session, total)) = self.inner.opening_cost() {
                if let Some((counted, charged)) = &state.provider_total {
                    // DOXA can hand a conversation over to a new one, whose sum
                    // starts at zero.
                    state.spent += (total - if *counted == session { *charged } else { 0.0 }).max(0.0);
                }
                state.provider_total = Some((session, total));
            }
        } else {
            if journal.path.try_exists()? { return Err(io::Error::other("budget journal already exists; explicit resume required")); }
            state.provider_total = self.inner.opening_cost();
        }
        journal.write(&state)?;
        self.state = Mutex::new(state); self.journal = Some(journal); Ok(self)
    }
}

impl BudgetHost {
    /// The user goes on although the cost of a turn is missing from the sum.
    /// Nothing else clears that state, and the limit itself stays.
    fn accept_unknown_spend(&self) -> Result<Value, String> {
        let mut state = self.state.try_lock().map_err(|_| "Wait until the current turn has ended")?;
        if !state.unknown { return Err("No cost is missing in this session".into()); }
        state.unknown = false;
        if self.journal.as_ref().is_some_and(|journal| journal.write(&state).is_err()) {
            state.unknown = true;
            return Err("The spending record could not be saved".into());
        }
        Ok(json!({"spent_usd":state.spent,"ceiling_usd":self.ceiling}))
    }
    fn prompt_impl(&self, text: &str, peer_origin: Option<&PeerTurnOrigin>, emit: &mut dyn FnMut(Value)) {
        self.prompt_impl_images(text,peer_origin,&[],emit);
    }
    fn prompt_impl_images(&self, text: &str, peer_origin: Option<&PeerTurnOrigin>, images: &[doxa_input::Attachment], emit: &mut dyn FnMut(Value)) {
        if peer_origin.is_some_and(|origin| origin.validate().is_err()) {
            emit(json!({"type":"turn_refused","data":{"reason":"budget","message":"Invalid host peer provenance"}}));
            return;
        }
        // Hold the accounting state across admission and provider completion so
        // concurrent host calls cannot overspend the ceiling.
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        if state.unknown || state.spent >= self.ceiling {
            let message = if state.unknown {
                format!("A turn was cut off and its cost is unknown, so the spending limit holds back further turns. Counted so far: ${:.4} of ${:.2}. Enter /usage accept to go on without counting the missing part", state.spent, self.ceiling)
            } else {
                "Session spend ceiling reached; further turns are withheld".into()
            };
            emit(json!({"type":"turn_refused","data":{
                "reason":"budget","message":message,"spent_usd":if state.unknown { None } else { Some(state.spent) },
                "ceiling_usd":self.ceiling,"peer_started":peer_origin.is_some(),
                "peer_origin":peer_origin.map(PeerTurnOrigin::display_label),
                "peer_origin_data":peer_origin.map(PeerTurnOrigin::to_value),"prompt":null
            }}));
            return;
        }
        if let (Some(priced), Some(effective)) = (self.priced_model.as_deref(), self.inner.initial_model()) {
            if effective != priced {
                emit(json!({"type":"turn_refused","data":{"reason":"budget","message":"Effective model differs from the session price basis; prompt withheld","spent_usd":state.spent,"ceiling_usd":self.ceiling}}));
                return;
            }
        }
        if self.request_limits {
            if let Err(message) = self.inner.set_request_budget(self.ceiling - state.spent) {
                emit(json!({"type":"turn_refused","data":{"reason":"budget","message":message}}));
                return;
            }
        }
        if let Some(journal) = &self.journal {
            let pending = BudgetState { spent: state.spent, unknown: true, input_total: state.input_total, output_total: state.output_total, provider_total: state.provider_total.clone() };
            if journal.write(&pending).is_err() {
                state.unknown = true;
                emit(json!({"type":"turn_refused","data":{"reason":"budget","message":"Budget admission could not be persisted; prompt withheld"}}));
                return;
            }
        }
        // Also mark memory before entering provider code: runtime catches host
        // panics, and a caught panic must not reopen the allowance in process.
        state.unknown = true;
        let mut terminal_seen = false;
        self.inner.prompt_with_images(text, images, peer_origin, &mut |mut event| {
            if event["type"] == "turn_done" {
                terminal_seen = true;
                let total = &event["data"]["provider_total"];
                let mut since_counted = None;
                if let (Some(session), Some(usd)) = (total["session"].as_str(), total["usd"].as_f64()) {
                    let counted = state.provider_total.replace((session.to_owned(), usd));
                    since_counted = counted.filter(|(counted, charged)| counted == session && usd >= *charged).map(|(_, charged)| usd - charged);
                }
                let cost = match self.pricing {
                    // Claude can start turns itself, which no limit admitted.
                    None => since_counted.or_else(|| event["data"]["cost_usd"].as_f64()
                        .map(|cost| cost + event["data"]["background_cost_usd"].as_f64().unwrap_or(0.0))),
                    Some(price) => {
                        let data = &event["data"];
                        let model_ok = data["model"].as_str()
                            == self.priced_model.as_deref();
                        if data["usage_complete"] == true && data["model_consistent"] == true && model_ok {
                            let tokens = if data["usage_source"].as_str().is_some_and(|source| source.starts_with("codex_")) {
                                if data["turn_input_tokens"].as_u64().is_some() {
                                    data["turn_input_tokens"].as_u64().zip(data["turn_output_tokens"].as_u64())
                                } else {
                                    data["input_tokens"].as_u64().zip(data["output_tokens"].as_u64()).and_then(|(input, output)| {
                                        let delta = input.checked_sub(state.input_total).zip(output.checked_sub(state.output_total));
                                        state.input_total = input; state.output_total = output; delta
                                    })
                                }
                            } else { data["prompt_tokens"].as_u64().zip(data["completion_tokens"].as_u64()) };
                            tokens.map(|(input, output)| (input as f64 * price.input + output as f64 * price.output) / 1_000_000.0)
                        } else { None }
                    }
                };
                match cost {
                    Some(cost) if cost.is_finite() && cost >= 0.0 => {
                        state.unknown = false;
                        state.spent += cost;
                        if !state.spent.is_finite() { state.unknown = true; }
                        if let Some(price) = self.pricing {
                            event["data"]["cost_usd"] = json!(cost);
                            event["data"]["session_cost_usd"] = json!(state.spent);
                            event["data"]["cost_basis"] = json!("priced_conservative");
                            event["data"]["cost_is_estimate"] = json!(true);
                            event["data"]["price_source"] = json!(price.source);
                            event["data"]["price_read_on"] = json!(price.as_of);
                        }
                    }
                    _ => state.unknown = true,
                }
            }
            if event["type"] == "turn_done" {
                if let Some(journal) = &self.journal {
                    if journal.write(&state).is_err() { state.unknown = true; }
                }
            }
            emit(event);
        });
        if !terminal_seen { state.unknown = true; }

    }
}

impl Host for BudgetHost {
    fn take_native_tool_audit(&self)->Option<Value>{self.inner.take_native_tool_audit()}
    fn supports_images(&self)->bool{self.inner.supports_images()}
    fn image_admission(&self)->Result<(),String>{self.inner.image_admission()}
    fn prompt_with_images(&self,text:&str,images:&[doxa_input::Attachment],origin:Option<&PeerTurnOrigin>,emit:&mut dyn FnMut(Value)){
        self.prompt_impl_images(text,origin,images,emit);
    }

    fn isolation_status(&self) -> Option<Value> { self.inner.isolation_status() }
    fn has_active_work(&self) -> bool { self.inner.has_active_work() }
    fn peer_tools_ready(&self) -> bool { self.inner.peer_tools_ready() }
    fn set_provider_event_handler(&self, handler: doxa_runtime::ProviderEventHandler) -> bool {
        // The ceiling is checked before each prompt. A turn nobody prompted would
        // spend past it unchecked, so it is refused.
        self.inner.set_provider_event_handler(Arc::new(move |event| match event {
            doxa_runtime::ProviderEvent::Turn(_) => false,
            event => handler(event),
        }))
    }
    fn background_tasks(&self) -> Option<Value> { self.inner.background_tasks() }
    fn set_session_tool_handler(&self, handler: doxa_runtime::PeerToolHandler) -> bool { self.inner.set_session_tool_handler(handler) }
    fn set_peer_tool_handler(&self, handler: doxa_runtime::PeerToolHandler) -> bool { self.inner.set_peer_tool_handler(handler) }
    fn initial_effort(&self) -> Option<String> { self.inner.initial_effort() }
    fn prompt_with_peer_origin(&self, text: &str, origin: Option<&PeerTurnOrigin>, emit: &mut dyn FnMut(Value)) {
        self.prompt_impl(text, origin, emit);
    }
    fn prompt(&self, text: &str, emit: &mut dyn FnMut(Value)) {
        self.prompt_impl(text, None, emit);
    }
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        if method == "accept_unknown_spend" { return self.accept_unknown_spend(); }
        if self.pricing.is_some() && method == "set_model" {
            return Err("model changes are unavailable under a priced session budget".into());
        }
        self.inner.call(method, params)
    }
    fn initial_model(&self) -> Option<String> { self.inner.initial_model() }
    fn initial_permission_mode(&self) -> String { self.inner.initial_permission_mode() }
    fn can_set_model(&self) -> bool { self.pricing.is_none() && self.inner.can_set_model() }
    fn model_change_requires_idle(&self) -> bool { self.inner.model_change_requires_idle() }
    fn can_set_permission_mode(&self) -> bool { self.inner.can_set_permission_mode() }
    fn permission_change_requires_idle(&self) -> bool { self.inner.permission_change_requires_idle() }
    fn can_set_permission_mode_while_running(&self, mode: &str) -> bool { self.inner.can_set_permission_mode_while_running(mode) }
    fn account_snapshot(&self) -> Option<Value> { self.inner.account_snapshot() }
    fn billing_snapshot(&self) -> Option<Value> {
        // The prompt holds the accounting lock during provider execution;
        // hello/status must remain responsive so a person can answer asks.
        let state = self.state.try_lock().ok();
        let mut value = self.inner.billing_snapshot().unwrap_or_else(|| json!({}));
        // Codex's normalized turn usage does not identify the billed service
        // tier, cache-write split or a provider-reported charge. Keep the
        // published upper bound and make that missing evidence explicit; a
        // provider event cannot silently authorize a cheaper rate.
        let price_evidence = self.pricing.map(|price| json!({
            "status":"static_upper_bound_only",
            "billing_tier":"unknown",
            "provider_charge":"unknown",
            "source":price.source,
            "checked_on":price.as_of,
            "input_bound_usd_per_million":price.input,
            "output_bound_usd_per_million":price.output
        }));
        value["budget"] = json!({"ceiling_usd":self.ceiling,
            "within_turn":if self.request_limits {"request_reservations"} else {"between_turns_only"},
            "spent_usd":state.as_ref().filter(|state| !state.unknown).map(|state| state.spent),
            "accounting_unknown":state.as_ref().is_some_and(|state| state.unknown),
            "accounting_pending":state.is_none(),
            "cost_basis":if self.pricing.is_some() { "priced_conservative" } else { "reported" },
            "price_evidence":price_evidence,
            "durable":self.journal.is_some()});
        Some(value)
    }
    fn lore_enabled(&self) -> Option<bool> { self.inner.lore_enabled() }
    fn lore_status(&self) -> Option<Value> { self.inner.lore_status() }
    fn lore_scrub_status(&self) -> Option<&'static str> { self.inner.lore_scrub_status() }
    fn public_prompt(&self, text: &str) -> Result<String, String> { self.inner.public_prompt(text) }
    fn transcript_snapshot(&self) -> io::Result<Option<(PathBuf, u64)>> { self.inner.transcript_snapshot() }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct CostHost(Option<f64>);
    impl Host for CostHost {
        fn prompt(&self, _: &str, emit: &mut dyn FnMut(Value)) {
            emit(json!({"type":"turn_done","data":{"cost_usd":self.0}}));
        }
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
    }
    #[test]
    fn measured_spend_refuses_the_next_turn_without_calling_host() {
        let host = BudgetHost::new(Arc::new(CostHost(Some(0.6))), 1.0);
        let mut events = Vec::new();
        for _ in 0..3 { host.prompt("hello", &mut |event| events.push(event)); }
        assert_eq!(events[2]["type"], "turn_refused");
        assert_eq!(events[2]["data"]["spent_usd"], 1.2);
        assert_eq!(events[2]["data"]["ceiling_usd"], 1.0);
    }
    #[test]
    fn turns_claude_started_itself_count_against_the_limit() {
        struct WithBackground;
        impl Host for WithBackground {
            fn prompt(&self, _: &str, emit: &mut dyn FnMut(Value)) {
                emit(json!({"type":"turn_done","data":{"cost_usd":0.25,"background_cost_usd":0.5}}));
            }
            fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
        }
        let host = BudgetHost::new(Arc::new(WithBackground), 0.7);
        let mut events = Vec::new();
        for _ in 0..2 { host.prompt("hello", &mut |event| events.push(event)); }
        assert_eq!(events[1]["type"], "turn_refused");
        assert_eq!(events[1]["data"]["spent_usd"], 0.75);
    }
    struct SelfStartingHost(std::sync::Mutex<Option<doxa_runtime::ProviderEventHandler>>);
    impl Host for SelfStartingHost {
        fn prompt(&self, _: &str, _: &mut dyn FnMut(Value)) {}
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
        fn set_provider_event_handler(&self, handler: doxa_runtime::ProviderEventHandler) -> bool {
            *self.0.lock().unwrap() = Some(handler); true
        }
        fn background_tasks(&self) -> Option<Value> { Some(json!({"running":1})) }
    }
    #[test]
    fn turns_nobody_prompted_cannot_spend_but_task_updates_pass() {
        let inner = Arc::new(SelfStartingHost(std::sync::Mutex::new(None)));
        let host = BudgetHost::new(inner.clone(), 1.0);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        assert!(host.set_provider_event_handler(Arc::new(move |event| {
            log.lock().unwrap().push(match event { doxa_runtime::ProviderEvent::Event(event) => event, _ => json!("turn") }); true
        })));
        let provider = inner.0.lock().unwrap().clone().unwrap();
        let (_events, turn) = std::sync::mpsc::sync_channel(1);
        assert!(!provider(doxa_runtime::ProviderEvent::Turn(turn)));
        assert!(provider(doxa_runtime::ProviderEvent::Event(json!({"type":"background_tasks"}))));
        assert_eq!(*seen.lock().unwrap(), [json!({"type":"background_tasks"})]);
        assert_eq!(host.background_tasks().unwrap()["running"], 1);
    }
    #[test]
    fn missing_cost_fails_closed_after_one_turn() {
        let host = BudgetHost::new(Arc::new(CostHost(None)), 1.0);
        let mut events = Vec::new();
        for _ in 0..2 { host.prompt("hello", &mut |event| events.push(event)); }
        assert_eq!(events[1]["type"], "turn_refused");
        assert!(events[1]["data"]["spent_usd"].is_null());
    }
    struct VendorCostHost(Value);
    impl Host for VendorCostHost {
        fn set_request_budget(&self, _: f64) -> Result<(), String> { Ok(()) }
        fn prompt(&self, _: &str, emit: &mut dyn FnMut(Value)) {
            emit(json!({"type":"turn_done","data":self.0}));
        }
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
        fn can_set_model(&self) -> bool { true }
    }
    fn priced_event() -> Value {
        json!({"model":"deepseek-flash","model_consistent":true,
            "usage_complete":true,"prompt_tokens":1_000_000,"completion_tokens":1_000_000})
    }
    #[test]
    fn vendor_price_conservatively_counts_all_prompt_tokens() {
        let host = BudgetHost::new_priced(
            Arc::new(VendorCostHost(priced_event())), 1.0, "deepseek", "deepseek-flash"
        ).unwrap();
        let mut events = Vec::new();
        host.prompt("hello", &mut |event| events.push(event));
        host.prompt("hello", &mut |event| events.push(event));
        assert_eq!(events[0]["data"]["cost_usd"], 1.5);
        assert_eq!(events[0]["data"]["cost_basis"], "priced_conservative");
        assert_eq!(events[0]["data"]["price_read_on"], "2026-10-10");
        assert_eq!(events[1]["type"], "turn_refused");
        assert!(host.call("set_model", &json!({"model":"glm-5-turbo"})).is_err());
        assert!(!host.can_set_model());
    }
    #[test]
    fn registry_capabilities_do_not_expand_native_price_admission() {
        let flash = vendor_price("deepseek", "deepseek-flash").unwrap();
        assert_eq!((flash.input, flash.output), (0.3, 1.2));
        assert!(vendor_price("deepseek", "deepseek-flash-latest").is_none());
        assert!(vendor_price("glm", "glm-5.3-flash-latest").is_none());
        assert!(vendor_price("glm", "glm-5.3-turbo").is_none());
        assert!(vendor_price("claude", "glm-5.3").is_none());
        assert!(vendor_price("codex", "gpt-5.6-sol").is_none());
        assert!(vendor_price("codex", "gpt-5.5").is_none());
    }
    #[test]
    fn priced_vendor_requires_complete_usage_and_consistent_model() {
        for field in ["usage_complete", "model_consistent"] {
            let mut data = priced_event();
            data[field] = json!(false);
            let host = BudgetHost::new_priced(
                Arc::new(VendorCostHost(data)), 1.0, "deepseek", "deepseek-flash"
            ).unwrap();
            let mut events = Vec::new();
            host.prompt("hello", &mut |event| events.push(event));
            host.prompt("hello", &mut |event| events.push(event));
            assert_eq!(events[1]["type"], "turn_refused");
            assert!(events[1]["data"]["spent_usd"].is_null());
        }
        assert!(BudgetHost::new_priced(
            Arc::new(VendorCostHost(priced_event())), 1.0, "glm", "glm-5-turbo"
        ).is_err());
    }
    #[test]
    fn durable_resume_retains_spend_and_refuses_changed_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/state.json");
        let identity = json!({"session":"same", "ceiling":1.0});
        let host = BudgetHost::new(Arc::new(CostHost(Some(0.6))), 1.0)
            .durable(path.clone(), identity.clone(), false).unwrap();
        host.prompt("hello", &mut |_| {});
        drop(host);
        let resumed = BudgetHost::new(Arc::new(CostHost(Some(0.6))), 1.0)
            .durable(path.clone(), identity.clone(), true).unwrap();
        let mut events = Vec::new();
        resumed.prompt("hello", &mut |event| events.push(event));
        resumed.prompt("hello", &mut |event| events.push(event));
        assert_eq!(events[1]["type"], "turn_refused");
        assert_eq!(events[1]["data"]["spent_usd"], 1.2);
        assert!(BudgetHost::new(Arc::new(CostHost(Some(0.6))), 1.0)
            .durable(path, json!({"session":"other"}), true).is_err());
    }
    #[test]
    fn codex_budget_journal_pins_new_bound_and_source_date() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/state.json");
        let host = BudgetHost::new_priced(
            Arc::new(VendorCostHost(json!({}))), 100.0, "codex", "gpt-6-astra"
        ).unwrap().durable(path.clone(), json!({"session":"priced"}), false).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["identity"]["accounting"]["input_rate"], 165.0);
        assert_eq!(saved["identity"]["accounting"]["output_rate"], 495.0);
        assert_eq!(saved["identity"]["accounting"]["read_on"], "2026-10-09");
        drop(host);
        assert!(BudgetHost::new_priced(
            Arc::new(VendorCostHost(json!({}))), 100.0, "codex", "gpt-6-astra"
        ).unwrap().durable(path.clone(), json!({"session":"priced"}), true).is_ok());
        let mut stale = saved;
        stale["identity"]["accounting"]["read_on"] = json!("2026-09-21");
        fs::write(&path, serde_json::to_vec(&stale).unwrap()).unwrap();
        assert!(BudgetHost::new_priced(
            Arc::new(VendorCostHost(json!({}))), 100.0, "codex", "gpt-6-astra"
        ).unwrap().durable(path, json!({"session":"priced"}), true).is_err());
    }
    /// Reports only the sum of its session, like a reopened Claude that did
    /// not answer when it was asked for that sum.
    struct TotalHost { opening: Option<f64>, total: f64 }
    impl Host for TotalHost {
        fn prompt(&self, _: &str, emit: &mut dyn FnMut(Value)) {
            emit(json!({"type":"turn_done","data":{"cost_usd":null,"provider_total":{"session":"s","usd":self.total}}}));
        }
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
        fn opening_cost(&self) -> Option<(String, f64)> { self.opening.map(|cost| ("s".into(), cost)) }
    }
    #[test]
    fn a_reopened_session_without_a_starting_sum_is_charged_from_the_last_counted_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let open = |opening, total, resume| BudgetHost::new(Arc::new(TotalHost { opening, total }), 2.0)
            .durable(dir.path().join("budget.json"), json!({"session":"s"}), resume).unwrap();
        for (host, spent) in [(open(Some(0.0), 1.0, false), 1.0), (open(None, 1.2, true), 1.2)] {
            host.prompt("hello", &mut |_| {});
            let state = host.state.lock().unwrap();
            assert!((state.spent - spent).abs() < 1e-9 && !state.unknown, "{} instead of {spent}", state.spent);
        }
    }
    #[test]
    fn interrupted_budget_marker_and_missing_journal_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/state.json");
        let identity = json!({"session":"same"});
        assert!(BudgetHost::new(Arc::new(CostHost(Some(0.6))), 1.0)
            .durable(path.clone(), identity.clone(), true).is_err());
        let host = BudgetHost::new(Arc::new(CostHost(None)), 1.0)
            .durable(path.clone(), identity.clone(), false).unwrap();
        host.prompt("hello", &mut |_| {});
        let resumed = BudgetHost::new(Arc::new(CostHost(Some(0.0))), 1.0)
            .durable(path, identity, true).unwrap();
        let mut events = Vec::new(); resumed.prompt("hello", &mut |event| events.push(event));
        assert_eq!(events[0]["type"], "turn_refused");
        assert!(events[0]["data"]["spent_usd"].is_null());
    }

    #[test]
    fn codex_price_requires_model_and_complete_usage_then_charges_turn_deltas() {
        let data = json!({"model":"gpt-5.6-terra","model_consistent":true,"usage_complete":true,
            "usage_source":"codex_cli_turn_completed","turn_input_tokens":1_000_000,"turn_output_tokens":1_000_000});
        let host = BudgetHost::new_priced(Arc::new(VendorCostHost(data.clone())), 50.0, "codex", "gpt-5.6-terra").unwrap();
        let mut events = Vec::new(); host.prompt("hello", &mut |event| events.push(event));
        host.prompt("hello", &mut |event| events.push(event));
        assert_eq!(events[0]["data"]["cost_usd"], 50.6);
        assert_eq!(events[0]["data"]["price_read_on"], "2026-10-09");
        assert_eq!(events[1]["type"], "turn_refused");
        for field in ["model_consistent", "usage_complete"] {
            let mut broken = data.clone(); broken[field] = json!(false);
            let host = BudgetHost::new_priced(Arc::new(VendorCostHost(broken)), 100.0, "codex", "gpt-5.6-terra").unwrap();
            let mut events = Vec::new(); host.prompt("hello", &mut |event| events.push(event));
            host.prompt("hello", &mut |event| events.push(event));
            assert_eq!(events[1]["type"], "turn_refused");
        }
        assert!(!priced_vendor_model("codex", "unpriced"));
    }

    struct PanicHost;
    impl Host for PanicHost {
        fn prompt(&self, _: &str, _: &mut dyn FnMut(Value)) { panic!("simulated provider failure"); }
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
    }
    #[test]
    fn caught_provider_panic_does_not_reopen_live_budget() {
        let host = BudgetHost::new(Arc::new(PanicHost), 1.0);
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| host.prompt("hello", &mut |_| {}))).is_err());
        let mut events = Vec::new(); host.prompt("hello", &mut |event| events.push(event));
        assert_eq!(events[0]["type"], "turn_refused");
        assert!(events[0]["data"]["spent_usd"].is_null());
    }

    #[test]
    fn codex_long_context_charges_bound_for_every_turn_token() {
        let data = json!({"model":"gpt-6-astra","model_consistent":true,"usage_complete":true,
            "usage_source":"codex_cli_turn_completed","turn_input_tokens":300_000,"turn_output_tokens":100_000});
        let host = BudgetHost::new_priced(Arc::new(VendorCostHost(data)), 90.0, "codex", "gpt-6-astra").unwrap();
        let mut events = Vec::new(); host.prompt("hello", &mut |event| events.push(event));
        host.prompt("hello", &mut |event| events.push(event));
        assert_eq!(events[0]["data"]["cost_usd"], 99.0);
        assert_eq!(events[1]["type"], "turn_refused");
        assert_eq!(events[1]["data"]["spent_usd"], 99.0);
        assert!(BudgetHost::new_priced(Arc::new(VendorCostHost(json!({}))), 90.0, "codex", "gpt-5.5").is_err());
        assert!(BudgetHost::new_priced(Arc::new(VendorCostHost(json!({}))), 90.0, "codex", "gpt-5.6-sol").is_err());
    }

    #[test]
    fn priced_status_exposes_missing_tier_and_ignores_unverified_tier_hint() {
        let mut data = json!({"model":"gpt-6-astra","model_consistent":true,"usage_complete":true,
            "usage_source":"codex_cli_turn_completed","turn_input_tokens":1_000_000,"turn_output_tokens":1_000_000});
        // This is not part of the trusted normalized Codex billing contract.
        data["service_tier"] = json!("default");
        data["cost_usd"] = json!(0.0);
        let host = BudgetHost::new_priced(Arc::new(VendorCostHost(data)), 1_000.0, "codex", "gpt-6-astra").unwrap();
        let before = host.billing_snapshot().unwrap();
        let evidence = &before["budget"]["price_evidence"];
        assert_eq!(evidence["status"], "static_upper_bound_only");
        assert_eq!(evidence["billing_tier"], "unknown");
        assert_eq!(evidence["provider_charge"], "unknown");
        assert_eq!(evidence["source"], "https://developers.openai.com/api/docs/pricing");
        assert_eq!(evidence["checked_on"], "2026-10-09");
        assert_eq!(evidence["input_bound_usd_per_million"], 165.0);
        assert_eq!(evidence["output_bound_usd_per_million"], 495.0);
        let mut events = Vec::new(); host.prompt("hello", &mut |event| events.push(event));
        assert_eq!(events[0]["data"]["cost_usd"], 660.0);
        assert_eq!(events[0]["data"]["cost_basis"], "priced_conservative");
        assert_eq!(host.billing_snapshot().unwrap()["budget"]["price_evidence"], *evidence);
        assert!(BudgetHost::new_priced(Arc::new(VendorCostHost(json!({}))), 1.0, "codex", "gpt-5.5").is_err());
        assert!(BudgetHost::new(Arc::new(CostHost(Some(0.1))), 1.0).billing_snapshot().unwrap()["budget"]["price_evidence"].is_null());
    }

    #[test]
    fn verified_initial_model_mismatch_is_refused_before_provider_admission() {
        struct InitialModelHost(std::sync::atomic::AtomicUsize);
        impl Host for InitialModelHost {
            fn initial_model(&self) -> Option<String> { Some("gpt-5.6-terra".into()) }
            fn prompt(&self, _: &str, _: &mut dyn FnMut(Value)) { self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
            fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
        }
        let inner = Arc::new(InitialModelHost(std::sync::atomic::AtomicUsize::new(0)));
        let host = BudgetHost::new_priced(inner.clone(), 1.0, "codex", "gpt-6-astra").unwrap();
        let mut events = Vec::new(); host.prompt("must not infer", &mut |event| events.push(event));
        assert_eq!(inner.0.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(events[0]["type"], "turn_refused"); assert_eq!(events[0]["data"]["reason"], "budget");
        assert_eq!(events[0]["data"]["spent_usd"], 0.0);
    }

}

#[cfg(test)]
#[path = "budget_host_queue_tests.rs"]
mod queue_tests;
