// Pure helpers for exporting and importing team files (`.baton-team.json`).
// No Tauri or React imports, so they can be unit-tested.

import { DEFAULT_PROFILE, type AgentInfo, type Profile, type Team, type TeamMember } from "../types";

/** Default name of a new team file in the save dialog. */
export const TEAM_FILE_NAME = "baton-teams.baton-team.json";
export const TEAM_FILE_FILTERS = [{ name: "baton-team.json", extensions: ["json"] }];

/** What to do when an imported team has the same name as one of the user's teams. */
export type ImportChoice = "overwrite" | "copy";

export interface ImportItem {
  /** The team as read from the file, with the account and fallback fixes already applied. */
  team: Team;
  /** The user's own team with the same name, if any. */
  conflict?: Team;
  /** Warnings to show before importing. */
  issues: string[];
}

/** Built-in teams can be exported too, but only the user's own are picked by default. */
export const defaultExportIds = (teams: Team[]) => teams.filter((t) => !t.builtin).map((t) => t.id);

/** A member's account is missing here when it names one that this agent doesn't have. */
const profileMissing = (m: TeamMember, profiles: Profile[]) =>
  m.profileId !== DEFAULT_PROFILE && !profiles.some((p) => p.id === m.profileId && p.agentId === m.agentId);

/** Warnings for a team read from a file, against this computer's agents and accounts. */
export function importIssues(team: Team, agents: AgentInfo[], profiles: Profile[]): string[] {
  const issues: string[] = [];
  const add = (message: string) => {
    if (!issues.includes(message)) issues.push(message);
  };
  const ids = new Set(team.members.map((m) => m.id));
  for (const m of team.members) {
    const agent = agents.find((a) => a.id === m.agentId);
    if (!agent?.installed) add(`${agent?.name ?? m.agentId} 에이전트가 설치돼 있지 않아요`);
    if (profileMissing(m, profiles)) add(`계정 '${m.profileId}'이 없어서 기본 계정으로 바꿔요`);
    if (m.fallback && !ids.has(m.fallback)) add(`대체 멤버 '${m.fallback}'가 팀에 없어서 자동으로 바꿔요`);
  }
  return issues;
}

/** Apply the fixes `importIssues` describes: missing accounts become the default, dangling fallbacks are cleared. */
export function fixImport(team: Team, profiles: Profile[]): Team {
  const ids = new Set(team.members.map((m) => m.id));
  return {
    ...team,
    members: team.members.map((m) => ({
      ...m,
      profileId: profileMissing(m, profiles) ? DEFAULT_PROFILE : m.profileId,
      fallback: m.fallback && ids.has(m.fallback) ? m.fallback : null,
    })),
  };
}

/** Preview rows for the teams in a file. A same-named user team defaults to a copy, so nothing is lost. */
export function importItems(teams: Team[], existing: Team[], agents: AgentInfo[], profiles: Profile[]): ImportItem[] {
  return teams.map((team) => {
    const conflict = existing.find((t) => !t.builtin && t.name.trim() === team.name.trim());
    return { team: fixImport(team, profiles), conflict, issues: importIssues(team, agents, profiles) };
  });
}

/** The teams to save: an overwrite keeps the existing team's id; everything else gets a new id. */
export function planImport(
  items: ImportItem[],
  choices: ImportChoice[],
  newId: (index: number) => string = (i) => `team-${Date.now()}-${i}`,
): Team[] {
  return items.map((item, i) => {
    if (item.conflict && choices[i] === "overwrite") {
      return { ...item.team, id: item.conflict.id, builtin: false };
    }
    const name = item.conflict ? `${item.team.name} (가져옴)` : item.team.name;
    return { ...item.team, id: newId(i), name, builtin: false };
  });
}
