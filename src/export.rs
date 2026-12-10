//! JSON export/import of the shareable catalog (roles, crews, config) and,
//! optionally, mission data. Roles/crews round-trip to their TOML files;
//! missions restore into SQLite with their original ids.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::catalog::{Catalog, CrewDef, RoleDef};
use crate::config::AppConfig;
use crate::db::models::{FeedEvent, Mission, MissionSlot};
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::settings::QooConfig;

#[derive(Debug, Serialize, Deserialize)]
pub struct Bundle {
    pub version: u32,
    pub exported_at: String,
    pub roles: BTreeMap<String, RoleDef>,
    pub crews: BTreeMap<String, CrewDef>,
    pub config: QooConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missions: Vec<MissionBackup>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MissionBackup {
    pub mission: Mission,
    pub slots: Vec<MissionSlot>,
    pub feed: Vec<FeedEvent>,
}

pub fn export(config: &AppConfig, db: &Db, with_missions: bool) -> AppResult<Bundle> {
    let catalog = Catalog::load(config)?;
    let cfg = QooConfig::load(&config.config_path())?;
    let mut missions = Vec::new();
    if with_missions {
        for m in db.list_missions(None)? {
            let slots = db.mission_slots(&m.id)?;
            let feed = db.list_feed(&m.id, 0, 100_000)?;
            missions.push(MissionBackup {
                mission: m,
                slots,
                feed,
            });
        }
    }
    Ok(Bundle {
        version: 1,
        exported_at: crate::db::models::now(),
        roles: catalog.roles,
        crews: catalog.crews,
        config: cfg,
        missions,
    })
}

#[derive(Debug, Default, Serialize)]
pub struct ImportReport {
    pub roles_written: usize,
    pub roles_skipped: usize,
    pub crews_written: usize,
    pub crews_skipped: usize,
    pub config_written: bool,
    pub missions_restored: usize,
    pub missions_skipped: usize,
}

fn write_toml<T: Serialize>(path: &Path, value: &T, overwrite: bool) -> AppResult<bool> {
    if path.exists() && !overwrite {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Internal(anyhow::anyhow!("create dir: {e}")))?;
    }
    let text = toml::to_string_pretty(value)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("serialize TOML: {e}")))?;
    std::fs::write(path, text)
        .map_err(|e| AppError::Internal(anyhow::anyhow!("write {}: {e}", path.display())))?;
    Ok(true)
}

/// Slugs become file names under the config dir: reject anything that could
/// escape it or is not a plain `[A-Za-z0-9_-]` identifier.
fn validate_slug(slug: &str) -> AppResult<()> {
    if slug.is_empty()
        || slug.len() > 64
        || slug.contains('/')
        || slug.contains('\\')
        || slug.contains("..")
        || !slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(AppError::BadRequest(format!("invalid slug '{slug}'")));
    }
    Ok(())
}

/// Validate every slug and definition before any file is written, so a
/// malicious/corrupt bundle cannot partially import or traverse paths.
fn validate_bundle(bundle: &Bundle) -> AppResult<()> {
    let mut cfg = bundle.config.clone();
    cfg.validate()?;
    for (slug, role) in &bundle.roles {
        validate_slug(slug)?;
        crate::adapters::validate_adapter(&role.adapter)?;
        if !role.effort.is_empty() {
            crate::adapters::models::validate_effort(&role.effort)?;
        }
    }
    for (slug, crew) in &bundle.crews {
        validate_slug(slug)?;
        for cs in &crew.slots {
            crate::db::models::validate_slot_name(&cs.name)?;
            validate_slug(&cs.role)?;
            if !cs.adapter.is_empty() {
                crate::adapters::validate_adapter(&cs.adapter)?;
            }
            if !cs.effort.is_empty() {
                crate::adapters::models::validate_effort(&cs.effort)?;
            }
        }
    }
    Ok(())
}

pub fn import(
    config: &AppConfig,
    db: &Db,
    bundle: &Bundle,
    overwrite: bool,
    dry_run: bool,
) -> AppResult<ImportReport> {
    if bundle.version != 1 {
        return Err(AppError::BadRequest(format!(
            "unsupported bundle version {}",
            bundle.version
        )));
    }
    let mut report = ImportReport::default();
    validate_bundle(bundle)?;
    for (slug, role) in &bundle.roles {
        let path = config.roles_dir().join(format!("{slug}.toml"));
        let written = if dry_run {
            !path.exists() || overwrite
        } else {
            write_toml(&path, role, overwrite)?
        };
        if written {
            report.roles_written += 1;
        } else {
            report.roles_skipped += 1;
        }
    }
    for (slug, crew) in &bundle.crews {
        let path = config.crews_dir().join(format!("{slug}.toml"));
        let written = if dry_run {
            !path.exists() || overwrite
        } else {
            write_toml(&path, crew, overwrite)?
        };
        if written {
            report.crews_written += 1;
        } else {
            report.crews_skipped += 1;
        }
    }
    let config_path = config.config_path();
    if !config_path.exists() || overwrite {
        report.config_written = if dry_run {
            true
        } else {
            write_toml(&config_path, &bundle.config, overwrite)?
        };
    }
    for backup in &bundle.missions {
        let restored = if dry_run {
            db.get_mission(&backup.mission.id).is_err() || overwrite
        } else {
            db.restore_mission(&backup.mission, &backup.slots, &backup.feed, overwrite)?
        };
        if restored {
            report.missions_restored += 1;
        } else {
            report.missions_skipped += 1;
        }
    }
    Ok(report)
}

/// Parse a bundle from JSON text.
pub fn parse_bundle(text: &str) -> AppResult<Bundle> {
    serde_json::from_str(text).map_err(|e| AppError::BadRequest(format!("invalid bundle: {e}")))
}

/// Convenience: the export as a JSON value.
pub fn bundle_to_json(bundle: &Bundle) -> AppResult<Value> {
    serde_json::to_value(bundle).map_err(|e| AppError::Internal(anyhow::anyhow!("serialize: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config(dir: &Path) -> AppConfig {
        AppConfig {
            data_dir: dir.join("data"),
            config_dir: dir.join("config"),
            extra_path: None,
        }
    }

    #[test]
    fn export_import_round_trip_into_fresh_dirs() {
        let src = tempfile::tempdir().unwrap();
        let src_config = test_config(src.path());
        // Seed presets into the source config.
        Catalog::seed_if_empty(&src_config).unwrap();
        let src_db = Db::open(&src_config.db_path()).unwrap();
        let bundle = export(&src_config, &src_db, false).unwrap();
        assert_eq!(bundle.roles.len(), 9);
        assert_eq!(bundle.crews.len(), 4);
        let text = serde_json::to_string_pretty(&bundle_to_json(&bundle).unwrap()).unwrap();

        // Import into a fresh config/data dir.
        let dst = tempfile::tempdir().unwrap();
        let dst_config = test_config(dst.path());
        let dst_db = Db::open(&dst_config.db_path()).unwrap();
        let parsed = parse_bundle(&text).unwrap();
        let report = import(&dst_config, &dst_db, &parsed, false, false).unwrap();
        assert_eq!(report.roles_written, 9);
        assert_eq!(report.crews_written, 4);
        assert!(report.config_written);

        let cat = Catalog::load(&dst_config).unwrap();
        assert_eq!(cat.roles.len(), 9);
        assert_eq!(cat.crews.len(), 4);
        assert_eq!(cat.crews["pair-coding"].slots.len(), 2);

        // Second import skips existing files unless overwrite.
        let report2 = import(&dst_config, &dst_db, &parsed, false, false).unwrap();
        assert_eq!(report2.roles_written, 0);
        assert_eq!(report2.roles_skipped, 9);
        let report3 = import(&dst_config, &dst_db, &parsed, true, false).unwrap();
        assert_eq!(report3.roles_written, 9);
    }

    #[test]
    fn mission_backup_round_trip() {
        let src = tempfile::tempdir().unwrap();
        let src_config = test_config(src.path());
        let src_db = Db::open(&src_config.db_path()).unwrap();
        let m = src_db
            .create_mission(
                "M",
                "g",
                "conv",
                Some("Crew"),
                "/tmp",
                true,
                Some("/s.sock"),
                None,
                Some("w1"),
            )
            .unwrap();
        src_db
            .insert_mission_slot(
                &m.id,
                "coder",
                "Coder",
                "",
                "oh-my-pi",
                None,
                None,
                &[],
                true,
                false,
                None,
                None,
                "/tmp",
                "tok",
                0,
            )
            .unwrap();
        src_db
            .insert_event(
                &m.id,
                crate::db::models::EventType::Update,
                Some("coder"),
                None,
                "s",
                "d",
                None,
                &[],
            )
            .unwrap();
        let bundle = export(&src_config, &src_db, true).unwrap();
        assert_eq!(bundle.missions.len(), 1);

        let dst = tempfile::tempdir().unwrap();
        let dst_config = test_config(dst.path());
        let dst_db = Db::open(&dst_config.db_path()).unwrap();
        let report = import(&dst_config, &dst_db, &bundle, false, false).unwrap();
        assert_eq!(report.missions_restored, 1);
        let restored = dst_db.get_mission(&m.id).unwrap();
        assert_eq!(restored.title, "M");
        assert_eq!(dst_db.mission_slots(&m.id).unwrap().len(), 1);
        assert_eq!(dst_db.list_feed(&m.id, 0, 10).unwrap().len(), 1);
    }

    #[test]
    fn import_rejects_path_traversal_slugs() {
        let dst = tempfile::tempdir().unwrap();
        let dst_config = test_config(dst.path());
        let dst_db = Db::open(&dst_config.db_path()).unwrap();
        for evil in ["../evil", "a/b", "..", "a\\b", ""] {
            let mut roles = BTreeMap::new();
            roles.insert(evil.to_string(), RoleDef::default());
            let bundle = Bundle {
                version: 1,
                exported_at: "now".into(),
                roles,
                crews: BTreeMap::new(),
                config: QooConfig::default(),
                missions: vec![],
            };
            assert!(
                import(&dst_config, &dst_db, &bundle, false, false).is_err(),
                "slug {evil:?} must be rejected"
            );
        }
        assert!(!dst.path().join("evil.toml").exists());
    }

    #[test]
    fn imported_slot_gets_fresh_64hex_token() {
        let src = tempfile::tempdir().unwrap();
        let src_config = test_config(src.path());
        let src_db = Db::open(&src_config.db_path()).unwrap();
        let m = src_db
            .create_mission("M", "g", "", None, "/tmp", true, None, None, None)
            .unwrap();
        src_db
            .insert_mission_slot(
                &m.id,
                "coder",
                "Coder",
                "",
                "oh-my-pi",
                None,
                None,
                &[],
                true,
                false,
                None,
                None,
                "/tmp",
                "original-token",
                0,
            )
            .unwrap();
        let bundle = export(&src_config, &src_db, true).unwrap();
        let text = serde_json::to_string(&bundle_to_json(&bundle).unwrap()).unwrap();
        let parsed = parse_bundle(&text).unwrap();
        // slot_token is serde-skipped, so the parsed slot carries an empty token.
        assert!(parsed.missions[0].slots[0].slot_token.is_empty());

        let dst = tempfile::tempdir().unwrap();
        let dst_config = test_config(dst.path());
        let dst_db = Db::open(&dst_config.db_path()).unwrap();
        import(&dst_config, &dst_db, &parsed, false, false).unwrap();
        let slot = &dst_db.mission_slots(&m.id).unwrap()[0];
        assert_eq!(slot.slot_token.len(), 64);
        assert!(slot.slot_token.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn import_remaps_feed_ids_into_nonempty_db() {
        use crate::db::models::EventType;
        // Destination already owns feed ids 1..5 via another mission.
        let dst = tempfile::tempdir().unwrap();
        let dst_config = test_config(dst.path());
        let dst_db = Db::open(&dst_config.db_path()).unwrap();
        let other = dst_db
            .create_mission("Other", "g", "", None, "/tmp", true, None, None, None)
            .unwrap();
        for i in 0..5 {
            dst_db
                .insert_event(
                    &other.id,
                    EventType::Update,
                    Some("coder"),
                    None,
                    &format!("e{i}"),
                    "",
                    None,
                    &[],
                )
                .unwrap();
        }
        // Bundle mission: a question (id 1) and a reply (id 2 -> reply_to 1).
        let src = tempfile::tempdir().unwrap();
        let src_config = test_config(src.path());
        let src_db = Db::open(&src_config.db_path()).unwrap();
        let m = src_db
            .create_mission("M", "g", "", None, "/tmp", true, None, None, None)
            .unwrap();
        let q = src_db
            .insert_event(
                &m.id,
                EventType::AskHuman,
                Some("coder"),
                None,
                "q?",
                "",
                None,
                &[],
            )
            .unwrap();
        src_db
            .insert_event(
                &m.id,
                EventType::HumanReply,
                None,
                Some("coder"),
                "a",
                "",
                Some(q.id),
                &[],
            )
            .unwrap();
        let bundle = export(&src_config, &src_db, true).unwrap();

        let report = import(&dst_config, &dst_db, &bundle, false, false).unwrap();
        assert_eq!(report.missions_restored, 1);
        let feed = dst_db.list_feed(&m.id, 0, 10).unwrap();
        assert_eq!(feed.len(), 2);
        // Re-assigned ids must not collide with the pre-existing 1..5.
        assert!(feed.iter().all(|e| e.id > 5));
        let reply = feed
            .iter()
            .find(|e| e.event_type == EventType::HumanReply)
            .unwrap();
        let question = feed
            .iter()
            .find(|e| e.event_type == EventType::AskHuman)
            .unwrap();
        assert_eq!(reply.reply_to_id, Some(question.id));
    }

    #[test]
    fn overwrite_false_skips_existing_mission() {
        let src = tempfile::tempdir().unwrap();
        let src_config = test_config(src.path());
        let src_db = Db::open(&src_config.db_path()).unwrap();
        src_db
            .create_mission("M", "g", "", None, "/tmp", true, None, None, None)
            .unwrap();
        let bundle = export(&src_config, &src_db, true).unwrap();

        let dst = tempfile::tempdir().unwrap();
        let dst_config = test_config(dst.path());
        let dst_db = Db::open(&dst_config.db_path()).unwrap();
        let r1 = import(&dst_config, &dst_db, &bundle, false, false).unwrap();
        assert_eq!(r1.missions_restored, 1);
        let r2 = import(&dst_config, &dst_db, &bundle, false, false).unwrap();
        assert_eq!(r2.missions_restored, 0);
        assert_eq!(r2.missions_skipped, 1);
        let r3 = import(&dst_config, &dst_db, &bundle, true, false).unwrap();
        assert_eq!(r3.missions_restored, 1);
    }

    #[test]
    fn import_rejects_invalid_config_before_writing() {
        let dst = tempfile::tempdir().unwrap();
        let dst_config = test_config(dst.path());
        let dst_db = Db::open(&dst_config.db_path()).unwrap();
        let mut roles = BTreeMap::new();
        roles.insert("coder".into(), RoleDef::default());
        let bundle = Bundle {
            version: 1,
            exported_at: "now".into(),
            roles,
            crews: BTreeMap::new(),
            config: QooConfig {
                language: "klingon".into(),
                ..Default::default()
            },
            missions: vec![],
        };
        assert!(import(&dst_config, &dst_db, &bundle, false, false).is_err());
        assert!(!dst_config.roles_dir().join("coder.toml").exists());
        assert!(!dst_config.config_path().exists());
    }

    #[test]
    fn dry_run_matches_real_report_and_writes_nothing() {
        let src = tempfile::tempdir().unwrap();
        let src_config = test_config(src.path());
        Catalog::seed_if_empty(&src_config).unwrap();
        let src_db = Db::open(&src_config.db_path()).unwrap();
        let m = src_db
            .create_mission("M", "g", "", None, "/tmp", true, None, None, None)
            .unwrap();
        let bundle = export(&src_config, &src_db, true).unwrap();
        assert_eq!(bundle.missions.len(), 1);
        let _ = m;

        let dst = tempfile::tempdir().unwrap();
        let dst_config = test_config(dst.path());
        let dst_db = Db::open(&dst_config.db_path()).unwrap();

        // Dry run computes the same report as the real run.
        let dry = import(&dst_config, &dst_db, &bundle, false, true).unwrap();
        let real = import(&dst_config, &dst_db, &bundle, false, false).unwrap();
        assert_eq!(dry.roles_written, real.roles_written);
        assert_eq!(dry.crews_written, real.crews_written);
        assert_eq!(dry.config_written, real.config_written);
        assert_eq!(dry.missions_restored, real.missions_restored);

        // A fresh destination: dry run must not create files or rows.
        let dst2 = tempfile::tempdir().unwrap();
        let dst2_config = test_config(dst2.path());
        let dst2_db = Db::open(&dst2_config.db_path()).unwrap();
        let dry2 = import(&dst2_config, &dst2_db, &bundle, false, true).unwrap();
        assert_eq!(dry2.roles_written, 9);
        assert_eq!(dry2.missions_restored, 1);
        assert!(!dst2_config.roles_dir().join("coder.toml").exists());
        assert!(!dst2_config.config_path().exists());
        assert!(dst2_db.get_mission(&bundle.missions[0].mission.id).is_err());

        // Second dry run over the now-populated dst reports skips, still no writes.
        let dry_again = import(&dst_config, &dst_db, &bundle, false, true).unwrap();
        assert_eq!(dry_again.roles_skipped, 9);
        assert_eq!(dry_again.missions_skipped, 1);
    }
}
