import { useEffect, useState } from "react";
import { ask, open, save } from "@tauri-apps/plugin-dialog";
import { ArrowLeft, Copy, Download, Pencil, Plus, Trash2, Upload } from "lucide-react";
import { api, toHubError } from "../api";
import type { State } from "../store";
import {
  AUTO_TEAM,
  DEFAULT_PROFILE,
  installedAgents,
  usableTeams,
  type AgentInfo,
  type ConfigOption,
  type SelectOption,
  type Team,
  type TeamMember,
} from "../types";
import {
  defaultExportIds,
  importItems,
  planImport,
  TEAM_FILE_FILTERS,
  TEAM_FILE_NAME,
  type ImportChoice,
  type ImportItem,
} from "./teamTransfer";

type Options = Record<string, ConfigOption[]>;

/** The export picker, or the import preview with its per-team choices. */
type Transfer =
  | { mode: "export"; picks: string[] }
  | { mode: "import"; file: string; items: ImportItem[]; choices: ImportChoice[] };

/** Flatten an ACP select option (grouped or not) into labelled choices. */
function choices(opt: ConfigOption | undefined): (SelectOption & { group?: string })[] {
  if (!opt || opt.type !== "select" || !opt.options) return [];
  return opt.options.flatMap((o) =>
    "options" in o ? o.options.map((c) => ({ ...c, group: o.name })) : [o as SelectOption],
  );
}

const findOpt = (opts: ConfigOption[] | undefined, test: (o: ConfigOption) => boolean) => opts?.find(test);
const modelOpt = (o?: ConfigOption[]) => findOpt(o, (x) => x.category === "model" || x.id === "model");
const effortOpt = (o?: ConfigOption[]) =>
  findOpt(o, (x) => x.category === "thought_level" || /effort|reasoning|thought/i.test(x.id));
const modeOpt = (o?: ConfigOption[]) => findOpt(o, (x) => x.category === "mode" || x.id === "mode");

const slug = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-|-$/g, "");

/** Name and id are derived from the choices so the lead sees meaningful ids. */
function describe(m: TeamMember, state: State, options: Options) {
  const agent = state.agents.find((a) => a.id === m.agentId);
  const model = choices(modelOpt(options[m.agentId])).find((c) => c.value === m.config.model);
  const profile = state.profiles.find((p) => p.id === m.profileId)?.name;
  const name = `${agent?.name ?? m.agentId} · ${model?.name ?? "기본 모델"}${profile ? ` (${profile})` : ""}`;
  const id = [m.agentId, slug(model?.name ?? "default"), profile ? slug(m.profileId) : ""].filter(Boolean).join("-");
  return { name, id };
}

function withNames(team: Team, state: State, options: Options): Team {
  const used = new Map<string, number>();
  const renamed = new Map<string, string>();
  const members = team.members.map((m) => {
    const { name, id } = describe(m, state, options);
    const n = (used.get(id) ?? 0) + 1;
    used.set(id, n);
    const next = n > 1 ? `${id}-${n}` : id;
    renamed.set(m.id, next);
    return { ...m, name, id: next };
  });
  // Ids follow the settings, so point fallbacks at the renamed members (removed ones are dropped).
  const fallback = (m: TeamMember) => {
    const to = m.fallback ? renamed.get(m.fallback) : undefined;
    return to && to !== m.id ? to : null;
  };
  return { ...team, members: members.map((m) => ({ ...m, fallback: fallback(m) })) };
}

export default function TeamsPanel({ state, onChanged }: { state: State; onChanged: () => void }) {
  const [options, setOptions] = useState<Options>({});
  const [editing, setEditing] = useState<Team | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [transfer, setTransfer] = useState<Transfer | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    api.agentOptions().then(setOptions);
  }, []);

  const run = async (fn: () => Promise<unknown>) => {
    setError(null);
    try {
      await fn();
    } catch (e) {
      setError(toHubError(e).message);
    }
  };

  if (editing) {
    return (
      <TeamEditor
        team={editing}
        state={state}
        options={options}
        error={error}
        onCancel={() => {
          setEditing(null);
          setError(null);
        }}
        onSave={(team) =>
          run(async () => {
            if (!team.name.trim()) throw new Error("팀 이름을 입력해 주세요");
            if (team.members.length === 0) throw new Error("멤버를 한 명 이상 추가해 주세요");
            await api.saveTeam(withNames(team, state, options));
            setEditing(null);
            onChanged();
          })
        }
      />
    );
  }

  const startExport = () => {
    setNotice(null);
    setTransfer({ mode: "export", picks: defaultExportIds(state.teams) });
  };

  const startImport = () => {
    setNotice(null);
    run(async () => {
      const file = await open({ multiple: false, directory: false, title: "팀 파일 선택", filters: TEAM_FILE_FILTERS });
      if (typeof file !== "string") return;
      const teams = await api.teamsImportRead(file);
      setTransfer({
        mode: "import",
        file,
        items: importItems(teams, state.teams, state.agents, state.profiles),
        choices: teams.map(() => "copy"),
      });
    });
  };

  const exportTeams = (ids: string[]) =>
    run(async () => {
      const path = await save({ defaultPath: TEAM_FILE_NAME, filters: TEAM_FILE_FILTERS });
      if (!path) return;
      await api.teamsExport(ids, path);
      setTransfer(null);
      setNotice(`${ids.length}개 팀을 내보냈어요.`);
    });

  const importTeams = (t: Extract<Transfer, { mode: "import" }>) =>
    run(async () => {
      for (const team of planImport(t.items, t.choices)) await api.saveTeam(team);
      setTransfer(null);
      setNotice(`${t.items.length}개 팀을 가져왔어요.`);
      onChanged();
    });

  if (transfer?.mode === "export") {
    return (
      <ExportView
        teams={state.teams}
        picks={transfer.picks}
        error={error}
        onPick={(picks) => setTransfer({ mode: "export", picks })}
        onCancel={() => {
          setTransfer(null);
          setError(null);
        }}
        onExport={exportTeams}
      />
    );
  }

  if (transfer?.mode === "import") {
    return (
      <ImportView
        file={transfer.file}
        items={transfer.items}
        choices={transfer.choices}
        error={error}
        onChoice={(i, choice) =>
          setTransfer({ ...transfer, choices: transfer.choices.map((c, n) => (n === i ? choice : c)) })
        }
        onCancel={() => {
          setTransfer(null);
          setError(null);
        }}
        onImport={() => importTeams(transfer)}
      />
    );
  }

  const copyOf = (t: Team): Team => ({
    ...t,
    id: `team-${Date.now()}`,
    name: t.id === AUTO_TEAM ? "내 팀" : `${t.name} 복사본`,
    builtin: false,
  });

  return (
    <div className="teams">
      <div className="panel-head">
        <p className="muted small">총괄이 일을 맡길 수 있는 멤버 명단이에요. 에이전트 모드의 입력창에서 팀을 고를 수 있어요.</p>
        <div className="panel-actions">
          <button className="btn small-btn" onClick={startExport}>
            <Upload size={14} /> 내보내기
          </button>
          <button className="btn small-btn" onClick={startImport}>
            <Download size={14} /> 가져오기
          </button>
          <button
            className="btn small-btn"
            onClick={() =>
              setEditing({ id: `team-${Date.now()}`, name: "", members: [], maxParallel: 3, isolation: "worktree" })
            }
          >
            <Plus size={14} /> 새 팀
          </button>
        </div>
      </div>
      {notice && <p className="muted small">{notice}</p>}
      <ul className="team-list">
        {usableTeams(state.teams, state.agents).map((t) => (
          <li key={t.id}>
            <div className="grow">
              <div className="team-name">
                {t.name}
                {t.builtin && <span className="pill subtle">기본 제공</span>}
                <span className="muted small">
                  동시 {t.maxParallel}개 · {t.isolation === "shared" ? "같은 폴더" : "작업별 분리"}
                </span>
              </div>
              <div className="muted small ellipsis">{t.members.map((m) => m.name).join(" · ")}</div>
            </div>
            {t.builtin ? (
              <button className="btn small-btn" onClick={() => setEditing(copyOf(t))}>
                <Copy size={14} /> 복제해서 새 팀으로
              </button>
            ) : (
              <>
                <button className="icon-btn" title="편집" onClick={() => setEditing(t)}>
                  <Pencil size={15} />
                </button>
                <button className="icon-btn" title="복제" onClick={() => setEditing(copyOf(t))}>
                  <Copy size={15} />
                </button>
                <button
                  className="icon-btn"
                  title="삭제"
                  onClick={() =>
                    run(async () => {
                      const ok = await ask(`'${t.name}' 팀을 삭제할까요?`, { title: "팀 삭제", kind: "warning" });
                      if (!ok) return;
                      await api.deleteTeam(t.id);
                      onChanged();
                    })
                  }
                >
                  <Trash2 size={15} />
                </button>
              </>
            )}
          </li>
        ))}
      </ul>
      {error && <p className="error-text small">{error}</p>}
    </div>
  );
}

function ExportView(p: {
  teams: Team[];
  picks: string[];
  error: string | null;
  onPick: (picks: string[]) => void;
  onCancel: () => void;
  onExport: (ids: string[]) => void;
}) {
  return (
    <div className="team-transfer">
      <button className="link-btn" onClick={p.onCancel}>
        <ArrowLeft size={14} /> 팀 목록
      </button>
      <div className="section-label">내보낼 팀</div>
      <p className="muted small">고른 팀을 팀 파일 하나로 저장해요. 기본 제공 팀도 함께 저장할 수 있어요.</p>
      <ul className="team-list">
        {p.teams.map((t) => (
          <li key={t.id}>
            <label className="grow team-name">
              <input
                type="checkbox"
                checked={p.picks.includes(t.id)}
                onChange={(e) =>
                  p.onPick(e.target.checked ? [...p.picks, t.id] : p.picks.filter((id) => id !== t.id))
                }
              />
              {t.name}
              {t.builtin && <span className="pill subtle">기본 제공</span>}
              <span className="muted small">멤버 {t.members.length}명</span>
            </label>
          </li>
        ))}
      </ul>
      {p.error && <p className="error-text small">{p.error}</p>}
      <div className="editor-actions">
        <button className="btn" onClick={p.onCancel}>
          취소
        </button>
        <button className="btn btn-primary" disabled={p.picks.length === 0} onClick={() => p.onExport(p.picks)}>
          내보내기
        </button>
      </div>
    </div>
  );
}

function ImportView(p: {
  file: string;
  items: ImportItem[];
  choices: ImportChoice[];
  error: string | null;
  onChoice: (index: number, choice: ImportChoice) => void;
  onCancel: () => void;
  onImport: () => void;
}) {
  const fileName = p.file.split(/[\\/]/).pop();
  return (
    <div className="team-transfer">
      <button className="link-btn" onClick={p.onCancel}>
        <ArrowLeft size={14} /> 팀 목록
      </button>
      <div className="section-label">가져올 팀</div>
      <p className="muted small">
        {fileName} 파일에서 팀 {p.items.length}개를 찾았어요. 가져오기 전에 확인해 주세요.
      </p>
      <ul className="team-list">
        {p.items.map((item, i) => (
          <li key={i}>
            <div className="grow">
              <div className="team-name">
                {item.team.name}
                <span className="muted small">멤버 {item.team.members.length}명</span>
              </div>
              <div className="muted small ellipsis">{item.team.members.map((m) => m.name).join(" · ")}</div>
              {item.conflict && <p className="muted small">같은 이름의 팀 '{item.conflict.name}'이 있어요.</p>}
              {item.issues.map((w) => (
                <p key={w} className="muted small">
                  {w}
                </p>
              ))}
            </div>
            {item.conflict && (
              <select
                id={`import-${i}-choice`}
                aria-label="같은 이름의 팀 처리"
                value={p.choices[i]}
                onChange={(e) => p.onChoice(i, e.target.value as ImportChoice)}
              >
                <option value="copy">사본으로 추가</option>
                <option value="overwrite">덮어쓰기</option>
              </select>
            )}
          </li>
        ))}
      </ul>
      {p.error && <p className="error-text small">{p.error}</p>}
      <div className="editor-actions">
        <button className="btn" onClick={p.onCancel}>
          취소
        </button>
        <button className="btn btn-primary" disabled={p.items.length === 0} onClick={p.onImport}>
          {p.items.length}개 가져오기
        </button>
      </div>
    </div>
  );
}

function TeamEditor(p: {
  team: Team;
  state: State;
  options: Options;
  error: string | null;
  onCancel: () => void;
  onSave: (team: Team) => void;
}) {
  const [team, setTeam] = useState<Team>(p.team);
  const setMember = (i: number, m: TeamMember) =>
    setTeam((t) => ({ ...t, members: t.members.map((x, n) => (n === i ? m : x)) }));
  const firstAgent = installedAgents(p.state.agents)[0]?.id ?? p.state.agents[0]?.id ?? "claude";

  return (
    <div className="team-editor">
      <button className="link-btn" onClick={p.onCancel}>
        <ArrowLeft size={14} /> 팀 목록
      </button>
      <div className="team-fields">
        <label className="field grow">
          <span>팀 이름</span>
          <input
            id="team-name"
            value={team.name}
            placeholder="예: 빠르게"
            onChange={(e) => setTeam({ ...team, name: e.target.value })}
          />
        </label>
        <label className="field">
          <span>파일 수정 작업</span>
          <select
            id="team-isolation"
            value={team.isolation ?? "worktree"}
            onChange={(e) => setTeam({ ...team, isolation: e.target.value as Team["isolation"] })}
          >
            <option value="worktree">작업별 분리 후 병합 (git worktree)</option>
            <option value="shared">같은 폴더에서 한 번에 하나</option>
          </select>
        </label>
        <label className="field">
          <span>동시 작업</span>
          <select
            id="team-parallel"
            value={team.maxParallel}
            onChange={(e) => setTeam({ ...team, maxParallel: Number(e.target.value) })}
          >
            {[1, 2, 3, 4, 5].map((n) => (
              <option key={n} value={n}>
                {n}개
              </option>
            ))}
          </select>
        </label>
      </div>

      <div className="section-label">멤버</div>
      <ul className="member-list">
        {team.members.map((m, i) => (
          <MemberRow
            key={i}
            index={i}
            member={m}
            state={p.state}
            options={p.options}
            others={team.members
              .filter((_, n) => n !== i)
              .map((o) => ({ id: o.id, name: describe(o, p.state, p.options).name }))}
            onChange={(next) => setMember(i, next)}
            onRemove={() => setTeam((t) => ({ ...t, members: t.members.filter((_, n) => n !== i) }))}
          />
        ))}
      </ul>
      <button
        className="btn small-btn"
        onClick={() =>
          setTeam((t) => ({
            ...t,
            members: [
              ...t.members,
              {
                // Placeholder until saving names it, so other members can pick it as a fallback.
                id: `new-${Date.now()}-${t.members.length}`,
                name: "",
                agentId: firstAgent,
                profileId: DEFAULT_PROFILE,
                launch: {},
                config: {},
                role: "",
              },
            ],
          }))
        }
      >
        <Plus size={14} /> 멤버 추가
      </button>

      {p.error && <p className="error-text small">{p.error}</p>}
      <div className="editor-actions">
        <button className="btn" onClick={p.onCancel}>
          취소
        </button>
        <button className="btn btn-primary" onClick={() => p.onSave(team)}>
          저장
        </button>
      </div>
    </div>
  );
}

function MemberRow(p: {
  index: number;
  member: TeamMember;
  state: State;
  options: Options;
  /** The team's other members, for the fallback choice. */
  others: { id: string; name: string }[];
  onChange: (m: TeamMember) => void;
  onRemove: () => void;
}) {
  const m = p.member;
  const agent: AgentInfo | undefined = p.state.agents.find((a) => a.id === m.agentId);
  const opts = p.options[m.agentId];
  const model = modelOpt(opts);
  const effort = effortOpt(opts);
  // Permission lives in a launch option for some agents (dsh) and a config option for others (Claude).
  const launchMode = agent?.launchOptions.find((o) => o.category === "mode");
  const configMode = launchMode ? undefined : modeOpt(opts);
  const accounts = agent?.multiAccount ? p.state.profiles.filter((pr) => pr.agentId === m.agentId) : [];
  const setConfig = (key: string, value: string) => {
    const config = { ...m.config };
    if (value) config[key] = value;
    else delete config[key];
    p.onChange({ ...m, config });
  };
  const id = (field: string) => `member-${p.index}-${field}`;

  return (
    <li className="member">
      <div className="member-selects">
        <select
          id={id("agent")}
          aria-label="에이전트"
          value={m.agentId}
          onChange={(e) => p.onChange({ ...m, agentId: e.target.value, profileId: DEFAULT_PROFILE, launch: {}, config: {} })}
        >
          {p.state.agents
            .filter((a) => a.installed || a.id === m.agentId)
            .map((a) => (
              <option key={a.id} value={a.id}>
                {a.installed ? a.name : `${a.name} (설치 안 됨)`}
              </option>
            ))}
        </select>
        {accounts.length > 0 && (
          <select
            id={id("account")}
            aria-label="계정"
            value={m.profileId}
            onChange={(e) => p.onChange({ ...m, profileId: e.target.value })}
          >
            <option value={DEFAULT_PROFILE}>기본 계정</option>
            {accounts.map((a) => (
              <option key={a.id} value={a.id}>
                {a.name}
              </option>
            ))}
          </select>
        )}
        <OptionSelect id={id("model")} label="모델" opt={model} value={m.config.model} onChange={(v) => setConfig(model!.id, v)} />
        <OptionSelect
          id={id("effort")}
          label="추론 강도"
          opt={effort}
          value={effort ? m.config[effort.id] : undefined}
          onChange={(v) => setConfig(effort!.id, v)}
        />
        {launchMode ? (
          <select
            id={id("permission")}
            aria-label={launchMode.name}
            value={m.launch[launchMode.id] ?? launchMode.default}
            onChange={(e) => p.onChange({ ...m, launch: { ...m.launch, [launchMode.id]: e.target.value } })}
          >
            {launchMode.choices.map((c) => (
              <option key={c.value} value={c.value}>
                {c.name}
              </option>
            ))}
          </select>
        ) : (
          <OptionSelect
            id={id("permission")}
            label="권한"
            opt={configMode}
            value={configMode ? m.config[configMode.id] : undefined}
            onChange={(v) => setConfig(configMode!.id, v)}
          />
        )}
        {p.others.length > 0 && (
          <select
            id={id("fallback")}
            aria-label="대체 멤버"
            title="이 멤버가 사용 한도에 걸리면 작업을 넘겨받을 멤버예요"
            value={m.fallback && p.others.some((o) => o.id === m.fallback) ? m.fallback : ""}
            onChange={(e) => p.onChange({ ...m, fallback: e.target.value || null })}
          >
            <option value="">대체 멤버: 자동</option>
            {p.others.map((o) => (
              <option key={o.id} value={o.id}>
                대체 멤버: {o.name}
              </option>
            ))}
          </select>
        )}
        <button className="icon-btn" title="멤버 삭제" onClick={p.onRemove}>
          <Trash2 size={15} />
        </button>
      </div>
      {!opts && (
        <p className="muted small">
          {agent?.name ?? m.agentId}로 대화를 한 번 시작하면 모델과 권한 목록이 보여요.
        </p>
      )}
      <input
        id={id("role")}
        className="member-role"
        value={m.role}
        placeholder="역할: 이 멤버에게 맡길 일 (예: 테스트 작성, 반복 작업)"
        onChange={(e) => p.onChange({ ...m, role: e.target.value })}
      />
    </li>
  );
}

/** A select over an agent's config option; the empty choice keeps the agent's default. */
function OptionSelect(p: {
  id: string;
  label: string;
  opt: ConfigOption | undefined;
  value: unknown;
  onChange: (v: string) => void;
}) {
  if (!p.opt) return null;
  const list = choices(p.opt);
  const groups = [...new Set(list.map((c) => c.group ?? ""))];
  return (
    <select id={p.id} aria-label={p.label} value={typeof p.value === "string" ? p.value : ""} onChange={(e) => p.onChange(e.target.value)}>
      <option value="">{p.label}: 기본값</option>
      {groups.map((g) =>
        g ? (
          <optgroup key={g} label={g}>
            {list
              .filter((c) => c.group === g)
              .map((c) => (
                <option key={c.value} value={c.value}>
                  {c.name}
                </option>
              ))}
          </optgroup>
        ) : (
          list
            .filter((c) => !c.group)
            .map((c) => (
              <option key={c.value} value={c.value}>
                {c.name}
              </option>
            ))
        ),
      )}
    </select>
  );
}
