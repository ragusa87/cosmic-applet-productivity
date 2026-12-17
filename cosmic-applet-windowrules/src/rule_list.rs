use crate::decide::{Resolved, output_has_workspace, resolve_output, workspace_exists};
use crate::models::{Rule, WorkspaceTarget};
use crate::wayland::{OutputSnapshot, WorkspaceSnapshot};

pub fn workspace_label(target: &WorkspaceTarget) -> String {
    match target {
        WorkspaceTarget::ByName(n) => format!("Workspace {n}"),
        WorkspaceTarget::ByIndex(i) => format!("Workspace {}", i + 1),
    }
}

/// Human name of a connected monitor, without its connector.
pub fn output_display_name(o: &OutputSnapshot) -> String {
    if o.builtin {
        return "Built-in screen".to_owned();
    }
    let mm = format!("{} {}", o.make, o.model).trim().to_owned();
    if !mm.is_empty() {
        return mm;
    }
    o.description.clone().unwrap_or_else(|| o.name.clone())
}

/// Where the rule sends windows, as a phrase following "on".
pub fn destination(rule: &Rule) -> String {
    match (&rule.monitor, &rule.target_output) {
        (Some(filter), _) => filter.phrase(),
        (None, Some(out)) => format!("port {out} only"),
        (None, None) => "any monitor".to_owned(),
    }
}

/// "Workspace 2 on the built-in screen".
pub fn summary(rule: &Rule) -> String {
    format!("{} on {}", workspace_label(&rule.target), destination(rule))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleStatus {
    /// Would act now; carries the connector it resolves to (`None` = any).
    Active(Option<String>),
    /// An earlier rule for the same windows takes precedence right now.
    Standby,
    MissingWorkspace {
        workspace: String,
        output: String,
    },
    NoMonitor,
    Disabled,
}

impl RuleStatus {
    pub fn text(&self, rule: &Rule) -> String {
        match self {
            Self::Active(Some(out)) => format!("● Active — {out}"),
            Self::Active(None) => "● Active".to_owned(),
            Self::Standby => "○ Standby — a rule above wins right now".to_owned(),
            Self::MissingWorkspace { workspace, output } => {
                format!("▲ Won't work — no {workspace} on {output} (not created)")
            }
            Self::NoMonitor => match (&rule.monitor, &rule.target_output) {
                (None, Some(out)) => format!("✕ Skipped — {out} not connected"),
                _ => format!("✕ Skipped — {} not connected", destination(rule)),
            },
            Self::Disabled => "Disabled".to_owned(),
        }
    }
}

/// What `rules[idx]` does on the monitors connected right now. Mirrors
/// `decide::select_rule`: the first enabled rule for the same windows whose
/// monitor resolves wins, the rest are on standby.
pub fn rule_status(
    rules: &[Rule],
    idx: usize,
    workspaces: &[WorkspaceSnapshot],
    outputs: &[OutputSnapshot],
) -> RuleStatus {
    let Some(rule) = rules.get(idx) else {
        return RuleStatus::Disabled;
    };
    if !rule.enabled {
        return RuleStatus::Disabled;
    }
    let shadowed = rules[..idx].iter().any(|r| {
        r.enabled
            && r.matches_same_windows(rule)
            && resolve_output(r, workspaces, outputs) != Resolved::Missing
    });
    if shadowed {
        return RuleStatus::Standby;
    }
    match resolve_output(rule, workspaces, outputs) {
        Resolved::Missing => RuleStatus::NoMonitor,
        Resolved::On(out) if !workspace_exists(&rule.target, Some(out), workspaces) => {
            RuleStatus::MissingWorkspace {
                workspace: workspace_label(&rule.target),
                output: out.to_owned(),
            }
        }
        Resolved::On(out) => RuleStatus::Active(Some(out.to_owned())),
        Resolved::Any if !workspace_exists(&rule.target, None, workspaces) => {
            RuleStatus::MissingWorkspace {
                workspace: workspace_label(&rule.target),
                output: "any monitor".to_owned(),
            }
        }
        Resolved::Any => RuleStatus::Active(None),
    }
}

/// Rules that match the same windows, in config order; groups ordered by
/// their first rule.
pub fn group_indices(rules: &[Rule]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (i, r) in rules.iter().enumerate() {
        match groups
            .iter_mut()
            .find(|g| rules[g[0]].matches_same_windows(r))
        {
            Some(g) => g.push(i),
            None => groups.push(vec![i]),
        }
    }
    groups
}

/// Index of the rule to swap with when moving `idx` by `delta` within its
/// group, if any.
pub fn group_neighbour(rules: &[Rule], idx: usize, delta: i32) -> Option<usize> {
    let group = group_indices(rules)
        .into_iter()
        .find(|g| g.contains(&idx))?;
    let pos = group.iter().position(|&i| i == idx)?;
    let target = match delta {
        -1 => pos.checked_sub(1)?,
        1 => pos + 1,
        _ => return None,
    };
    group.get(target).copied()
}

/// Connected monitors (those exposing a workspace), sorted by connector.
pub fn connected_outputs<'a>(
    outputs: &'a [OutputSnapshot],
    workspaces: &[WorkspaceSnapshot],
) -> Vec<&'a OutputSnapshot> {
    let mut v: Vec<_> = outputs
        .iter()
        .filter(|o| output_has_workspace(&o.name, workspaces))
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{MonitorFilter, Orientation, Place};

    fn ws(name: &str, index: u32, output: &str) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            name: name.into(),
            index,
            output_name: Some(output.into()),
            is_pinned: false,
            is_active: false,
        }
    }

    fn out(name: &str, portrait: bool) -> OutputSnapshot {
        OutputSnapshot {
            name: name.into(),
            make: "Dell".into(),
            model: "U2720Q".into(),
            description: None,
            portrait,
            builtin: crate::wayland::is_builtin_connector(name),
        }
    }

    fn rule(app: &str, ws: &str, output: Option<&str>, filter: Option<MonitorFilter>) -> Rule {
        let mut r = Rule::new(app, WorkspaceTarget::ByName(ws.into()));
        r.target_output = output.map(Into::into);
        r.monitor = filter;
        r
    }

    fn setup() -> (Vec<WorkspaceSnapshot>, Vec<OutputSnapshot>) {
        (
            vec![
                ws("1", 0, "eDP-1"),
                ws("2", 1, "eDP-1"),
                ws("1", 0, "DP-4"),
                ws("2", 1, "DP-4"),
                ws("3", 2, "DP-4"),
            ],
            vec![out("eDP-1", false), out("DP-4", false)],
        )
    }

    #[test]
    fn summary_wording() {
        assert_eq!(
            summary(&rule(
                "a",
                "2",
                None,
                Some(MonitorFilter::place(Place::Builtin))
            )),
            "Workspace 2 on the built-in screen"
        );
        assert_eq!(
            summary(&rule(
                "a",
                "2",
                None,
                Some(MonitorFilter::orientation(Orientation::Portrait))
            )),
            "Workspace 2 on any portrait monitor"
        );
        assert_eq!(
            summary(&rule("a", "1", Some("DP-4"), None)),
            "Workspace 1 on port DP-4 only"
        );
        let mm = MonitorFilter::make_model("Dell", "U2720Q");
        assert_eq!(
            summary(&rule("a", "1", None, Some(mm))),
            "Workspace 1 on Dell U2720Q (any port)"
        );
        let mut idx = Rule::new("a", WorkspaceTarget::ByIndex(0));
        idx.target_output = None;
        assert_eq!(summary(&idx), "Workspace 1 on any monitor");
    }

    #[test]
    fn active_resolves_port() {
        let (w, o) = setup();
        let rules = vec![rule(
            "a",
            "2",
            None,
            Some(MonitorFilter::place(Place::Builtin)),
        )];
        assert_eq!(
            rule_status(&rules, 0, &w, &o),
            RuleStatus::Active(Some("eDP-1".into()))
        );
    }

    #[test]
    fn missing_workspace_is_reported() {
        let (w, o) = setup();
        let rules = vec![rule(
            "a",
            "3",
            None,
            Some(MonitorFilter::place(Place::Builtin)),
        )];
        assert_eq!(
            rule_status(&rules, 0, &w, &o),
            RuleStatus::MissingWorkspace {
                workspace: "Workspace 3".into(),
                output: "eDP-1".into()
            }
        );
    }

    #[test]
    fn unplugged_port_is_skipped() {
        let (w, o) = setup();
        let rules = vec![rule("a", "1", Some("HDMI-A-1"), None)];
        let st = rule_status(&rules, 0, &w, &o);
        assert_eq!(st, RuleStatus::NoMonitor);
        assert_eq!(st.text(&rules[0]), "✕ Skipped — HDMI-A-1 not connected");
    }

    #[test]
    fn fallback_is_standby_while_first_resolves() {
        let (w, o) = setup();
        let rules = vec![
            rule("a", "2", Some("DP-4"), None),
            rule("a", "1", None, Some(MonitorFilter::place(Place::Builtin))),
        ];
        assert_eq!(rule_status(&rules, 1, &w, &o), RuleStatus::Standby);
    }

    #[test]
    fn fallback_takes_over_when_first_is_unplugged() {
        let (w, o) = setup();
        let rules = vec![
            rule("a", "2", Some("HDMI-A-1"), None),
            rule("a", "1", None, Some(MonitorFilter::place(Place::Builtin))),
        ];
        assert_eq!(
            rule_status(&rules, 1, &w, &o),
            RuleStatus::Active(Some("eDP-1".into()))
        );
    }

    #[test]
    fn disabled_rule_never_shadows() {
        let (w, o) = setup();
        let mut first = rule("a", "2", Some("DP-4"), None);
        first.enabled = false;
        let rules = vec![
            first,
            rule("a", "1", None, Some(MonitorFilter::place(Place::Builtin))),
        ];
        assert_eq!(rule_status(&rules, 0, &w, &o), RuleStatus::Disabled);
        assert!(matches!(
            rule_status(&rules, 1, &w, &o),
            RuleStatus::Active(_)
        ));
    }

    #[test]
    fn groups_by_window_match_in_first_seen_order() {
        let rules = vec![
            rule("a", "1", None, None),
            rule("b", "1", None, None),
            rule("a", "2", None, None),
        ];
        assert_eq!(group_indices(&rules), vec![vec![0, 2], vec![1]]);
        assert_eq!(group_neighbour(&rules, 2, -1), Some(0));
        assert_eq!(group_neighbour(&rules, 0, 1), Some(2));
        assert_eq!(group_neighbour(&rules, 0, -1), None);
        assert_eq!(group_neighbour(&rules, 1, 1), None);
    }
}
