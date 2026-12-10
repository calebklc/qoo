use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::AppConfig;
use crate::error::{AppError, AppResult};

async fn git(config: &AppConfig, cwd: &Path, args: &[&str]) -> AppResult<std::process::Output> {
    tokio::time::timeout(
        Duration::from_secs(30),
        tokio::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("PATH", config.effective_path())
            .output(),
    )
    .await
    .map_err(|_| AppError::Internal(anyhow::anyhow!("git timed out")))?
    .map_err(|e| AppError::Internal(anyhow::anyhow!("git spawn: {e}")))
}

/// (is_git_repo, current_branch) for a project directory.
pub async fn detect_git(config: &AppConfig, cwd: &Path) -> (bool, Option<String>) {
    let Ok(out) = git(config, cwd, &["rev-parse", "--is-inside-work-tree"]).await else {
        return (false, None);
    };
    if !out.status.success() || String::from_utf8_lossy(&out.stdout).trim() != "true" {
        return (false, None);
    }
    let branch = git(config, cwd, &["branch", "--show-current"])
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());
    (true, branch)
}

/// Create an isolated worktree + branch for one mission slot.
pub async fn create(
    config: &AppConfig,
    project_cwd: &Path,
    mission_id: &str,
    slot_name: &str,
) -> AppResult<(String, String)> {
    let (is_repo, _) = detect_git(config, project_cwd).await;
    if !is_repo {
        return Err(AppError::BadRequest(format!(
            "project {} is not a git repository; cannot create a worktree",
            project_cwd.display()
        )));
    }
    let short = &mission_id[..mission_id.len().min(8)];
    let branch = format!("qoo/{short}/{slot_name}");
    let path = config.worktrees_dir().join(mission_id).join(slot_name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("create worktree dir: {e}")))?;
    }
    let path_s = path.display().to_string();
    let out = git(
        config,
        project_cwd,
        &["worktree", "add", "-b", &branch, &path_s],
    )
    .await?;
    if !out.status.success() {
        return Err(AppError::BadRequest(format!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok((path_s, branch))
}

/// Remove a worktree (branch is preserved for review/merge).
pub async fn remove(config: &AppConfig, project_cwd: &Path, worktree_path: &str) -> AppResult<()> {
    let out = git(config, project_cwd, &["worktree", "remove", worktree_path]).await?;
    if !out.status.success() {
        return Err(AppError::Conflict(format!(
            "git worktree remove {worktree_path} failed (uncommitted changes?): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

pub fn worktree_path_for(config: &AppConfig, mission_id: &str, slot_name: &str) -> PathBuf {
    config.worktrees_dir().join(mission_id).join(slot_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config(dir: &Path) -> AppConfig {
        AppConfig {
            data_dir: dir.to_path_buf(),
            config_dir: dir.join("config"),
            extra_path: None,
        }
    }

    async fn init_repo(dir: &Path) {
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap()
        };
        assert!(run(&["init", "-q", "-b", "main"]).status.success());
        std::fs::write(dir.join("f.txt"), "hi").unwrap();
        assert!(run(&["add", "."]).status.success());
        assert!(run(&["commit", "-qm", "init"]).status.success());
    }

    #[tokio::test]
    async fn worktree_create_and_remove() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo).await;
        let config = test_config(tmp.path());

        let (is_repo, branch) = detect_git(&config, &repo).await;
        assert!(is_repo);
        assert_eq!(branch.as_deref(), Some("main"));

        let mission_id = uuid::Uuid::new_v4().to_string();
        let (path, branch) = create(&config, &repo, &mission_id, "coder").await.unwrap();
        assert!(Path::new(&path).join("f.txt").exists());
        assert!(branch.starts_with("qoo/"));
        assert!(branch.ends_with("/coder"));
        // Branch exists and worktree is registered.
        let list = git(&config, &repo, &["worktree", "list"]).await.unwrap();
        assert!(String::from_utf8_lossy(&list.stdout).contains(&path));

        remove(&config, &repo, &path).await.unwrap();
        assert!(!Path::new(&path).exists());
        // Branch preserved.
        let branches = git(&config, &repo, &["branch", "--list", &branch])
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&branches.stdout).contains(&branch));

        // Non-git dir rejected.
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(create(&config, &plain, &mission_id, "x").await.is_err());
    }
}
