use crate::decide::{output_has_workspace, resolve_selector, workspace_exists};
use crate::models::{OutputSelector, Rule, WorkspaceTarget};
use crate::rule_list::{
    connected_outputs, destination, kind_phrase, output_display_name, summary, workspace_label,
};
use crate::wayland::{OutputSnapshot, WorkspaceSnapshot};

const KINDS: [OutputSelector; 4] = [
    OutputSelector::Builtin,
    OutputSelector::External,
    OutputSelector::Portrait,
    OutputSelector::Landscape,
];

/// The rule editor's monitor choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorPick {
    /// A connected monitor, by connector. Whether the rule follows it to
    /// other ports is the form's separate "follow" toggle.
    Port(String),
    Kind(OutputSelector),
    /// The edited rule's destination, kept as-is because no live choice
    /// expresses it (monitor unplugged, or a legacy "any monitor" rule).
    Saved {
        target_output: Option<String>,
        selector: Option<OutputSelector>,
    },
}

#[derive(Debug, Clone)]
pub struct MonitorChoice {
    pub pick: MonitorPick,
    pub title: String,
    pub detail: String,
}

/// Monitor entries: each connected monitor, then each kind with the
/// monitors it fits right now, then `saved` when given.
pub fn build_monitor_choices(
    outputs: &[OutputSnapshot],
    workspaces: &[WorkspaceSnapshot],
    saved: Option<&MonitorPick>,
) -> Vec<MonitorChoice> {
    let connected = connected_outputs(outputs, workspaces);
    let mut choices: Vec<MonitorChoice> = connected
        .iter()
        .map(|o| {
            let count = workspaces
                .iter()
                .filter(|w| w.output_name.as_deref() == Some(o.name.as_str()))
                .count();
            let place = if o.builtin { "built-in" } else { "external" };
            let shape = if o.portrait { "portrait" } else { "landscape" };
            let noun = if count == 1 {
                "workspace"
            } else {
                "workspaces"
            };
            MonitorChoice {
                pick: MonitorPick::Port(o.name.clone()),
                title: format!("{}  ({})", output_display_name(o), o.name),
                detail: format!("{place} · {shape} · {count} {noun}"),
            }
        })
        .collect();
    for sel in KINDS {
        let fits: Vec<&str> = connected
            .iter()
            .filter(|o| sel.matches(o))
            .map(|o| o.name.as_str())
            .collect();
        let detail = if fits.is_empty() {
            "Fits now: none connected".to_owned()
        } else {
            format!("Fits now: {}", fits.join(", "))
        };
        choices.push(MonitorChoice {
            title: capitalize(&kind_phrase(&sel)),
            detail,
            pick: MonitorPick::Kind(sel),
        });
    }
    if let Some(saved @ MonitorPick::Saved { .. }) = saved {
        choices.push(MonitorChoice {
            title: saved_title(saved),
            detail: "Not connected right now — kept as saved".to_owned(),
            pick: saved.clone(),
        });
    }
    choices
}

fn saved_title(pick: &MonitorPick) -> String {
    match pick {
        MonitorPick::Saved {
            selector: Some(sel),
            ..
        } => capitalize(&kind_phrase(sel)),
        MonitorPick::Saved {
            target_output: Some(out),
            ..
        } => format!("Port {out}"),
        _ => "Any monitor".to_owned(),
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or_default(|f| f.to_uppercase().collect::<String>() + c.as_str())
}

/// Lines for the editor's "What this rule does" card.
pub fn explain(
    pick: &MonitorPick,
    follow: bool,
    target: &WorkspaceTarget,
    outputs: &[OutputSnapshot],
    workspaces: &[WorkspaceSnapshot],
) -> Vec<String> {
    let Ok((target_output, output_selector)) = destination_of(pick, follow, outputs) else {
        return Vec::new();
    };
    let mut rule = Rule::new("", target.clone());
    rule.target_output = target_output;
    rule.output_selector = output_selector;
    let now = target_output_for_rule(&rule, workspaces, outputs);
    let mut lines = vec![match now {
        Some(out) => format!("Windows go to {} — {out} right now.", summary(&rule)),
        None => format!(
            "Windows go to {} — not connected right now.",
            summary(&rule)
        ),
    }];
    if let MonitorPick::Kind(sel) = pick {
        let fits: Vec<&str> = connected_outputs(outputs, workspaces)
            .into_iter()
            .filter(|o| sel.matches(o))
            .map(|o| o.name.as_str())
            .collect();
        if fits.len() > 1 {
            lines.push(format!(
                "Several monitors fit ({}); the lowest port name wins.",
                fits.join(", ")
            ));
        }
    }
    lines.push(format!(
        "When {} isn't connected, the next rule for this window is tried; with \
         none, the window stays where it opened.",
        destination(&rule)
    ));
    lines
}

fn target_output_for_rule<'a>(
    rule: &'a Rule,
    workspaces: &[WorkspaceSnapshot],
    outputs: &'a [OutputSnapshot],
) -> Option<&'a str> {
    match crate::decide::resolve_output(rule, workspaces, outputs) {
        crate::decide::Resolved::On(out) => Some(out),
        _ => None,
    }
}

/// The form state that reproduces `rule`'s destination: `(pick, follow)`.
pub fn pick_for_rule(
    rule: &Rule,
    outputs: &[OutputSnapshot],
    workspaces: &[WorkspaceSnapshot],
) -> (MonitorPick, bool) {
    let saved = || MonitorPick::Saved {
        target_output: rule.target_output.clone(),
        selector: rule.output_selector.clone(),
    };
    match (&rule.output_selector, &rule.target_output) {
        (Some(OutputSelector::MakeModel { make, model }), _) => {
            connected_outputs(outputs, workspaces)
                .into_iter()
                .find(|o| &o.make == make && &o.model == model)
                .map_or((saved(), false), |o| {
                    (MonitorPick::Port(o.name.clone()), true)
                })
        }
        (Some(sel), _) => (MonitorPick::Kind(sel.clone()), false),
        (None, Some(out)) if output_has_workspace(out, workspaces) => {
            (MonitorPick::Port(out.clone()), false)
        }
        _ => (saved(), false),
    }
}

/// The connector whose workspaces the picker lists right now.
pub fn target_output<'a>(
    pick: &'a MonitorPick,
    outputs: &'a [OutputSnapshot],
    workspaces: &[WorkspaceSnapshot],
) -> Option<&'a str> {
    match pick {
        MonitorPick::Port(p) => Some(p.as_str()),
        MonitorPick::Kind(sel)
        | MonitorPick::Saved {
            selector: Some(sel),
            ..
        } => resolve_selector(sel, workspaces, outputs),
        MonitorPick::Saved {
            target_output: Some(out),
            ..
        } if output_has_workspace(out, workspaces) => Some(out.as_str()),
        MonitorPick::Saved { .. } => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsChoice {
    pub label: String,
    pub target: WorkspaceTarget,
    pub missing: bool,
    /// COSMIC may prune it when it empties, which would void the rule.
    pub unpinned: bool,
}

/// Workspaces of `output`, plus `selected` flagged missing when it isn't
/// among them (so switching monitors never silently drops the choice).
pub fn build_ws_choices(
    output: Option<&str>,
    workspaces: &[WorkspaceSnapshot],
    selected: Option<&WorkspaceTarget>,
) -> Vec<WsChoice> {
    let mut choices: Vec<WsChoice> = match output {
        Some(out) => workspaces
            .iter()
            .filter(|w| w.output_name.as_deref() == Some(out))
            .map(|w| {
                let target = if w.name.is_empty() {
                    WorkspaceTarget::ByIndex(w.index)
                } else {
                    WorkspaceTarget::ByName(w.name.clone())
                };
                let mut label = workspace_label(&target);
                if !w.is_pinned {
                    label.push_str(" · not pinned");
                }
                WsChoice {
                    label,
                    target,
                    missing: false,
                    unpinned: !w.is_pinned,
                }
            })
            .collect(),
        None => Vec::new(),
    };
    if let Some(sel) = selected
        && !choices.iter().any(|c| &c.target == sel)
    {
        choices.push(WsChoice {
            label: format!("{} · missing", workspace_label(sel)),
            target: sel.clone(),
            missing: true,
            unpinned: false,
        });
    }
    choices
}

/// Turn the form's choice into the rule's `(target_output, output_selector)`.
pub fn destination_of(
    pick: &MonitorPick,
    follow: bool,
    outputs: &[OutputSnapshot],
) -> Result<(Option<String>, Option<OutputSelector>), String> {
    match pick {
        MonitorPick::Port(p) if !follow => Ok((Some(p.clone()), None)),
        MonitorPick::Port(p) => {
            let o = outputs
                .iter()
                .find(|o| &o.name == p)
                .ok_or_else(|| format!("{p} is no longer connected."))?;
            if o.make.is_empty() && o.model.is_empty() {
                return Err(format!(
                    "{p} doesn't report a make or model; turn off \"Follow this monitor\"."
                ));
            }
            Ok((
                None,
                Some(OutputSelector::MakeModel {
                    make: o.make.clone(),
                    model: o.model.clone(),
                }),
            ))
        }
        MonitorPick::Kind(sel) => Ok((None, Some(sel.clone()))),
        MonitorPick::Saved {
            target_output,
            selector,
        } => Ok((target_output.clone(), selector.clone())),
    }
}

/// Warning for the chosen workspace on the monitors the pick may resolve to.
pub fn workspace_warning(
    pick: &MonitorPick,
    target: &WorkspaceTarget,
    outputs: &[OutputSnapshot],
    workspaces: &[WorkspaceSnapshot],
) -> Option<String> {
    let label = workspace_label(target);
    let now = target_output(pick, outputs, workspaces)?;
    if !workspace_exists(target, Some(now), workspaces) {
        return Some(format!(
            "{label} doesn't exist on {now} right now. Workspaces aren't created \
             for you, so the move would be skipped."
        ));
    }
    let MonitorPick::Kind(sel) = pick else {
        return None;
    };
    let lacking: Vec<&str> = connected_outputs(outputs, workspaces)
        .into_iter()
        .filter(|o| sel.matches(o) && o.name != now)
        .filter(|o| !workspace_exists(target, Some(&o.name), workspaces))
        .map(|o| o.name.as_str())
        .collect();
    (!lacking.is_empty()).then(|| {
        format!(
            "{label} isn't on {}. If {now} is unplugged, the move would be skipped there.",
            lacking.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(name: &str, index: u32, output: &str) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            name: name.into(),
            index,
            output_name: Some(output.into()),
            is_pinned: false,
            is_active: false,
        }
    }

    fn out(name: &str, model: &str, portrait: bool) -> OutputSnapshot {
        OutputSnapshot {
            name: name.into(),
            make: if model.is_empty() { "" } else { "Acme" }.into(),
            model: model.into(),
            description: None,
            portrait,
            builtin: crate::wayland::is_builtin_connector(name),
        }
    }

    fn setup() -> (Vec<WorkspaceSnapshot>, Vec<OutputSnapshot>) {
        (
            vec![
                ws("1", 0, "eDP-1"),
                ws("2", 1, "eDP-1"),
                ws("1", 0, "DP-4"),
                ws("2", 1, "DP-4"),
                ws("3", 2, "DP-4"),
                ws("1", 0, "DP-5"),
            ],
            vec![
                out("eDP-1", "Panel", false),
                out("DP-4", "27X", false),
                out("DP-5", "24P", true),
            ],
        )
    }

    fn name(n: &str) -> WorkspaceTarget {
        WorkspaceTarget::ByName(n.into())
    }

    #[test]
    fn monitor_choices_list_ports_then_kinds() {
        let (w, o) = setup();
        let c = build_monitor_choices(&o, &w, None);
        assert_eq!(c.len(), 7);
        assert_eq!(c[0].pick, MonitorPick::Port("DP-4".into()));
        assert_eq!(c[0].title, "Acme 27X  (DP-4)");
        assert_eq!(c[0].detail, "external · landscape · 3 workspaces");
        assert_eq!(c[2].title, "Built-in screen  (eDP-1)");
        assert_eq!(c[3].title, "The built-in screen");
        assert_eq!(c[3].detail, "Fits now: eDP-1");
        assert_eq!(c[4].detail, "Fits now: DP-4, DP-5");
    }

    #[test]
    fn saved_pick_is_appended() {
        let (w, o) = setup();
        let saved = MonitorPick::Saved {
            target_output: Some("HDMI-A-1".into()),
            selector: None,
        };
        let c = build_monitor_choices(&o, &w, Some(&saved));
        assert_eq!(c.last().map(|c| c.title.as_str()), Some("Port HDMI-A-1"));
    }

    #[test]
    fn workspaces_come_from_the_picked_monitor_only() {
        let (w, o) = setup();
        let pick = MonitorPick::Kind(OutputSelector::Builtin);
        let target = target_output(&pick, &o, &w);
        assert_eq!(target, Some("eDP-1"));
        let mut w = w;
        w[1].is_pinned = true;
        let c = build_ws_choices(target, &w, None);
        let labels: Vec<_> = c.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["Workspace 1 · not pinned", "Workspace 2"]);
        assert!(c[0].unpinned);
        assert!(!c[1].unpinned);
    }

    #[test]
    fn kind_resolves_to_lowest_port() {
        let (w, o) = setup();
        let pick = MonitorPick::Kind(OutputSelector::External);
        assert_eq!(target_output(&pick, &o, &w), Some("DP-4"));
    }

    #[test]
    fn selected_workspace_missing_on_new_monitor_is_kept_and_flagged() {
        let (w, _) = setup();
        let c = build_ws_choices(Some("eDP-1"), &w, Some(&name("3")));
        assert_eq!(c.len(), 3);
        assert!(c[2].missing);
        assert_eq!(c[2].label, "Workspace 3 · missing");
    }

    #[test]
    fn destination_per_pick() {
        let (_, o) = setup();
        assert_eq!(
            destination_of(&MonitorPick::Port("DP-4".into()), false, &o),
            Ok((Some("DP-4".into()), None))
        );
        assert_eq!(
            destination_of(&MonitorPick::Port("DP-4".into()), true, &o),
            Ok((
                None,
                Some(OutputSelector::MakeModel {
                    make: "Acme".into(),
                    model: "27X".into()
                })
            ))
        );
        assert_eq!(
            destination_of(&MonitorPick::Kind(OutputSelector::Portrait), false, &o),
            Ok((None, Some(OutputSelector::Portrait)))
        );
    }

    #[test]
    fn follow_needs_make_or_model() {
        let o = vec![out("DP-9", "", false)];
        assert!(destination_of(&MonitorPick::Port("DP-9".into()), true, &o).is_err());
    }

    #[test]
    fn pick_round_trips_rules() {
        let (w, o) = setup();
        let mut r = Rule::new("a", name("1"));
        r.output_selector = Some(OutputSelector::MakeModel {
            make: "Acme".into(),
            model: "24P".into(),
        });
        assert_eq!(
            pick_for_rule(&r, &o, &w),
            (MonitorPick::Port("DP-5".into()), true)
        );

        r.output_selector = None;
        r.target_output = Some("DP-4".into());
        assert_eq!(
            pick_for_rule(&r, &o, &w),
            (MonitorPick::Port("DP-4".into()), false)
        );

        r.target_output = Some("HDMI-A-1".into());
        let (pick, _) = pick_for_rule(&r, &o, &w);
        assert_eq!(
            destination_of(&pick, false, &o),
            Ok((Some("HDMI-A-1".into()), None))
        );
    }

    #[test]
    fn warns_when_workspace_missing_now_or_on_other_fitting_monitor() {
        let (w, o) = setup();
        let builtin = MonitorPick::Kind(OutputSelector::Builtin);
        assert!(workspace_warning(&builtin, &name("3"), &o, &w).is_some());
        assert!(workspace_warning(&builtin, &name("2"), &o, &w).is_none());
        let external = MonitorPick::Kind(OutputSelector::External);
        let warn = workspace_warning(&external, &name("2"), &o, &w);
        assert!(warn.is_some_and(|s| s.contains("DP-5")));
    }

    #[test]
    fn explain_names_destination_and_fallback() {
        let (w, o) = setup();
        let lines = explain(
            &MonitorPick::Kind(OutputSelector::External),
            false,
            &name("2"),
            &o,
            &w,
        );
        assert_eq!(
            lines[0],
            "Windows go to Workspace 2 on any external monitor — DP-4 right now."
        );
        assert!(lines[1].contains("DP-4, DP-5"));
        assert!(lines[2].starts_with("When any external monitor isn't connected"));
    }
}
