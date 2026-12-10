//! Pure renderers: data + `&Styles` -> String. No I/O, no env; tests use
//! `Styles::plain()` and fixed widths/clocks.

use anstyle::{AnsiColor, Color, Style};
use serde_json::Value;

use crate::db::models::{EventType, FeedEvent, Mission};

use super::output::{
    self, local_clock, rel_time, short_id, status_badge, tilde, wrap_indent, Styles,
};

/// One `qoo mission list` row (computed from the DB, no herdr calls).
pub struct MissionRow {
    pub mission: Mission,
    pub running: usize,
    pub total: usize,
    pub open_questions: i64,
}

pub fn mission_list(
    rows: &[MissionRow],
    marker: Option<&str>,
    styles: &Styles,
    width: u16,
) -> String {
    let mut t = output::table(
        &[
            "", "ID", "TITLE", "STATUS", "CREW", "SLOTS", "ASK", "CWD", "CREATED",
        ],
        width,
        styles,
    );
    for r in rows {
        let m = &r.mission;
        t.add_row([
            if marker == Some(m.id.as_str()) {
                "*"
            } else {
                ""
            },
            short_id(&m.id),
            &m.title,
            &status_badge(m.status.as_str(), styles),
            m.crew_name.as_deref().unwrap_or("-"),
            &format!("{}/{}", r.running, r.total),
            &if r.open_questions > 0 {
                r.open_questions.to_string()
            } else {
                "-".into()
            },
            &tilde(&m.cwd),
            &rel_time(&m.created_at),
        ]);
    }
    t.to_string()
}

/// `qoo mission context` from the `mission_get_context` tool JSON.
pub fn context(v: &Value, styles: &Styles, width: u16) -> String {
    let m = &v["mission"];
    let title = m["title"].as_str().unwrap_or("");
    let id = m["id"].as_str().unwrap_or("");
    let status = m["status"].as_str().unwrap_or("active");
    let nudge = if m["auto_nudge"].as_bool().unwrap_or(false) {
        "auto-nudge on"
    } else {
        "auto-nudge off"
    };
    let mut out = String::new();
    out.push_str(&format!(
        "{}  ({} · {} · {nudge})\n",
        styles.paint(styles.bold, title),
        short_id(id),
        status_badge(status, styles)
    ));
    let goal = m["goal"].as_str().unwrap_or("");
    if !goal.is_empty() {
        out.push_str(&format!(
            "\nGoal\n{}\n",
            wrap_indent(goal, 2, width as usize)
        ));
    }
    let conventions = m["conventions"].as_str().unwrap_or("");
    if !conventions.is_empty() {
        out.push_str(&format!(
            "\nConventions\n{}\n",
            wrap_indent(conventions, 2, width as usize)
        ));
    }
    if let Some(caller) = v["caller"].as_object() {
        let slot = caller["slot_name"].as_str().unwrap_or("");
        let role = caller["role_name"].as_str().unwrap_or("");
        let adapter = caller["adapter"].as_str().unwrap_or("");
        out.push_str(&format!(
            "\nYou are {} ({} · {})\n",
            styles.paint(styles.bold, &format!("@{slot}")),
            role,
            adapter
        ));
    }
    if let Some(roster) = v["roster"].as_array() {
        let mut t = output::table(&["SLOT", "ROLE", "ADAPTER", "STATUS", "CWD"], width, styles);
        for s in roster {
            let name = s["slot_name"].as_str().unwrap_or("");
            let lead = s["is_lead"].as_bool().unwrap_or(false);
            t.add_row([
                &format!("{}{name}", if lead { "★ " } else { "" }),
                s["role_name"].as_str().unwrap_or(""),
                s["adapter"].as_str().unwrap_or(""),
                &status_badge(s["status"].as_str().unwrap_or("unknown"), styles),
                &tilde(s["cwd"].as_str().unwrap_or("")),
            ]);
        }
        out.push('\n');
        for line in t.to_string().lines() {
            out.push_str(&format!("  {line}\n"));
        }
    }
    out.trim_end().to_string()
}

fn event_tag(t: EventType, styles: &Styles) -> String {
    let blue = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Blue)));
    // Pad the plain label BEFORE painting so ANSI escape codes never break
    // column alignment (`HANDOFF` is 7 chars; pad to 7 + 1 = 8 display cols).
    let (label, style) = match t {
        EventType::UserMessage => ("HUMAN", Some(styles.info)),
        EventType::Update => ("UPDATE", None),
        EventType::Handoff => ("HANDOFF", Some(blue)),
        EventType::AskHuman => ("ASK", Some(styles.accent)),
        EventType::HumanReply => ("REPLY", Some(styles.ok)),
        EventType::System => ("SYSTEM", Some(styles.dim)),
    };
    let padded = format!("{label:<8}");
    match style {
        Some(s) => styles.paint(s, &padded),
        None => padded,
    }
}

fn event_from(e: &FeedEvent) -> String {
    match &e.from_slot {
        Some(s) => format!("@{s}"),
        None => match e.event_type {
            EventType::HumanReply | EventType::UserMessage => "human".into(),
            EventType::System => "system".into(),
            _ => "?".into(),
        },
    }
}

/// `qoo mission feed` timeline. `oneline` prints summaries only.
pub fn feed(
    events: &[FeedEvent],
    latest_id: i64,
    styles: &Styles,
    width: u16,
    oneline: bool,
) -> String {
    if events.is_empty() {
        let head = if latest_id == 0 {
            "No events yet."
        } else {
            "No new events."
        };
        return if latest_id > 0 {
            format!("{head}\n{}", feed_footer(latest_id, styles))
        } else {
            head.to_string()
        };
    }
    let mut out = feed_events(events, styles, width, oneline);
    out.push_str(&feed_footer(latest_id, styles));
    out
}

/// Event lines without the empty-state header or footer (`feed --follow`
/// increments).
pub fn feed_events(events: &[FeedEvent], styles: &Styles, width: u16, oneline: bool) -> String {
    let id_width = events
        .iter()
        .map(|e| e.id.to_string().len())
        .max()
        .unwrap_or(1);
    let route_width = events
        .iter()
        .map(|e| {
            let mut r = event_from(e);
            if let Some(to) = &e.to_slot {
                r.push_str(&format!(" → @{to}"));
            }
            r.chars().count()
        })
        .max()
        .unwrap_or(8);
    let clocks: Vec<String> = events.iter().map(|e| local_clock(&e.created_at)).collect();
    let clock_width = clocks.iter().map(|c| c.len()).max().unwrap_or(5);
    let mut out = String::new();
    for (e, clock) in events.iter().zip(&clocks) {
        let mut route = event_from(e);
        if let Some(to) = &e.to_slot {
            route.push_str(&format!(" → @{to}"));
        }
        let mut summary = e.summary.clone();
        if e.event_type == EventType::HumanReply {
            if let Some(q) = e.reply_to_id {
                summary = format!("↩ #{q}  {summary}");
            }
        }
        let ask_suffix = if e.event_type == EventType::AskHuman {
            if e.resolved {
                format!("  {}", styles.paint(styles.dim, "resolved"))
            } else {
                format!("  {}", styles.paint(styles.warn, "open"))
            }
        } else {
            String::new()
        };
        out.push_str(&format!(
            "{}  {:>clock_width$}  {:<route_width$}  {}  {}{ask_suffix}\n",
            styles.paint(styles.dim, &format!("#{:>id_width$}", e.id)),
            clock,
            route,
            event_tag(e.event_type, styles),
            summary,
        ));
        if !oneline {
            if !e.details.is_empty() {
                out.push_str(&wrap_indent(&e.details, 12, width as usize));
                out.push('\n');
            }
            if !e.options.is_empty() {
                out.push_str(&wrap_indent(&options_line(&e.options), 12, width as usize));
                out.push('\n');
            }
        }
    }
    out
}

fn options_line(options: &[crate::db::models::FeedOption]) -> String {
    let render_opts = |opts: &[crate::db::models::FeedOption]| -> String {
        opts.iter()
            .map(|o| {
                format!(
                    "{}) {}{}",
                    o.key,
                    o.label,
                    if o.recommended { " (recommended)" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join("   ")
    };
    // Grouped (multi-part) questions render one line per part.
    let groups: Vec<&str> = options
        .iter()
        .map(|o| o.group.as_str())
        .filter(|g| !g.is_empty())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if groups.is_empty() {
        return render_opts(options);
    }
    let mut lines = Vec::new();
    for g in groups {
        let opts: Vec<_> = options.iter().filter(|o| o.group == g).cloned().collect();
        let title = opts
            .first()
            .map(|o| o.group_title.as_str())
            .unwrap_or("")
            .to_string();
        let head = if title.is_empty() {
            format!("[{g}]")
        } else {
            format!("[{g}] {title}")
        };
        lines.push(format!("{head}: {}", render_opts(&opts)));
    }
    lines.join("\n")
}

/// `qoo doctor` sectioned report with a summary line.
pub fn doctor(checks: &[crate::doctor::Check], styles: &Styles) -> String {
    use crate::doctor::Group;
    let mut out = String::new();
    for (group, header) in [(Group::Agents, "Agents"), (Group::Herdr, "herdr")] {
        let items: Vec<&crate::doctor::Check> =
            checks.iter().filter(|c| c.group == group).collect();
        if items.is_empty() {
            continue;
        }
        out.push_str(&styles.paint(styles.bold, header));
        out.push('\n');
        let title_width = items
            .iter()
            .map(|c| c.title.chars().count())
            .max()
            .unwrap_or(0);
        for c in items {
            let badge = if c.ok {
                styles.paint(styles.ok, "✔")
            } else {
                styles.paint(styles.err, "✕")
            };
            let fix = if c.fix.is_some() {
                format!("  {}", styles.paint(styles.warn, "fix available"))
            } else {
                String::new()
            };
            out.push_str(&format!(
                "  {badge} {:<title_width$}  {}{fix}\n",
                c.title, c.detail
            ));
        }
    }
    let ok = checks.iter().filter(|c| c.ok).count();
    let failing = checks.len() - ok;
    let mut summary = format!("{ok} ok · {failing} failing");
    if checks.iter().any(|c| c.fix.is_some()) {
        summary.push_str(" — run `qoo doctor --fix`");
    }
    out.push_str(&summary);
    out
}

/// `qoo import` summary table (WRITTEN/SKIPPED per kind).
pub fn import_report(
    report: &crate::export::ImportReport,
    styles: &Styles,
    dry_run: bool,
) -> String {
    let mut out = String::new();
    if dry_run {
        out.push_str(&styles.paint(styles.dim, "Dry run — no files or rows written."));
        out.push('\n');
    }
    let mut t = output::table(&["", "WRITTEN", "SKIPPED"], 60, styles);
    t.add_row([
        "Roles",
        &report.roles_written.to_string(),
        &report.roles_skipped.to_string(),
    ]);
    t.add_row([
        "Crews",
        &report.crews_written.to_string(),
        &report.crews_skipped.to_string(),
    ]);
    t.add_row([
        "Missions",
        &report.missions_restored.to_string(),
        &report.missions_skipped.to_string(),
    ]);
    t.add_row([
        "Config",
        if report.config_written {
            "written"
        } else {
            "skipped"
        },
        "",
    ]);
    out.push_str(&t.to_string());
    out
}

fn feed_footer(latest_id: i64, styles: &Styles) -> String {
    styles.paint(
        styles.dim,
        &format!("── latest #{latest_id} · next: qoo mission feed --since {latest_id}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::{FeedOption, MissionStatus};

    fn styles() -> Styles {
        Styles::plain()
    }

    fn mission(id: &str, title: &str) -> Mission {
        Mission {
            id: id.into(),
            title: title.into(),
            goal: "the goal".into(),
            conventions: "be terse".into(),
            crew_name: Some("pair-coding".into()),
            cwd: "/tmp/p".into(),
            herdr_socket: None,
            herdr_session: None,
            herdr_workspace_id: None,
            feed_pane_id: None,
            auto_nudge: true,
            status: MissionStatus::Active,
            created_at: "2026-12-10T10:00:00Z".into(),
            updated_at: "2026-12-10T10:00:00Z".into(),
        }
    }

    #[test]
    fn mission_list_marker_and_counts() {
        let rows = vec![
            MissionRow {
                mission: mission("1a2b3c4d-0000", "Refactor auth"),
                running: 3,
                total: 4,
                open_questions: 1,
            },
            MissionRow {
                mission: mission("77c0ffee-0000", "Docs pass"),
                running: 0,
                total: 2,
                open_questions: 0,
            },
        ];
        let out = mission_list(&rows, Some("1a2b3c4d-0000"), &styles(), 120);
        assert!(out.contains("* 1a2b3c4d"));
        assert!(out.contains("3/4"));
        assert!(out.contains("0/2"));
        assert!(out.contains("● active"));
        assert!(!out.contains('\x1b'));
        // The unmarked row has no star.
        assert!(out
            .lines()
            .any(|l| l.contains("77c0ffee") && !l.contains('*')));
    }

    #[test]
    fn context_renders_sections_and_roster() {
        let v = serde_json::json!({
            "mission": {"id": "1a2b3c4d-0000", "title": "Refactor auth", "goal": "Replace cookies.",
                        "conventions": "Coordinate via feed.", "status": "active", "auto_nudge": true},
            "caller": {"slot_name": "coder", "role_name": "Coder", "adapter": "oh-my-pi"},
            "roster": [
                {"slot_name": "lead", "role_name": "Team Lead", "adapter": "agy", "is_lead": true, "status": "idle", "cwd": "/tmp/p"},
                {"slot_name": "coder", "role_name": "Coder", "adapter": "oh-my-pi", "is_lead": false, "status": "working", "cwd": "/tmp/p"}
            ]
        });
        let out = context(&v, &styles(), 100);
        assert!(out.starts_with("Refactor auth  (1a2b3c4d · ● active · auto-nudge on)"));
        assert!(out.contains("Goal\n  Replace cookies."));
        assert!(out.contains("Conventions\n  Coordinate via feed."));
        assert!(out.contains("You are @coder (Coder · oh-my-pi)"));
        assert!(out.contains("★ lead"));
        assert!(out.contains("○ idle"));
        assert!(out.contains("● working"));
    }

    fn event(
        id: i64,
        t: EventType,
        from: Option<&str>,
        to: Option<&str>,
        summary: &str,
    ) -> FeedEvent {
        FeedEvent {
            id,
            mission_id: "m".into(),
            event_type: t,
            from_slot: from.map(Into::into),
            to_slot: to.map(Into::into),
            summary: summary.into(),
            details: String::new(),
            options: vec![],
            reply_to_id: None,
            resolved: false,
            created_at: "2026-12-10T10:02:00Z".into(),
        }
    }

    #[test]
    fn feed_all_event_types_options_and_footer() {
        let mut ask = event(43, EventType::AskHuman, Some("coder"), None, "Deploy now?");
        ask.options = vec![
            FeedOption {
                key: "A".into(),
                label: "Deploy now".into(),
                description: String::new(),
                recommended: true,
                group: String::new(),
                group_title: String::new(),
            },
            FeedOption {
                key: "B".into(),
                label: "Wait for review".into(),
                description: String::new(),
                recommended: false,
                group: String::new(),
                group_title: String::new(),
            },
        ];
        let mut reply = event(44, EventType::HumanReply, None, Some("coder"), "A");
        reply.reply_to_id = Some(43);
        reply.resolved = true;
        let mut handoff = event(
            41,
            EventType::Handoff,
            Some("lead"),
            Some("coder"),
            "Implement refresh",
        );
        handoff.details = "Use the existing middleware.".into();
        let events = vec![
            handoff,
            event(42, EventType::Update, Some("coder"), None, "Tests pass"),
            ask,
            reply,
            event(45, EventType::UserMessage, None, Some("coder"), "go ahead"),
            event(46, EventType::System, None, None, "Mission archived."),
        ];
        let out = feed(&events, 46, &styles(), 100, false);
        assert!(out.contains("HANDOFF"));
        assert!(out.contains("@lead → @coder"));
        assert!(out.contains("            Use the existing middleware."));
        assert!(out.contains("UPDATE"));
        assert!(out.contains("ASK"));
        assert!(out.contains("open"));
        assert!(out.contains("A) Deploy now (recommended)   B) Wait for review"));
        assert!(out.contains("REPLY"));
        assert!(out.contains("↩ #43  A"));
        assert!(out.contains("HUMAN"));
        assert!(out.contains("SYSTEM"));
        assert!(out.contains("── latest #46 · next: qoo mission feed --since 46"));
        assert!(!out.contains('\x1b'));

        // oneline drops details and options.
        let one = feed(&events, 46, &styles(), 100, true);
        assert!(!one.contains("Use the existing middleware."));
        assert!(!one.contains("A) Deploy now"));
        assert!(one.contains("Implement refresh"));
    }

    #[test]
    fn feed_resolved_badge_and_empty() {
        let mut ask = event(7, EventType::AskHuman, Some("qa"), None, "q?");
        ask.resolved = true;
        let out = feed(&[ask], 7, &styles(), 100, false);
        assert!(out.contains("resolved"));
        assert!(!out.contains("open"));
        assert_eq!(feed(&[], 0, &styles(), 100, false), "No events yet.");
        let empty_new = feed(&[], 9, &styles(), 100, false);
        assert!(empty_new.starts_with("No new events."));
        assert!(empty_new.contains("--since 9"));
    }

    #[test]
    fn feed_grouped_options() {
        let mut ask = event(1, EventType::AskHuman, Some("lead"), None, "two parts");
        ask.options = vec![
            FeedOption {
                key: "1A".into(),
                label: "Yes".into(),
                description: String::new(),
                recommended: false,
                group: "1".into(),
                group_title: "Part one".into(),
            },
            FeedOption {
                key: "2A".into(),
                label: "No".into(),
                description: String::new(),
                recommended: false,
                group: "2".into(),
                group_title: "Part two".into(),
            },
        ];
        let out = feed(&[ask], 1, &styles(), 100, false);
        assert!(out.contains("[1] Part one: 1A) Yes"));
        assert!(out.contains("[2] Part two: 2A) No"));
    }

    #[test]
    fn doctor_sections_and_summary() {
        use crate::doctor::{Check, Fix, Group};
        let checks = vec![
            Check {
                group: Group::Agents,
                title: "oh-my-pi (omp)".into(),
                ok: true,
                detail: "12.3.0 · MCP: configured".into(),
                fix: None,
            },
            Check {
                group: Group::Agents,
                title: "agy (agy)".into(),
                ok: false,
                detail: "1.4.0 · MCP: missing".into(),
                fix: Some(Fix::SetupMcp("agy".into())),
            },
            Check {
                group: Group::Herdr,
                title: "herdr ≥ 0.9.5".into(),
                ok: true,
                detail: "0.9.6".into(),
                fix: None,
            },
        ];
        let out = doctor(&checks, &styles());
        assert!(out.starts_with("Agents\n"));
        assert!(out.contains("✔ oh-my-pi (omp)"));
        assert!(out.contains("✕ agy (agy)"));
        assert!(out.contains("fix available"));
        assert!(out.contains("herdr\n"));
        assert!(out.ends_with("2 ok · 1 failing — run `qoo doctor --fix`"));
        assert!(!out.contains('\x1b'));
    }

    #[test]
    fn import_report_table_and_dry_run_note() {
        let report = crate::export::ImportReport {
            roles_written: 3,
            roles_skipped: 1,
            crews_written: 2,
            crews_skipped: 0,
            config_written: true,
            missions_restored: 1,
            missions_skipped: 0,
        };
        let out = import_report(&report, &styles(), false);
        assert!(out.contains("WRITTEN"));
        assert!(out.contains("Roles"));
        assert!(out.contains("written"));
        assert!(!out.contains("Dry run"));
        let dry = import_report(&report, &styles(), true);
        assert!(dry.starts_with("Dry run — no files or rows written."));
        assert!(!dry.contains('\x1b'));
    }

    #[test]
    fn colored_feed_aligns_identically_to_plain() {
        let events = vec![
            event(1, EventType::Handoff, Some("lead"), Some("coder"), "one"),
            event(2, EventType::Update, Some("coder"), None, "two"),
            event(3, EventType::AskHuman, Some("coder"), None, "three"),
            event(4, EventType::HumanReply, None, Some("coder"), "four"),
            event(5, EventType::UserMessage, None, None, "five"),
            event(6, EventType::System, None, None, "six"),
        ];
        let plain = feed(&events, 6, &Styles::plain(), 100, false);
        let colored = feed(&events, 6, &Styles::colored(), 100, false);
        assert!(colored.contains('\x1b'));
        let stripped = anstream::adapter::strip_str(&colored).to_string();
        assert_eq!(stripped, plain);
    }
}
