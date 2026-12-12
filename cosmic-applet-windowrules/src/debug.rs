use std::collections::BTreeMap;

use cosmic::iced::futures::StreamExt;

use crate::cap::{CapOptions, CapPlanner};
use crate::cap_exceptions::{ExceptionMatcher, cap_exempt};
use crate::config::Config;
use crate::decide::{
    MonitorWatch, RESHUFFLE_SETTLE, Reshuffle, Resolved, Selected, SettleTicket, connected_outputs,
    matching_rules, reshuffle_moves, resolve_output, select_rule,
};
use crate::wayland::{OutputSnapshot, ToplevelSnapshot, WlEvent, WorkspaceSnapshot, run as wl_run};

/// CLI debug mode: stream every wayland subscription event to stdout AND replay
/// the exact decisions the running applet would make (a dry run — nothing is
/// actually moved). Two things are explained:
///
///  * Per new window, the *rule* decision — the reproduction tool for
///    "screenshot with flameshot → redirected to an empty workspace": the log
///    shows the transient window's `app_id`/`title`, which rule (if any)
///    captures it, and whether that rule would *switch* the active workspace.
///
///  * Per snapshot, the *capping* decision — the reproduction tool for the
///    experimental "cap N windows per workspace" mode: the log shows each
///    workspace's occupancy, which windows are exempt, and the exact batch of
///    moves the [`CapPlanner`] would emit to converge toward the capped layout.
///    Because nothing is dispatched, the compositor state never changes, so the
///    planner replans the same move until its in-flight TTL lapses — that's
///    expected in a dry run; it shows *what* it would do, not the full cascade.
pub fn run() {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("failed to build tokio runtime: {e}");
            return;
        }
    };
    runtime.block_on(async move {
        let config = Config::load();
        print_rules(&config);
        print_cap_config(&config);

        // Latest workspace snapshot, kept so the dry-run rule selection honours
        // the same "is the target monitor connected?" logic as the applet.
        let mut workspaces: Vec<WorkspaceSnapshot> = Vec::new();
        let mut outputs: Vec<OutputSnapshot> = Vec::new();

        // Dry-run capping state, mirroring `AppModel`: the matcher decides which
        // windows are exempt, the planner computes the convergence moves. We
        // drive it exactly like the applet (note_new on NewToplevel, step on
        // Snapshot) but never dispatch the moves.
        let cap_matcher = ExceptionMatcher::new(&config.cap_exceptions);
        let mut cap_planner = CapPlanner::default();

        // Same settle-then-reshuffle the applet does on monitor hotplug.
        let mut monitors = MonitorWatch::default();
        let mut toplevels: Vec<ToplevelSnapshot> = Vec::new();
        let mut pending: Option<(SettleTicket, tokio::time::Instant)> = None;

        let stream = wl_run();
        tokio::pin!(stream);
        println!("listening to wayland subscription — Ctrl-C to quit");
        loop {
            let ev = tokio::select! {
                ev = stream.next() => match ev {
                    Some(ev) => ev,
                    None => break,
                },
                () = sleep_until(pending.map(|(_, at)| at)), if pending.is_some() => {
                    if let Some((ticket, _)) = pending.take()
                        && monitors.is_settled(ticket)
                    {
                        explain_reshuffle(&config, &workspaces, &outputs, &toplevels);
                    }
                    continue;
                }
            };
            match ev {
                WlEvent::Ready { caps, .. } => {
                    println!("[ready] caps = {caps:?}");
                }
                WlEvent::Snapshot {
                    caps: _,
                    workspaces: ws,
                    toplevels: tls,
                    outputs: outs,
                } => {
                    print_snapshot(&ws, &tls, &outs);
                    // Refresh before evaluating any subsequent NewToplevel.
                    workspaces = ws;
                    outputs = outs;
                    toplevels = tls;
                    explain_cap(
                        &config,
                        &cap_matcher,
                        &mut cap_planner,
                        &workspaces,
                        &toplevels,
                    );
                    if let Some(ticket) = monitors.observe(&workspaces) {
                        println!(
                            "[monitors changed] connected = {:?}; reshuffle in {} ms",
                            connected_outputs(&workspaces),
                            RESHUFFLE_SETTLE.as_millis()
                        );
                        pending = Some((ticket, tokio::time::Instant::now() + RESHUFFLE_SETTLE));
                    }
                }
                WlEvent::NewToplevel(t) => {
                    println!(
                        "[new toplevel] app_id={:?} title={:?} id={:?}",
                        t.app_id, t.title, t.identifier
                    );
                    explain_decision(&config, &workspaces, &outputs, &t);
                    // Queue it for placement, same as the applet, so the next
                    // snapshot's cap step accounts for it.
                    cap_planner.note_new(&t.identifier);
                }
            }
        }
    });
}

fn print_rules(config: &Config) {
    println!("loaded {} rule(s) from config:", config.rules.len());
    for r in &config.rules {
        let status = if r.enabled { "enabled" } else { "disabled" };
        println!(
            "  [{status}] label={:?} app_id={:?} title_contains={:?} \
             → target={} output={:?} selector={:?} switch_to_workspace={} skip_empty_title={}",
            r.label,
            r.app_id,
            r.title_contains,
            r.target.display(),
            r.target_output,
            r.output_selector,
            r.switch_to_workspace,
            r.skip_empty_title,
        );
    }
}

fn print_cap_config(config: &Config) {
    if !config.cap_enabled {
        println!("cap windows per workspace: DISABLED");
        return;
    }
    println!(
        "cap windows per workspace: ENABLED max_windows={} only_place_new={}",
        config.cap_max_windows.max(1),
        config.cap_only_place_new,
    );
    println!("  {} exemption rule(s):", config.cap_exceptions.len());
    for e in &config.cap_exceptions {
        println!("    - app_id={:?} title={:?}", e.appid, e.title);
    }
}

/// Log the capping decision for the current snapshot: per-workspace occupancy of
/// eligible windows, which windows are exempt, and the exact batch of moves the
/// planner would emit. Mirrors `AppModel::run_cap_step` without dispatching.
fn explain_cap(
    config: &Config,
    matcher: &ExceptionMatcher,
    planner: &mut CapPlanner,
    workspaces: &[WorkspaceSnapshot],
    toplevels: &[ToplevelSnapshot],
) {
    if !config.cap_enabled {
        return;
    }
    let opts = CapOptions {
        max_windows: config.cap_max_windows.max(1),
        only_place_new: config.cap_only_place_new,
    };

    // Same partition the applet makes: exempt windows are never counted toward a
    // workspace's cap, never moved.
    let (eligible, exempt): (Vec<ToplevelSnapshot>, Vec<ToplevelSnapshot>) = toplevels
        .iter()
        .cloned()
        .partition(|t| !cap_exempt(matcher, &t.app_id, &t.title));

    // Occupancy of eligible windows per placed workspace (output, index),
    // ordered for a stable read. Windows on 0 or >1 workspaces don't have a
    // single position to pack, so they don't count toward a workspace's load.
    let mut occ: BTreeMap<(Option<String>, u32), usize> = BTreeMap::new();
    for t in &eligible {
        if let [ws] = t.workspaces.as_slice() {
            *occ.entry((ws.output_name.clone(), ws.index)).or_default() += 1;
        }
    }
    println!(
        "    [cap] {} eligible, {} exempt window(s); occupancy (cap={}):",
        eligible.len(),
        exempt.len(),
        opts.max_windows,
    );
    for ((output, index), n) in &occ {
        let over = if *n > opts.max_windows as usize {
            "  <-- OVER CAP"
        } else {
            ""
        };
        println!("        output={output:?} workspace#{index}: {n} window(s){over}");
    }
    for t in &exempt {
        println!("        exempt: app_id={:?} title={:?}", t.app_id, t.title);
    }

    let moves = planner.step(&eligible, &exempt, workspaces, &opts);
    if moves.is_empty() {
        println!(
            "    [cap] → no move this snapshot (converged, or waiting on an in-flight batch)."
        );
    } else {
        for mv in &moves {
            println!(
                "    [cap] → WOULD MOVE id={:?} to workspace#{} output={:?}{}",
                mv.identifier,
                mv.target_index,
                mv.output,
                if mv.activate { " (+ switch to it)" } else { "" },
            );
        }
    }
}

/// Log the rule decision for a freshly created window: every rule that matches,
/// the one that would win, and what it would do to the window. Mirrors
/// `AppModel::handle_new_toplevel` without dispatching anything.
fn explain_decision(
    config: &Config,
    workspaces: &[WorkspaceSnapshot],
    outputs: &[OutputSnapshot],
    t: &ToplevelSnapshot,
) {
    let competitors = matching_rules(&config.rules, &t.app_id, &t.title);
    if competitors.is_empty() {
        // Explain *why* nothing matched — the two silent filters bite here.
        let empty_title_skipped = t.title.is_empty()
            && config
                .rules
                .iter()
                .any(|r| r.enabled && r.app_id == t.app_id && r.skip_empty_title);
        if empty_title_skipped {
            println!(
                "    → no rule applies: a rule targets app_id={:?} but the window \
                 has an empty title and skip_empty_title is on (treated as a \
                 transient popup). Disable skip_empty_title on that rule to \
                 capture it.",
                t.app_id
            );
        } else {
            println!("    → no rule applies: window left where the compositor placed it.");
        }
        return;
    }

    println!("    → {} rule(s) match this window:", competitors.len());
    for r in &competitors {
        let avail = match (resolve_output(r, workspaces, outputs), &r.output_selector) {
            (Resolved::On(out), Some(sel)) => format!("{} connected as {out}", sel.describe()),
            (Resolved::On(_) | Resolved::Any, _) => "target monitor connected".to_owned(),
            (Resolved::Missing, Some(sel)) => {
                format!("no {} connected — rule skipped", sel.describe())
            }
            (Resolved::Missing, None) => "target monitor NOT connected".to_owned(),
        };
        println!("        - {:?} → {} ({avail})", r.label, r.target.display());
    }

    let Some(selected) = select_rule(&config.rules, workspaces, outputs, &t.app_id, &t.title)
    else {
        println!("    → no rule applies: no matching rule's monitor is connected.");
        return;
    };
    describe_action(selected);
}

fn describe_action(Selected { rule, output }: Selected<'_>) {
    println!(
        "    → WOULD MOVE to workspace {}{}",
        rule.target.display(),
        output.map_or_default(|o| format!(" on output {o:?}")),
    );
    if rule.switch_to_workspace {
        println!(
            "    → WOULD SWITCH the active workspace to {} — this is what \
             redirects you. Turn off \"switch to workspace\" on rule {:?} to \
             move the window silently.",
            rule.target.display(),
            rule.label,
        );
    }
}

async fn sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        // Never resolve: if this branch were ever polled with no deadline,
        // returning at once would turn the select! loop into a busy-wait.
        None => std::future::pending().await,
    }
}

fn explain_reshuffle(
    config: &Config,
    workspaces: &[WorkspaceSnapshot],
    outputs: &[OutputSnapshot],
    toplevels: &[ToplevelSnapshot],
) {
    if config.cap_enabled {
        println!("[reshuffle] skipped: cap mode overrides rules");
        return;
    }
    let moves = reshuffle_moves(&config.rules, workspaces, outputs, toplevels);
    if moves.is_empty() {
        println!("[reshuffle] every rule-governed window is already in place");
        return;
    }
    println!("[reshuffle] {} window(s) would move:", moves.len());
    for Reshuffle {
        toplevel,
        rule,
        output,
        ..
    } in moves
    {
        println!(
            "    {:?} ({:?}) → workspace {}{} via rule {:?}",
            toplevel.app_id,
            toplevel.title,
            rule.target.display(),
            output.map_or_default(|o| format!(" on output {o:?}")),
            rule.label
        );
    }
}

fn print_snapshot(ws: &[WorkspaceSnapshot], tls: &[ToplevelSnapshot], outs: &[OutputSnapshot]) {
    println!(
        "[snapshot] {} output(s), {} workspace(s), {} toplevel(s)",
        outs.len(),
        ws.len(),
        tls.len()
    );
    outs.iter()
        .map(|o| {
            let orient = if o.portrait { "portrait" } else { "landscape" };
            let kind = if o.builtin { "built-in" } else { "external" };
            format!(
                "  output    name={:?} make={:?} model={:?} description={:?} \
                 {orient} {kind}",
                o.name, o.make, o.model, o.description
            )
        })
        .for_each(|line| println!("{line}"));
    for w in ws {
        let pin = if w.is_pinned { " [pinned]" } else { "" };
        let act = if w.is_active { " [active]" } else { "" };
        println!(
            "  workspace name={:?} index={} output={:?}{}{}",
            w.name, w.index, w.output_name, pin, act
        );
    }
    for t in tls {
        let on: Vec<String> = t
            .workspaces
            .iter()
            .map(|w| format!("{:?}#{}", w.output_name, w.index))
            .collect();
        println!(
            "  toplevel  app_id={:?} title={:?} id={:?} on=[{}]",
            t.app_id,
            t.title,
            t.identifier,
            on.join(", ")
        );
    }
}
