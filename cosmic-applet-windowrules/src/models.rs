use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::wayland::OutputSnapshot;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "StoredRule")]
pub struct Rule {
    pub id: Uuid,
    pub label: String,
    pub enabled: bool,
    pub app_id: String,
    pub title_contains: Option<String>,
    pub target: WorkspaceTarget,
    /// Output (monitor) name the target workspace is on, e.g. `"DP-4"` or
    /// `"eDP-1"`. Required to disambiguate workspaces with identical names
    /// across monitors (COSMIC names workspaces `"1"`, `"2"`, … per output,
    /// so name alone is ambiguous). `None` on rules persisted before this
    /// field existed; behaviour in that case is "first match wins".
    #[serde(default)]
    pub target_output: Option<String>,
    /// After moving the matching window, also switch the current workspace
    /// to the target. Default `false` so the window is moved silently.
    #[serde(default)]
    pub switch_to_workspace: bool,
    /// Skip toplevels with an empty title. The cosmic/ext protocols don't
    /// expose a parent/child or "is modal" flag, so empty-title is the only
    /// signal we have for transient popups (e.g. `JetBrains`' search overlay
    /// shares the IDE's `app_id` but has no title and shouldn't be moved).
    #[serde(default = "default_skip_empty_title")]
    pub skip_empty_title: bool,
    /// Pick the monitor by its properties instead of by connector. When set,
    /// it takes precedence over `target_output` (which is then left `None`).
    /// Never an empty filter: "any monitor" is `None` with no `target_output`.
    #[serde(default)]
    pub monitor: Option<MonitorFilter>,
}

fn default_skip_empty_title() -> bool {
    true
}

/// What the config may hold: today's fields plus the single-property
/// `output_selector` that `monitor` replaced, folded in on load.
#[derive(Deserialize)]
struct StoredRule {
    id: Uuid,
    label: String,
    enabled: bool,
    app_id: String,
    title_contains: Option<String>,
    target: WorkspaceTarget,
    #[serde(default)]
    target_output: Option<String>,
    #[serde(default)]
    switch_to_workspace: bool,
    #[serde(default = "default_skip_empty_title")]
    skip_empty_title: bool,
    #[serde(default)]
    monitor: Option<MonitorFilter>,
    #[serde(default)]
    output_selector: Option<LegacySelector>,
}

impl From<StoredRule> for Rule {
    fn from(s: StoredRule) -> Self {
        let monitor = s
            .monitor
            .or_else(|| s.output_selector.map(MonitorFilter::from))
            .and_then(MonitorFilter::non_empty);
        Self {
            id: s.id,
            label: s.label,
            enabled: s.enabled,
            app_id: s.app_id,
            title_contains: s.title_contains,
            target: s.target,
            target_output: if monitor.is_some() {
                None
            } else {
                s.target_output
            },
            switch_to_workspace: s.switch_to_workspace,
            skip_empty_title: s.skip_empty_title,
            monitor,
        }
    }
}

impl Rule {
    pub fn matches(&self, app_id: &str, title: &str) -> bool {
        if !self.enabled {
            return false;
        }
        if self.skip_empty_title && title.is_empty() {
            return false;
        }
        if self.app_id != app_id {
            return false;
        }
        if let Some(needle) = &self.title_contains
            && !title.to_lowercase().contains(&needle.to_lowercase())
        {
            return false;
        }
        true
    }

    pub fn new(app_id: impl Into<String>, target: WorkspaceTarget) -> Self {
        let app_id = app_id.into();
        Self {
            id: Uuid::new_v4(),
            label: app_id.clone(),
            enabled: true,
            app_id,
            title_contains: None,
            target,
            target_output: None,
            switch_to_workspace: false,
            skip_empty_title: true,
            monitor: None,
        }
    }

    /// A copy of this rule with a fresh `id`, so it's a distinct entry. Used by
    /// the "Duplicate" action and by import (to avoid id collisions).
    pub fn duplicated(&self) -> Self {
        Self {
            id: Uuid::new_v4(),
            ..self.clone()
        }
    }

    /// Returns `true` when `other` covers exactly the same windows as `self`
    /// — same `app_id`, same `title_contains` (case-insensitive). Two such
    /// rules would compete for the same toplevel; `find_matching_rule` picks
    /// whichever was added first, which is confusing. Used by the settings
    /// dialog to reject duplicate creations.
    pub fn matches_same_windows(&self, other: &Rule) -> bool {
        if self.app_id != other.app_id {
            return false;
        }
        match (&self.title_contains, &other.title_contains) {
            (None, None) => true,
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => false,
        }
    }

    /// True when `other` is an exact behavioural duplicate: it matches the same
    /// windows AND sends them to the same destination (workspace target +
    /// output). Such a rule is pointless and is rejected by the editor.
    ///
    /// Two rules that match the same windows but target a *different*
    /// workspace/output are allowed on purpose — ordered top-to-bottom they act
    /// as a fallback list (e.g. "workspace 1 on the external monitor, else
    /// workspace 1 on the laptop panel"). See `select_rule` in app.rs.
    pub fn is_duplicate_of(&self, other: &Rule) -> bool {
        self.matches_same_windows(other)
            && self.target == other.target
            && self.target_output == other.target_output
            && self.monitor == other.monitor
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Place {
    /// The laptop's own panel (`eDP-*` / `LVDS-*` / `DSI-*`).
    Builtin,
    External,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Orientation {
    /// Rotated by 90° or 270°.
    Portrait,
    Landscape,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MakeModel {
    pub make: String,
    pub model: String,
}

/// Picks a monitor by what it is rather than which port it's plugged into.
/// Each axis left `None` accepts any monitor; a monitor must satisfy every
/// axis that is set.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonitorFilter {
    #[serde(default)]
    pub place: Option<Place>,
    #[serde(default)]
    pub orientation: Option<Orientation>,
    #[serde(default)]
    pub make_model: Option<MakeModel>,
}

impl MonitorFilter {
    pub fn place(place: Place) -> Self {
        Self {
            place: Some(place),
            ..Self::default()
        }
    }

    pub fn orientation(orientation: Orientation) -> Self {
        Self {
            orientation: Some(orientation),
            ..Self::default()
        }
    }

    pub fn make_model(make: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            make_model: Some(MakeModel {
                make: make.into(),
                model: model.into(),
            }),
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.place.is_none() && self.orientation.is_none() && self.make_model.is_none()
    }

    /// `None` for the empty filter, which a rule stores as "any monitor".
    pub fn non_empty(self) -> Option<Self> {
        (!self.is_empty()).then_some(self)
    }

    pub fn matches(&self, output: &OutputSnapshot) -> bool {
        let place = self.place.is_none_or(|p| match p {
            Place::Builtin => output.builtin,
            Place::External => !output.builtin,
        });
        let orientation = self.orientation.is_none_or(|o| match o {
            Orientation::Portrait => output.portrait,
            Orientation::Landscape => !output.portrait,
        });
        let make_model = self
            .make_model
            .as_ref()
            .is_none_or(|mm| output.make == mm.make && output.model == mm.model);
        place && orientation && make_model
    }

    /// The monitors it accepts, as a phrase following "on": "the built-in
    /// screen", "any external landscape monitor", "Dell U2720Q (any port)".
    pub fn phrase(&self) -> String {
        let shape = self.orientation.map(|o| match o {
            Orientation::Portrait => "portrait",
            Orientation::Landscape => "landscape",
        });
        let in_shape = |s: String| match shape {
            Some(o) => format!("{s} in {o}"),
            None => s,
        };
        match (&self.make_model, self.place) {
            (Some(mm), _) => in_shape(format!("{} {} (any port)", mm.make, mm.model)),
            (None, Some(Place::Builtin)) => in_shape("the built-in screen".to_owned()),
            (None, place) => {
                let mut words = vec!["any"];
                if place == Some(Place::External) {
                    words.push("external");
                }
                words.extend(shape);
                words.push("monitor");
                words.join(" ")
            }
        }
    }
}

/// The single-property selector rules were saved with before `MonitorFilter`.
#[derive(Deserialize)]
enum LegacySelector {
    Portrait,
    Landscape,
    Builtin,
    External,
    MakeModel { make: String, model: String },
}

impl From<LegacySelector> for MonitorFilter {
    fn from(s: LegacySelector) -> Self {
        match s {
            LegacySelector::Portrait => Self::orientation(Orientation::Portrait),
            LegacySelector::Landscape => Self::orientation(Orientation::Landscape),
            LegacySelector::Builtin => Self::place(Place::Builtin),
            LegacySelector::External => Self::place(Place::External),
            LegacySelector::MakeModel { make, model } => Self::make_model(make, model),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum WorkspaceTarget {
    ByName(String),
    ByIndex(u32),
}

impl WorkspaceTarget {
    pub fn display(&self) -> String {
        match self {
            Self::ByName(n) => format!("\"{n}\""),
            Self::ByIndex(i) => format!("#{i}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_rule(app: &str, title_contains: Option<&str>, enabled: bool) -> Rule {
        Rule {
            id: Uuid::nil(),
            label: app.into(),
            enabled,
            app_id: app.into(),
            title_contains: title_contains.map(Into::into),
            target: WorkspaceTarget::ByIndex(0),
            target_output: None,
            switch_to_workspace: false,
            skip_empty_title: true,
            monitor: None,
        }
    }

    fn output(name: &str, portrait: bool) -> OutputSnapshot {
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
    fn filter_matches_every_set_axis() {
        let laptop = output("eDP-1", false);
        let rotated = output("DP-1", true);
        let flat = output("DP-2", false);
        let portrait = MonitorFilter::orientation(Orientation::Portrait);
        assert!(portrait.matches(&rotated));
        assert!(!portrait.matches(&laptop));
        assert!(MonitorFilter::orientation(Orientation::Landscape).matches(&laptop));
        assert!(MonitorFilter::place(Place::Builtin).matches(&laptop));
        assert!(!MonitorFilter::place(Place::Builtin).matches(&rotated));
        assert!(MonitorFilter::place(Place::External).matches(&rotated));
        assert!(MonitorFilter::make_model("Acme", "27X").matches(&rotated));
        assert!(!MonitorFilter::make_model("Acme", "24Y").matches(&rotated));

        let external_landscape = MonitorFilter {
            place: Some(Place::External),
            orientation: Some(Orientation::Landscape),
            make_model: None,
        };
        assert!(external_landscape.matches(&flat));
        assert!(!external_landscape.matches(&laptop));
        assert!(!external_landscape.matches(&rotated));
        assert!(MonitorFilter::default().matches(&laptop));
    }

    #[test]
    fn filter_phrases() {
        assert_eq!(MonitorFilter::default().phrase(), "any monitor");
        assert_eq!(
            MonitorFilter::place(Place::Builtin).phrase(),
            "the built-in screen"
        );
        assert_eq!(
            MonitorFilter::orientation(Orientation::Portrait).phrase(),
            "any portrait monitor"
        );
        let external_landscape = MonitorFilter {
            place: Some(Place::External),
            orientation: Some(Orientation::Landscape),
            make_model: None,
        };
        assert_eq!(
            external_landscape.phrase(),
            "any external landscape monitor"
        );
        let mut mm = MonitorFilter::make_model("Dell", "U2720Q");
        assert_eq!(mm.phrase(), "Dell U2720Q (any port)");
        mm.orientation = Some(Orientation::Portrait);
        assert_eq!(mm.phrase(), "Dell U2720Q (any port) in portrait");
    }

    #[test]
    fn duplicate_considers_monitor() {
        let a = make_rule("code", None, true);
        let mut b = a.clone();
        b.monitor = Some(MonitorFilter::orientation(Orientation::Portrait));
        assert!(!a.is_duplicate_of(&b));
    }

    #[test]
    fn matches_exact_app_id() {
        let r = make_rule("firefox", None, true);
        assert!(r.matches("firefox", "Some Page"));
        assert!(!r.matches("Firefox", "Some Page"));
        assert!(!r.matches("firefox-extra", "Some Page"));
    }

    #[test]
    fn ignores_when_disabled() {
        let r = make_rule("firefox", None, false);
        assert!(!r.matches("firefox", "Some Page"));
    }

    #[test]
    fn skips_empty_title_by_default() {
        let r = make_rule("jetbrains-idea", None, true);
        assert!(!r.matches("jetbrains-idea", ""));
        assert!(r.matches("jetbrains-idea", "Project — Main.rs"));
    }

    #[test]
    fn empty_title_matches_when_skip_disabled() {
        let mut r = make_rule("jetbrains-idea", None, true);
        r.skip_empty_title = false;
        assert!(r.matches("jetbrains-idea", ""));
    }

    #[test]
    fn title_substring_is_case_insensitive() {
        let r = make_rule("firefox", Some("private"), true);
        assert!(r.matches("firefox", "Private Browsing"));
        assert!(r.matches("firefox", "PRIVATE"));
        assert!(!r.matches("firefox", "Normal Window"));
    }

    #[test]
    fn workspace_target_display() {
        assert_eq!(
            WorkspaceTarget::ByName("Coding".into()).display(),
            "\"Coding\""
        );
        assert_eq!(WorkspaceTarget::ByIndex(2).display(), "#2");
    }

    #[test]
    fn matches_same_windows_catches_duplicate_app_id() {
        let a = make_rule("Spotify", None, true);
        let b = make_rule("Spotify", None, true);
        assert!(a.matches_same_windows(&b));
    }

    #[test]
    fn matches_same_windows_ignores_different_app_id() {
        let a = make_rule("Spotify", None, true);
        let b = make_rule("Firefox", None, true);
        assert!(!a.matches_same_windows(&b));
    }

    #[test]
    fn matches_same_windows_allows_distinct_title_filters() {
        let a = make_rule("Firefox", None, true);
        let b = make_rule("Firefox", Some("Private"), true);
        // One filter present, other absent → not the same coverage.
        assert!(!a.matches_same_windows(&b));
        let c = make_rule("Firefox", Some("Work"), true);
        // Two different filters → not the same coverage.
        assert!(!b.matches_same_windows(&c));
    }

    #[test]
    fn matches_same_windows_collapses_case_in_title_filter() {
        let a = make_rule("Firefox", Some("PRIVATE"), true);
        let b = make_rule("Firefox", Some("private"), true);
        assert!(a.matches_same_windows(&b));
    }

    #[test]
    fn duplicate_requires_same_target_and_output() {
        let mut a = make_rule("Slack", None, true);
        a.target = WorkspaceTarget::ByName("1".into());
        a.target_output = Some("DP-4".into());

        // Same window, same workspace, but a different monitor → NOT a duplicate
        // (this is the fallback case we want to allow).
        let mut b = a.clone();
        b.target_output = Some("eDP-1".into());
        assert!(!a.is_duplicate_of(&b));

        // Identical window + workspace + output → duplicate.
        let c = a.clone();
        assert!(a.is_duplicate_of(&c));

        // Same monitor but a different workspace → not a duplicate.
        let mut d = a.clone();
        d.target = WorkspaceTarget::ByName("2".into());
        assert!(!a.is_duplicate_of(&d));
    }
}
