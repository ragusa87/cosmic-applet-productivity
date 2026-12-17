use std::collections::HashMap;

use cosmic::Element;
use cosmic::app::Task;
use cosmic::iced::{self, Alignment, Length, Size, Subscription};
use cosmic::widget::{
    Column, Row, button, container, dropdown, flex_row, radio, scrollable, spin_button, text,
    text_input, toggler,
};
use uuid::Uuid;

use crate::apply;
use crate::cap_exceptions::{CapException, default_cap_exceptions};
use crate::config::{APP_ID, Config};
use crate::editor::{self, MonitorChoice, MonitorPick, WsChoice, WsScope};
use crate::models::{Rule, WorkspaceTarget};
use crate::rule_list::{self, RuleStatus};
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
    monitor_choices: Vec<MonitorChoice>,
    ws_choices: Vec<WsChoice>,
    // Starts with a synthetic "pick…" entry at index 0 so the dropdown always
    // has something visible to render; real windows live at 1..=N.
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

#[derive(Debug, Clone)]
struct Form {
    app_id: String,
    title_contains: String,
    picked_toplevel_idx: Option<usize>, // index into `toplevels`
    monitor: Option<MonitorPick>,
    /// The edited rule's destination when no live choice expresses it.
    saved_monitor: Option<MonitorPick>,
    /// Match the picked monitor by make and model instead of by port.
    follow_monitor: bool,
    workspace: Option<WorkspaceTarget>,
    switch_to_workspace: bool,
    skip_empty_title: bool,
    mode: FormMode,
}

impl Default for Form {
    fn default() -> Self {
        // skip_empty_title mirrors `Rule`'s default — see models.rs.
        Self {
            app_id: String::new(),
            title_contains: String::new(),
            picked_toplevel_idx: None,
            monitor: None,
            saved_monitor: None,
            follow_monitor: true,
            workspace: None,
            switch_to_workspace: false,
            skip_empty_title: true,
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
    /// Index into `monitor_choices`.
    FormPickMonitor(usize),
    FormFollowMonitor(bool),
    /// Index into `editor::PLACES`.
    FormPlace(usize),
    /// Index into `editor::ORIENTATIONS`.
    FormOrientation(usize),
    /// Index into `ws_choices`.
    FormPickWorkspace(usize),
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
                 (reorder with ↑/↓ within its group).",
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
                let mut col = Column::new().spacing(10);
                for group in rule_list::group_indices(&self.config.rules) {
                    col = col.push(self.rule_group(&group, form_open, editing_id));
                }
                col.into()
            };

            let rules_card =
                container(Column::new().spacing(8).push(rules_header).push(rules_body))
                    .padding(12)
                    .width(Length::Fill)
                    .class(cosmic::theme::Container::Card);

            root = root.push(sub);
            if form_open {
                root = root.push(self.form_card());
            }
            root = root.push(rules_card);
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
            Msg::FormPickMonitor(idx) => {
                if let Some(c) = self.monitor_choices.get(idx) {
                    // Following an identical twin would land on whichever
                    // sorts first, so default to the port the user picked.
                    if let MonitorPick::Port(port) = &c.pick {
                        self.form.follow_monitor =
                            editor::twins_of(port, &self.outputs, &self.workspaces).is_empty();
                    }
                    self.form.monitor = Some(c.pick.clone());
                    self.refresh_labels();
                }
            }
            Msg::FormFollowMonitor(v) => self.form.follow_monitor = v,
            Msg::FormPlace(idx) => {
                if let (Some(MonitorPick::Matching { place, .. }), Some(v)) =
                    (self.form.monitor.as_mut(), editor::PLACES.get(idx))
                {
                    *place = *v;
                    self.refresh_labels();
                }
            }
            Msg::FormOrientation(idx) => {
                if let (Some(MonitorPick::Matching { orientation, .. }), Some(v)) =
                    (self.form.monitor.as_mut(), editor::ORIENTATIONS.get(idx))
                {
                    *orientation = *v;
                    self.refresh_labels();
                }
            }
            Msg::FormPickWorkspace(idx) => {
                if let Some(c) = self.ws_choices.get(idx) {
                    self.form.workspace = Some(c.target.clone());
                    self.refresh_labels();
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

        self.monitor_choices = editor::build_monitor_choices(
            &self.outputs,
            &self.workspaces,
            self.form.monitor.as_ref(),
            self.form.saved_monitor.as_ref(),
        );
        let scope = self.form_scope();
        self.ws_choices =
            editor::build_ws_choices(scope, &self.workspaces, self.form.workspace.as_ref());
    }

    fn form_scope(&self) -> WsScope<'_> {
        self.form.monitor.as_ref().map_or(WsScope::Nowhere, |m| {
            editor::ws_scope(m, &self.outputs, &self.workspaces)
        })
    }

    fn save_config(&mut self) {
        if let Err(e) = self.config.save() {
            self.status = Some(Status::error(format!("Save failed: {e}")));
        }
    }

    fn save_rule(&mut self) {
        let app_id = self.form.app_id.trim().to_owned();
        if app_id.is_empty() {
            self.status = Some(Status::error("App ID is required."));
            return;
        }
        let Some(monitor) = self.form.monitor.as_ref() else {
            self.status = Some(Status::error("Choose a monitor."));
            return;
        };
        let Some(target) = self.form.workspace.clone() else {
            self.status = Some(Status::error("Choose a target workspace."));
            return;
        };
        let (target_output, monitor) =
            match editor::destination_of(monitor, self.form.follow_monitor, &self.outputs) {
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
        candidate.monitor.clone_from(&monitor);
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
                r.monitor = monitor;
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
        let (pick, follow) = editor::pick_for_rule(&rule, &self.outputs, &self.workspaces);
        let saved_monitor = matches!(pick, MonitorPick::Saved { .. }).then(|| pick.clone());
        self.form = Form {
            app_id: rule.app_id.clone(),
            title_contains: rule.title_contains.clone().unwrap_or_default(),
            picked_toplevel_idx: None,
            monitor: Some(pick),
            saved_monitor,
            follow_monitor: follow,
            workspace: Some(rule.target.clone()),
            switch_to_workspace: rule.switch_to_workspace,
            skip_empty_title: rule.skip_empty_title,
            mode: FormMode::Editing(id),
        };
        self.refresh_labels();
        self.status = Some(Status::info(format!("Editing rule for {}", rule.app_id)));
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
        let Some(swap_with) = rule_list::group_neighbour(&self.config.rules, pos, delta) else {
            return;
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
                None => TryOutcome::NoMonitor(rule_list::destination(&rule)),
                Some(0) => TryOutcome::NoMatch,
                Some(count) => TryOutcome::Moved {
                    count,
                    target: rule_list::summary(&rule),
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
        let pick = dropdown(&self.toplevel_labels, pick_label_idx, Msg::FormPickToplevel);
        let window_section = section(
            "1 · Window".to_owned(),
            Column::new()
                .spacing(8)
                .push(text::caption("Pick an open window (autofills App ID)"))
                .push(pick)
                .push(app_id)
                .push(title)
                .into(),
        );

        let options_section = section(
            "4 · Options".to_owned(),
            Column::new()
                .spacing(8)
                .push(
                    toggler(self.form.switch_to_workspace)
                        .label("Switch to the chosen workspace".to_owned())
                        .on_toggle(Msg::FormSwitchToWorkspace),
                )
                .push(
                    toggler(self.form.skip_empty_title)
                        .label("Skip windows with an empty title".to_owned())
                        .on_toggle(Msg::FormSkipEmptyTitle),
                )
                .into(),
        );

        let status: Element<'_, Msg> = match &self.status {
            Some(Status::Info(s)) => text::caption(s.clone()).into(),
            Some(Status::Error(s)) => text::caption(s.clone())
                .class(cosmic::theme::Text::Custom(error_text_style))
                .into(),
            None => text::caption("").into(),
        };

        let footer = Row::new()
            .spacing(8)
            .push(container(status).width(Length::Fill))
            .push(button::standard("Cancel").on_press(Msg::CancelEdit))
            .push(button::suggested(save_label).on_press(Msg::SaveRule));

        let mut body = Column::new()
            .spacing(12)
            .push(header_row)
            .push(window_section)
            .push(self.monitor_section())
            .push(self.workspace_section());
        if let Some(explain) = self.explain_section() {
            body = body.push(explain);
        }
        let body = body.push(options_section).push(footer);

        container(body)
            .padding(12)
            .width(Length::Fill)
            .class(cosmic::theme::Container::Card)
            .into()
    }

    fn monitor_section(&self) -> Element<'_, Msg> {
        let selected = self.form.monitor.as_ref().and_then(|p| {
            self.monitor_choices
                .iter()
                .position(|c| c.pick.same_entry(p))
        });
        let mut list = Column::new().spacing(10);
        for (i, c) in self.monitor_choices.iter().enumerate() {
            let label = Column::new()
                .spacing(2)
                .push(text::body(c.title.clone()))
                .push(text::caption(c.detail.clone()));
            list = list.push(radio(label, i, selected, Msg::FormPickMonitor));
        }

        let mut col = Column::new().spacing(12).push(list);
        if let Some(MonitorPick::Matching { place, orientation }) = &self.form.monitor {
            let place_idx = editor::PLACES.iter().position(|p| p == place);
            let orientation_idx = editor::ORIENTATIONS.iter().position(|o| o == orientation);
            col = col.push(
                Row::new()
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .push(text::body("Any monitor that is"))
                    .push(dropdown(&editor::PLACE_LABELS, place_idx, Msg::FormPlace))
                    .push(dropdown(
                        &editor::ORIENTATION_LABELS,
                        orientation_idx,
                        Msg::FormOrientation,
                    )),
            );
        }
        if let Some(MonitorPick::Port(port)) = &self.form.monitor {
            let twins = editor::twins_of(port, &self.outputs, &self.workspaces);
            let mut hint = if self.form.follow_monitor {
                "Matched by make and model, so it keeps working through a dock or another cable."
                    .to_owned()
            } else {
                format!("Matched by port only: any monitor plugged into {port} gets the window.")
            };
            if !twins.is_empty() {
                hint = format!(
                    "{hint} {} has the same make and model, so following can't tell them \
                     apart (the lowest port name wins).",
                    twins.join(", ")
                );
            }
            col = col
                .push(
                    toggler(self.form.follow_monitor)
                        .label("Follow this monitor to any port".to_owned())
                        .on_toggle(Msg::FormFollowMonitor),
                )
                .push(text::caption(hint));
        }
        section("2 · Monitor".to_owned(), col.into())
    }

    fn workspace_section(&self) -> Element<'_, Msg> {
        let scope = self.form_scope();
        let heading = match scope
            .monitor()
            .and_then(|t| self.outputs.iter().find(|o| o.name == t))
        {
            Some(o) => format!(
                "3 · Workspace on {} ({})",
                rule_list::output_display_name(o),
                o.name
            ),
            None if scope == WsScope::Everywhere => "3 · Workspace on any monitor".to_owned(),
            None => "3 · Workspace".to_owned(),
        };
        let mut col = Column::new().spacing(8);
        if self.form.monitor.is_none() {
            col = col.push(text::caption("Choose a monitor first."));
        } else if self.ws_choices.is_empty() {
            col = col.push(text::caption("This monitor has no workspaces right now."));
        } else {
            let chips: Vec<Element<'_, Msg>> = self
                .ws_choices
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let label = c.label.clone();
                    let on = self.form.workspace.as_ref() == Some(&c.target);
                    let b = if on {
                        button::suggested(label)
                    } else {
                        button::standard(label)
                    };
                    b.on_press(Msg::FormPickWorkspace(i)).into()
                })
                .collect();
            col = col.push(flex_row(chips).spacing(8));
        }
        let selected_unpinned = self
            .ws_choices
            .iter()
            .find(|c| self.form.workspace.as_ref() == Some(&c.target))
            .filter(|c| c.unpinned);
        if let Some(c) = selected_unpinned {
            col = col.push(
                text::caption(format!(
                    "▲ {} isn't pinned. COSMIC removes empty unpinned workspaces, and \
                     the rule then does nothing until it exists again. Pin it from the \
                     overview (hover the thumbnail, click the pin).",
                    rule_list::workspace_label(&c.target)
                ))
                .class(cosmic::theme::Text::Custom(warning_text_style)),
            );
            col = col.push(
                button::standard("Open Workspaces overview").on_press(Msg::OpenWorkspaceOverview),
            );
        }
        if let (Some(pick), Some(ws)) = (&self.form.monitor, &self.form.workspace)
            && let Some(warn) = editor::workspace_warning(pick, ws, &self.outputs, &self.workspaces)
        {
            col = col.push(
                text::caption(format!("▲ {warn}"))
                    .class(cosmic::theme::Text::Custom(warning_text_style)),
            );
        }
        section(heading, col.into())
    }

    fn explain_section(&self) -> Option<Element<'_, Msg>> {
        let pick = self.form.monitor.as_ref()?;
        let ws = self.form.workspace.as_ref()?;
        let lines = editor::explain(
            pick,
            self.form.follow_monitor,
            ws,
            &self.outputs,
            &self.workspaces,
        );
        let mut it = lines.into_iter();
        let mut col = Column::new().spacing(4).push(text::body(it.next()?));
        for l in it {
            col = col.push(text::caption(l));
        }
        Some(section("What this rule does".to_owned(), col.into()))
    }

    fn rule_group(
        &self,
        group: &[usize],
        form_open: bool,
        editing_id: Option<Uuid>,
    ) -> Element<'_, Msg> {
        let rules = &self.config.rules;
        let first = &rules[group[0]];
        let mut header = Row::new()
            .spacing(8)
            .align_y(Alignment::Center)
            .push(text::heading(first.app_id.clone()));
        if let Some(t) = &first.title_contains {
            header = header.push(text::caption(format!("title contains \"{t}\"")));
        }
        let note = if group.len() > 1 {
            format!("{} rules · topmost connected wins", group.len())
        } else {
            String::new()
        };
        header = header.push(
            container(text::caption(note))
                .width(Length::Fill)
                .align_x(cosmic::iced::alignment::Horizontal::Right),
        );

        let mut col = Column::new().spacing(2).push(header);
        for (pos, &idx) in group.iter().enumerate() {
            let rule = &rules[idx];
            let status = rule_list::rule_status(rules, idx, &self.workspaces, &self.outputs);
            col = col.push(rule_row(
                rule,
                &status,
                RowPlace {
                    pos,
                    len: group.len(),
                },
                form_open,
                editing_id,
                self.try_results.get(&rule.id).map(|e| &e.outcome),
            ));
        }
        container(col)
            .padding(10)
            .width(Length::Fill)
            .class(cosmic::theme::Container::Card)
            .into()
    }
}

fn section(title: String, content: Element<'_, Msg>) -> Element<'_, Msg> {
    container(
        Column::new()
            .spacing(8)
            .push(text::caption_heading(title))
            .push(content),
    )
    .padding(12)
    .width(Length::Fill)
    .class(cosmic::theme::Container::Card)
    .into()
}

fn warning_text_style(theme: &cosmic::Theme) -> cosmic::iced::widget::text::Style {
    let palette = theme.cosmic();
    cosmic::iced::widget::text::Style {
        color: Some(palette.warning_text_color().into()),
        selected_fill: palette.accent_color().into(),
    }
}

fn accent_text_style(theme: &cosmic::Theme) -> cosmic::iced::widget::text::Style {
    let palette = theme.cosmic();
    cosmic::iced::widget::text::Style {
        color: Some(palette.accent_text_color().into()),
        selected_fill: palette.accent_color().into(),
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

#[derive(Debug, Clone, Copy)]
struct RowPlace {
    pos: usize,
    len: usize,
}

fn rule_row<'a>(
    r: &'a Rule,
    status: &RuleStatus,
    place: RowPlace,
    form_open: bool,
    editing_id: Option<Uuid>,
    try_outcome: Option<&TryOutcome>,
) -> Element<'a, Msg> {
    let rank = if place.len > 1 {
        format!("{}. ", place.pos + 1)
    } else {
        String::new()
    };
    let primary = format!("{rank}{}", rule_list::summary(r));
    let mut status_line = Row::new().spacing(12).push({
        let t = text::caption(status.text(r));
        match status {
            RuleStatus::Active(_) => t.class(cosmic::theme::Text::Custom(accent_text_style)),
            RuleStatus::MissingWorkspace { .. } => {
                t.class(cosmic::theme::Text::Custom(warning_text_style))
            }
            RuleStatus::NoMonitor => t.class(cosmic::theme::Text::Custom(error_text_style)),
            RuleStatus::Standby | RuleStatus::Disabled => t,
        }
    });
    if r.switch_to_workspace {
        status_line = status_line.push(text::caption("Switches to it"));
    }
    let summary = Column::new()
        .spacing(2)
        .push(text::body(primary))
        .push(status_line)
        .width(Length::Fill);

    let enabled_toggle = toggler(r.enabled).on_toggle(move |_| Msg::ToggleEnabled(r.id));

    let is_being_edited = editing_id == Some(r.id);
    let mut edit_btn = button::standard("Edit");
    if !form_open || is_being_edited {
        edit_btn = edit_btn.on_press(Msg::EditRule(r.id));
    }

    // Reorder + duplicate are only actionable when no form is open, so they
    // can't fight with an in-progress edit. Order only matters between rules
    // for the same windows, so ↑/↓ moves within the group.
    let mut buttons_row = Row::new().spacing(8);
    if place.len > 1 {
        let mut up_btn = button::standard("\u{2191}");
        if !form_open && place.pos > 0 {
            up_btn = up_btn.on_press(Msg::MoveRuleUp(r.id));
        }
        let mut down_btn = button::standard("\u{2193}");
        if !form_open && place.pos + 1 < place.len {
            down_btn = down_btn.on_press(Msg::MoveRuleDown(r.id));
        }
        buttons_row = buttons_row.push(up_btn).push(down_btn);
    }
    let mut dup_btn = button::standard("Duplicate");
    if !form_open {
        dup_btn = dup_btn.on_press(Msg::DuplicateRule(r.id));
    }
    let del_btn = button::destructive("Delete").on_press(Msg::DeleteRule(r.id));
    buttons_row = buttons_row.push(edit_btn).push(dup_btn).push(del_btn);

    // Try-now: only actionable when the rule is enabled AND no form is open.
    let mut try_link = button::link("try now");
    if r.enabled && !form_open {
        try_link = try_link.on_press(Msg::TryNow(r.id));
    }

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
            text::caption(format!("Moved {count} {noun} to {target}.")).into()
        }
        TryOutcome::NoMatch => text::caption("No matching windows.").into(),
        TryOutcome::NoMonitor(what) => text::caption(format!("No {what} connected.")).into(),
        TryOutcome::NoSender => text::caption("Wayland not ready — try again in a moment.")
            .class(cosmic::theme::Text::Custom(error_text_style))
            .into(),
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

#[cfg(test)]
mod tests {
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
