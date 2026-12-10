//! `qoo skills`: table listing with substring/source filters, and `show` by
//! id, dir name, frontmatter name or (legacy) path, with a TTY pager.

use std::io::IsTerminal;
use std::path::Path;

use crate::adapters::mcp_skills::{self, SkillEntry};

use super::context::Ctx;
use super::error::CliError;
use super::output::{self, tilde};
use super::resolve::suggest;
use super::{prompt, SkillsCmd};

pub fn run(ctx: &Ctx, cmd: SkillsCmd) -> Result<(), CliError> {
    match cmd {
        SkillsCmd::List { query, source } => list(ctx, query.as_deref(), source.as_deref()),
        SkillsCmd::Show { skill, no_pager } => show(ctx, &skill, no_pager),
    }
}

fn list(ctx: &Ctx, query: Option<&str>, source: Option<&str>) -> Result<(), CliError> {
    let mut skills = mcp_skills::find_skills(query.unwrap_or(""))?;
    if let Some(src) = source {
        if !mcp_skills::SKILL_SOURCES.contains(&src) {
            let mut err = CliError::new(format!("unknown skill source '{src}'"));
            if let Some(s) = suggest(src, &mcp_skills::SKILL_SOURCES) {
                err = err.hint(format!("did you mean '{s}'?"));
            }
            return Err(err.hint(format!("sources: {}", mcp_skills::SKILL_SOURCES.join(", "))));
        }
        skills.retain(|s| s.source == src);
    }
    if ctx.json {
        return ctx
            .print_json(&serde_json::to_value(&skills).map_err(|e| CliError::new(e.to_string()))?);
    }
    if skills.is_empty() {
        ctx.out_line("No skills found.");
        return Ok(());
    }
    let mut t = output::table(
        &["NAME", "SOURCE", "DESCRIPTION"],
        output::term_width(),
        &ctx.styles,
    );
    for s in &skills {
        let name = format!(
            "{}  {}",
            s.name,
            ctx.styles.paint(ctx.styles.dim, &format!("({})", s.id))
        );
        t.add_row([name.as_str(), s.source.as_str(), s.description.as_str()]);
    }
    ctx.out_line(&t.to_string());
    Ok(())
}

/// Match order: exact id → exact dir name → case-insensitive name →
/// substring over name/id.
fn resolve_matches<'a>(skills: &'a [SkillEntry], needle: &str) -> Vec<&'a SkillEntry> {
    let exact: Vec<_> = skills.iter().filter(|s| s.id == needle).collect();
    if !exact.is_empty() {
        return exact;
    }
    let dir: Vec<_> = skills
        .iter()
        .filter(|s| s.id.split('/').nth(1) == Some(needle))
        .collect();
    if !dir.is_empty() {
        return dir;
    }
    let name: Vec<_> = skills
        .iter()
        .filter(|s| s.name.eq_ignore_ascii_case(needle))
        .collect();
    if !name.is_empty() {
        return name;
    }
    let lower = needle.to_ascii_lowercase();
    skills
        .iter()
        .filter(|s| {
            s.name.to_ascii_lowercase().contains(&lower)
                || s.id.to_ascii_lowercase().contains(&lower)
        })
        .collect()
}

fn is_legacy_skill_path(needle: &str) -> bool {
    let p = Path::new(needle);
    // Avoid hijacking `qoo skills show alpha` when a local directory or
    // unrelated file named `alpha` happens to exist in cwd.
    p.is_file() && p.file_name().and_then(|n| n.to_str()) == Some("SKILL.md")
}

fn show(ctx: &Ctx, needle: &str, no_pager: bool) -> Result<(), CliError> {
    // Legacy form: an existing SKILL.md path (the traversal guard in
    // read_skill_content stays authoritative).
    if is_legacy_skill_path(needle) {
        let content = mcp_skills::read_skill_content(needle)?;
        let name = Path::new(needle)
            .parent()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "skill".into());
        return emit(ctx, &name, "path", needle, &content, no_pager);
    }
    let skills = mcp_skills::list_skills()?;
    let matches = resolve_matches(&skills, needle);
    let entry = match matches.len() {
        0 => {
            let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
            let mut err = CliError::new(format!("skill '{needle}' not found"));
            if let Some(s) = suggest(needle, &names) {
                err = err.hint(format!("did you mean '{s}'?"));
            }
            return Err(err.hint("list skills with `qoo skills list`"));
        }
        1 => matches[0].clone(),
        _ if ctx.interactive => {
            let labels: Vec<String> = matches
                .iter()
                .map(|s| format!("{} ({})", s.name, s.id))
                .collect();
            let i = prompt::select(ctx, "Select a skill to show", &labels)?;
            matches[i].clone()
        }
        _ => {
            let lines: Vec<String> = matches
                .iter()
                .map(|s| format!("  {} ({})", s.name, s.id))
                .collect();
            return Err(CliError::new(format!(
                "{} skills match '{needle}'\n{}",
                matches.len(),
                lines.join("\n")
            ))
            .hint("pass the full id, e.g. `qoo skills show oh-my-pi/alpha`"));
        }
    };
    let content = mcp_skills::read_skill_content(&entry.path)?;
    emit(
        ctx,
        &entry.name,
        &entry.source,
        &entry.path,
        &content,
        no_pager,
    )
}

fn emit(
    ctx: &Ctx,
    name: &str,
    source: &str,
    path: &str,
    content: &str,
    no_pager: bool,
) -> Result<(), CliError> {
    if ctx.json {
        return ctx.print_json(&serde_json::json!({
            "name": name,
            "source": source,
            "path": path,
            "content": content,
        }));
    }
    // Header on stderr, content on stdout.
    ctx.err_line(&format!(
        "{} · {} · {}",
        ctx.styles.paint(ctx.styles.bold, name),
        source,
        tilde(path)
    ));
    // D5: never spawn a pager inside a slot PTY, CI, --no-input or --json.
    if !no_pager && ctx.interactive && std::io::stdout().is_terminal() {
        let height = crossterm::terminal::size().map(|(_, h)| h).unwrap_or(24);
        if content.lines().count() > height as usize {
            return pager(ctx, content);
        }
    }
    ctx.out_line(content.trim_end());
    Ok(())
}

fn pager(ctx: &Ctx, content: &str) -> Result<(), CliError> {
    let pager_cmd = std::env::var("PAGER").unwrap_or_else(|_| "less -R".into());
    let parts =
        shell_words::split(&pager_cmd).map_err(|e| CliError::new(format!("bad $PAGER: {e}")))?;
    if parts.is_empty() {
        ctx.out_line(content.trim_end());
        return Ok(());
    }
    let mut child = std::process::Command::new(&parts[0])
        .args(&parts[1..])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| CliError::new(format!("spawn pager '{}': {e}", parts[0])))?;
    {
        use std::io::Write;
        if let Some(stdin) = child.stdin.as_mut() {
            // A pager quit early (q) closes the pipe; that is not an error.
            let _ = stdin.write_all(content.as_bytes());
        }
    }
    let status = child
        .wait()
        .map_err(|e| CliError::new(format!("pager wait: {e}")))?;
    if !status.success() {
        return Err(CliError::new(format!("pager exited with {status}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(source: &str, dir: &str, name: &str) -> SkillEntry {
        SkillEntry {
            id: format!("{source}/{dir}"),
            source: source.into(),
            name: name.into(),
            description: String::new(),
            path: format!("/tmp/{source}/{dir}/SKILL.md"),
        }
    }

    #[test]
    fn resolve_matches_precedence_and_ambiguity() {
        let skills = vec![
            skill("oh-my-pi", "alpha", "Alpha Tool"),
            skill("agy", "alpha", "Alpha Agent"),
            skill("shared", "beta", "Beta Helper"),
        ];
        // Exact id wins uniquely.
        let m = resolve_matches(&skills, "agy/alpha");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].source, "agy");
        // Dir name matches both sources -> ambiguous (2).
        assert_eq!(resolve_matches(&skills, "alpha").len(), 2);
        // Case-insensitive frontmatter name.
        let m = resolve_matches(&skills, "beta helper");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].id, "shared/beta");
        // Substring fallback.
        let m = resolve_matches(&skills, "helper");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].id, "shared/beta");
    }

    #[test]
    fn legacy_path_check_ignores_dirs_and_non_skill_files() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("alpha");
        std::fs::create_dir_all(&sub).unwrap();
        let other = dir.path().join("readme.md");
        std::fs::write(&other, "hi").unwrap();
        let skill_md = sub.join("SKILL.md");
        std::fs::write(&skill_md, "# Alpha").unwrap();

        assert!(!is_legacy_skill_path(sub.to_str().unwrap()));
        assert!(!is_legacy_skill_path(other.to_str().unwrap()));
        assert!(is_legacy_skill_path(skill_md.to_str().unwrap()));
    }
}
