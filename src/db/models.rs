use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Slot names become filesystem path components (briefings, worktrees) and
/// MCP identities: keep them strict slugs.
pub fn validate_slot_name(name: &str) -> AppResult<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(AppError::BadRequest(format!(
            "invalid slot_name '{name}': 1-32 chars, starting alphanumeric, then [a-zA-Z0-9_-]"
        )))
    }
}

/// Lifecycle of one mission slot. `running` covers working/idle/blocked herdr
/// agent states; the live herdr status is layered on top for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotState {
    Stopped,
    Running,
    WaitingHuman,
    Exited,
}

impl SlotState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Running => "running",
            Self::WaitingHuman => "waiting_human",
            Self::Exited => "exited",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "waiting_human" => Self::WaitingHuman,
            "exited" => Self::Exited,
            _ => Self::Stopped,
        }
    }

    pub fn is_live(self) -> bool {
        matches!(self, Self::Running | Self::WaitingHuman)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionStatus {
    Active,
    Archived,
}

impl MissionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "archived" => Self::Archived,
            _ => Self::Active,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mission {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub conventions: String,
    pub crew_name: Option<String>,
    pub cwd: String,
    /// Socket path of the herdr server owning this mission's panes. Pane ids
    /// are only unique per server, so every pane lookup is socket-keyed.
    pub herdr_socket: Option<String>,
    pub herdr_session: Option<String>,
    pub herdr_workspace_id: Option<String>,
    pub feed_pane_id: Option<String>,
    pub auto_nudge: bool,
    pub status: MissionStatus,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionSlot {
    pub id: String,
    pub mission_id: String,
    pub slot_name: String,
    pub role_name: String,
    pub system_prompt: String,
    pub adapter: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub extra_args: Vec<String>,
    pub is_lead: bool,
    pub use_worktree: bool,
    pub worktree_path: Option<String>,
    pub worktree_branch: Option<String>,
    pub cwd: String,
    pub herdr_pane_id: Option<String>,
    pub agent_name: Option<String>,
    pub state: SlotState,
    /// Per-slot MCP bearer secret. Never serialized to clients.
    #[serde(skip)]
    pub slot_token: String,
    pub sort_order: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionSummary {
    #[serde(flatten)]
    pub mission: Mission,
    pub slots: Vec<MissionSlot>,
    pub unresolved_questions: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    UserMessage,
    Update,
    Handoff,
    AskHuman,
    HumanReply,
    System,
}

impl EventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserMessage => "user_message",
            Self::Update => "update",
            Self::Handoff => "handoff",
            Self::AskHuman => "ask_human",
            Self::HumanReply => "human_reply",
            Self::System => "system",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "user_message" => Self::UserMessage,
            "update" => Self::Update,
            "handoff" => Self::Handoff,
            "ask_human" => Self::AskHuman,
            "human_reply" => Self::HumanReply,
            _ => Self::System,
        }
    }
}

/// A selectable answer option attached to an `ask_human` question.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedOption {
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recommended: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group_title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedEvent {
    pub id: i64,
    pub mission_id: String,
    pub event_type: EventType,
    pub from_slot: Option<String>,
    pub to_slot: Option<String>,
    pub summary: String,
    pub details: String,
    #[serde(default)]
    pub options: Vec<FeedOption>,
    pub reply_to_id: Option<i64>,
    pub resolved: bool,
    pub created_at: String,
}

/// A nudge waiting for its target agent to leave the `blocked` state (D6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingNudge {
    pub id: i64,
    pub slot_id: String,
    pub text: String,
    pub created_at: String,
    pub attempts: i64,
}

/// Per-slot override when instantiating a mission.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SlotOverride {
    pub slot_name: String,
    pub adapter: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    pub use_worktree: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_name_validation() {
        assert!(validate_slot_name("coder").is_ok());
        assert!(validate_slot_name("a1-b_2").is_ok());
        assert!(validate_slot_name("").is_err());
        assert!(validate_slot_name("-lead").is_err());
        assert!(validate_slot_name("_x").is_err());
        assert!(validate_slot_name("has space").is_err());
        assert!(validate_slot_name("has.dot").is_err());
        assert!(validate_slot_name("ümlaut").is_err());
        assert!(validate_slot_name(&"x".repeat(33)).is_err());
        assert!(validate_slot_name(&"x".repeat(32)).is_ok());
    }

    #[test]
    fn slot_token_never_serializes() {
        let slot = MissionSlot {
            id: "s1".into(),
            mission_id: "m1".into(),
            slot_name: "coder".into(),
            role_name: "Coder".into(),
            system_prompt: String::new(),
            adapter: "oh-my-pi".into(),
            model: None,
            effort: None,
            extra_args: vec![],
            is_lead: true,
            use_worktree: false,
            worktree_path: None,
            worktree_branch: None,
            cwd: "/tmp".into(),
            herdr_pane_id: None,
            agent_name: None,
            state: SlotState::Stopped,
            slot_token: "secret".into(),
            sort_order: 0,
        };
        let json = serde_json::to_value(&slot).unwrap();
        assert!(json.get("slot_token").is_none());
        assert_eq!(json["state"], "stopped");
    }
}
