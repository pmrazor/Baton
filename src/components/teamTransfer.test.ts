import { describe, expect, it } from "vitest";
import type { AgentInfo, Profile, Team, TeamMember } from "../types";
import {
  defaultExportIds,
  fixImport,
  importIssues,
  importItems,
  planImport,
} from "./teamTransfer";

const member = (id: string, agentId: string, extra: Partial<TeamMember> = {}): TeamMember => ({
  id,
  name: id.toUpperCase(),
  agentId,
  profileId: "default",
  launch: {},
  config: {},
  role: "r",
  ...extra,
});

const team = (id: string, members: TeamMember[], extra: Partial<Team> = {}): Team => ({
  id,
  name: id,
  members,
  maxParallel: 3,
  isolation: "worktree",
  ...extra,
});

const agent = (id: string, installed: boolean) => ({ id, name: `${id}-name`, installed }) as AgentInfo;
const agents = [agent("claude", true), agent("codex", false)];
const profiles: Profile[] = [{ id: "work", agentId: "claude", name: "회사" }];

describe("defaultExportIds", () => {
  it("picks the user's own teams, not the built-in ones", () => {
    const teams = [team("auto", [], { builtin: true }), team("mine", []), team("other", [], { builtin: false })];
    expect(defaultExportIds(teams)).toEqual(["mine", "other"]);
  });
});

describe("importIssues", () => {
  it("warns about uninstalled agents once per message", () => {
    const t = team("t", [member("a", "codex"), member("b", "codex")]);
    expect(importIssues(t, agents, profiles)).toEqual(["codex-name 에이전트가 설치돼 있지 않아요"]);
  });

  it("warns about accounts that don't exist here, and only for that agent", () => {
    const ok = team("t", [member("a", "claude", { profileId: "work" })]);
    expect(importIssues(ok, agents, profiles)).toEqual([]);

    const missing = team("t", [member("a", "claude", { profileId: "gone" })]);
    expect(importIssues(missing, agents, profiles)).toEqual(["계정 'gone'이 없어서 기본 계정으로 바꿔요"]);

    // "work" belongs to claude, so a codex member with that id has no account here.
    const wrongAgent = team("t", [member("a", "claude", { profileId: "work" })]);
    expect(importIssues(wrongAgent, agents, [{ id: "work", agentId: "codex", name: "x" }])).toEqual([
      "계정 'work'이 없어서 기본 계정으로 바꿔요",
    ]);
  });

  it("warns about fallbacks that point at a missing member", () => {
    const t = team("t", [member("a", "claude", { fallback: "zzz" }), member("b", "claude", { fallback: "a" })]);
    expect(importIssues(t, agents, profiles)).toEqual(["대체 멤버 'zzz'가 팀에 없어서 자동으로 바꿔요"]);
  });

  it("has no warnings for a team that fits this computer", () => {
    const t = team("t", [member("a", "claude", { profileId: "work", fallback: "b" }), member("b", "claude")]);
    expect(importIssues(t, agents, profiles)).toEqual([]);
  });
});

describe("fixImport", () => {
  it("resets missing accounts and clears dangling fallbacks, leaving the rest alone", () => {
    const t = team("t", [
      member("a", "claude", { profileId: "gone", fallback: "b" }),
      member("b", "claude", { profileId: "work", fallback: "nope" }),
      member("c", "claude", { fallback: "a" }),
    ]);
    const fixed = fixImport(t, profiles);
    expect(fixed.members.map((m) => m.profileId)).toEqual(["default", "work", "default"]);
    expect(fixed.members.map((m) => m.fallback)).toEqual(["b", null, "a"]);
    // The result has no warnings left for the same fields.
    expect(importIssues(fixed, agents, profiles)).toEqual([]);
  });

  it("does not change the input", () => {
    const t = team("t", [member("a", "claude", { profileId: "gone" })]);
    fixImport(t, profiles);
    expect(t.members[0].profileId).toBe("gone");
  });
});

describe("importItems and planImport", () => {
  const existing = [
    team("u1", [member("x", "claude")], { name: "빠르게" }),
    team("b1", [member("y", "claude")], { name: "Claude", builtin: true }),
  ];

  it("finds same-named user teams only (built-ins are never overwritten)", () => {
    const incoming = [team("f1", [member("a", "claude")], { name: " 빠르게 " }), team("f2", [member("b", "claude")], { name: "Claude" })];
    const items = importItems(incoming, existing, agents, profiles);
    expect(items[0].conflict?.id).toBe("u1");
    expect(items[1].conflict).toBeUndefined();
  });

  it("copies by default and adds the suffix; overwrite keeps the existing id", () => {
    const incoming = [team("f1", [member("a", "claude")], { name: "빠르게" }), team("f2", [member("b", "claude")], { name: "새 팀" })];
    const items = importItems(incoming, existing, agents, profiles);
    const copies = planImport(items, ["copy", "copy"], (i) => `new-${i}`);
    expect(copies.map((t) => [t.id, t.name])).toEqual([
      ["new-0", "빠르게 (가져옴)"],
      ["new-1", "새 팀"],
    ]);

    const overwrite = planImport(items, ["overwrite", "copy"], (i) => `new-${i}`);
    expect(overwrite[0].id).toBe("u1");
    expect(overwrite[0].name).toBe("빠르게");
    expect(overwrite[0].members[0].id).toBe("a");
  });

  it("keeps member ids and never marks a team built-in", () => {
    const incoming = [team("f1", [member("keep-me", "claude")], { builtin: true, name: "새 팀" })];
    const [saved] = planImport(importItems(incoming, existing, agents, profiles), ["copy"], () => "fresh");
    expect(saved.builtin).toBe(false);
    expect(saved.members[0].id).toBe("keep-me");
  });

  it("applies the fixes before saving", () => {
    const incoming = [team("f1", [member("a", "claude", { profileId: "gone", fallback: "missing" })], { name: "새 팀" })];
    const [saved] = planImport(importItems(incoming, existing, agents, profiles), ["copy"], () => "fresh");
    expect(saved.members[0].profileId).toBe("default");
    expect(saved.members[0].fallback).toBeNull();
  });
});
