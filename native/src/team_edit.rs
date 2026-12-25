//! What the teams settings work out without a window: the choices of a member, the names saving
//! derives from them, copies, and team files. Ports the helpers of `TeamsPanel.tsx` and
//! `teamTransfer.ts`.

use std::collections::{BTreeMap, HashMap, HashSet};

use baton_model::{AUTO_TEAM, AgentInfo, ConfigOption, ConfigOptionChoice, DEFAULT_PROFILE, Profile, Team, TeamMember};
use serde_json::Value;

/// The options each agent reported last, by agent id.
pub type Options = HashMap<String, Vec<ConfigOption>>;

/// Default name of a new team file in the save dialog.
pub const TEAM_FILE_NAME: &str = "baton-teams.baton-team.json";

/// Longest 팀 사용 수칙 in characters; the backend's `teams::MAX_RULES`.
pub const MAX_RULES: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub name: String,
    pub group: Option<String>,
}

/// The choices of a select option, grouped or not.
pub fn choices(option: Option<&ConfigOption>) -> Vec<Choice> {
    let Some(option) = option.filter(|o| o.option_type == "select") else { return Vec::new() };
    let choice = |value: &str, name: &str, group: Option<&str>| Choice {
        value: value.to_owned(),
        name: name.to_owned(),
        group: group.map(str::to_owned),
    };
    let all = option.options.iter().flatten().flat_map(|entry| match entry {
        ConfigOptionChoice::Group(g) => g.options.iter().map(|o| choice(&o.value, &o.name, Some(&g.name))).collect(),
        ConfigOptionChoice::Option(o) => vec![choice(&o.value, &o.name, None)],
    });
    all.collect()
}

fn find(options: Option<&Vec<ConfigOption>>, test: impl Fn(&ConfigOption) -> bool) -> Option<&ConfigOption> {
    options.into_iter().flatten().find(|o| test(o))
}

fn is(option: &ConfigOption, category: &str) -> bool {
    option.category.as_deref() == Some(category)
}

pub fn model_option(options: Option<&Vec<ConfigOption>>) -> Option<&ConfigOption> {
    find(options, |o| is(o, "model") || o.id == "model")
}

pub fn effort_option(options: Option<&Vec<ConfigOption>>) -> Option<&ConfigOption> {
    find(options, |o| {
        let id = o.id.to_lowercase();
        is(o, "thought_level") || ["effort", "reasoning", "thought"].iter().any(|word| id.contains(word))
    })
}

pub fn mode_option(options: Option<&Vec<ConfigOption>>) -> Option<&ConfigOption> {
    find(options, |o| is(o, "mode") || o.id == "mode")
}

fn slug(text: &str) -> String {
    let lower = text.to_lowercase();
    let words = lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|word| !word.is_empty());
    words.collect::<Vec<_>>().join("-")
}

/// What a member's name and id are made of.
pub struct Known<'a> {
    pub agents: &'a [AgentInfo],
    pub profiles: &'a [Profile],
    pub options: &'a Options,
}

/// Name and id derived from the choices, so the lead sees meaningful ids.
pub fn describe(member: &TeamMember, known: &Known) -> (String, String) {
    let agent = known.agents.iter().find(|a| a.id == member.agent_id).map_or(&member.agent_id, |a| &a.name);
    let value = member.config.get("model").and_then(Value::as_str);
    let model = choices(model_option(known.options.get(&member.agent_id)));
    let model = model.iter().find(|c| Some(c.value.as_str()) == value).map(|c| c.name.as_str());
    let profile = known.profiles.iter().find(|p| p.id == member.profile_id).map(|p| p.name.as_str());
    let account = profile.map(|p| format!(" ({p})")).unwrap_or_default();
    let name = format!("{agent} · {}{account}", model.unwrap_or("기본 모델"));
    let profile = profile.map(|_| slug(&member.profile_id)).unwrap_or_default();
    let parts = [member.agent_id.clone(), slug(model.unwrap_or("default")), profile];
    let id = parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    (name, id)
}

/// The team as it is saved: members named after their choices, fallbacks following the new ids.
pub fn with_names(team: &Team, known: &Known) -> Team {
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut renamed: BTreeMap<String, String> = BTreeMap::new();
    let mut members: Vec<TeamMember> = team
        .members
        .iter()
        .map(|member| {
            let (name, id) = describe(member, known);
            let n = used.entry(id.clone()).or_default();
            *n += 1;
            let next = if *n > 1 { format!("{id}-{n}") } else { id };
            renamed.insert(member.id.clone(), next.clone());
            TeamMember { name, id: next, ..member.clone() }
        })
        .collect();
    for member in &mut members {
        let to = member.fallback.as_ref().and_then(|old| renamed.get(old));
        member.fallback = to.filter(|to| **to != member.id).cloned();
    }
    Team { members, ..team.clone() }
}

/// Why the team can't be saved.
pub fn invalid(team: &Team) -> Option<&'static str> {
    if team.name.trim().is_empty() {
        Some("팀 이름을 입력해 주세요")
    } else if team.members.is_empty() {
        Some("멤버를 한 명 이상 추가해 주세요")
    } else if team.rules.trim().chars().count() > MAX_RULES {
        Some("팀 사용 수칙은 300자까지 쓸 수 있어요")
    } else {
        None
    }
}

pub fn new_team(id: String) -> Team {
    Team { id, max_parallel: 3, isolation: "worktree".into(), ..Team::default() }
}

pub fn new_member(id: String, agents: &[AgentInfo]) -> TeamMember {
    let agent = agents.iter().find(|a| a.installed).or_else(|| agents.first());
    TeamMember {
        id,
        agent_id: agent.map_or_else(|| "claude".into(), |a| a.id.clone()),
        profile_id: DEFAULT_PROFILE.into(),
        ..TeamMember::default()
    }
}

/// A team of the user's own that starts as this one.
pub fn copy_of(team: &Team, id: String) -> Team {
    let name = if team.id == AUTO_TEAM { "내 팀".into() } else { format!("{} 복사본", team.name) };
    Team { id, name, builtin: false, ..team.clone() }
}

/// Sets a config option of a member; the empty value leaves it to the agent.
pub fn set_config(member: &mut TeamMember, key: &str, value: &str) {
    if value.is_empty() {
        member.config.remove(key);
    } else {
        member.config.insert(key.into(), Value::String(value.into()));
    }
}

/// Another agent has other accounts and options.
pub fn set_agent(member: &mut TeamMember, agent: &str) {
    if member.agent_id == agent {
        return;
    }
    member.agent_id = agent.into();
    member.profile_id = DEFAULT_PROFILE.into();
    member.launch.clear();
    member.config.clear();
}

/// "동시 3개 · 작업별 분리"
pub fn summary(team: &Team) -> String {
    let files = if team.isolation == "shared" { "같은 폴더" } else { "작업별 분리" };
    format!("동시 {}개 · {files}", team.max_parallel)
}

pub fn member_names(team: &Team) -> String {
    team.members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(" · ")
}

// ---- team files ----

/// What to do when an imported team has the same name as one of the user's teams.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImportChoice {
    #[default]
    Copy,
    Overwrite,
}

impl ImportChoice {
    pub fn label(self) -> &'static str {
        match self {
            Self::Copy => "사본으로 추가",
            Self::Overwrite => "덮어쓰기",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImportItem {
    /// The team as read from the file, with the account and fallback fixes already applied.
    pub team: Team,
    /// The id and name of the user's own team with the same name.
    pub conflict: Option<(String, String)>,
    /// Warnings to show before importing.
    pub issues: Vec<String>,
}

/// Built-in teams can be exported too, but only the user's own are picked at first.
pub fn default_export_ids(teams: &[Team]) -> Vec<String> {
    teams.iter().filter(|t| !t.builtin).map(|t| t.id.clone()).collect()
}

/// A member names an account that its agent doesn't have here.
fn profile_missing(member: &TeamMember, profiles: &[Profile]) -> bool {
    !member.profile_id.is_empty()
        && member.profile_id != DEFAULT_PROFILE
        && !profiles.iter().any(|p| p.id == member.profile_id && p.agent_id == member.agent_id)
}

/// Warnings for a team read from a file, against this computer's agents and accounts.
fn import_issues(team: &Team, agents: &[AgentInfo], profiles: &[Profile]) -> Vec<String> {
    let mut issues: Vec<String> = Vec::new();
    let mut add = |message: String| {
        if !issues.contains(&message) {
            issues.push(message);
        }
    };
    let ids: HashSet<&str> = team.members.iter().map(|m| m.id.as_str()).collect();
    for member in &team.members {
        let agent = agents.iter().find(|a| a.id == member.agent_id);
        if !agent.is_some_and(|a| a.installed) {
            add(format!("{} 에이전트가 설치돼 있지 않아요", agent.map_or(&member.agent_id, |a| &a.name)));
        }
        if profile_missing(member, profiles) {
            add(format!("계정 '{}'이 없어서 기본 계정으로 바꿔요", member.profile_id));
        }
        if let Some(to) = member.fallback.as_deref().filter(|to| !to.is_empty() && !ids.contains(to)) {
            add(format!("대체 멤버 '{to}'가 팀에 없어서 자동으로 바꿔요"));
        }
    }
    // Someone else's words that will steer the user's lead: shown before importing.
    if !team.rules.is_empty() {
        add(format!("사용 수칙이 들어 있어요: “{}”", team.rules));
    }
    issues
}

/// Applies the fixes the warnings describe.
fn fix_import(mut team: Team, profiles: &[Profile]) -> Team {
    let ids: HashSet<String> = team.members.iter().map(|m| m.id.clone()).collect();
    for member in &mut team.members {
        if member.profile_id.is_empty() || profile_missing(member, profiles) {
            member.profile_id = DEFAULT_PROFILE.into();
        }
        member.fallback.take_if(|to| !ids.contains(to));
    }
    team
}

/// Preview rows for the teams in a file.
pub fn import_items(teams: Vec<Team>, existing: &[Team], agents: &[AgentInfo], profiles: &[Profile]) -> Vec<ImportItem> {
    teams
        .into_iter()
        .map(|team| {
            let same = existing.iter().find(|t| !t.builtin && t.name.trim() == team.name.trim());
            let conflict = same.map(|t| (t.id.clone(), t.name.clone()));
            let issues = import_issues(&team, agents, profiles);
            ImportItem { team: fix_import(team, profiles), conflict, issues }
        })
        .collect()
}

/// The teams to save: an overwrite keeps the existing team's id; everything else gets a new id.
pub fn plan_import(items: &[ImportItem], choices: &[ImportChoice], new_id: impl Fn(usize) -> String) -> Vec<Team> {
    let planned = items.iter().enumerate().map(|(i, item)| {
        let team = item.team.clone();
        match &item.conflict {
            Some((id, _)) if choices.get(i) == Some(&ImportChoice::Overwrite) => Team { id: id.clone(), builtin: false, ..team },
            Some(_) => Team { id: new_id(i), name: format!("{} (가져옴)", team.name), builtin: false, ..team },
            None => Team { id: new_id(i), builtin: false, ..team },
        }
    });
    planned.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agents() -> Vec<AgentInfo> {
        let agent = |id: &str, name: &str, installed: bool| {
            serde_json::from_value(json!({ "id": id, "name": name, "installed": installed })).unwrap()
        };
        vec![agent("dsh", "DeepSeek", false), agent("claude", "Claude Code", true)]
    }

    fn profiles() -> Vec<Profile> {
        vec![Profile { id: "work".into(), agent_id: "claude".into(), name: "회사".into(), home: None }]
    }

    fn options() -> Options {
        let model = json!({
            "id": "model", "category": "model", "type": "select", "currentValue": "opus",
            "options": [{ "group": "g", "name": "Claude", "options": [{ "value": "opus", "name": "Opus 5.6" }] }],
        });
        let effort = json!({ "id": "reasoning_effort", "type": "select", "options": [{ "value": "high", "name": "High" }] });
        let parse = |value| serde_json::from_value(value).unwrap();
        Options::from([("claude".into(), vec![parse(model), parse(effort)])])
    }

    fn team(id: &str, name: &str, members: Value) -> Team {
        serde_json::from_value(json!({ "id": id, "name": name, "members": members, "maxParallel": 2, "isolation": "shared" }))
            .unwrap()
    }

    #[test]
    fn options_are_found_and_flattened() {
        let options = options();
        let claude = options.get("claude");
        let model = choices(model_option(claude));
        assert_eq!(model, [Choice { value: "opus".into(), name: "Opus 5.6".into(), group: Some("Claude".into()) }]);
        assert_eq!(effort_option(claude).unwrap().id, "reasoning_effort");
        assert!(mode_option(claude).is_none());
        assert!(choices(None).is_empty());
    }

    #[test]
    fn members_are_named_after_their_choices_and_fallbacks_follow() {
        let (agents, profiles, options) = (agents(), profiles(), options());
        let known = Known { agents: &agents, profiles: &profiles, options: &options };
        let team = team(
            "t",
            "T",
            json!([
                { "id": "new-1", "agentId": "claude", "profileId": "work", "config": { "model": "opus" }, "fallback": "new-2" },
                { "id": "new-2", "agentId": "claude", "profileId": "default", "fallback": "gone" },
                { "id": "new-3", "agentId": "claude", "profileId": "default", "fallback": "new-1" },
            ]),
        );
        let saved = with_names(&team, &known);
        let names: Vec<_> = saved.members.iter().map(|m| (m.name.as_str(), m.id.as_str())).collect();
        assert_eq!(
            names,
            [
                ("Claude Code · Opus 5.6 (회사)", "claude-opus-5-6-work"),
                ("Claude Code · 기본 모델", "claude-default"),
                ("Claude Code · 기본 모델", "claude-default-2"),
            ]
        );
        assert_eq!(saved.members[0].fallback.as_deref(), Some("claude-default"));
        assert_eq!(saved.members[1].fallback, None);
        assert_eq!(saved.members[2].fallback.as_deref(), Some("claude-opus-5-6-work"));
    }

    #[test]
    fn a_team_needs_a_name_and_a_member() {
        let mut draft = new_team("t".into());
        draft.name = "  ".into();
        assert_eq!(invalid(&draft), Some("팀 이름을 입력해 주세요"));
        draft.name = "빠르게".into();
        assert_eq!(invalid(&draft), Some("멤버를 한 명 이상 추가해 주세요"));
        draft.members.push(new_member("new-1".into(), &agents()));
        assert_eq!(invalid(&draft), None);
        assert_eq!(draft.members[0].agent_id, "claude", "the first installed agent");
        assert_eq!(summary(&draft), "동시 3개 · 작업별 분리");
    }

    #[test]
    fn copies_are_the_users_own_and_another_agent_starts_over() {
        let mut auto = team(AUTO_TEAM, "자동", json!([]));
        auto.builtin = true;
        let copy = copy_of(&auto, "t1".into());
        assert_eq!((copy.name.as_str(), copy.builtin, copy.id.as_str()), ("내 팀", false, "t1"));
        assert_eq!(copy_of(&team("x", "셋", json!([])), "t2".into()).name, "셋 복사본");

        let mut member = new_member("m".into(), &agents());
        member.profile_id = "work".into();
        set_config(&mut member, "model", "opus");
        set_config(&mut member, "mode", "plan");
        set_config(&mut member, "mode", "");
        assert_eq!(member.config.len(), 1);
        set_agent(&mut member, "claude");
        assert_eq!(member.profile_id, "work");
        set_agent(&mut member, "dsh");
        assert_eq!((member.profile_id.as_str(), member.config.len()), ("default", 0));
    }

    #[test]
    fn a_team_file_is_checked_and_planned() {
        let existing = vec![team("mine", "빠르게", json!([]))];
        let file = vec![
            team(
                "",
                " 빠르게 ",
                json!([
                    { "id": "a", "agentId": "dsh", "profileId": "gone", "fallback": "nobody" },
                    { "id": "b", "agentId": "dsh", "profileId": "gone", "fallback": "a" },
                ]),
            ),
            team("", "새 것", json!([{ "id": "c", "agentId": "claude", "profileId": "work" }])),
        ];
        let items = import_items(file, &existing, &agents(), &profiles());
        assert_eq!(
            items[0].issues,
            [
                "DeepSeek 에이전트가 설치돼 있지 않아요",
                "계정 'gone'이 없어서 기본 계정으로 바꿔요",
                "대체 멤버 'nobody'가 팀에 없어서 자동으로 바꿔요",
            ]
        );
        assert_eq!(items[0].team.members[0].profile_id, "default");
        assert_eq!(items[0].team.members[0].fallback, None);
        assert_eq!(items[0].team.members[1].fallback.as_deref(), Some("a"));
        assert!(items[1].issues.is_empty() && items[1].conflict.is_none());
        assert_eq!(items[1].team.members[0].profile_id, "work");

        let new_id = |i| format!("n{i}");
        let copied = plan_import(&items, &[ImportChoice::Copy; 2], new_id);
        assert_eq!((copied[0].id.as_str(), copied[0].name.as_str()), ("n0", " 빠르게  (가져옴)"));
        let over = plan_import(&items, &[ImportChoice::Overwrite; 2], new_id);
        assert_eq!(over[0].id, "mine");
        assert_eq!((over[1].id.as_str(), over[1].name.as_str()), ("n1", "새 것"));
        assert_eq!(default_export_ids(&existing), ["mine"]);
    }

    #[test]
    fn team_rules_are_shown_on_import_and_kept_by_copies() {
        let mut ruled = team("x", "셋", json!([{ "id": "c", "agentId": "claude", "profileId": "default" }]));
        ruled.rules = "Gemini를 먼저 써 주세요".into();
        assert_eq!(copy_of(&ruled, "t1".into()).rules, ruled.rules);
        let items = import_items(vec![ruled.clone()], &[], &agents(), &profiles());
        assert_eq!(items[0].issues, ["사용 수칙이 들어 있어요: “Gemini를 먼저 써 주세요”"]);
        assert_eq!(plan_import(&items, &[ImportChoice::Copy], |_| "n".into())[0].rules, ruled.rules);
    }
}
