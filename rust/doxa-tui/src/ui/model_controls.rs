//! Model, effort, permission and new-session picker lifecycle controls.
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::mpsc::{self, TryRecvError};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{
    effort_choices, engine_name, new_session_preferences, panes, permission_choices, permission_index, vendor_models,
    App, EffortPicker, ModelPicker, NewSession, ENGINE_CHOICES, MAX_INPUT_BYTES,
};
use crate::launch;

#[derive(Debug)]
pub(super) struct CatalogJob {
    pub(super) engine: launch::Engine,
    pub(super) generation: u64,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) receiver: mpsc::Receiver<Result<serde_json::Value, &'static str>>,
}

#[derive(Clone, Debug)]
pub(super) struct CatalogRequest {
    engine: launch::Engine,
    generation: u64,
    cwd: PathBuf,
}

impl App {
    #[cfg(test)]
    pub(super) fn install_catalog_receiver_for_test(&mut self, engine: launch::Engine,
        receiver: mpsc::Receiver<Result<serde_json::Value, &'static str>>) {
        self.new_session_catalog_pending=Some(CatalogJob {
            engine, generation:self.catalog_generation, cancel:Arc::new(AtomicBool::new(false)), receiver,
        });
    }

    pub(super) fn open_model_picker(&mut self) {
        if self.active_remote() { self.notice = "Remote model is controlled on the session host".into(); return; }
        if self.size.width > 0 && (self.size.width < 29 || self.size.height < 11) {
            self.notice = "Enlarge terminal to open model picker".into();
            return;
        }
        let Some(id) = self.groups[self.active_group]
            .active_id()
            .map(str::to_owned)
        else {
            self.notice = "Select a session to inspect its model".into();
            return;
        };
        if !self
            .session_capabilities
            .get(&id)
            .is_some_and(|capabilities| capabilities.live_model_switch)
        {
            self.notice = "This session cannot change models".into();
            return;
        }
        self.model_refresh_after = None;
        self.model_picker = Some(ModelPicker {
            session_id: id.clone(),
            models: Vec::new(),
            selected: 0,
            note: "Loading this engine's model catalog…".into(),
            loading: true,
            catalog_pending: false,
        });
        self.pending_model_queries.push(id);
    }

    pub(super) fn poll_model_catalog(&mut self, now: Instant) -> bool {
        let Some(picker) = self.model_picker.as_mut() else {
            self.model_refresh_after = None;
            return false;
        };
        if self.groups[self.active_group].active_id() != Some(picker.session_id.as_str()) {
            self.model_refresh_after = None;
            return false;
        }
        if picker.loading || self.model_refresh_after.is_none_or(|due| now < due) {
            return false;
        }
        self.model_refresh_after = None;
        picker.loading = true;
        self.pending_model_queries.push(picker.session_id.clone());
        true
    }

    pub(super) fn session_effort_levels(&self, id: &str, engine: &str, model: &str) -> Vec<String> {
        if let Some(levels) = self
            .session_catalogs
            .get(id)
            .and_then(|catalog| catalog.efforts(engine, model))
        {
            // An authoritative catalog that omits a model or its efforts must
            // not resurrect a measured fallback for that model.
            levels.to_vec()
        } else {
            effort_choices(engine, model)
                .iter()
                .map(|level| (*level).to_owned())
                .collect()
        }
    }

    pub(super) fn open_effort_picker(&mut self) {
        if self.active_remote() { self.notice = "Remote reasoning effort is controlled on the session host".into(); return; }
        if self.size.width > 0 && (self.size.width < 29 || self.size.height < 11) {
            self.notice = "Enlarge terminal to open effort picker".into();
            return;
        }
        let Some(id) = self.groups[self.active_group]
            .active_id()
            .map(str::to_owned)
        else {
            self.notice = "Select a session to inspect its effort".into();
            return;
        };
        if let Some(effort) = self.pending_effort_verifications.get(&id) {
            self.notice = format!("Requested effort {effort} · awaiting provider verification");
            return;
        }
        let Some((Some(engine), Some(model))) = self.session_identity.get(&id) else {
            self.notice = "Effort capability is unknown for this session".into();
            return;
        };
        if matches!(engine.as_str(), "codex" | "claude" | "antigravity")
            && !self
                .session_catalogs
                .get(&id)
                .is_some_and(|catalog| catalog.reported_for(engine))
        {
            self.effort_catalog_pending = Some((id.clone(), engine.clone(), model.clone()));
            self.model_picker = Some(ModelPicker {
                session_id: id.clone(),
                models: Vec::new(),
                selected: 0,
                note: "Loading effort capabilities for the current model…".into(),
                loading: true,
                catalog_pending: true,
            });
            self.pending_model_queries.push(id);
            self.notice = "Loading current model effort capabilities…".into();
            return;
        }
        let levels = self.session_effort_levels(&id, engine, model);
        if levels.is_empty() {
            self.notice = "Live effort change is unavailable for this session model".into();
            return;
        }
        let selected = self
            .session_efforts
            .get(&id)
            .and_then(|current| levels.iter().position(|level| level == current))
            .unwrap_or(0);
        self.effort_picker = Some(EffortPicker {
            session_id: id,
            engine: engine.clone(),
            model: model.clone(),
            levels,
            selected,
        });
    }

    pub(super) fn select_effort(&mut self) {
        let Some(picker) = self.effort_picker.take() else {
            return;
        };
        if let Some(effort) = self.pending_effort_verifications.get(&picker.session_id) {
            self.notice = format!("Requested effort {effort} · awaiting provider verification");
            return;
        }
        let Some((Some(engine), Some(model))) = self.session_identity.get(&picker.session_id)
        else {
            return;
        };
        if engine != &picker.engine || model != &picker.model {
            return;
        }
        let Some(chosen) = picker.levels.get(picker.selected) else {
            return;
        };
        let allowed = self.session_effort_levels(&picker.session_id, engine, model);
        if !allowed.contains(chosen) {
            return;
        }
        self.pending_effort_verifications
            .insert(picker.session_id.clone(), chosen.clone());
        self.pending_effort_changes
            .push((picker.session_id, chosen.clone()));
        self.notice = format!("Requesting {engine} effort {chosen} for this session…");
    }

    pub(super) fn effort_picker_key(&mut self, key: KeyEvent) -> bool {
        let Some(picker) = self.effort_picker.as_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Esc => {
                self.effort_picker = None;
                self.requested_argument = None;
            }
            KeyCode::Up => picker.selected = picker.selected.saturating_sub(1),
            KeyCode::Down => {
                picker.selected = (picker.selected + 1).min(picker.levels.len().saturating_sub(1))
            }
            KeyCode::Enter => self.select_effort(),
            _ => return false,
        }
        true
    }

    pub(super) fn open_permission_picker(&mut self) {
        if self.active_remote() { self.notice = "Remote permission mode is controlled on the session host".into(); return; }
        if self.size.width > 0 && (self.size.width < 60 || self.size.height < 15) {
            self.notice = "Enlarge terminal to open permission picker".into();
            return;
        }
        let Some(id) = self.groups[self.active_group]
            .active_id()
            .map(str::to_owned)
        else {
            self.notice = "Select a session to inspect permissions".into();
            return;
        };
        if !self
            .session_capabilities
            .get(&id)
            .is_some_and(|capabilities| capabilities.permission_modes)
        {
            self.notice = match self.session_identity.get(&id).and_then(|identity| identity.0.as_deref()) {
                Some("codex") => "This Codex transport cannot change permission modes".into(),
                Some("deepseek" | "glm") =>
                    "This DeepSeek/GLM session cannot change permission modes".into(),
                Some("router") => "This router has no configured CLI permission surface".into(),
                _ => "This session cannot change permission modes".into(),
            };
            return;
        }
        let engine = self.session_identity.get(&id).and_then(|identity| identity.0.as_deref());
        let selected = self
            .permission_modes
            .get(&id)
            .and_then(|mode| permission_index(mode, engine))
            .unwrap_or(0);
        self.permission_picker = Some((id, selected));
        self.permission_confirm_dont_ask = false;
        self.permission_confirm_native_auto = false;
    }

    pub(super) fn select_permission_mode(&mut self) {
        let Some((id, selected)) = self.permission_picker.as_ref() else {
            return;
        };
        if !self
            .session_capabilities
            .get(id)
            .is_some_and(|capabilities| capabilities.permission_modes)
        {
            self.notice = "This session cannot change permission modes".into();
            return;
        }
        let engine = self.session_identity.get(id).and_then(|identity| identity.0.as_deref());
        let Some(mode) = permission_choices(engine).get(*selected).map(|choice| choice.0) else {
            self.notice = "Permission selection changed; reopen the picker".into();
            return;
        };
        if mode == "dontAsk"
            && self
                .permission_modes
                .get(id)
                .is_none_or(|current| current != mode)
            && !self
                .session_activity
                .get(id)
                .is_some_and(|(busy, queued)| !busy && *queued == 0)
        {
            self.notice = "dontAsk requires an idle session with no queued prompts".into();
            return;
        }
        if mode == "dontAsk"
            && self
                .permission_modes
                .get(id)
                .is_none_or(|current| current != mode)
            && !self.permission_confirm_dont_ask
        {
            self.permission_confirm_dont_ask = true;
            self.notice =
                "dontAsk denies unapproved calls silently; press Enter again to confirm".into();
            return;
        }
        if matches!(engine, Some("deepseek" | "glm"))
            && mode == "auto"
            && !self.is_docker_isolated(id)
            && self
                .permission_modes
                .get(id)
                .is_none_or(|current| current != mode)
            && !self.permission_confirm_native_auto
        {
            self.permission_confirm_native_auto = true;
            self.notice = "Native Auto runs without a sandbox (edits, Bash, WebFetch, GitHub run without prompts); press Enter again to confirm".into();
            return;
        }
        self.pending_permission_changes
            .push((id.clone(), mode.to_owned()));
        self.notice = format!("Requesting permission mode · {mode}");
        self.permission_picker = None;
        self.permission_confirm_dont_ask = false;
        self.permission_confirm_native_auto = false;
    }

    pub(super) fn permission_picker_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.permission_picker = None;
                self.permission_confirm_dont_ask = false;
                self.permission_confirm_native_auto = false;
            }
            KeyCode::Up => {
                if let Some((_, selected)) = &mut self.permission_picker {
                    *selected = selected.saturating_sub(1);
                    self.permission_confirm_dont_ask = false;
                    self.permission_confirm_native_auto = false;
                }
            }
            KeyCode::Down => {
                let count = self.permission_picker.as_ref().map(|(id, _)| {
                    permission_choices(self.session_identity.get(id).and_then(|identity| identity.0.as_deref())).len()
                }).unwrap_or(0);
                if let Some((_, selected)) = &mut self.permission_picker {
                    *selected = (*selected + 1).min(count.saturating_sub(1));
                    self.permission_confirm_dont_ask = false;
                    self.permission_confirm_native_auto = false;
                }
            }
            KeyCode::Enter => self.select_permission_mode(),
            _ => return false,
        }
        true
    }

    // Keyboard and mouse selection share the same current capability gate.
    pub(super) fn select_model(&mut self) {
        let Some(picker) = self.model_picker.as_ref().filter(|picker| !picker.loading) else {
            return;
        };
        if !self
            .session_capabilities
            .get(&picker.session_id)
            .is_some_and(|capabilities| capabilities.live_model_switch)
        {
            self.notice = "This session cannot change models".into();
            return;
        }
        let Some(model) = picker.models.get(picker.selected) else {
            return;
        };
        self.pending_model_changes
            .push((picker.session_id.clone(), model.clone()));
        self.notice = format!("Requesting model · {model}");
        self.model_picker = None;
    }

    pub(super) fn model_picker_key(&mut self, key: KeyEvent) -> bool {
        let picker = self.model_picker.as_mut().unwrap();
        match key.code {
            KeyCode::Esc => {
                self.model_picker = None;
                self.effort_catalog_pending = None;
                self.requested_argument = None;
            }
            KeyCode::Up => picker.selected = picker.selected.saturating_sub(1),
            KeyCode::Down => {
                picker.selected = (picker.selected + 1).min(picker.models.len().saturating_sub(1))
            }
            KeyCode::Char('r' | 'R') if !picker.loading => {
                picker.loading = true;
                picker.catalog_pending = false;
                picker.note = "Refreshing this engine's model catalog…".into();
                self.model_refresh_after = None;
                self.pending_model_queries.push(picker.session_id.clone());
            }
            KeyCode::Enter if !picker.loading => self.select_model(),
            _ => return false,
        }
        true
    }

    pub(super) fn manual_tab_available(&mut self) -> bool {
        self.manual_tab_available_for(None)
    }

    pub(super) fn manual_tab_available_for(&mut self, candidate: Option<&str>) -> bool {
        if self
            .groups
            .iter()
            .map(|group| group.tabs.len())
            .sum::<usize>()
            + self.attaching_ids.len()
            + usize::from(self.launching)
            >= panes::MAX_TABS
        {
            self.notice = "256 tab slots occupied · detach a tab before opening another".into();
            return false;
        }
        let retained = self
            .groups
            .iter()
            .flat_map(|group| &group.tabs)
            .chain(self.detached_this_run.iter())
            .chain(self.attaching_ids.iter())
            .filter(|id| {
                !self.killed_this_run.contains(*id) && !self.clear_stop_after_save.contains(*id)
            })
            .collect::<HashSet<_>>();
        if candidate.is_none_or(|id| !retained.iter().any(|retained| retained.as_str() == id))
            && retained.len() + usize::from(self.launching) >= panes::MAX_TABS
        {
            self.notice =
                "256 retained session records · stop an old session before starting another".into();
            return false;
        }
        true
    }

    pub(super) fn open_engine_picker(&mut self) {
        if self.active_remote() { self.notice = "Remote engine is controlled on the session host".into(); return; }
        if !self.manual_tab_available() {
            return;
        }
        if self.size.width > 0 && (self.size.width < 29 || self.size.height < 11) {
            self.notice = "Enlarge terminal to open engine picker".into();
            return;
        }
        let engine = self.groups[self.active_group]
            .active_id()
            .and_then(|id| self.session_identity.get(id))
            .and_then(|identity| identity.0.as_deref());
        let configured = engine_name(launch::configured_engine());
        let explicit_default=crate::settings::raw("engine");
        self.engine_selected = ENGINE_CHOICES.iter().position(|name| *name==explicit_default)
            .or_else(||engine.and_then(|engine| ENGINE_CHOICES.iter().position(|name| *name == engine)))
            .or_else(|| ENGINE_CHOICES.iter().position(|name| *name == configured))
            .unwrap_or(1);
        self.engine_picker = true;
    }

    pub(super) fn engine_picker_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => self.engine_picker = false,
            KeyCode::Up => self.engine_selected = self.engine_selected.saturating_sub(1),
            KeyCode::Down => {
                self.engine_selected = (self.engine_selected + 1).min(ENGINE_CHOICES.len() - 1)
            }
            KeyCode::Enter => {
                self.select_new_engine();
            }
            _ => return false,
        }
        true
    }

    pub(super) fn select_new_engine(&mut self) {
        self.cancel_new_session_catalog();
        self.choice_dropdown = None;
        if !self.manual_tab_available() {
            self.engine_picker = false;
            return;
        }
        let engine = match self.engine_selected {
            0 => launch::Engine::Codex,
            1 => launch::Engine::Claude,
            2 => launch::Engine::DeepSeek,
            3 => launch::Engine::Glm,
            4 => launch::Engine::Router,
            _ => launch::Engine::Antigravity,
        };
        self.engine_picker = false;
        self.new_session=None;
        self.docker_setup=None;
        if engine==launch::Engine::Router {
            let (path,config)=match launch::router_config(None) {
                Ok(value)=>value,
                Err(_)=>{self.notice="Model Router: /settings → Session → Model Router config; enter a private JSON path, Ctrl+P review, Ctrl+S save".into();return;}
            };
            let config_defaults=crate::settings::config_path().map(|path|doxa_state::load_config(&path)).unwrap_or_default();
            let (model,_)=new_session_preferences(engine,&config_defaults,None,None);
            let current_review=self.router_review_result(&path).filter(|review|review.current(&path)).cloned();
            let mut models=vec!["auto".to_owned()];
            if let Some(review)=&current_review {
                models.extend(review.targets.iter().filter(|target|target.availability==crate::router_setup::Availability::Available)
                    .map(|target|target.id.clone()));
            }
            let pending=if current_review.is_some() {false} else {self.start_router_review(path.clone())};
            self.vendor_catalog_pending=None;
            self.new_session=Some(NewSession {
                isolation:doxa_isolation::Profile::Native,engine,router_config:Some(path),model,models,
                model_efforts:HashMap::new(),catalog_note:current_review.as_ref()
                    .map(|review|format!("{} · {}",review.summary(),review.cost_scope()))
                    .unwrap_or_else(||if pending {"Checking current account/catalog targets… no inference"} else {"Account/catalog unverified · R reviews; /settings config"}.into()),
                catalog_pending:pending,launch_error:None,retry_allowed:true,effort:None,prompt:String::new(),field:0,
            });
            // A saved target pin is never silently replaced by the fallback or Auto.
            if self.new_session.as_ref().is_some_and(|form|form.model!="auto" && config.candidate(&form.model).is_none()) {
                self.notice="Saved Router target is absent from the current config; choose Auto or an available exact target".into();
            }
            return;
        }
        let models = vendor_models(engine);
        let engine_id = engine_name(engine);
        let config = crate::settings::config_path()
            .map(|path| doxa_state::load_config(&path))
            .unwrap_or_default();
        let (model, configured_effort) = new_session_preferences(
            engine,
            &config,
            std::env::var("DOXA_MODEL").ok().as_deref(),
            std::env::var("DOXA_EFFORT").ok().as_deref(),
        );
        // A previous account-scoped catalog must not survive a vendor
        // re-selection when a later lookup fails or the credential changes.
        let model_efforts = models
            .iter()
            .map(|name| {
                (
                    (*name).to_owned(),
                    effort_choices(engine_id, name)
                        .iter()
                        .map(|level| (*level).to_owned())
                        .collect(),
                )
            })
            .collect::<HashMap<_, _>>();
        let effort = self
            .next_efforts
            .get(engine_id)
            .cloned()
            .or(configured_effort)
            .filter(|level| {
                models.is_empty() || effort_choices(engine_id, &model).contains(&level.as_str())
            })
            .or_else(|| (!models.is_empty()).then(|| "high".to_owned()));
        self.vendor_catalog_pending = None;
        let catalog_pending = if matches!(engine, launch::Engine::Codex | launch::Engine::Claude | launch::Engine::Antigravity) {
            self.request_new_session_catalog(engine)
        } else { self.request_vendor_catalog(engine) };
        self.new_session = Some(NewSession {
            router_config:None,
            isolation: if engine == launch::Engine::Antigravity {
                doxa_isolation::Profile::Native
            } else {
                doxa_isolation::home().and_then(|home|doxa_isolation::configured_profile(&home)).unwrap_or_default()
            },
            engine,
            model,
            models: models.iter().map(|name| (*name).to_owned()).collect(),
            model_efforts,
            catalog_note: if catalog_pending {
                "Loading this engine's live model catalog…".into()
            } else if models.is_empty() {
                "Live catalog unavailable · R retries; Start uses the displayed model/default".into()
            } else {
                "Static fallback; vendor catalog unavailable".into()
            },
            catalog_pending,
            launch_error: None,
            retry_allowed: true,
            effort,
            prompt: String::new(),
            field: 0,
        });
        self.refresh_docker_setup();
    }

    pub(super) fn request_new_session_catalog(&mut self, engine: launch::Engine) -> bool {
        let Ok(cwd) = std::env::current_dir() else { return false; };
        let request = CatalogRequest { engine, generation: self.catalog_generation, cwd };
        if self.new_session_catalog_pending.is_some() {
            if let Some(job) = self.new_session_catalog_pending.as_ref() {
                job.cancel.store(true, Ordering::Release);
            }
            self.new_session_catalog_queued = Some(request);
            return true;
        }
        self.launch_new_session_catalog(request)
    }

    fn launch_new_session_catalog(&mut self, request: CatalogRequest) -> bool {
        if cfg!(test) || request.generation != self.catalog_generation { return false; }
        let (tx, receiver) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let engine = request.engine;
        let cwd = request.cwd;
        if std::thread::Builder::new().name("new-session-model-catalog".into()).spawn(move || {
            let result = crate::new_session_catalog::load_cancellable(engine, &cwd, &worker_cancel);
            let _ = tx.send(result);
        }).is_err() { return false; }
        self.new_session_catalog_pending = Some(CatalogJob {
            engine, generation: request.generation, cancel, receiver,
        });
        true
    }

    /// Invalidate results as soon as the form changes and ask an active owned
    /// provider process to stop. Its receiver remains installed until reaping
    /// completes, so repeated switches cannot create more than one job.
    pub(super) fn cancel_new_session_catalog(&mut self) {
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        self.new_session_catalog_queued = None;
        if let Some(job) = self.new_session_catalog_pending.as_ref() {
            job.cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn refresh_new_session_catalog(&mut self) {
        self.invalidate_host_auth();
        let Some(engine) = self.new_session.as_ref().filter(|form| !form.catalog_pending).map(|form| form.engine) else { return; };
        self.cancel_new_session_catalog();
        let pending = if matches!(engine, launch::Engine::Codex | launch::Engine::Claude | launch::Engine::Antigravity) {
            self.request_new_session_catalog(engine)
        } else if engine == launch::Engine::Router {
            let Some(path)=self.new_session.as_ref().and_then(|form|form.router_config.clone()) else {return;};
            let pending=self.start_router_review(path);
            if let Some(form)=self.new_session.as_mut() {
                form.catalog_pending=pending;
                form.models=vec!["auto".into()];
                form.catalog_note=if pending {"Refreshing current account/catalog targets… no inference"} else {"Account/catalog unverified · R retries"}.into();
            }
            self.refresh_choice_dropdown();
            return;
        }
        else { self.request_vendor_catalog(engine) };
        if let Some(form) = self.new_session.as_mut() {
            form.catalog_pending = pending;
            form.catalog_note = if pending { "Refreshing live model catalog…" } else { "Live model catalog unavailable · R retries" }.into();
            if matches!(engine, launch::Engine::Codex | launch::Engine::Claude | launch::Engine::Antigravity) { form.models.clear(); }
        }
        self.refresh_choice_dropdown();
    }

    pub(super) fn poll_new_session_catalog(&mut self) -> bool {
        let (engine, generation, result) = match self.new_session_catalog_pending.as_ref() {
            Some(job) => match job.receiver.try_recv() {
                Ok(result) => (job.engine, job.generation, result),
                Err(TryRecvError::Disconnected) => (job.engine, job.generation, Err("Live model catalog worker disconnected")),
                Err(TryRecvError::Empty) => return false,
            },
            None => return false,
        };
        self.new_session_catalog_pending = None;
        let current = generation == self.catalog_generation
            && self.new_session.as_ref().is_some_and(|form| form.engine == engine);
        if current { self.apply_new_session_catalog(engine, result); }
        let mut changed=current;
        if let Some(request) = self.new_session_catalog_queued.take() {
            if request.generation == self.catalog_generation
                && self.new_session.as_ref().is_some_and(|form| form.engine == request.engine) {
                changed=true;
                if !self.launch_new_session_catalog(request) {
                    if let Some(form) = self.new_session.as_mut() {
                        form.catalog_pending = false;
                        form.catalog_note = "Live model catalog unavailable · R retries".into();
                    }
                }
            }
        }
        if current { self.refresh_choice_dropdown(); }
        changed
    }

    fn apply_new_session_catalog(&mut self, engine: launch::Engine,
        result: Result<serde_json::Value, &'static str>) {
        let Some(form) = self.new_session.as_mut().filter(|form| form.engine == engine) else { return; };
        form.catalog_pending = false;
        match result {
            Ok(reply) => {
                form.models = reply["models"].as_array().into_iter().flatten().filter_map(|value| value.as_str())
                    .filter(|model| !model.is_empty() && model.len() <= 128 && !model.chars().any(char::is_control))
                    .take(100).map(str::to_owned).collect();
                let mut seen = HashSet::new();
                form.models.retain(|model| seen.insert(model.clone()));
                if engine == launch::Engine::Antigravity && !form.model.is_empty() && !form.models.contains(&form.model) {
                    let mut matches = reply["capabilities"].as_array().into_iter().flatten()
                        .filter(|row| row["name"] == form.model)
                        .filter_map(|row| row["model"].as_str().filter(|model| form.models.iter().any(|id| id == model)));
                    if let Some(model) = matches.next().filter(|_| matches.next().is_none()) {
                        form.model = model.to_owned();
                    }
                } else if !form.models.is_empty() && !form.models.contains(&form.model) {
                    form.model = reply["capabilities"].as_array().into_iter().flatten()
                        .find(|row| row["is_default"] == true && row["model"].as_str().is_some_and(|model| form.models.iter().any(|id| id == model)))
                        .and_then(|row| row["model"].as_str()).map(str::to_owned).unwrap_or_else(|| form.models[0].clone());
                }
                form.catalog_note = if form.models.is_empty() { "Live catalog returned no selectable models · R retries".into() }
                    else { reply["note"].as_str().map(super::safe_label).unwrap_or_else(|| "Live engine model catalog".into()) };
            }
            Err(error) => { form.models.clear(); form.catalog_note = format!("{error} · R retries; Start uses displayed model/default"); }
        }
    }

    pub(super) fn request_vendor_catalog(&mut self, engine: launch::Engine) -> bool {
        self.vendor_catalog_pending = None;
        let vendor = match engine {
            launch::Engine::DeepSeek => doxa_vendors::Vendor::DeepSeek,
            launch::Engine::Glm => doxa_vendors::Vendor::Glm,
            _ => return false,
        };
        if cfg!(test) || !doxa_vendors::credentials::status(vendor).is_ok_and(|status| status != doxa_vendors::credentials::CredentialStatus::Missing) { return false; }
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()
                .and_then(|runtime| runtime.block_on(doxa_vendors::catalog_models(vendor)));
            let _ = tx.send(result);
        });
        self.vendor_catalog_pending = Some((engine, rx));
        true
    }

    pub(super) fn poll_vendor_catalog(&mut self) -> bool {
        let result = match self.vendor_catalog_pending.as_ref() {
            Some((engine, rx)) => match rx.try_recv() {
                Ok(result) => Some((*engine, result)),
                Err(TryRecvError::Disconnected) => Some((*engine, None)),
                Err(TryRecvError::Empty) => None,
            },
            None => None,
        };
        let Some((engine, result)) = result else {
            return false;
        };
        self.vendor_catalog_pending = None;
        let Some(form) = self
            .new_session
            .as_mut()
            .filter(|form| form.engine == engine)
        else {
            return false;
        };
        form.catalog_pending = false;
        if let Some(live) = result {
            let vetted = vendor_models(engine);
            let mut model_efforts = HashMap::new();
            let mut defaults = HashMap::new();
            let mut metadata_count = 0;
            for row in live {
                let row = row.resolved(if engine == launch::Engine::DeepSeek {
                    doxa_vendors::Vendor::DeepSeek
                } else { doxa_vendors::Vendor::Glm });
                let known = vetted.contains(&row.id.as_str());
                let mut levels = row.efforts.clone();
                if row.effort_metadata_present && !row.efforts.is_empty() {
                    metadata_count += 1;
                    // The DeepSeek catalogue omits `none`, which disables thinking;
                    // only the measured legacy models may offer it.
                    if engine == launch::Engine::DeepSeek
                        && known
                        && !levels.iter().any(|level| level == "none")
                    {
                        levels.insert(0, "none".into());
                    }
                }
                if !levels.is_empty() {
                    if let Some(default) = row.default_effort {
                        defaults.insert(row.id.clone(), default);
                    }
                    model_efforts.insert(row.id, levels);
                }
            }
            form.models = model_efforts.keys().cloned().collect();
            form.models.sort();
            form.model_efforts = model_efforts;
            form.catalog_note = if form.models.is_empty() {
                "Live catalog has no models with verified effort support; choose another engine or retry later".into()
            } else if metadata_count > 0 {
                "Live vendor catalog · per-model effort where available; known models use measured fallback".into()
            } else {
                "Live vendor catalog · measured effort fallback for known models".into()
            };
            if !form.models.contains(&form.model) {
                form.model = form.models.first().cloned().unwrap_or_default();
            }
            let levels = form
                .model_efforts
                .get(&form.model)
                .cloned()
                .unwrap_or_default();
            if form
                .effort
                .as_ref()
                .is_none_or(|level| !levels.contains(level))
            {
                form.effort = defaults
                    .get(&form.model)
                    .cloned()
                    .or_else(|| levels.iter().find(|level| *level == "high").cloned())
                    .or_else(|| levels.first().cloned());
            }
        } else {
            form.catalog_note = "Static fallback; vendor catalog unavailable".into();
        }
        self.refresh_choice_dropdown();
        true
    }

    pub(super) fn retain_launch_failure(&mut self) {
        if let Some(form) = self.new_session.as_mut() {
            form.launch_error = Some(self.notice.clone());
        }
        if self.sessions.is_empty() {
            self.awaiting_initial_attach = false;
            self.startup_recovery = Some(self.notice.clone());
        }
    }

    pub(super) fn new_session_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('o') {
            return self.open_docker_settings();
        }
        if self.choice_dropdown.is_some() { return self.choice_dropdown_key(key); }
        if matches!(key.code, KeyCode::Enter | KeyCode::Left | KeyCode::Right)
            && self.open_new_session_dropdown() { return true; }
        if self.launching {
            if key.code == KeyCode::Esc {
                self.cancel_new_session_catalog();
                self.new_session = None;
            }
            return true;
        }
        let form = self.new_session.as_mut().unwrap();
        let vendor = !vendor_models(form.engine).is_empty();
        let router = form.engine==launch::Engine::Router;
        let fields = form.field_count();
        let prompt_field = form.prompt_field();
        match key.code {
            KeyCode::Esc => { self.cancel_new_session_catalog(); self.new_session = None; }
            KeyCode::Tab | KeyCode::Down => form.field = (form.field + 1) % fields,
            KeyCode::BackTab | KeyCode::Up => form.field = (form.field + fields - 1) % fields,
            KeyCode::Backspace => {
                if form.field == prompt_field {
                    form.prompt.pop();
                }
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !c.is_control() =>
            {
                if form.field == prompt_field {
                    if form.prompt.len() + c.len_utf8() <= MAX_INPUT_BYTES {
                        form.prompt.push(c);
                    }
                }
            }
            KeyCode::Enter if form.field < fields-1 => form.field += 1,
            KeyCode::Enter => {
                if self.launching {
                    self.notice = "Session launch already in progress".into();
                    return true;
                }
                if form.catalog_pending {
                    self.notice = "Waiting for live model catalog".into();
                    return true;
                }
                if !form.models.is_empty() && !form.models.contains(&form.model) {
                    self.notice = "Model catalog changed; choose an available model".into();
                    return true;
                }
                if vendor && form.models.is_empty() {
                    self.notice = "No verified models with effort capability are available".into();
                    return true;
                }
                if !form.retry_allowed {
                    return true;
                }
                if !self.manual_tab_available() {
                    return true;
                }
                self.refresh_docker_setup();
                if let Some(setup) = self.docker_setup.as_ref().filter(|setup| !setup.ready()) {
                    self.notice = "Docker setup required · Ctrl+O opens Docker image Settings · containers/session/README.md".into();
                    self.new_session.as_mut().unwrap().launch_error = Some(format!("Docker setup: {}", setup.label()));
                    return true;
                }
                let form = self.new_session.as_ref().unwrap().clone();
                let mut options = launch::LaunchOptions {
                    isolation: Some(form.isolation),
                    engine: form.engine,
                    router_config:form.router_config.clone(),
                    ..Default::default()
                };
                if !form.model.trim().is_empty() {
                    options.model = Some(form.model.trim().to_owned());
                }
                if router && (!form.models.contains(&form.model) || form.router_config.is_none()) {
                    self.notice="Router target or reviewed config changed; session was not started".into();return true;
                }
                if router && !form.router_config.as_deref().is_some_and(|path|self.router_review_result(path)
                    .is_some_and(|review|review.ready() && review.current(path))) {
                    self.notice="Model Router config/account/catalog unverified or expired; R reviews before Start".into();return true;
                }
                if vendor {
                    let allowed = form
                        .model_efforts
                        .get(&form.model)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    if !form.models.contains(&form.model)
                        || form
                            .effort
                            .as_ref()
                            .is_none_or(|level| !allowed.contains(level))
                    {
                        self.notice =
                            "Model or effort capability changed; session was not started".into();
                        return true;
                    }
                }
                if vendor || form.engine == launch::Engine::Antigravity {
                    options.effort = form.effort;
                }
                if matches!(form.engine,launch::Engine::Claude | launch::Engine::Router) {
                    options.claude_bin =
                        std::env::var_os("DOXA_CLAUDE_BIN").map(PathBuf::from);
                }
                let prompt = if form.prompt.trim().is_empty() {
                    None
                } else {
                    Some(form.prompt)
                };
                self.pending_launches
                    .push((options, prompt, self.active_group));
                self.new_session.as_mut().unwrap().launch_error = None;
                self.launching = true;
                self.notice = format!("Starting {} session…", engine_name(form.engine));
            }
            _ => return false,
        }
        true
    }
}
