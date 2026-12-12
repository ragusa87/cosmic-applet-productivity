//! Pure rule-selection logic, shared by the running applet (`app.rs`) and the
//! `--debug` dry-run explainer (`debug.rs`).
//!
//! Kept free of any Wayland/iced state so it can be unit-tested in isolation:
//! it takes plain slices of rules and workspace snapshots and returns which
//! rule (if any) governs a given window. `debug.rs` reuses the exact same
//! decision the applet makes, so the logged "would move / would switch"
//! explanation matches what really happens in the panel.

use crate::models::Rule;
use crate::wayland::{OutputSnapshot, WorkspaceSnapshot};

/// A rule chosen for a window, with the connector its move should target.
#[derive(Debug, Clone, Copy)]
pub struct Selected<'a> {
    pub rule: &'a Rule,
    /// `None` = any output (rule has neither a selector nor `target_output`).
    pub output: Option<&'a str>,
}

/// Where a rule's move would go given the monitors connected right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolved<'a> {
    /// Neither a selector nor `target_output`: any output.
    Any,
    On(&'a str),
    /// The rule's monitor isn't connected.
    Missing,
}

/// Resolve the connector `rule` targets right now.
///
/// A selector picks the matching monitor with the lowest connector name, so
/// the choice is stable when several fit (e.g. two portrait screens). Only
/// monitors that currently expose a workspace count as connected, same as for
/// `target_output`.
pub fn resolve_output<'a>(
    rule: &'a Rule,
    workspaces: &[WorkspaceSnapshot],
    outputs: &'a [OutputSnapshot],
) -> Resolved<'a> {
    let has_workspace = |name: &str| {
        workspaces
            .iter()
            .any(|w| w.output_name.as_deref() == Some(name))
    };
    if let Some(sel) = &rule.output_selector {
        return outputs
            .iter()
            .filter(|o| sel.matches(o) && has_workspace(&o.name))
            .map(|o| o.name.as_str())
            .min()
            .map_or(Resolved::Missing, Resolved::On);
    }
    match rule.target_output.as_deref() {
        None => Resolved::Any,
        Some(out) if has_workspace(out) => Resolved::On(out),
        Some(_) => Resolved::Missing,
    }
}

/// Every enabled rule whose predicate accepts this window, in config order.
/// Exposed so the debugger can show *all* competitors, not just the winner —
/// that's how you spot an unexpected rule (e.g. a catch-all) grabbing a
/// transient window like flameshot's overlay.
pub fn matching_rules<'a>(rules: &'a [Rule], app_id: &str, title: &str) -> Vec<&'a Rule> {
    rules.iter().filter(|r| r.matches(app_id, title)).collect()
}

/// Pick the rule to apply to a window. Rules matching the same window form an
/// ordered fallback list: prefer the first (top-most) whose target monitor is
/// currently connected, so "workspace 1 on the external screen" wins when it's
/// plugged in and "workspace 1 on the laptop panel" takes over when it isn't.
/// If none of the targets' monitors are present, fall back to the first
/// connector-based match (best effort — the move may silently no-op). Rules
/// with a selector never take part in that fallback: with no monitor resolved
/// they would carry `output: None`, which means "any monitor".
pub fn select_rule<'a>(
    rules: &'a [Rule],
    workspaces: &[WorkspaceSnapshot],
    outputs: &'a [OutputSnapshot],
    app_id: &str,
    title: &str,
) -> Option<Selected<'a>> {
    let matches = matching_rules(rules, app_id, title);
    matches
        .iter()
        .find_map(|r| match resolve_output(r, workspaces, outputs) {
            Resolved::Any => Some(Selected {
                rule: r,
                output: None,
            }),
            Resolved::On(out) => Some(Selected {
                rule: r,
                output: Some(out),
            }),
            Resolved::Missing => None,
        })
        .or_else(|| {
            matches
                .iter()
                .find(|r| r.output_selector.is_none())
                .map(|r| Selected {
                    rule: r,
                    output: r.target_output.as_deref(),
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{OutputSelector, WorkspaceTarget};
    use uuid::Uuid;

    fn rule(app: &str, output: Option<&str>) -> Rule {
        Rule {
            id: Uuid::new_v4(),
            label: app.into(),
            enabled: true,
            app_id: app.into(),
            title_contains: None,
            target: WorkspaceTarget::ByName("1".into()),
            target_output: output.map(Into::into),
            switch_to_workspace: false,
            skip_empty_title: true,
            output_selector: None,
        }
    }

    fn sel_rule(app: &str, sel: OutputSelector) -> Rule {
        let mut r = rule(app, None);
        r.output_selector = Some(sel);
        r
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

    fn ws(output: &str) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            name: "1".into(),
            index: 0,
            output_name: Some(output.into()),
            is_pinned: false,
            is_active: false,
        }
    }

    #[test]
    fn no_rules_no_match() {
        assert!(select_rule(&[], &[], &[], "flameshot", "Flameshot").is_none());
    }

    #[test]
    fn matches_by_app_id() {
        let rules = vec![rule("firefox", None)];
        assert!(select_rule(&rules, &[], &[], "firefox", "Page").is_some());
        assert!(select_rule(&rules, &[], &[], "flameshot", "Page").is_none());
    }

    #[test]
    fn skip_empty_title_hides_transient_from_selection() {
        // A transient overlay (empty title) sharing an app_id must NOT be
        // captured while skip_empty_title is on — this is the flameshot case.
        let rules = vec![rule("flameshot", None)];
        assert!(select_rule(&rules, &[], &[], "flameshot", "").is_none());
        assert!(select_rule(&rules, &[], &[], "flameshot", "Flameshot").is_some());
    }

    #[test]
    fn prefers_rule_whose_output_is_connected() {
        // Two fallback rules for the same window on different monitors.
        let rules = vec![
            rule("firefox", Some("DP-4")),
            rule("firefox", Some("eDP-1")),
        ];
        // Only the laptop panel is connected → the eDP-1 rule wins.
        let picked = select_rule(&rules, &[ws("eDP-1")], &[], "firefox", "Page").unwrap();
        assert_eq!(picked.output, Some("eDP-1"));
    }

    #[test]
    fn falls_back_to_first_match_when_no_output_present() {
        let rules = vec![
            rule("firefox", Some("DP-4")),
            rule("firefox", Some("eDP-1")),
        ];
        // Neither monitor connected → first match wins (best effort).
        let picked = select_rule(&rules, &[], &[], "firefox", "Page").unwrap();
        assert_eq!(picked.output, Some("DP-4"));
    }

    #[test]
    fn matching_rules_lists_all_competitors() {
        let rules = vec![
            rule("firefox", Some("DP-4")),
            rule("firefox", Some("eDP-1")),
        ];
        assert_eq!(matching_rules(&rules, "firefox", "Page").len(), 2);
    }

    #[test]
    fn selector_resolves_to_matching_connector() {
        // VS Code case: portrait monitor first, laptop panel as fallback.
        let rules = vec![
            sel_rule("code", OutputSelector::Portrait),
            sel_rule("code", OutputSelector::Builtin),
        ];
        let outputs = [out("DP-2", true), out("eDP-1", false)];
        let wss = [ws("DP-2"), ws("eDP-1")];
        let picked = select_rule(&rules, &wss, &outputs, "code", "x").unwrap();
        assert_eq!(picked.rule.output_selector, Some(OutputSelector::Portrait));
        assert_eq!(picked.output, Some("DP-2"));

        // Unplug the portrait monitor: the built-in rule takes over.
        let picked = select_rule(&rules, &wss[1..], &outputs[1..], "code", "x").unwrap();
        assert_eq!(picked.rule.output_selector, Some(OutputSelector::Builtin));
        assert_eq!(picked.output, Some("eDP-1"));
    }

    #[test]
    fn unmatched_selector_is_never_the_fallback() {
        let rules = vec![sel_rule("code", OutputSelector::Portrait)];
        let outputs = [out("eDP-1", false)];
        assert!(select_rule(&rules, &[ws("eDP-1")], &outputs, "code", "x").is_none());

        // A connector rule after it still gets the best-effort fallback.
        let rules = vec![
            sel_rule("code", OutputSelector::Portrait),
            rule("code", Some("DP-4")),
        ];
        let picked = select_rule(&rules, &[ws("eDP-1")], &outputs, "code", "x").unwrap();
        assert_eq!(picked.output, Some("DP-4"));
    }

    #[test]
    fn selector_picks_lowest_connector_when_several_match() {
        let r = sel_rule("code", OutputSelector::External);
        let outputs = [out("HDMI-A-1", false), out("DP-3", false)];
        let wss = [ws("HDMI-A-1"), ws("DP-3")];
        assert_eq!(resolve_output(&r, &wss, &outputs), Resolved::On("DP-3"));
    }

    #[test]
    fn selector_ignores_outputs_without_workspaces() {
        let r = sel_rule("code", OutputSelector::Portrait);
        let outputs = [out("DP-1", true)];
        assert_eq!(resolve_output(&r, &[], &outputs), Resolved::Missing);
    }
}
