//! `qoo mcp`: per-agent server listing, agent inference for
//! enable/disable/rm, and a simpler `add` (`-- CMD ARGS...` or `--url`).
//! Legacy `<agent> <name>` and `--command/--arg` forms stay accepted.

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::adapters::mcp_skills::{self, AgentMcpGroup, UpsertMcpServerReq, MCP_AGENTS};

use super::context::Ctx;
use super::error::CliError;
use super::output::{self, tilde};
use super::resolve::suggest;
use super::{prompt, McpCmd};

pub fn run(ctx: &Ctx, cmd: McpCmd) -> Result<(), CliError> {
    match cmd {
        McpCmd::List { agent } => list(ctx, agent.as_deref()),
        McpCmd::Enable {
            targets,
            agents,
            all_agents,
        } => toggle(ctx, &targets, &agents, all_agents, true),
        McpCmd::Disable {
            targets,
            agents,
            all_agents,
        } => toggle(ctx, &targets, &agents, all_agents, false),
        McpCmd::Rm {
            targets,
            agents,
            all_agents,
            yes,
        } => rm(ctx, &targets, &agents, all_agents, yes),
        McpCmd::Add {
            targets,
            agents,
            all_agents,
            env,
            url,
            command,
            args,
            trailing,
        } => add(
            ctx, &targets, &agents, all_agents, &env, url, command, args, trailing,
        ),
    }
}

/// `targets` is `<NAME>` (inference) or legacy `<AGENT> <NAME>`.
fn parse_targets(targets: &[String]) -> Result<(Option<String>, String), CliError> {
    match targets.len() {
        1 => Ok((None, targets[0].clone())),
        2 => {
            validate_agents(&targets[..1])?;
            Ok((Some(targets[0].clone()), targets[1].clone()))
        }
        _ => Err(CliError::new(
            "expected a server name (or legacy <agent> <name>)",
        )),
    }
}

fn check_agent_conflicts(
    legacy_agent: &Option<String>,
    agents_flag: &[String],
    all_agents: bool,
) -> Result<(), CliError> {
    if !agents_flag.is_empty() && all_agents {
        return Err(CliError::new("cannot pass both --agent and --all-agents"));
    }
    if legacy_agent.is_some() && (!agents_flag.is_empty() || all_agents) {
        return Err(CliError::new(
            "cannot combine a positional <agent> with --agent or --all-agents",
        ));
    }
    Ok(())
}

fn validate_agents(agents: &[String]) -> Result<(), CliError> {
    for a in agents {
        if !MCP_AGENTS.contains(&a.as_str()) {
            let mut err = CliError::new(format!("unknown MCP agent '{a}'"));
            if let Some(s) = suggest(a, &MCP_AGENTS) {
                err = err.hint(format!("did you mean '{s}'?"));
            }
            return Err(err.hint(format!("agents: {}", MCP_AGENTS.join(", "))));
        }
    }
    Ok(())
}

fn server_not_found(name: &str, groups: &[AgentMcpGroup]) -> CliError {
    let all: Vec<String> = groups
        .iter()
        .flat_map(|g| g.servers.iter().map(|s| s.name.clone()))
        .collect();
    let mut err = CliError::new(format!("MCP server '{name}' not found in any agent config"));
    if let Some(s) = suggest(name, &all) {
        err = err.hint(format!("did you mean '{s}'?"));
    }
    err.hint("list servers with `qoo mcp list`")
}

/// Explicit `--agent` wins; legacy agent next; else agents whose config
/// contains the server: one → use it, many → `--all-agents` or interactive
/// multi-select, none → error with a suggestion.
fn resolve_mcp_targets(
    ctx: &Ctx,
    name: &str,
    legacy_agent: Option<String>,
    agents_flag: &[String],
    all_agents: bool,
    groups: &[AgentMcpGroup],
) -> Result<Vec<String>, CliError> {
    check_agent_conflicts(&legacy_agent, agents_flag, all_agents)?;
    if !agents_flag.is_empty() {
        validate_agents(agents_flag)?;
        return Ok(agents_flag.to_vec());
    }
    if let Some(a) = legacy_agent {
        return Ok(vec![a]);
    }
    let containing: Vec<String> = groups
        .iter()
        .filter(|g| g.servers.iter().any(|s| s.name == name))
        .map(|g| g.agent.clone())
        .collect();
    if containing.is_empty() {
        return Err(server_not_found(name, groups));
    }
    if all_agents || containing.len() == 1 {
        return Ok(containing);
    }
    if ctx.interactive {
        let defaults = vec![true; containing.len()];
        let idx = prompt::multi_select(
            ctx,
            &format!("Select agents for '{name}'"),
            &containing,
            &defaults,
        )?;
        if idx.is_empty() {
            return Err(CliError::cancelled());
        }
        return Ok(idx.iter().map(|&i| containing[i].clone()).collect());
    }
    Err(CliError::new(format!(
        "server '{name}' exists in {} agents: {}",
        containing.len(),
        containing.join(", ")
    ))
    .hint("pass --all-agents or --agent <agent>"))
}

// ---- list ----

fn list(ctx: &Ctx, agent: Option<&str>) -> Result<(), CliError> {
    if let Some(a) = agent {
        validate_agents(&[a.to_string()])?;
    }
    let groups = mcp_skills::list_mcp_groups()?;
    let groups: Vec<AgentMcpGroup> = match agent {
        Some(a) => groups.into_iter().filter(|g| g.agent == a).collect(),
        None => groups,
    };
    if ctx.json {
        return ctx
            .print_json(&serde_json::to_value(&groups).map_err(|e| CliError::new(e.to_string()))?);
    }
    let mut out = String::new();
    for g in &groups {
        out.push_str(&format!(
            "{}  {}\n",
            ctx.styles.paint(ctx.styles.bold, &g.agent),
            tilde(&g.config_path)
        ));
        if let Some(err) = &g.parse_error {
            out.push_str(&format!(
                "  {} cannot parse: {err}\n",
                ctx.styles.paint(ctx.styles.err, "✕")
            ));
            continue;
        }
        if !g.exists {
            out.push_str("  (no config file)\n");
            continue;
        }
        if g.servers.is_empty() {
            out.push_str("  (no servers)\n");
            continue;
        }
        let name_width = g
            .servers
            .iter()
            .map(|s| s.name.chars().count())
            .max()
            .unwrap_or(4);
        for s in &g.servers {
            let badge = if s.enabled {
                ctx.styles.paint(ctx.styles.ok, "●")
            } else {
                ctx.styles.paint(ctx.styles.dim, "○")
            };
            let target = match s.transport.as_str() {
                "http" => s.url.clone().unwrap_or_default(),
                _ => {
                    let mut parts = vec![s.command.clone().unwrap_or_default()];
                    parts.extend(s.args.iter().cloned());
                    parts.join(" ")
                }
            };
            let env = match s.env_keys.len() {
                0 => String::new(),
                1 => "   (1 env key)".to_string(),
                n => format!("   ({n} env keys)"),
            };
            out.push_str(&format!(
                "  {badge} {:<name_width$}  {:<5}  {}{env}\n",
                s.name, s.transport, target
            ));
        }
    }
    ctx.out_line(out.trim_end());
    Ok(())
}

// ---- enable / disable / rm ----

fn toggle(
    ctx: &Ctx,
    targets: &[String],
    agents_flag: &[String],
    all_agents: bool,
    enabled: bool,
) -> Result<(), CliError> {
    let (legacy_agent, name) = parse_targets(targets)?;
    check_agent_conflicts(&legacy_agent, agents_flag, all_agents)?;
    let groups = mcp_skills::list_mcp_groups()?;
    let agents = resolve_mcp_targets(ctx, &name, legacy_agent, agents_flag, all_agents, &groups)?;
    let verb = if enabled { "Enabled" } else { "Disabled" };
    let mut results: Vec<Value> = Vec::new();
    for a in &agents {
        let g = mcp_skills::toggle_mcp_server(a, &name, enabled)?;
        if ctx.json {
            results.push(serde_json::to_value(&g).map_err(|e| CliError::new(e.to_string()))?);
        } else {
            ctx.out_line(&output::success(
                &ctx.styles,
                &format!("{verb} '{name}' in {a}"),
            ));
        }
    }
    if ctx.json {
        print_groups(ctx, results)?;
    }
    Ok(())
}

fn rm(
    ctx: &Ctx,
    targets: &[String],
    agents_flag: &[String],
    all_agents: bool,
    yes: bool,
) -> Result<(), CliError> {
    let (legacy_agent, name) = parse_targets(targets)?;
    check_agent_conflicts(&legacy_agent, agents_flag, all_agents)?;
    let groups = mcp_skills::list_mcp_groups()?;
    let agents = resolve_mcp_targets(ctx, &name, legacy_agent, agents_flag, all_agents, &groups)?;
    prompt::confirm_yes(
        ctx,
        yes,
        &format!("Remove '{name}' from {}?", agents.join(", ")),
    )?;
    for a in &agents {
        mcp_skills::delete_mcp_server(a, &name)?;
        if !ctx.json {
            ctx.out_line(&output::success(
                &ctx.styles,
                &format!("Removed '{name}' from {a}"),
            ));
        }
    }
    if ctx.json {
        ctx.print_json(&json!({"removed": name, "agents": agents}))?;
    }
    Ok(())
}

/// Single-agent keeps today's `AgentMcpGroup` JSON; multi-agent emits an array.
fn print_groups(ctx: &Ctx, results: Vec<Value>) -> Result<(), CliError> {
    if results.len() == 1 {
        ctx.print_json(&results[0])
    } else {
        ctx.print_json(&Value::Array(results))
    }
}

// ---- add ----

#[allow(clippy::too_many_arguments)]
fn add(
    ctx: &Ctx,
    targets: &[String],
    agents_flag: &[String],
    all_agents: bool,
    env: &[String],
    url: Option<String>,
    command: Option<String>,
    args: Vec<String>,
    trailing: Vec<String>,
) -> Result<(), CliError> {
    let (legacy_agent, name) = parse_targets(targets)?;
    check_agent_conflicts(&legacy_agent, agents_flag, all_agents)?;
    let (transport, command, args, url) = if let Some(url) = url {
        ("http", None, None, Some(url))
    } else if let Some(cmd) = command {
        // Legacy --command/--arg form.
        ("stdio", Some(cmd), Some(args), None)
    } else if !trailing.is_empty() {
        let mut it = trailing.into_iter();
        let cmd = it.next().unwrap();
        ("stdio", Some(cmd), Some(it.collect()), None)
    } else {
        return Err(
            CliError::new("add requires a command after -- or --url URL")
                .hint("e.g. qoo mcp add github --agent agy -- npx -y @mcp/github"),
        );
    };
    let env_map = if env.is_empty() {
        None
    } else {
        let mut map = HashMap::new();
        for pair in env {
            let (k, v) = pair
                .split_once('=')
                .ok_or_else(|| CliError::new(format!("--env '{pair}' must be KEY=VALUE")))?;
            if k.trim().is_empty() {
                return Err(CliError::new(format!("--env '{pair}' has an empty key")));
            }
            map.insert(k.trim().to_string(), v.to_string());
        }
        Some(map)
    };
    let agents: Vec<String> = if !agents_flag.is_empty() {
        validate_agents(agents_flag)?;
        agents_flag.to_vec()
    } else if let Some(a) = legacy_agent {
        vec![a]
    } else if all_agents {
        MCP_AGENTS.iter().map(|s| s.to_string()).collect()
    } else if ctx.interactive {
        let items: Vec<String> = MCP_AGENTS.iter().map(|s| s.to_string()).collect();
        let defaults = vec![false; items.len()];
        let idx =
            prompt::multi_select(ctx, "Select agents to add the server to", &items, &defaults)?;
        if idx.is_empty() {
            return Err(CliError::cancelled());
        }
        idx.iter().map(|&i| items[i].clone()).collect()
    } else {
        return Err(CliError::new(format!("no agent given for '{name}'"))
            .hint("pass --agent <agent> (repeatable) or --all-agents"));
    };
    let req = UpsertMcpServerReq {
        name: name.clone(),
        transport: transport.into(),
        command,
        args,
        url,
        env: env_map,
    };
    let mut results: Vec<Value> = Vec::new();
    for a in &agents {
        let g = mcp_skills::upsert_mcp_server(a, &req)?;
        if ctx.json {
            results.push(serde_json::to_value(&g).map_err(|e| CliError::new(e.to_string()))?);
        }
    }
    if ctx.json {
        print_groups(ctx, results)?;
    } else {
        ctx.out_line(&output::success(
            &ctx.styles,
            &format!("Added {transport} server '{name}' to {}", agents.join(", ")),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::mcp_skills::McpServerView;

    fn test_ctx() -> Ctx {
        let mut ctx = Ctx::new(&super::super::GlobalOpts {
            json: false,
            color: super::super::ColorChoice::Never,
            no_input: true,
        });
        ctx.quiet = true;
        ctx
    }

    fn group(agent: &str, names: &[&str]) -> AgentMcpGroup {
        AgentMcpGroup {
            agent: agent.into(),
            config_path: format!("/tmp/{agent}.json"),
            exists: true,
            parse_error: None,
            servers: names
                .iter()
                .map(|n| McpServerView {
                    name: (*n).into(),
                    transport: "stdio".into(),
                    command: Some("echo".into()),
                    args: vec![],
                    url: None,
                    enabled: true,
                    env_keys: vec![],
                })
                .collect(),
        }
    }

    #[test]
    fn parse_targets_single_legacy_and_suggestion() {
        assert_eq!(
            parse_targets(&["github".into()]).unwrap(),
            (None, "github".into())
        );
        assert_eq!(
            parse_targets(&["agy".into(), "github".into()]).unwrap(),
            (Some("agy".into()), "github".into())
        );
        let err = parse_targets(&["oh-my-p".into(), "github".into()]).unwrap_err();
        assert!(err
            .hints
            .iter()
            .any(|h| h.contains("did you mean 'oh-my-pi'?")));
    }

    #[test]
    fn resolve_targets_infers_one_errors_many_and_suggests_none() {
        let ctx = test_ctx();
        let groups = vec![
            group("oh-my-pi", &["qoo", "only-omp"]),
            group("agy", &["qoo"]),
            group("qwen-code", &[]),
        ];
        // Unique server inferred automatically.
        assert_eq!(
            resolve_mcp_targets(&ctx, "only-omp", None, &[], false, &groups).unwrap(),
            vec!["oh-my-pi"]
        );
        // Present in multiple agents: non-interactive errors without --all-agents.
        let err = resolve_mcp_targets(&ctx, "qoo", None, &[], false, &groups).unwrap_err();
        assert!(err.message.contains("2 agents"));
        // With --all-agents: returns both containing agents.
        assert_eq!(
            resolve_mcp_targets(&ctx, "qoo", None, &[], true, &groups).unwrap(),
            vec!["oh-my-pi", "agy"]
        );
        // Legacy <agent> <name> selects that agent directly.
        assert_eq!(
            resolve_mcp_targets(&ctx, "qoo", Some("agy".into()), &[], false, &groups).unwrap(),
            vec!["agy"]
        );
        // Unknown server gets a "did you mean" hint.
        let err = resolve_mcp_targets(&ctx, "only-om", None, &[], false, &groups).unwrap_err();
        assert!(err
            .hints
            .iter()
            .any(|h| h.contains("did you mean 'only-omp'?")));
        // Conflicting selectors are rejected.
        assert!(resolve_mcp_targets(
            &ctx,
            "qoo",
            Some("agy".into()),
            &["oh-my-pi".into()],
            false,
            &groups
        )
        .is_err());
        assert!(
            resolve_mcp_targets(&ctx, "qoo", None, &["oh-my-pi".into()], true, &groups).is_err()
        );
    }
}
