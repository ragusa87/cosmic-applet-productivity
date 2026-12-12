use std::collections::HashMap;

use cosmic::Element;
use cosmic::app::Task;
use cosmic::iced::{self, Alignment, Length, Size, Subscription};
use cosmic::widget::{
    Column, Row, button, container, dropdown, scrollable, spin_button, text, text_input, toggler,
};
use uuid::Uuid;

use crate::apply;
use crate::cap_exceptions::{CapException, default_cap_exceptions};
use crate::config::{APP_ID, Config};
use crate::models::{OutputSelector, Rule, WorkspaceTarget};
use crate::wayland::{
    OutputSnapshot, ToplevelSnapshot, WlEvent, WlSender, WorkspaceSnapshot, run as wl_run,
};

pub fn run() -> iced::Result {
    let settings = cosmic::app::Settings::default().size(Size::new(680.0, 600.0));
    cosmic::app::run::<SettingsApp>(settings, ())
}

#[derive(Default)]
pub struct SettingsApp {
    core: cosmic::Core,
    config: Config,
    workspaces: Vec<WorkspaceSnapshot>,
    toplevels: Vec<ToplevelSnapshot>,
    outputs: Vec<OutputSnapshot>,
    // Both label vectors start with a synthetic "pick…" entry at index 0 so
    // the dropdown always has something visible to render when nothing real
    // is selected. The real items live at index 1..=N.
    workspace_labels: Vec<String>,
    // Selectable workspace destinations, parallel to `workspace_labels[1..]`
    // (label index 0 is the synthetic "pick…" placeholder). `form.workspace_idx`
    // indexes into this. Rebuilt from the live snapshot in `refresh_labels`.
    ws_choices: Vec<WsChoice>,
    toplevel_labels: Vec<String>,
    form: Form,
    // Draft inputs for a new cap exception (experimental card).
    exc_appid: String,
    exc_title: String,
    status: Option<Status>,
    sender: Option<WlSender>,
    try_results: HashMap<Uuid, TryResultEntry>,
    next_try_token: u64,
}

#[derive(Debug, Clone)]
struct TryResultEntry {
    token: u64,
    outcome: TryOutcome,
}

#[derive(Debug, Clone)]
enum TryOutcome {
    Moved { count: usize, target: String },
    NoMatch,
    NoMonitor(String),
    NoSender,
}

const TRY_RESULT_TTL_SECS: u64 = 3;

#[derive(Debug, Clone)]
enum Status {
    Info(String),
    Error(String),
}

impl Status {
    fn info(s: impl Into<String>) -> Self {
        Self::Info(s.into())
    }
    fn error(s: impl Into<String>) -> Self {
        Self::Error(s.into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormMode {
    Idle,
    Creating,
    Editing(Uuid),
}

impl FormMode {
    fn is_open(&self) -> bool {
        !matches!(self, FormMode::Idle)
    }
    fn editing_id(&self) -> Option<Uuid> {
        match self {
            FormMode::Editing(id) => Some(*id),
            _ => None,
        }
    }
}

/// How the rule editor picks the target monitor. `Connector` is the legacy
/// exact-port match; the rest map onto an [`OutputSelector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonitorMatch {
    Connector,
    Portrait,
    Landscape,
    Builtin,
    External,
    MakeModel,
}

impl MonitorMatch {
    const ALL: [Self; 6] = [
        Self::Connector,
        Self::Portrait,
        Self::Landscape,
        Self::Builtin,
        Self::External,
        Self::MakeModel,
    ];
    const LABELS: [&'static str; 6] = [
        "This connector (port)",
        "Any portrait monitor",
        "Any landscape monitor",
        "The built-in screen",
        "Any external monitor",
        "This make and model",
    ];

    fn from_rule(rule: &Rule) -> Self {
        match &rule.output_selector {
            None => Self::Connector,
            Some(OutputSelector::Portrait) => Self::Portrait,
            Some(OutputSelector::Landscape) => Self::Landscape,
            Some(OutputSelector::Builtin) => Self::Builtin,
            Some(OutputSelector::External) => Self::External,
            Some(OutputSelector::MakeModel { .. }) => Self::MakeModel,
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }
}

#[derive(Debug, Clone)]
struct Form {
    app_id: String,
    title_contains: String,
    workspace_idx: Option<usize>, // index into `workspaces` (real, not label-shifted)
    picked_toplevel_idx: Option<usize>, // index into `toplevels`
    switch_to_workspace: bool,
    skip_empty_title: bool,
    monitor_match: MonitorMatch,
    mode: FormMode,
}

impl Default for Form {
    fn default() -> Self {
        // skip_empty_title mirrors `Rule`'s default — see models.rs.
        Self {
            app_id: String::new(),
            title_contains: String::new(),
            workspace_idx: None,
            picked_toplevel_idx: None,
            switch_to_workspace: false,
            skip_empty_title: true,
            monitor_match: MonitorMatch::Connector,
            mode: FormMode::Idle,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Msg {
    WlEvt(WlEvent),
    FormAppId(String),
    FormTitle(String),
    /// Receives the dropdown's label-index (0 = the synthetic placeholder).
    FormPickToplevel(usize),
    /// Receives the dropdown's label-index (0 = the synthetic placeholder).
    FormPickWorkspace(usize),
    FormMonitorMatch(usize),
    FormSwitchToWorkspace(bool),
    FormSkipEmptyTitle(bool),
    StartCreate,
    SaveRule,
    EditRule(Uuid),
    CancelEdit,
    DeleteRule(Uuid),
    DuplicateRule(Uuid),
    MoveRuleUp(Uuid),
    MoveRuleDown(Uuid),
    ToggleEnabled(Uuid),
    TryNow(Uuid),
    ClearTryResult {
        id: Uuid,
        token: u64,
    },
    OpenWorkspaceOverview,
    OverviewResult(Result<(), String>),
    ToggleCapEnabled(bool),
    CapMaxWindows(u32),
    ToggleCapOnlyPlaceNew(bool),
    CapExcAppId(String),
    CapExcTitle(String),
    CapExcAdd,
    CapExcDelete(usize),
    CapExcToggle(usize),
    CapExcRestoreDefaults,
}

impl cosmic::Application for SettingsApp {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Msg;

    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &cosmic::Core {
        &self.core
    }
    fn core_mut(&mut self) -> &mut cosmic::Core {
        &mut self.core
    }

    fn init(core: cosmic::Core, _flags: Self::Flags) -> (Self, Task<Self::Message>) {
        let mut app = Self {
            core,
            config: Config::load(),
            ..Self::default()
        };
        app.refresh_labels();
        (app, Task::none())
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        Subscription::run(wl_run).map(Msg::WlEvt)
    }

    fn view(&self) -> Element<'_, Self::Message> {
        let header = text::title3("COSMIC Window Rules");

        let mut root = Column::new().padding(16).spacing(12).push(header);

        // While the experimental cap is enabled it fully overrides rules, so
        // the rules UI (list, editor, pin tip) is hidden to avoid implying
        // rules are still in effect.
        if !self.config.cap_enabled {
            let sub = text::caption(
                "When a window matching App ID (and optionally a title substring) appears, \
                 send it to the chosen workspace once. Add several rules for the same \
                 window to build a fallback: the topmost whose monitor is connected wins \
                 (reorder with ↑/↓).",
            );

            let form_open = self.form.mode.is_open();
            let editing_id = self.form.mode.editing_id();

            // Rules card: header (heading + Add rule button) + list / empty-state.
            let mut add_btn = button::suggested("Add rule");
            if !form_open {
                add_btn = add_btn.on_press(Msg::StartCreate);
            }
            let rules_header = Row::new()
                .align_y(Alignment::Center)
                .spacing(8)
                .push(text::heading("Rules").width(Length::Fill))
                .push(add_btn);

            let rules_body: Element<'_, Msg> = if self.config.rules.is_empty() {
                text::caption("No rules yet. Click \"Add rule\" to get started.").into()
            } else {
                let total = self.config.rules.len();
                let mut col = Column::new().spacing(6);
                for (idx, r) in self.config.rules.iter().enumerate() {
                    col = col.push(rule_row(
                        r,
                        &self.workspaces,
                        &self.outputs,
                        idx,
                        total,
                        form_open,
                        editing_id,
                        self.try_results.get(&r.id).map(|e| &e.outcome),
                    ));
                }
                col.into()
            };

            let rules_card =
                container(Column::new().spacing(8).push(rules_header).push(rules_body))
                    .padding(12)
                    .width(Length::Fill)
                    .class(cosmic::theme::Container::Card);

            root = root.push(sub).push(rules_card);
            if form_open {
                root = root.push(self.form_card());
            }
            root = root.push(pin_workspace_tip());
        }

        root = root.push(self.experimental_card());

        container(scrollable(root).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    #[allow(clippy::too_many_lines)]
    fn update(&mut self, message: Self::Message) -> Task<Self::Message> {
        match message {
            Msg::WlEvt(ev) => self.on_wl(ev),
            Msg::FormAppId(s) => self.form.app_id = s,
            Msg::FormTitle(s) => self.form.title_contains = s,
            Msg::FormPickToplevel(label_idx) => {
                // label_idx 0 = synthetic placeholder
                if label_idx == 0 {
                    self.form.picked_toplevel_idx = None;
                } else {
                    let real = label_idx - 1;
                    self.form.picked_toplevel_idx = Some(real);
                    if let Some(t) = self.toplevels.get(real) {
                        self.form.app_id = t.app_id.clone();
                    }
                }
            }
            Msg::FormPickWorkspace(label_idx) => {
                if label_idx == 0 {
                    self.form.workspace_idx = None;
                } else {
                    self.form.workspace_idx = Some(label_idx - 1);
                }
            }
            Msg::FormMonitorMatch(idx) => {
                if let Some(m) = MonitorMatch::ALL.get(idx) {
                    self.form.monitor_match = *m;
                }
            }
            Msg::FormSwitchToWorkspace(v) => self.form.switch_to_workspace = v,
            Msg::FormSkipEmptyTitle(v) => self.form.skip_empty_title = v,
            Msg::StartCreate => {
                self.form = Form::default();
                self.form.mode = FormMode::Creating;
                self.status = None;
                // Drop any leftover "not connected" entry from a prior edit.
                self.refresh_labels();
            }
            Msg::SaveRule => self.save_rule(),
            Msg::EditRule(id) => self.start_edit(id),
            Msg::CancelEdit => {
                let was_editing = matches!(self.form.mode, FormMode::Editing(_));
                self.form = Form::default();
                self.refresh_labels();
                self.status = Some(Status::info(if was_editing {
                    "Edit cancelled."
                } else {
                    "Cancelled."
                }));
            }
            Msg::DeleteRule(id) => self.delete_rule(id),
            Msg::DuplicateRule(id) => self.duplicate_rule(id),
            Msg::MoveRuleUp(id) => self.move_rule(id, -1),
            Msg::MoveRuleDown(id) => self.move_rule(id, 1),
            Msg::ToggleEnabled(id) => self.toggle_enabled(id),
            Msg::TryNow(id) => return self.try_now(id),
            Msg::ClearTryResult { id, token } => {
                if self.try_results.get(&id).is_some_and(|e| e.token == token) {
                    self.try_results.remove(&id);
                }
            }
            Msg::OpenWorkspaceOverview => {
                return cosmic::task::future(async move {
                    let res = crate::dbus::show_workspace_overview()
                        .await
                        .map_err(|e| e.to_string());
                    Msg::OverviewResult(res)
                });
            }
            Msg::OverviewResult(Ok(())) => {
                self.status = Some(Status::info("Workspace overview opened."));
            }
            Msg::OverviewResult(Err(e)) => {
                self.status = Some(Status::error(format!("Failed to open overview: {e}")));
            }
            Msg::ToggleCapEnabled(v) => {
                self.config.cap_enabled = v;
                self.save_config();
            }
            Msg::CapMaxWindows(v) => {
                self.config.cap_max_windows = v.max(1);
                self.save_config();
            }
            Msg::ToggleCapOnlyPlaceNew(v) => {
                self.config.cap_only_place_new = v;
                self.save_config();
            }
            Msg::CapExcAppId(s) => self.exc_appid = s,
            Msg::CapExcTitle(s) => self.exc_title = s,
            Msg::CapExcAdd => self.add_cap_exception(),
            Msg::CapExcDelete(idx) => {
                if idx < self.config.cap_exceptions.len() {
                    self.config.cap_exceptions.remove(idx);
                    self.save_config();
                }
            }
            Msg::CapExcToggle(idx) => {
                if let Some(e) = self.config.cap_exceptions.get_mut(idx) {
                    e.enabled = !e.enabled;
                    self.save_config();
                }
            }
            Msg::CapExcRestoreDefaults => {
                self.config.cap_exceptions = default_cap_exceptions();
                self.save_config();
                self.status = Some(Status::info("Built-in exceptions restored."));
            }
        }
        Task::none()
    }
}

impl SettingsApp {
    fn on_wl(&mut self, ev: WlEvent) {
        match ev {
            WlEvent::Snapshot {
                workspaces,
                toplevels,
                outputs,
                ..
            } => {
                self.workspaces = workspaces;
                self.toplevels = toplevels;
                self.outputs = outputs;
                self.refresh_labels();
            }
            WlEvent::Ready { cmd_tx, .. } => {
                self.sender = Some(cmd_tx);
            }
            WlEvent::NewToplevel(_) => {}
        }
    }

    fn refresh_labels(&mut self) {
        let pick_count = self.toplevels.len();
        let mut tl = Vec::with_capacity(self.toplevels.len() + 1);
        tl.push(if pick_count == 0 {
            "— no open windows visible —".to_owned()
        } else {
            format!("— pick one of {pick_count} open window(s) —")
        });
        for t in &self.toplevels {
            tl.push(format!("{} — {}", t.app_id, truncate(&t.title, 48)));
        }
        self.toplevel_labels = tl;

        self.ws_choices = build_ws_choices(&self.workspaces, &self.outputs, self.editing_rule());
        let ws_count = self.ws_choices.len();
        let mut ws = Vec::with_capacity(ws_count + 1);
        ws.push(if ws_count == 0 {
            "— no workspaces yet —".to_owned()
        } else {
            format!("— pick one of {ws_count} workspace(s) —")
        });
        for c in &self.ws_choices {
            ws.push(c.label.clone());
        }
        self.workspace_labels = ws;
    }

    fn save_config(&mut self) {
        if let Err(e) = self.config.save() {
            self.status = Some(Status::error(format!("Save failed: {e}")));
        }
    }

    fn editing_rule(&self) -> Option<&Rule> {
        let id = self.form.mode.editing_id()?;
        self.config.rules.iter().find(|r| r.id == id)
    }

    fn save_rule(&mut self) {
        let app_id = self.form.app_id.trim().to_owned();
        if app_id.is_empty() {
            self.status = Some(Status::error("App ID is required."));
            return;
        }
        let Some(ws_idx) = self.form.workspace_idx else {
            self.status = Some(Status::error("Choose a target workspace."));
            return;
        };
        let Some(choice) = self.ws_choices.get(ws_idx) else {
            self.status = Some(Status::error("Selected workspace no longer exists."));
            return;
        };
        let target = choice.target.clone();
        let (target_output, output_selector) = match self.selector_for(choice) {
            Ok(v) => v,
            Err(e) => {
                self.status = Some(Status::error(e));
                return;
            }
        };
        let title = self.form.title_contains.trim();
        let title_contains = if title.is_empty() {
            None
        } else {
            Some(title.to_owned())
        };

        // The new rule (its id is discarded if we end up editing in place).
        let mut candidate = Rule::new(&app_id, target.clone());
        candidate.title_contains.clone_from(&title_contains);
        candidate.target_output.clone_from(&target_output);
        candidate.output_selector.clone_from(&output_selector);
        candidate.switch_to_workspace = self.form.switch_to_workspace;
        candidate.skip_empty_title = self.form.skip_empty_title;

        // Reject only an *exact* duplicate — same window match AND same
        // workspace+output destination. Two rules matching the same window but
        // pointing at different workspaces/monitors are allowed: they form an
        // ordered fallback list (see `select_rule` in app.rs). When editing,
        // the rule being edited is exempted.
        let editing_id = self.form.mode.editing_id();
        if let Some(dup) = self
            .config
            .rules
            .iter()
            .find(|r| editing_id != Some(r.id) && r.is_duplicate_of(&candidate))
        {
            self.status = Some(Status::error(format!(
                "An identical rule for {} already targets workspace {} — \
                 edit or delete it instead.",
                dup.app_id,
                dup.target.display()
            )));
            return;
        }

        if let Some(id) = editing_id {
            // Edit existing — preserve id, label, enabled, mode.
            if let Some(r) = self.config.rules.iter_mut().find(|r| r.id == id) {
                r.app_id = app_id;
                r.label = r.app_id.clone();
                r.title_contains = title_contains;
                r.target = target;
                r.target_output = target_output;
                r.output_selector = output_selector;
                r.switch_to_workspace = self.form.switch_to_workspace;
                r.skip_empty_title = self.form.skip_empty_title;
                self.try_results.remove(&id);
            } else {
                self.status = Some(Status::error("Rule no longer exists."));
                return;
            }
        } else {
            self.config.rules.push(candidate);
        }

        if let Err(e) = self.config.save() {
            self.status = Some(Status::error(format!("Save failed: {e}")));
            return;
        }
        let was_editing = editing_id.is_some();
        self.form = Form::default();
        self.refresh_labels();
        self.status = Some(Status::info(if was_editing {
            "Rule updated."
        } else {
            "Rule added."
        }));
    }

    fn start_edit(&mut self, id: Uuid) {
        let Some(rule) = self.config.rules.iter().find(|r| r.id == id).cloned() else {
            self.status = Some(Status::error("Rule not found."));
            return;
        };
        self.form = Form {
            app_id: rule.app_id.clone(),
            title_contains: rule.title_contains.clone().unwrap_or_default(),
            workspace_idx: None,
            picked_toplevel_idx: None,
            switch_to_workspace: rule.switch_to_workspace,
            skip_empty_title: rule.skip_empty_title,
            monitor_match: MonitorMatch::from_rule(&rule),
            mode: FormMode::Editing(id),
        };
        // Rebuild the choices now that we're editing: `build_ws_choices` keeps
        // the rule's saved destination selectable even if its monitor is
        // disconnected (a synthetic "not connected" entry), so the dropdown can
        // point at it and the rule can be saved unchanged. Resolve the index by
        // the same predicate — the entry is guaranteed present.
        self.refresh_labels();
        self.form.workspace_idx = self
            .ws_choices
            .iter()
            .position(|c| choice_matches_rule(c, &rule, &self.outputs));
        self.status = Some(Status::info(format!("Editing rule for {}", rule.app_id)));
    }

    /// Turn the form's monitor choice into the rule's `(target_output,
    /// output_selector)` pair.
    fn selector_for(
        &self,
        choice: &WsChoice,
    ) -> Result<(Option<String>, Option<OutputSelector>), String> {
        let sel = match self.form.monitor_match {
            MonitorMatch::Connector => return Ok((choice.output.clone(), None)),
            MonitorMatch::Portrait => OutputSelector::Portrait,
            MonitorMatch::Landscape => OutputSelector::Landscape,
            MonitorMatch::Builtin => OutputSelector::Builtin,
            MonitorMatch::External => OutputSelector::External,
            MonitorMatch::MakeModel => {
                let live = choice
                    .output
                    .as_deref()
                    .and_then(|n| self.outputs.iter().find(|o| o.name == n));
                match live {
                    Some(o) if o.make.is_empty() && o.model.is_empty() => {
                        return Err(format!(
                            "{} doesn't report a make or model; match it another way.",
                            o.name
                        ));
                    }
                    Some(o) => OutputSelector::MakeModel {
                        make: o.make.clone(),
                        model: o.model.clone(),
                    },
                    // The saved destination's monitor is unplugged: keep the
                    // make and model the rule already has.
                    None => match self.editing_rule().and_then(|r| r.output_selector.clone()) {
                        Some(mm @ OutputSelector::MakeModel { .. }) if choice.synthetic => mm,
                        _ => {
                            return Err("Pick a workspace on a connected monitor to read \
                                        its make and model."
                                .to_owned());
                        }
                    },
                }
            }
        };
        Ok((None, Some(sel)))
    }

    fn delete_rule(&mut self, id: Uuid) {
        self.config.rules.retain(|r| r.id != id);
        self.try_results.remove(&id);
        if self.form.mode.editing_id() == Some(id) {
            self.form = Form::default();
        }
        self.refresh_labels();
        if let Err(e) = self.config.save() {
            self.status = Some(Status::error(format!("Save failed: {e}")));
        }
    }

    fn duplicate_rule(&mut self, id: Uuid) {
        let Some(pos) = self.config.rules.iter().position(|r| r.id == id) else {
            return;
        };
        // Insert the copy disabled and directly after the source, then open it
        // in the editor. The uniqueness check rejects saving it as-is (same
        // app_id + title as the original), forcing the user to differentiate
        // it before it can act.
        let mut dup = self.config.rules[pos].duplicated();
        dup.enabled = false;
        let new_id = dup.id;
        self.config.rules.insert(pos + 1, dup);
        if let Err(e) = self.config.save() {
            self.status = Some(Status::error(format!("Save failed: {e}")));
            return;
        }
        self.start_edit(new_id);
        self.status = Some(Status::info("Duplicated — adjust the copy, then save."));
    }

    fn move_rule(&mut self, id: Uuid, delta: i32) {
        let Some(pos) = self.config.rules.iter().position(|r| r.id == id) else {
            return;
        };
        let swap_with = match delta {
            -1 if pos > 0 => pos - 1,
            1 if pos + 1 < self.config.rules.len() => pos + 1,
            _ => return,
        };
        self.config.rules.swap(pos, swap_with);
        if let Err(e) = self.config.save() {
            self.status = Some(Status::error(format!("Save failed: {e}")));
        }
    }

    fn toggle_enabled(&mut self, id: Uuid) {
        if let Some(r) = self.config.rules.iter_mut().find(|r| r.id == id) {
            r.enabled = !r.enabled;
        }
        // The "try now" outcome is tied to the rule's previous enabled state
        // and target; clear it so the row doesn't show a stale caption while
        // the rule sits in its new state.
        self.try_results.remove(&id);
        if let Err(e) = self.config.save() {
            self.status = Some(Status::error(format!("Save failed: {e}")));
        }
    }

    fn try_now(&mut self, id: Uuid) -> Task<Msg> {
        let Some(rule) = self.config.rules.iter().find(|r| r.id == id).cloned() else {
            return Task::none();
        };
        let outcome = match self.sender.as_ref() {
            Some(sender) => match apply::apply_rule(
                &rule,
                &self.toplevels,
                &self.workspaces,
                &self.outputs,
                sender,
                true,
            ) {
                None => TryOutcome::NoMonitor(
                    rule.output_selector
                        .as_ref()
                        .map_or_default(OutputSelector::describe),
                ),
                Some(0) => TryOutcome::NoMatch,
                Some(count) => TryOutcome::Moved {
                    count,
                    target: render_target(&rule, &self.workspaces, &self.outputs),
                },
            },
            None => TryOutcome::NoSender,
        };

        // Bump the token so a still-pending clear-timer from a previous
        // click on this row can't wipe the fresh outcome.
        self.next_try_token = self.next_try_token.wrapping_add(1);
        let token = self.next_try_token;
        self.try_results
            .insert(id, TryResultEntry { token, outcome });

        cosmic::task::future(async move {
            tokio::time::sleep(std::time::Duration::from_secs(TRY_RESULT_TTL_SECS)).await;
            Msg::ClearTryResult { id, token }
        })
    }

    fn add_cap_exception(&mut self) {
        match validate_exception(&self.exc_appid, &self.exc_title) {
            Ok(exc) => {
                self.config.cap_exceptions.push(exc);
                self.save_config();
                self.exc_appid.clear();
                self.exc_title.clear();
                self.status = Some(Status::info("Exception added."));
            }
            Err(e) => self.status = Some(Status::error(e)),
        }
    }

    fn form_card(&self) -> Element<'_, Msg> {
        let is_editing = matches!(self.form.mode, FormMode::Editing(_));
        let heading_text = if is_editing { "Edit rule" } else { "Add rule" };
        let save_label = if is_editing {
            "Save changes"
        } else {
            "Add rule"
        };

        let header_row = Row::new()
            .align_y(Alignment::Center)
            .spacing(8)
            .push(text::heading(heading_text).width(Length::Fill))
            .push(button::standard("Cancel").on_press(Msg::CancelEdit));

        let app_id = text_input("e.g. org.mozilla.firefox", &self.form.app_id)
            .label("App ID (required, exact)")
            .on_input(Msg::FormAppId);
        let title = text_input("optional substring", &self.form.title_contains)
            .label("Title contains (optional)")
            .on_input(Msg::FormTitle);

        let pick_label_idx = self
            .form
            .picked_toplevel_idx
            .map_or(Some(0), |i| Some(i + 1));
        let ws_label_idx = self.form.workspace_idx.map_or(Some(0), |i| Some(i + 1));

        let pick = dropdown(&self.toplevel_labels, pick_label_idx, Msg::FormPickToplevel);
        let ws_pick = dropdown(&self.workspace_labels, ws_label_idx, Msg::FormPickWorkspace);

        let pick_section = labeled_picker("Pick an open window (autofills App ID)", pick.into());
        let ws_section = labeled_picker("Target workspace", ws_pick.into());

        let monitor_pick = dropdown(
            &MonitorMatch::LABELS,
            Some(self.form.monitor_match.index()),
            Msg::FormMonitorMatch,
        );
        let monitor_hint = match self.form.monitor_match {
            MonitorMatch::Connector => {
                "Uses the monitor of the workspace picked above, by port name. \
                 The rule stops matching if that monitor is plugged into another port."
            }
            MonitorMatch::MakeModel => {
                "Reads the make and model of the workspace's monitor above, so \
                 the rule follows that monitor to any port."
            }
            _ => {
                "Only the workspace is taken from the pick above; the monitor is \
                 whichever connected one fits (lowest port name if several do). \
                 When none fits, the rule is skipped and the next one is tried."
            }
        };
        let monitor_section = container(
            Column::new()
                .spacing(4)
                .push(text::caption("Match monitor by"))
                .push(monitor_pick)
                .push(text::caption(monitor_hint)),
        )
        .padding(8)
        .width(Length::Fill)
        .class(cosmic::theme::Container::Card);

        let switch_toggle = toggler(self.form.switch_to_workspace)
            .label("Switch to the chosen workspace".to_owned())
            .on_toggle(Msg::FormSwitchToWorkspace);

        let skip_empty_toggle = toggler(self.form.skip_empty_title)
            .label("Skip windows with an empty title".to_owned())
            .on_toggle(Msg::FormSkipEmptyTitle);

        let status: Element<'_, Msg> = match &self.status {
            Some(Status::Info(s)) => text::caption(s.clone()).into(),
            Some(Status::Error(s)) => text::caption(s.clone())
                .class(cosmic::theme::Text::Custom(error_text_style))
                .into(),
            None => text::caption("").into(),
        };

        let footer = Row::new()
            .spacing(8)
            .push(button::standard("Cancel").on_press(Msg::CancelEdit))
            .push(button::suggested(save_label).on_press(Msg::SaveRule));

        let body = Column::new()
            .spacing(10)
            .push(header_row)
            .push(pick_section)
            .push(app_id)
            .push(title)
            .push(ws_section)
            .push(monitor_section)
            .push(switch_toggle)
            .push(skip_empty_toggle)
            .push(status)
            .push(footer);

        container(body)
            .padding(12)
            .width(Length::Fill)
            .class(cosmic::theme::Container::Card)
            .into()
    }
}

// `Text::Custom` takes a function pointer (no captures), so this must be a free `fn`.
fn error_text_style(theme: &cosmic::Theme) -> cosmic::iced::widget::text::Style {
    let palette = theme.cosmic();
    cosmic::iced::widget::text::Style {
        color: Some(palette.destructive_text_color().into()),
        selected_fill: palette.accent_color().into(),
    }
}

fn labeled_picker<'a>(label: &'a str, picker: Element<'a, Msg>) -> Element<'a, Msg> {
    let inner = Column::new()
        .spacing(4)
        .push(text::caption(label))
        .push(picker);
    container(inner)
        .padding(8)
        .width(Length::Fill)
        .class(cosmic::theme::Container::Card)
        .into()
}

impl SettingsApp {
    fn experimental_card(&self) -> Element<'_, Msg> {
        let config = &self.config;
        let heading = text::heading("Experimental");
        let enable_toggle = toggler(config.cap_enabled)
            .label("Cap windows per workspace".to_owned())
            .on_toggle(Msg::ToggleCapEnabled);
        let caption = text::caption(
            "New windows are placed on the first workspace with a free slot and \
             focused; when a workspace empties, the following workspaces shift \
             down as whole groups so no gaps are left. While enabled, the rules \
             above are NOT applied.",
        );

        let mut inner = Column::new().spacing(8).push(heading).push(enable_toggle);
        if config.cap_enabled {
            // spin_button's `label` is the text shown between the -/+ buttons,
            // i.e. the formatted value — the description goes in the row instead.
            let max_spin = Row::new()
                .align_y(Alignment::Center)
                .spacing(8)
                .push(text::body("Maximum windows per workspace").width(Length::Fill))
                .push(spin_button(
                    config.cap_max_windows.max(1).to_string(),
                    config.cap_max_windows.max(1),
                    1,
                    1,
                    20,
                    Msg::CapMaxWindows,
                ));
            let place_only_toggle = toggler(config.cap_only_place_new)
                .label("Only place new windows".to_owned())
                .on_toggle(Msg::ToggleCapOnlyPlaceNew);
            let place_only_caption = text::caption(
                "Never reposition existing windows to enforce the cap — windows \
                 you move or stack yourself are left alone. Empty-workspace gaps \
                 are still compacted.",
            );
            inner = inner
                .push(max_spin)
                .push(place_only_toggle)
                .push(place_only_caption)
                .push(self.exceptions_section());
        }
        inner = inner.push(caption);
        container(inner)
            .padding(12)
            .width(Length::Fill)
            .class(cosmic::theme::Container::Card)
            .into()
    }

    /// Editable list of cap exceptions — windows the cap never moves or
    /// counts. Seeded from cosmic-comp's tiling exceptions.
    fn exceptions_section(&self) -> Element<'_, Msg> {
        let heading = text::body("Exceptions");
        let caption = text::caption(
            "Windows matching a regex pair below (empty = any) are left where \
             they open — they are not moved, not counted toward the cap and \
             not evicted. Use this for dialogs the compositor can't identify, \
             e.g. Firefox's download prompt. Windows with an empty title are \
             always skipped.",
        );

        let mut list = Column::new().spacing(2);
        for (idx, e) in self.config.cap_exceptions.iter().enumerate() {
            list = list.push(exception_row(idx, e));
        }

        let add_row = Row::new()
            .align_y(Alignment::Center)
            .spacing(8)
            .push(
                text_input("app id regex (empty = any)", &self.exc_appid)
                    .on_input(Msg::CapExcAppId),
            )
            .push(
                text_input("title regex (empty = any)", &self.exc_title).on_input(Msg::CapExcTitle),
            )
            .push(button::suggested("Add").on_press(Msg::CapExcAdd));

        let restore =
            button::standard("Restore built-in exceptions").on_press(Msg::CapExcRestoreDefaults);

        Column::new()
            .spacing(8)
            .push(heading)
            .push(caption)
            .push(list)
            .push(add_row)
            .push(restore)
            .into()
    }
}

fn exception_row(idx: usize, e: &CapException) -> Element<'_, Msg> {
    let appid = if e.appid.is_empty() {
        "any app".to_owned()
    } else {
        e.appid.clone()
    };
    let title = if e.title.is_empty() {
        "any title".to_owned()
    } else {
        e.title.clone()
    };
    let summary = text::body(format!("{appid}  —  {title}")).width(Length::Fill);
    let enabled_toggle = toggler(e.enabled).on_toggle(move |_| Msg::CapExcToggle(idx));
    let del_btn = button::destructive("Delete").on_press(Msg::CapExcDelete(idx));
    Row::new()
        .align_y(Alignment::Center)
        .spacing(10)
        .push(enabled_toggle)
        .push(summary)
        .push(del_btn)
        .into()
}

/// Validate the draft exception inputs, returning the entry to store. Both
/// fields are regexes; empty means "match any", but at least one must be
/// given (an entry matching everything would disable the cap entirely).
fn validate_exception(appid: &str, title: &str) -> Result<CapException, String> {
    let appid = appid.trim();
    let title = title.trim();
    if appid.is_empty() && title.is_empty() {
        return Err("Provide an app id and/or title regex.".to_owned());
    }
    for (field, pattern) in [("app id", appid), ("title", title)] {
        if !pattern.is_empty()
            && let Err(e) = regex::Regex::new(pattern)
        {
            return Err(format!("Invalid {field} regex: {e}"));
        }
    }
    Ok(CapException::new(appid, title))
}

fn pin_workspace_tip<'a>() -> Element<'a, Msg> {
    let heading = text::body("💡 Pin the target workspace");
    let body = text::caption(
        "COSMIC prunes unused workspaces dynamically. If your target workspace \
         gets pruned before the matching window appears, the rule will \
         silently do nothing. In the overview, hover the workspace thumbnail \
         and click the pin icon — pinned workspaces survive both dynamic \
         pruning and reboots.",
    );
    let open = button::standard("Open Workspaces overview").on_press(Msg::OpenWorkspaceOverview);
    let inner = Column::new().spacing(6).push(heading).push(body).push(open);
    container(inner)
        .padding(10)
        .width(Length::Fill)
        .class(cosmic::theme::Container::Card)
        .into()
}

#[allow(clippy::too_many_arguments)]
fn rule_row<'a>(
    r: &'a Rule,
    workspaces: &'a [WorkspaceSnapshot],
    outputs: &'a [OutputSnapshot],
    idx: usize,
    total: usize,
    form_open: bool,
    editing_id: Option<Uuid>,
    try_outcome: Option<&TryOutcome>,
) -> Element<'a, Msg> {
    let target_str = render_target(r, workspaces, outputs);
    let switch_suffix = if r.switch_to_workspace {
        "  + switch"
    } else {
        ""
    };
    let primary = match &r.title_contains {
        Some(t) => format!("{}  (title ⊇ \"{}\")", r.app_id, t),
        None => r.app_id.clone(),
    };
    let secondary = format!("→  workspace {target_str}{switch_suffix}");
    let summary = Column::new()
        .spacing(2)
        .push(text::body(primary))
        .push(text::caption(secondary))
        .width(Length::Fill);

    let enabled_toggle = toggler(r.enabled).on_toggle(move |_| Msg::ToggleEnabled(r.id));

    let is_being_edited = editing_id == Some(r.id);
    let mut edit_btn = button::standard("Edit");
    if !form_open || is_being_edited {
        edit_btn = edit_btn.on_press(Msg::EditRule(r.id));
    }

    // Reorder + duplicate are only actionable when no form is open, so they
    // can't fight with an in-progress edit. First-match-wins makes order
    // meaningful, hence up/down.
    let mut up_btn = button::standard("\u{2191}");
    if !form_open && idx > 0 {
        up_btn = up_btn.on_press(Msg::MoveRuleUp(r.id));
    }
    let mut down_btn = button::standard("\u{2193}");
    if !form_open && idx + 1 < total {
        down_btn = down_btn.on_press(Msg::MoveRuleDown(r.id));
    }
    let mut dup_btn = button::standard("Duplicate");
    if !form_open {
        dup_btn = dup_btn.on_press(Msg::DuplicateRule(r.id));
    }

    let del_btn = button::destructive("Delete").on_press(Msg::DeleteRule(r.id));

    // Try-now: only actionable when the rule is enabled AND no form is open.
    let mut try_link = button::link("try now");
    if r.enabled && !form_open {
        try_link = try_link.on_press(Msg::TryNow(r.id));
    }

    let buttons_row = Row::new()
        .spacing(8)
        .push(up_btn)
        .push(down_btn)
        .push(edit_btn)
        .push(dup_btn)
        .push(del_btn);
    let mut actions = Column::new()
        .spacing(2)
        .align_x(Alignment::End)
        .push(buttons_row)
        .push(try_link);
    if let Some(outcome) = try_outcome {
        actions = actions.push(try_outcome_caption(outcome));
    }

    let row = Row::new()
        .align_y(Alignment::Center)
        .spacing(10)
        .push(enabled_toggle)
        .push(summary)
        .push(actions);

    let class = if is_being_edited {
        cosmic::theme::Container::Primary
    } else {
        cosmic::theme::Container::Transparent
    };
    container(row)
        .padding(8)
        .width(Length::Fill)
        .class(class)
        .into()
}

fn try_outcome_caption<'a>(outcome: &TryOutcome) -> Element<'a, Msg> {
    match outcome {
        TryOutcome::Moved { count, target } => {
            let noun = if *count == 1 { "window" } else { "windows" };
            text::caption(format!("Moved {count} {noun} to workspace {target}.")).into()
        }
        TryOutcome::NoMatch => text::caption("No matching windows.").into(),
        TryOutcome::NoMonitor(what) => text::caption(format!("No {what} connected.")).into(),
        TryOutcome::NoSender => text::caption("Wayland not ready — try again in a moment.")
            .class(cosmic::theme::Text::Custom(error_text_style))
            .into(),
    }
}

// Prefer the rule's saved `target_output` (authoritative on multi-monitor
// setups where two workspaces can share a name); fall back to the live snapshot
// for rules persisted before `target_output` existed.
fn render_target(
    rule: &Rule,
    workspaces: &[WorkspaceSnapshot],
    outputs: &[OutputSnapshot],
) -> String {
    if let Some(sel) = &rule.output_selector {
        let now = match crate::decide::resolve_output(rule, workspaces, outputs) {
            crate::decide::Resolved::On(out) => out.to_owned(),
            _ => "none connected".to_owned(),
        };
        return format!("{} on {} ({now})", rule.target.display(), sel.describe());
    }
    let output = rule.target_output.clone().or_else(|| {
        workspaces
            .iter()
            .find(|w| match &rule.target {
                WorkspaceTarget::ByName(n) => &w.name == n,
                WorkspaceTarget::ByIndex(i) => w.index == *i,
            })
            .and_then(|w| w.output_name.clone())
    });
    match output {
        Some(out) => format!("{} ({out})", rule.target.display()),
        None => rule.target.display(),
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn display_ws_name(name: &str, idx: usize) -> String {
    if name.is_empty() {
        format!("Workspace {}", idx + 1)
    } else {
        format!("Workspace {name}")
    }
}

/// A selectable workspace destination in the rule editor's dropdown, carrying
/// the exact `(target, output)` it resolves to. Usually a live workspace; when
/// editing a rule whose target monitor is disconnected, a synthetic entry is
/// appended so the saved destination stays selectable (and the rule saveable).
#[derive(Debug, Clone)]
struct WsChoice {
    label: String,
    target: WorkspaceTarget,
    output: Option<String>,
    /// The editing rule's saved destination, kept because no live workspace
    /// fits it.
    synthetic: bool,
}

/// Whether `choice` is where `rule` sends windows. For a selector rule any
/// live workspace with the right target on a monitor the selector accepts
/// qualifies.
fn choice_matches_rule(choice: &WsChoice, rule: &Rule, outputs: &[OutputSnapshot]) -> bool {
    if choice.target != rule.target {
        return false;
    }
    match &rule.output_selector {
        None => choice.output == rule.target_output,
        Some(sel) => {
            choice.synthetic
                || choice
                    .output
                    .as_deref()
                    .and_then(|n| outputs.iter().find(|o| o.name == n))
                    .is_some_and(|o| sel.matches(o))
        }
    }
}

/// Build the ordered dropdown choices: every live workspace, plus — when
/// `editing`'s destination isn't among them (e.g. its monitor is unplugged) — a
/// trailing "not connected" entry for that saved destination. Pure so it can be
/// unit-tested.
fn build_ws_choices(
    workspaces: &[WorkspaceSnapshot],
    outputs: &[OutputSnapshot],
    editing: Option<&Rule>,
) -> Vec<WsChoice> {
    let mut choices: Vec<WsChoice> = workspaces
        .iter()
        .map(|w| {
            let name = display_ws_name(&w.name, w.index as usize);
            let mut label = match &w.output_name {
                Some(out) => format!("{name}  ({out})"),
                None => name,
            };
            if w.is_pinned {
                label.push_str("  (pinned)");
            }
            let target = if w.name.is_empty() {
                WorkspaceTarget::ByIndex(w.index)
            } else {
                WorkspaceTarget::ByName(w.name.clone())
            };
            WsChoice {
                label,
                target,
                output: w.output_name.clone(),
                synthetic: false,
            }
        })
        .collect();

    if let Some(rule) = editing {
        let present = choices
            .iter()
            .any(|c| choice_matches_rule(c, rule, outputs));
        if !present {
            let name = match &rule.target {
                WorkspaceTarget::ByName(n) => format!("Workspace {n}"),
                WorkspaceTarget::ByIndex(i) => format!("Workspace {}", i + 1),
            };
            let label = match (&rule.output_selector, &rule.target_output) {
                (Some(sel), _) => format!("{name}  — no {} connected", sel.describe()),
                (None, Some(out)) => format!("{name}  ({out})  — not connected"),
                (None, None) => format!("{name}  — not connected"),
            };
            choices.push(WsChoice {
                label,
                target: rule.target.clone(),
                output: rule.target_output.clone(),
                synthetic: true,
            });
        }
    }
    choices
}

#[cfg(test)]
mod tests {
    use super::{WsChoice, build_ws_choices, choice_matches_rule};
    use crate::models::{OutputSelector, Rule, WorkspaceTarget};
    use crate::wayland::{OutputSnapshot, WorkspaceSnapshot};

    fn ws(name: &str, index: u32, output: Option<&str>) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            name: name.into(),
            index,
            output_name: output.map(Into::into),
            is_pinned: false,
            is_active: false,
        }
    }

    fn rule_on(target: WorkspaceTarget, output: Option<&str>) -> Rule {
        let mut r = Rule::new("slack", target);
        r.target_output = output.map(Into::into);
        r
    }

    fn resolve(choices: &[WsChoice], rule: &Rule) -> Option<usize> {
        choices
            .iter()
            .position(|c| choice_matches_rule(c, rule, &[]))
    }

    fn out(name: &str, portrait: bool) -> OutputSnapshot {
        OutputSnapshot {
            name: name.into(),
            make: "Acme".into(),
            model: "27X".into(),
            description: None,
            portrait,
            builtin: crate::wayland::is_builtin_connector(name),
        }
    }

    #[test]
    fn selector_rule_preselects_live_workspace_on_matching_monitor() {
        let live = vec![ws("1", 0, Some("eDP-1")), ws("1", 0, Some("DP-2"))];
        let outputs = [out("eDP-1", false), out("DP-2", true)];
        let mut editing = rule_on(WorkspaceTarget::ByName("1".into()), None);
        editing.output_selector = Some(OutputSelector::Portrait);

        let choices = build_ws_choices(&live, &outputs, Some(&editing));

        assert_eq!(choices.len(), 2);
        let idx = choices
            .iter()
            .position(|c| choice_matches_rule(c, &editing, &outputs));
        assert_eq!(idx, Some(1));
    }

    #[test]
    fn selector_rule_without_matching_monitor_synthesizes() {
        let live = vec![ws("1", 0, Some("eDP-1"))];
        let outputs = [out("eDP-1", false)];
        let mut editing = rule_on(WorkspaceTarget::ByName("1".into()), None);
        editing.output_selector = Some(OutputSelector::Portrait);

        let choices = build_ws_choices(&live, &outputs, Some(&editing));

        assert_eq!(choices.len(), 2);
        assert!(choices[1].synthetic);
        assert!(choices[1].label.contains("no portrait monitor connected"));
    }

    #[test]
    fn disconnected_target_stays_selectable() {
        // Rule targets workspace "1" on DP-4, but only eDP-1 is connected.
        let live = vec![ws("1", 0, Some("eDP-1"))];
        let editing = rule_on(WorkspaceTarget::ByName("1".into()), Some("DP-4"));

        let choices = build_ws_choices(&live, &[], Some(&editing));

        // Live workspace + a synthetic entry for the disconnected target.
        assert_eq!(choices.len(), 2);
        let synth = &choices[1];
        assert_eq!(synth.target, WorkspaceTarget::ByName("1".into()));
        assert_eq!(synth.output.as_deref(), Some("DP-4"));
        assert!(synth.label.contains("not connected"));

        // The saved destination resolves to the synthetic entry, so the editor
        // can preselect it and the rule saves unchanged.
        assert_eq!(resolve(&choices, &editing), Some(1));
    }

    #[test]
    fn connected_target_adds_no_synthetic() {
        let live = vec![ws("1", 0, Some("DP-4"))];
        let editing = rule_on(WorkspaceTarget::ByName("1".into()), Some("DP-4"));

        let choices = build_ws_choices(&live, &[], Some(&editing));

        assert_eq!(choices.len(), 1);
        assert!(!choices[0].label.contains("not connected"));
        assert_eq!(resolve(&choices, &editing), Some(0));
    }

    #[test]
    fn same_name_different_monitor_still_synthesizes() {
        // A workspace "1" exists, but on the wrong monitor — the exact
        // (target, output) pair is still absent, so we keep the saved one.
        let live = vec![ws("1", 0, Some("eDP-1")), ws("2", 1, Some("eDP-1"))];
        let editing = rule_on(WorkspaceTarget::ByName("1".into()), Some("DP-4"));

        let choices = build_ws_choices(&live, &[], Some(&editing));

        assert_eq!(choices.len(), 3);
        assert_eq!(resolve(&choices, &editing), Some(2));
    }

    #[test]
    fn no_editing_yields_only_live_workspaces() {
        let live = vec![ws("1", 0, Some("DP-4"))];
        let choices = build_ws_choices(&live, &[], None);
        assert_eq!(choices.len(), 1);
    }

    mod validate_exception {
        use super::super::validate_exception;

        #[test]
        fn trims_and_accepts_valid_regexes() {
            let e = validate_exception(" firefox ", " ^Opening ").unwrap();
            assert_eq!(e.appid, "firefox");
            assert_eq!(e.title, "^Opening");
            assert!(e.enabled);
        }

        #[test]
        fn one_empty_field_is_fine() {
            assert!(validate_exception("zoom", "").is_ok());
            assert!(validate_exception("", "Steam").is_ok());
        }

        #[test]
        fn both_empty_is_rejected() {
            assert!(validate_exception("  ", "").is_err());
        }

        #[test]
        fn invalid_regex_is_rejected_with_field_name() {
            let err = validate_exception("([", "").unwrap_err();
            assert!(err.contains("app id"), "{err}");
            let err = validate_exception("", "([").unwrap_err();
            assert!(err.contains("title"), "{err}");
        }
    }
}
