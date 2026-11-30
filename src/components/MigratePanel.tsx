import { useCallback, useEffect, useState } from "react";
import { ask, open } from "@tauri-apps/plugin-dialog";
import { api } from "../api";
import type { MigrateOrphan } from "../types";

/** Window event asking App to reload a workspace's saved chats (detail = workspace path). */
export const RELOAD_SESSIONS_EVENT = "baton:reload-sessions";

const errText = (e: unknown) => (e as { message?: string })?.message ?? String(e);

/** Settings → 대화 이전: move agent records of folders that no longer exist to a new folder. */
export default function MigratePanel() {
  const [orphans, setOrphans] = useState<MigrateOrphan[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [results, setResults] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(
    () =>
      api
        .migrateOrphans()
        .then((o) => {
          setOrphans(o);
          setError(null);
        })
        .catch((e) => {
          setOrphans([]);
          setError(errText(e));
        }),
    [],
  );

  useEffect(() => {
    refresh();
  }, [refresh]);

  const move = async (o: MigrateOrphan) => {
    const dir = await open({ directory: true, multiple: false, title: "새 폴더 선택" });
    if (typeof dir !== "string") return;
    if (!(await ask(`'${o.oldPath}'의 기록을 '${dir}'(으)로 옮길까요? 옮기기 전에 백업을 만들어 둬요.`, { kind: "warning" }))) return;
    setBusy(true);
    try {
      const s = await api.migrateApply(o.oldPath, dir, dir);
      window.dispatchEvent(new CustomEvent(RELOAD_SESSIONS_EVENT, { detail: dir }));
      setResults((r) => ({
        ...r,
        [o.oldPath]: `대화 ${s.batonChats}개와 Claude 기록 ${s.claudeSessions}개를 옮겼어요${s.backupDir ? ` · 백업: ${s.backupDir}` : ""}${s.notes.length ? ` · ${s.notes.join(" ")}` : ""}`,
      }));
    } catch (e) {
      setResults((r) => ({ ...r, [o.oldPath]: `옮기지 못했어요. ${errText(e)}` }));
    } finally {
      setBusy(false);
      refresh();
    }
  };

  return (
    <div className="mcp-panel">
      <div className="settings-head">
        <h3>대화 이전하기</h3>
      </div>
      <p className="muted small">
        운영체제를 다시 설치하고 파일을 복원했는데 프로젝트 폴더 위치가 달라졌다면, 예전 위치의 Claude 기록을 새 폴더로 옮겨서
        이어서 대화할 수 있어요. 폴더 안 .baton 대화와 ~/.claude 등은 미리 복원해 두세요.
      </p>
      {error && <p className="muted small">{error}</p>}
      {orphans === null ? (
        <p className="muted small">기록을 찾는 중이에요…</p>
      ) : orphans.length === 0 ? (
        <p className="muted small">폴더가 사라진 기록이 없어요.</p>
      ) : (
        <ul className="settings-agents">
          {orphans.map((o) => (
            <li key={o.oldPath} className="mcp-item">
              <div className="mcp-row-main">
                <div className="grow">
                  <div className="mcp-name ellipsis" title={o.oldPath}>
                    {o.oldPath}
                  </div>
                  <div className="muted small">
                    Claude 기록 {o.claudeSessions}개 · 마지막 사용 {new Date(o.lastModified).toLocaleString("ko-KR")}
                  </div>
                  {results[o.oldPath] && <div className="muted small">{results[o.oldPath]}</div>}
                </div>
                <button className="btn small-btn" disabled={busy} onClick={() => move(o)}>
                  새 폴더 고르기
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
