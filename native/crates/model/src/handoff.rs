//! A lead that hit its usage limit, and handing its conversation to another agent.
//! Port of `src/handoff.ts` and `src/concurrency.ts`.

use crate::{
    state::AppState,
    team::{MergeState, TaskInfo, TaskStatus},
    turns::group_turns,
    types::{ChatItem, Session, account_key, profile_of},
    usage::{AccountLimit, account_limit},
};

/// Header of the memo in the new lead's chat.
pub const HANDOFF_BRIEF_LABEL: &str = "이전 총괄에게서 인수인계";

const MAX_MSG_CHARS: usize = 1500;
const MAX_MEMO_CHARS: usize = 24_000;
const TRUNC_SUFFIX: &str = "… [truncated]";

const LIMIT_PHRASES: &[&str] = &[
    "usage limit",
    "rate limit",
    "usagelimitexceeded",
    "ratelimitexceeded",
    "resource_exhausted",
    "quota exceeded",
];

fn has_standalone_429(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut start = 0;
    while let Some(rel) = s[start..].find("429") {
        let i = start + rel;
        let before_digit = i > 0 && bytes[i - 1].is_ascii_digit();
        let after_digit = bytes.get(i + 3).is_some_and(u8::is_ascii_digit);
        if !before_digit && !after_digit {
            return true;
        }
        start = i + 3;
    }
    false
}

/// Whether an error message says the account hit a usage or rate limit.
pub fn is_limit_error(message: &str) -> bool {
    let s = message.to_lowercase();
    if s.contains("hit your") && s.contains("limit") {
        return true;
    }
    if LIMIT_PHRASES.iter().any(|p| s.contains(p)) {
        return true;
    }
    has_standalone_429(&s)
}

/// Whether the lead conversation should offer a handoff now (`leadLimit`).
pub fn lead_limit(state: &AppState, session: &Session, now: u64) -> Option<AccountLimit> {
    if session.lead.is_none() || session.draft {
        return None;
    }
    if session.limited.is_some_and(|l| l.dismissed) {
        return None;
    }
    let acc = account_limit(
        state
            .account_usage
            .get(&account_key(&session.agent_id, profile_of(&session.launch))),
        now,
    );
    if let Some(lim) = session.limited {
        return Some(AccountLimit {
            resets_at: lim.resets_at.or_else(|| acc.and_then(|a| a.resets_at)),
        });
    }
    if session.handed_to.as_deref().is_some_and(|s| !s.is_empty()) {
        return None;
    }
    acc
}

fn truncate(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let keep = max_chars.saturating_sub(TRUNC_SUFFIX.chars().count());
    let mut out: String = trimmed.chars().take(keep).collect();
    out.push_str(TRUNC_SUFFIX);
    out
}

fn task_status_str(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "queued",
        TaskStatus::Starting => "starting",
        TaskStatus::WaitingLock => "waiting_lock",
        TaskStatus::Running => "running",
        TaskStatus::Done => "done",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
    }
}

fn merge_state_str(state: MergeState) -> &'static str {
    match state {
        MergeState::Pending => "pending",
        MergeState::Merged => "merged",
        MergeState::Conflict => "conflict",
        MergeState::Discarded => "discarded",
        MergeState::None => "none",
    }
}

fn format_tasks(tasks: &[TaskInfo]) -> String {
    if tasks.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(tasks.len() + 2);
    lines.push("## Tasks".to_owned());
    lines.push(
        "These tasks now belong to you. Use get_result, wait, or merge_task with these task ids."
            .to_owned(),
    );
    for t in tasks {
        let mut parts = vec![format!(
            "- [{}] \"{}\" ({}) — status: {}",
            t.id,
            t.title,
            t.member_name,
            task_status_str(t.status)
        )];
        if let Some(ms) = t.merge_state {
            parts.push(format!("mergeState: {}", merge_state_str(ms)));
        }
        if !t.changes.is_empty() {
            parts.push(format!("changed files: {}", t.changes.join(", ")));
        }
        if let Some(err) = t.error.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("error: {}", truncate(err, 300)));
        }
        lines.push(parts.join("; "));
    }
    lines.join("\n")
}

/// First message to the lead that takes over (`handoffMemo`). `agent_name`: the previous lead's.
pub fn handoff_memo(old: &Session, agent_name: &str) -> String {
    let header = format!(
        "[Baton handoff — note from the app] The previous lead ({agent_name}) hit its usage limit. You are taking over this conversation with the same team. Below is a summary Baton kept; details the previous lead only had in its head are not included, so re-read files as needed."
    );
    let footer = "Start by calling list_agents and checking unfinished tasks, then continue the user's request. First reply to the user in Korean, briefly saying what you picked up.";
    let tasks_block = format_tasks(&old.tasks);

    let mut turn_blocks = Vec::new();
    for turn in group_turns(&old.items) {
        let mut lines = Vec::new();
        if let Some(item) = turn.user_item(&old.items) {
            let (label, text, attachments) = match item {
                ChatItem::User { text, attachments, .. } => ("User", text.as_str(), attachments.as_slice()),
                ChatItem::Brief { text, attachments, .. } => ("Handoff", text.as_str(), attachments.as_slice()),
                _ => ("", "", &[][..]),
            };
            if !label.is_empty() {
                let body = text.trim();
                let files = if !attachments.is_empty() {
                    let paths: Vec<_> = attachments.iter().map(|a| a.path.as_str()).collect();
                    format!(" [attachments: {}]", paths.join(", "))
                } else {
                    String::new()
                };
                if !body.is_empty() || !files.is_empty() {
                    lines.push(
                        format!("{label}: {}{files}", truncate(body, MAX_MSG_CHARS))
                            .trim_end()
                            .to_owned(),
                    );
                }
            }
        }
        if let Some(ChatItem::Assistant { text, .. }) = turn.answer_item(&old.items)
            && !text.trim().is_empty()
        {
            lines.push(format!("Lead: {}", truncate(text, MAX_MSG_CHARS)));
        }
        if !lines.is_empty() {
            turn_blocks.push(lines.join("\n"));
        }
    }

    let mut conversation_block = String::new();
    if !turn_blocks.is_empty() {
        let fixed_parts: Vec<&str> = [header.as_str(), tasks_block.as_str(), footer]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        let conv_heading = "## Conversation\n";
        let fixed_len: usize = fixed_parts.iter().map(|s| s.chars().count()).sum::<usize>()
            + 2 * fixed_parts.len().saturating_sub(1);
        let overhead = fixed_len + 2 + conv_heading.chars().count();
        let budget = MAX_MEMO_CHARS.saturating_sub(overhead);
        let omit_reserve = format!("({} earlier turns omitted)\n\n", turn_blocks.len())
            .chars()
            .count();

        let mut kept = Vec::new();
        let mut used = 0usize;
        for (i, block) in turn_blocks.iter().enumerate().rev() {
            let block_chars = block.chars().count();
            let sep = if kept.is_empty() { 0 } else { 2 };
            let reserve = if i > 0 { omit_reserve } else { 0 };
            if used + sep + block_chars + reserve <= budget {
                kept.push(block.as_str());
                used += sep + block_chars;
            } else {
                break;
            }
        }
        kept.reverse();
        let omitted = turn_blocks.len() - kept.len();
        let mut body_parts = Vec::with_capacity(kept.len() + usize::from(omitted > 0));
        if omitted > 0 {
            let noun = if omitted == 1 { "turn" } else { "turns" };
            body_parts.push(format!("({omitted} earlier {noun} omitted)"));
        }
        body_parts.extend(kept.into_iter().map(str::to_owned));
        conversation_block = format!("{conv_heading}{}", body_parts.join("\n\n"));
    }

    [header.as_str(), conversation_block.as_str(), tasks_block.as_str(), footer]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Normalize a folder path for comparison: no trailing separators; case-insensitive for Windows paths.
pub fn folder_key(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let b = path.as_bytes();
    let is_windows = (b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b[2], b'/' | b'\\'))
        || path.starts_with("\\\\");
    if is_windows {
        trimmed.replace('\\', "/").to_lowercase()
    } else {
        trimmed.to_owned()
    }
}

fn is_working(session: &Session) -> bool {
    session.busy || (session.lead.is_some() && session.tasks.iter().any(|t| t.status.is_active()))
}

/// Other top-level conversations working in the same folder (`otherWorkInFolder`).
pub fn other_work_in_folder<'a>(state: &'a AppState, current: &Session) -> Vec<&'a Session> {
    if current.cwd.is_empty() {
        return Vec::new();
    }
    let folder = folder_key(&current.cwd);
    state
        .sessions
        .iter()
        .filter(|s| {
            s.parent.is_none()
                && !s.draft
                && !s.archived
                && s.key != current.key
                && !s.cwd.is_empty()
                && folder_key(&s.cwd) == folder
                && is_working(s)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        team::{Lead, TaskParent},
        types::{AccountUsage, Attachment, QuotaEntry, QuotaStatus, SessionLimit},
    };
    use serde_json::Map;
    use std::collections::BTreeMap;

    fn make_session(key: &str) -> Session {
        Session {
            key: key.to_owned(),
            agent_id: "claude".to_owned(),
            session_id: "old".to_owned(),
            cwd: "/work/app".to_owned(),
            title: "로그인 버그 수정".to_owned(),
            attached: true,
            lead: Some(Lead { team_id: "auto".to_owned() }),
            ..Session::default()
        }
    }

    fn make_task(id: &str) -> TaskInfo {
        TaskInfo {
            id: id.to_owned(),
            lead_agent_id: "claude".to_owned(),
            lead_session_id: "old".to_owned(),
            title: format!("Task {id}"),
            member_id: "codex-mid".to_owned(),
            member_name: "Codex".to_owned(),
            agent_id: "codex".to_owned(),
            session_id: Some(format!("sub-{id}")),
            status: TaskStatus::Done,
            writes: true,
            started_at: Some(100),
            ended_at: Some(200),
            isolated: true,
            changes: vec!["M src/auth.ts".to_owned()],
            merge_state: Some(MergeState::Pending),
            ..TaskInfo::default()
        }
    }

    fn user_item(id: &str, text: &str) -> ChatItem {
        ChatItem::User {
            id: id.to_owned(),
            text: text.to_owned(),
            started_at: None,
            duration_ms: None,
            attachments: Vec::new(),
            tag: None,
            extra: Map::new(),
        }
    }

    fn assistant_item(id: &str, text: &str) -> ChatItem {
        ChatItem::Assistant {
            id: id.to_owned(),
            text: text.to_owned(),
            extra: Map::new(),
        }
    }

    #[test]
    fn detects_limit_errors_and_ignores_unrelated() {
        for msg in [
            "You've hit your 5-hour limit · resets 1:30am",
            "HIT YOUR weekly LIMIT",
            "Monthly usage limit reached",
            "Rate limit exceeded, try again later",
            "Error: UsageLimitExceeded",
            "RateLimitExceeded: slow down",
            "RESOURCE_EXHAUSTED: no tokens left",
            "Quota exceeded for model",
            "HTTP 429 Too Many Requests",
            "status=429",
            "429",
            "4291 then 429",
        ] {
            assert!(is_limit_error(msg), "expected hit: {msg}");
        }
        for msg in [
            "Network timeout",
            "Authentication required",
            "You've hit your keyboard",
            "Memory limit is fine",
            "Process exited on port 4290",
            "Line 1429 failed",
            "429429",
        ] {
            assert!(!is_limit_error(msg), "expected miss: {msg}");
        }
    }

    #[test]
    fn lead_limit_checks_lead_draft_dismiss_handoff_and_usage() {
        let now = 1_000_000;
        let mut entries = BTreeMap::new();
        entries.insert(
            "a".to_owned(),
            QuotaEntry {
                id: "a".to_owned(),
                label: "5h".to_owned(),
                status: QuotaStatus::Limited,
                utilization: None,
                resets_at: Some(now + 60_000),
                detail: None,
            },
        );
        let mut state = AppState::new();
        state.account_usage.insert(
            "claude/default".to_owned(),
            AccountUsage { entries, updated_at: now },
        );

        let base = make_session("claude:old");
        assert_eq!(
            lead_limit(&state, &Session { lead: None, ..base.clone() }, now),
            None
        );
        assert_eq!(
            lead_limit(&state, &Session { draft: true, ..base.clone() }, now),
            None
        );
        assert_eq!(
            lead_limit(&state, &base, now),
            Some(AccountLimit { resets_at: Some(now + 60_000) })
        );
        assert_eq!(
            lead_limit(
                &state,
                &Session {
                    limited: Some(SessionLimit { resets_at: None, dismissed: true }),
                    ..base.clone()
                },
                now,
            ),
            None
        );
        assert_eq!(
            lead_limit(
                &state,
                &Session { handed_to: Some("codex:new".to_owned()), ..base.clone() },
                now,
            ),
            None
        );
        assert_eq!(
            lead_limit(
                &AppState::new(),
                &Session {
                    limited: Some(SessionLimit { resets_at: None, dismissed: false }),
                    ..base
                },
                now,
            ),
            Some(AccountLimit { resets_at: None })
        );
    }

    #[test]
    fn handoff_memo_formats_conversation_tasks_and_truncates_safely() {
        let old = Session {
            items: vec![
                ChatItem::Brief {
                    id: "b0".to_owned(),
                    text: "Pick up".to_owned(),
                    label: HANDOFF_BRIEF_LABEL.to_owned(),
                    started_at: None,
                    duration_ms: None,
                    attachments: vec![Attachment {
                        path: "/w/a.png".to_owned(),
                        name: "a.png".to_owned(),
                        image: true,
                        video: None,
                    }],
                    extra: Map::new(),
                },
                user_item("u1", "Fix the login bug"),
                ChatItem::Thought {
                    id: "th1".to_owned(),
                    text: "secret internal thought".to_owned(),
                    extra: Map::new(),
                },
                assistant_item("a1-interim", "Let me check..."),
                assistant_item("a1-final", "I delegated the fix to Codex."),
                user_item("u2", "Also add unit tests"),
            ],
            tasks: vec![
                TaskInfo {
                    title: "Fix auth token".to_owned(),
                    status: TaskStatus::WaitingLock,
                    changes: vec!["M src/auth.ts".to_owned(), "A src/auth.test.ts".to_owned()],
                    ..make_task("r1-1")
                },
                TaskInfo {
                    title: "Check API".to_owned(),
                    member_name: "DeepSeek".to_owned(),
                    status: TaskStatus::Failed,
                    merge_state: None,
                    changes: Vec::new(),
                    error: Some("connection refused".to_owned()),
                    ..make_task("r1-2")
                },
            ],
            ..make_session("claude:old")
        };
        let memo = handoff_memo(&old, "Claude Code");
        assert!(memo.contains(
            "[Baton handoff — note from the app] The previous lead (Claude Code) hit its usage limit. You are taking over this conversation with the same team."
        ));
        assert!(memo.contains("Handoff: Pick up [attachments: /w/a.png]"));
        assert!(memo.contains("User: Fix the login bug"));
        assert!(memo.contains("Lead: I delegated the fix to Codex."));
        assert!(!memo.contains("secret internal thought"));
        assert!(!memo.contains("Let me check..."));
        assert!(memo.contains("User: Also add unit tests"));
        assert!(memo.contains("status: waiting_lock"));
        assert!(memo.contains("mergeState: pending"));
        assert!(memo.contains("M src/auth.ts, A src/auth.test.ts"));
        assert!(memo.contains("status: failed"));
        assert!(memo.contains("error: connection refused"));
        assert!(memo.contains("get_result, wait, or merge_task"));
        assert!(memo.contains(
            "Start by calling list_agents and checking unfinished tasks, then continue the user's request. First reply to the user in Korean, briefly saying what you picked up."
        ));

        // Multibyte Korean text truncates cleanly on char boundaries.
        let long = Session {
            items: vec![
                user_item("u1", &"가".repeat(3000)),
                assistant_item("a1", &"나".repeat(3000)),
            ],
            ..make_session("claude:old")
        };
        let long_memo = handoff_memo(&long, "Claude Code");
        assert!(!long_memo.contains(&"가".repeat(1600)));
        assert!(!long_memo.contains(&"나".repeat(1600)));
        assert!(long_memo.contains(TRUNC_SUFFIX));

        // 25 turns stay under 24,000 chars and report omitted earlier turns.
        let mut many_items = Vec::new();
        for i in 1..=25 {
            many_items.push(user_item(&format!("u{i}"), &format!("Turn {i} user: {}", "x".repeat(1200))));
            many_items.push(assistant_item(&format!("a{i}"), &format!("Turn {i} answer: {}", "y".repeat(1200))));
        }
        let capped = handoff_memo(&Session { items: many_items, ..make_session("claude:old") }, "Claude Code");
        assert!(capped.chars().count() <= MAX_MEMO_CHARS);
        assert!(capped.contains("earlier turns omitted)"));
        assert!(capped.contains("Turn 25 user:"));
        assert!(capped.contains("Turn 25 answer:"));
        assert!(!capped.contains("Turn 1 user:"));
    }

    #[test]
    fn other_work_in_folder_filters_and_normalizes_paths() {
        let cur = Session { lead: None, ..make_session("cur") };
        let other = |key: &str, f: &mut dyn FnMut(&mut Session)| {
            let mut s = Session { lead: None, ..make_session(key) };
            f(&mut s);
            s
        };
        let keys_of = |state: &AppState, current: &Session| -> Vec<String> {
            other_work_in_folder(state, current)
                .into_iter()
                .map(|s| s.key.clone())
                .collect()
        };

        let mut state = AppState::new();
        state.sessions = vec![
            Session { busy: true, ..cur.clone() },
            other("busy-chat", &mut |s| s.busy = true),
            other("busy-lead", &mut |s| {
                s.busy = true;
                s.lead = Some(Lead { team_id: "auto".to_owned() });
            }),
            other("active-lead", &mut |s| {
                s.lead = Some(Lead { team_id: "auto".to_owned() });
                s.tasks = vec![TaskInfo { status: TaskStatus::Running, ..make_task("t") }];
            }),
            other("pending-merge-lead", &mut |s| {
                s.lead = Some(Lead { team_id: "auto".to_owned() });
                s.tasks = vec![make_task("t")];
            }),
            other("idle-chat", &mut |_| {}),
            other("done-lead", &mut |s| {
                s.lead = Some(Lead { team_id: "auto".to_owned() });
                s.tasks = vec![TaskInfo { merge_state: None, ..make_task("t") }];
            }),
            other("other-dir", &mut |s| {
                s.busy = true;
                s.cwd = "/work/other".to_owned();
            }),
            other("task-chat", &mut |s| {
                s.busy = true;
                s.parent = Some(TaskParent { key: "p".to_owned(), task_id: "1".to_owned() });
            }),
            other("draft-chat", &mut |s| {
                s.busy = true;
                s.draft = true;
            }),
            other("archived-chat", &mut |s| {
                s.busy = true;
                s.archived = true;
            }),
            other("trailing-slash", &mut |s| {
                s.busy = true;
                s.cwd = "/work/app/".to_owned();
            }),
            other("unix-case", &mut |s| {
                s.busy = true;
                s.cwd = "/WORK/app".to_owned();
            }),
        ];
        assert_eq!(
            keys_of(&state, &cur),
            vec!["busy-chat", "busy-lead", "active-lead", "trailing-slash"]
        );

        let win = Session { cwd: "C:\\Work\\App".to_owned(), ..cur };
        state.sessions = vec![other("win-match", &mut |s| {
            s.busy = true;
            s.cwd = "c:/work/app\\".to_owned();
        })];
        assert_eq!(keys_of(&state, &win), vec!["win-match"]);
        assert_eq!(folder_key("\\\\Server\\Share\\"), "//server/share");
    }
}
