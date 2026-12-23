//! Conversations as the native front end shows them, built from `baton-core` events. No GPUI here.

pub mod event;
pub mod saved;
pub mod state;
pub mod turns;
pub mod types;
pub mod usage;

pub use event::{AgentUpdate, BackendEvent};
pub use state::{
    Action, AppState, Changes, ItemChange, SessionChange, has_late_questions, is_async_question,
    path_from_file_uri,
};
pub use turns::{Turn, group_turns, group_turns_from, regroup_from};
pub use types::{
    AccountUsage, AgentCommand, AgentInfo, AgentStatus, AgentStatusEntry, Attachment, AuthAccount,
    AuthMethod, AuthPrompt, AuthStatus, ChatItem, ConfigOption, ConfigOptionChoice, ConfigValue,
    ContentBlock, DEFAULT_PROFILE, DELIVERED_TAG, ElicitationCloseReason, ElicitationRequest,
    ElicitationSchema, HubError, InstallInfo, Launch, LaunchChoice, LaunchOption, NoticeLink,
    NoticeTone, PermissionOption, PermissionRequest, PermissionToolCall, PlanEntry, Profile,
    QueuedMessage, QuotaEntry, QuotaStatus, SelectOption, SelectOptionGroup, Session,
    SessionLimit, SessionMode, SessionModes, SessionUsage, ToolCallContent, ToolCallFields,
    ToolLocation, TurnStats, UsageCost, account_key, attachment_of, installed_agents, profile_of,
    session_key,
};
pub use usage::{AccountLimit, account_limit, quotas_from_update, quotas_from_usage_report};
