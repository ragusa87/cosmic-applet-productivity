use crate::decide::{
    Resolved, output_has_workspace, resolve_filter, resolve_output, workspace_exists,
};
use crate::models::{MonitorFilter, Orientation, Place, Rule, WorkspaceTarget};
use crate::rule_list::{
    connected_outputs, destination, output_display_name, summary, workspace_label,
};
use crate::wayland::{OutputSnapshot, WorkspaceSnapshot};

/// The "Any monitor that is…" dropdowns: values and their labels, index-aligned.
pub const PLACES: [Option<Place>; 3] = [None, Some(Place::Builtin), Some(Place::External)];
pub const PLACE_LABELS: [&str; 3] = ["Built-in or external", "Built-in", "External"];
pub const ORIENTATIONS: [Option<Orientation>; 3] = [
    None,
    Some(Orientation::Portrait),
    Some(Orientation::Landscape),
];
pub const ORIENTATION_LABELS: [&str; 3] = ["Any orientation", "Portrait", "Landscape"];

/// The rule editor's monitor choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorPick {
    /// A connected monitor, by connector. Whether the rule follows it to
    /// other ports is the form's separate "follow" toggle.
    Port(String),
    /// "Any monitor that is…": each axis `None` accepts either value, so
    /// both `None` is "any monitor".
    Matching {
        place: Option<Place>,
        orientation: Option<Orientation>,
    },
    /// The edited rule's destination, kept as-is because no live choice
    /// expresses it (monitor unplugged, or a filter the form can't build).
    Saved {
        target_output: Option<String>,
        filter: Option<MonitorFilter>,
    },
}

impl MonitorPick {
    pub const ANY: Self = Self::Matching {
        place: None,
        orientation: None,
    };

    /// Whether both are the same radio entry; the "Any monitor that is…"
    /// entry is one entry whatever its dropdowns say.
    pub fn same_entry(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Matching { .. }, Self::Matching { .. })
        ) || self == other
    }

    fn filter(&self) -> Option<MonitorFilter> {
        match self {
            Self::Port(_) => None,
            Self::Matching { place, orientation } => MonitorFilter {
                place: *place,
                orientation: *orientation,
                make_model: None,
            }
            .non_empty(),
            Self::Saved { filter, .. } => filter.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MonitorChoice {
    pub pick: MonitorPick,
    pub title: String,
    pub detail: String,
}

/// Monitor entries: each connected monitor, then "Any monitor that is…"
/// (carrying `current`'s axes when it is that entry), then `saved` when given.
pub fn build_monitor_choices(
    outputs: &[OutputSnapshot],
    workspaces: &[WorkspaceSnapshot],
    current: Option<&MonitorPick>,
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
    let matching = current
        .filter(|c| matches!(c, MonitorPick::Matching { .. }))
        .cloned()
        .unwrap_or(MonitorPick::ANY);
    let filter = matching.filter();
    choices.push(MonitorChoice {
        title: capitalize(
            &filter
                .as_ref()
                .map_or("any monitor".to_owned(), MonitorFilter::phrase),
        ),
        detail: match &filter {
            Some(f) => fits_detail(f, &connected),
            None => "Wherever the workspace exists · narrow it down below".to_owned(),
        },
        pick: matching,
    });
    if let Some(saved @ MonitorPick::Saved { filter, .. }) = saved {
        let fits = filter
            .as_ref()
            .is_some_and(|f| connected.iter().any(|o| f.matches(o)));
        choices.push(MonitorChoice {
            title: saved_title(saved),
            detail: if fits {
                "Kept as saved".to_owned()
            } else {
                "Not connected right now — kept as saved".to_owned()
            },
            pick: saved.clone(),
        });
    }
    choices
}

fn fits_detail(filter: &MonitorFilter, connected: &[&OutputSnapshot]) -> String {
    let fits: Vec<&str> = connected
        .iter()
        .filter(|o| filter.matches(o))
        .map(|o| o.name.as_str())
        .collect();
    if fits.is_empty() {
        "Fits now: none connected".to_owned()
    } else {
        format!("Fits now: {}", fits.join(", "))
    }
}

fn saved_title(pick: &MonitorPick) -> String {
    match pick {
        MonitorPick::Saved {
            filter: Some(f), ..
        } => capitalize(&f.phrase()),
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
    let Ok((target_output, monitor)) = destination_of(pick, follow, outputs) else {
        return Vec::new();
    };
    let mut rule = Rule::new("", target.clone());
    rule.target_output = target_output;
    rule.monitor = monitor;
    let resolved = resolve_output(&rule, workspaces, outputs);
    let mut lines = vec![match resolved {
        Resolved::On(out) => format!("Windows go to {} — {out} right now.", summary(&rule)),
        Resolved::Any => format!(
            "Windows go to {} on whichever monitor has it.",
            workspace_label(target)
        ),
        Resolved::Missing => format!(
            "Windows go to {} — not connected right now.",
            summary(&rule)
        ),
    }];
    let connected = connected_outputs(outputs, workspaces);
    if let Some(filter) = &rule.monitor {
        let fits: Vec<&str> = connected
            .iter()
            .filter(|o| filter.matches(o))
            .map(|o| o.name.as_str())
            .collect();
        if fits.len() > 1 {
            lines.push(format!(
                "Several monitors fit ({}); the lowest port name wins.",
                fits.join(", ")
            ));
        }
    }
    if resolved == Resolved::Any {
        let having: Vec<&str> = connected
            .iter()
            .filter(|o| workspace_exists(target, Some(&o.name), workspaces))
            .map(|o| o.name.as_str())
            .collect();
        if having.len() > 1 {
            lines.push(format!(
                "{} exists on {}; the first one COSMIC lists gets the window.",
                workspace_label(target),
                having.join(", ")
            ));
        }
    } else {
        lines.push(format!(
            "When {} isn't connected, the next rule for this window is tried; with \
             none, the window stays where it opened.",
            destination(&rule)
        ));
    }
    lines
}

/// The form state that reproduces `rule`'s destination: `(pick, follow)`.
pub fn pick_for_rule(
    rule: &Rule,
    outputs: &[OutputSnapshot],
    workspaces: &[WorkspaceSnapshot],
) -> (MonitorPick, bool) {
    let saved = || MonitorPick::Saved {
        target_output: rule.target_output.clone(),
        filter: rule.monitor.clone(),
    };
    match (&rule.monitor, &rule.target_output) {
        (
            Some(MonitorFilter {
                place,
                orientation,
                make_model: None,
            }),
            _,
        ) => (
            MonitorPick::Matching {
                place: *place,
                orientation: *orientation,
            },
            false,
        ),
        (
            Some(MonitorFilter {
                place: None,
                orientation: None,
                make_model: Some(mm),
            }),
            _,
        ) => connected_outputs(outputs, workspaces)
            .into_iter()
            .find(|o| o.make == mm.make && o.model == mm.model)
            .map_or((saved(), false), |o| {
                (MonitorPick::Port(o.name.clone()), true)
            }),
        (None, Some(out)) if output_has_workspace(out, workspaces) => {
            (MonitorPick::Port(out.clone()), false)
        }
        (None, None) => (MonitorPick::ANY, false),
        _ => (saved(), false),
    }
}

/// Other connected monitors with `port`'s make and model, which "Follow this
/// monitor" can't tell apart from it.
pub fn twins_of<'a>(
    port: &str,
    outputs: &'a [OutputSnapshot],
    workspaces: &[WorkspaceSnapshot],
) -> Vec<&'a str> {
    let connected = connected_outputs(outputs, workspaces);
    let Some(me) = connected.iter().find(|o| o.name == port) else {
        return Vec::new();
    };
    if me.make.is_empty() && me.model.is_empty() {
        return Vec::new();
    }
    connected
        .iter()
        .filter(|o| o.name != port && o.make == me.make && o.model == me.model)
        .map(|o| o.name.as_str())
        .collect()
}

/// Which workspaces the picker lists for a monitor choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsScope<'a> {
    Monitor(&'a str),
    /// Any monitor: every workspace name, once.
    Everywhere,
    /// The choice resolves to no connected monitor.
    Nowhere,
}

impl<'a> WsScope<'a> {
    pub fn monitor(self) -> Option<&'a str> {
        match self {
            Self::Monitor(out) => Some(out),
            Self::Everywhere | Self::Nowhere => None,
        }
    }
}

pub fn ws_scope<'a>(
    pick: &'a MonitorPick,
    outputs: &'a [OutputSnapshot],
    workspaces: &[WorkspaceSnapshot],
) -> WsScope<'a> {
    let on = |out: Option<&'a str>| out.map_or(WsScope::Nowhere, WsScope::Monitor);
    match pick {
        MonitorPick::Port(p) => WsScope::Monitor(p.as_str()),
        MonitorPick::Matching { .. }
        | MonitorPick::Saved {
            filter: Some(_), ..
        } => match pick.filter() {
            Some(f) => on(resolve_filter(&f, workspaces, outputs)),
            None => WsScope::Everywhere,
        },
        MonitorPick::Saved {
            target_output: Some(out),
            ..
        } => on(output_has_workspace(out, workspaces).then_some(out.as_str())),
        MonitorPick::Saved { .. } => WsScope::Everywhere,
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

/// Workspaces in `scope`, plus `selected` flagged missing when it isn't
/// among them (so switching monitors never silently drops the choice).
pub fn build_ws_choices(
    scope: WsScope<'_>,
    workspaces: &[WorkspaceSnapshot],
    selected: Option<&WorkspaceTarget>,
) -> Vec<WsChoice> {
    let in_scope = workspaces.iter().filter(|w| match scope {
        WsScope::Monitor(out) => w.output_name.as_deref() == Some(out),
        WsScope::Everywhere => true,
        WsScope::Nowhere => false,
    });
    // Across monitors a name repeats; it's one choice, unpinned only when no
    // copy of it is pinned.
    let mut found: Vec<(u32, WorkspaceTarget, bool)> = Vec::new();
    for w in in_scope {
        let target = if w.name.is_empty() {
            WorkspaceTarget::ByIndex(w.index)
        } else {
            WorkspaceTarget::ByName(w.name.clone())
        };
        match found.iter_mut().find(|(_, t, _)| *t == target) {
            Some((index, _, unpinned)) => {
                *index = (*index).min(w.index);
                *unpinned &= !w.is_pinned;
            }
            None => found.push((w.index, target, !w.is_pinned)),
        }
    }
    found.sort_by_key(|(index, _, _)| *index);
    let mut choices: Vec<WsChoice> = found
        .into_iter()
        .map(|(_, target, unpinned)| {
            let mut label = workspace_label(&target);
            if unpinned {
                label.push_str(" · not pinned");
            }
            WsChoice {
                label,
                target,
                missing: false,
                unpinned,
            }
        })
        .collect();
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

/// Turn the form's choice into the rule's `(target_output, monitor)`.
pub fn destination_of(
    pick: &MonitorPick,
    follow: bool,
    outputs: &[OutputSnapshot],
) -> Result<(Option<String>, Option<MonitorFilter>), String> {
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
            Ok((None, Some(MonitorFilter::make_model(&o.make, &o.model))))
        }
        MonitorPick::Matching { .. } => Ok((None, pick.filter())),
        MonitorPick::Saved {
            target_output,
            filter,
        } => Ok((target_output.clone(), filter.clone())),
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
    let now = match ws_scope(pick, outputs, workspaces) {
        WsScope::Monitor(now) => now,
        WsScope::Everywhere => {
            return (!workspace_exists(target, None, workspaces)).then(|| {
                format!(
                    "{label} doesn't exist on any monitor right now. Workspaces aren't \
                     created for you, so the move would be skipped."
                )
            });
        }
        WsScope::Nowhere => return None,
    };
    if !workspace_exists(target, Some(now), workspaces) {
        return Some(format!(
            "{label} doesn't exist on {now} right now. Workspaces aren't created \
             for you, so the move would be skipped."
        ));
    }
    let MonitorPick::Matching { .. } = pick else {
        return None;
    };
    let filter = pick.filter()?;
    let lacking: Vec<&str> = connected_outputs(outputs, workspaces)
        .into_iter()
        .filter(|o| filter.matches(o) && o.name != now)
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

    fn matching(place: Option<Place>, orientation: Option<Orientation>) -> MonitorPick {
        MonitorPick::Matching { place, orientation }
    }

    #[test]
    fn monitor_choices_list_ports_then_matching() {
        let (w, o) = setup();
        let c = build_monitor_choices(&o, &w, None, None);
        assert_eq!(c.len(), 4);
        assert_eq!(c[0].pick, MonitorPick::Port("DP-4".into()));
        assert_eq!(c[0].title, "Acme 27X  (DP-4)");
        assert_eq!(c[0].detail, "external · landscape · 3 workspaces");
        assert_eq!(c[2].title, "Built-in screen  (eDP-1)");
        assert_eq!(c[3].pick, MonitorPick::ANY);
        assert_eq!(c[3].title, "Any monitor");
    }

    #[test]
    fn matching_entry_reflects_current_axes() {
        let (w, o) = setup();
        let current = matching(Some(Place::External), Some(Orientation::Landscape));
        let c = build_monitor_choices(&o, &w, Some(&current), None);
        assert_eq!(c[3].pick, current);
        assert_eq!(c[3].title, "Any external landscape monitor");
        assert_eq!(c[3].detail, "Fits now: DP-4");
        assert!(c[3].pick.same_entry(&MonitorPick::ANY));
        assert!(!c[0].pick.same_entry(&MonitorPick::ANY));
    }

    #[test]
    fn saved_pick_is_appended() {
        let (w, o) = setup();
        let saved = MonitorPick::Saved {
            target_output: Some("HDMI-A-1".into()),
            filter: None,
        };
        let c = build_monitor_choices(&o, &w, None, Some(&saved));
        assert_eq!(c.last().map(|c| c.title.as_str()), Some("Port HDMI-A-1"));
    }

    #[test]
    fn workspaces_come_from_the_picked_monitor_only() {
        let (w, o) = setup();
        let pick = matching(Some(Place::Builtin), None);
        let scope = ws_scope(&pick, &o, &w);
        assert_eq!(scope, WsScope::Monitor("eDP-1"));
        let mut w = w;
        w[1].is_pinned = true;
        let c = build_ws_choices(scope, &w, None);
        let labels: Vec<_> = c.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["Workspace 1 · not pinned", "Workspace 2"]);
        assert!(c[0].unpinned);
        assert!(!c[1].unpinned);
    }

    #[test]
    fn any_monitor_lists_each_workspace_name_once() {
        let (mut w, o) = setup();
        assert_eq!(ws_scope(&MonitorPick::ANY, &o, &w), WsScope::Everywhere);
        w[2].is_pinned = true;
        let c = build_ws_choices(WsScope::Everywhere, &w, Some(&name("2")));
        let labels: Vec<_> = c.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Workspace 1",
                "Workspace 2 · not pinned",
                "Workspace 3 · not pinned"
            ]
        );
        assert!(c.iter().all(|c| !c.missing));
    }

    #[test]
    fn filter_resolves_to_lowest_port() {
        let (w, o) = setup();
        let pick = matching(Some(Place::External), None);
        assert_eq!(ws_scope(&pick, &o, &w), WsScope::Monitor("DP-4"));
        let pick = matching(Some(Place::External), Some(Orientation::Portrait));
        assert_eq!(ws_scope(&pick, &o, &w), WsScope::Monitor("DP-5"));
        let pick = matching(Some(Place::Builtin), Some(Orientation::Portrait));
        assert_eq!(ws_scope(&pick, &o, &w), WsScope::Nowhere);
    }

    #[test]
    fn selected_workspace_missing_on_new_monitor_is_kept_and_flagged() {
        let (w, _) = setup();
        let c = build_ws_choices(WsScope::Monitor("eDP-1"), &w, Some(&name("3")));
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
            Ok((None, Some(MonitorFilter::make_model("Acme", "27X"))))
        );
        assert_eq!(
            destination_of(&matching(None, Some(Orientation::Portrait)), false, &o),
            Ok((
                None,
                Some(MonitorFilter::orientation(Orientation::Portrait))
            ))
        );
        assert_eq!(
            destination_of(
                &matching(Some(Place::External), Some(Orientation::Landscape)),
                false,
                &o
            ),
            Ok((
                None,
                Some(MonitorFilter {
                    place: Some(Place::External),
                    orientation: Some(Orientation::Landscape),
                    make_model: None,
                })
            ))
        );
        assert_eq!(
            destination_of(&MonitorPick::ANY, false, &o),
            Ok((None, None))
        );
    }

    #[test]
    fn twins_share_make_and_model() {
        let (w, mut o) = setup();
        assert!(twins_of("DP-4", &o, &w).is_empty());
        o[2].model = "27X".into();
        assert_eq!(twins_of("DP-4", &o, &w), ["DP-5"]);
        assert_eq!(twins_of("DP-5", &o, &w), ["DP-4"]);
        assert!(twins_of("eDP-1", &o, &w).is_empty());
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
        r.monitor = Some(MonitorFilter::make_model("Acme", "24P"));
        assert_eq!(
            pick_for_rule(&r, &o, &w),
            (MonitorPick::Port("DP-5".into()), true)
        );

        r.monitor = None;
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

        r.target_output = None;
        assert_eq!(pick_for_rule(&r, &o, &w), (MonitorPick::ANY, false));

        let both = MonitorFilter {
            place: Some(Place::External),
            orientation: Some(Orientation::Landscape),
            make_model: None,
        };
        r.monitor = Some(both.clone());
        let (pick, _) = pick_for_rule(&r, &o, &w);
        assert_eq!(destination_of(&pick, false, &o), Ok((None, Some(both))));

        let mut rotated_dell = MonitorFilter::make_model("Acme", "27X");
        rotated_dell.orientation = Some(Orientation::Portrait);
        r.monitor = Some(rotated_dell.clone());
        let (pick, _) = pick_for_rule(&r, &o, &w);
        assert!(matches!(pick, MonitorPick::Saved { .. }));
        assert_eq!(
            destination_of(&pick, false, &o),
            Ok((None, Some(rotated_dell)))
        );
    }

    #[test]
    fn warns_when_workspace_missing_now_or_on_other_fitting_monitor() {
        let (w, o) = setup();
        let builtin = matching(Some(Place::Builtin), None);
        assert!(workspace_warning(&builtin, &name("3"), &o, &w).is_some());
        assert!(workspace_warning(&builtin, &name("2"), &o, &w).is_none());
        let external = matching(Some(Place::External), None);
        let warn = workspace_warning(&external, &name("2"), &o, &w);
        assert!(warn.is_some_and(|s| s.contains("DP-5")));
        assert!(workspace_warning(&MonitorPick::ANY, &name("3"), &o, &w).is_none());
        assert!(workspace_warning(&MonitorPick::ANY, &name("9"), &o, &w).is_some());
    }

    #[test]
    fn explain_names_destination_and_fallback() {
        let (w, o) = setup();
        let lines = explain(
            &matching(Some(Place::External), None),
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

    #[test]
    fn explain_any_monitor_has_no_fallback_line() {
        let (w, o) = setup();
        let lines = explain(&MonitorPick::ANY, false, &name("1"), &o, &w);
        assert_eq!(
            lines[0],
            "Windows go to Workspace 1 on whichever monitor has it."
        );
        assert!(lines[1].contains("first one COSMIC lists"));
        assert_eq!(lines.len(), 2);
    }
}
