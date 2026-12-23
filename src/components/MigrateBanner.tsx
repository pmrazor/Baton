import { memo, useEffect, useState } from "react";
import { api } from "../api";
import type { MigrateCandidate } from "../types";
import { RELOAD_SESSIONS_EVENT } from "./MigratePanel";

/** Workspaces already scanned during this run. */
const scanned = new Set<string>();

export default memo(MigrateBanner);

/** Offers to move chats made at an old location of this folder (after a reinstall / moved project). */
function MigrateBanner({ workspace }: { workspace: string }) {
  const [candidates, setCandidates] = useState<MigrateCandidate[]>([]);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<string | null>(null);

  useEffect(() => {
    setCandidates([]);
    setResult(null);
    if (scanned.has(workspace)) return;
    scanned.add(workspace);
    let alive = true;
    api
      .migrateScan(workspace)
      .then((r) => alive && setCandidates(r.candidates))
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [workspace]);

  const move = async (c: MigrateCandidate) => {
    setBusy(true);
    try {
      const s = await api.migrateApply(c.oldPath, workspace, workspace);
      window.dispatchEvent(new CustomEvent(RELOAD_SESSIONS_EVENT, { detail: workspace }));
      setCandidates((list) => list.filter((x) => x.oldPath !== c.oldPath));
      setResult(
        `대화 ${s.batonChats}개와 Claude 기록 ${s.claudeSessions}개를 옮겼어요${s.backupDir ? ` · 백업: ${s.backupDir}` : ""}${s.notes.length ? ` · ${s.notes.join(" ")}` : ""}`,
      );
    } catch (e) {
      setResult(`옮기지 못했어요. ${(e as { message?: string })?.message ?? e}`);
    } finally {
      setBusy(false);
    }
  };

  const dismiss = (c: MigrateCandidate) => setCandidates((list) => list.filter((x) => x.oldPath !== c.oldPath));

  if (candidates.length === 0 && !result) return null;
  return (
    <>
      {candidates.map((c) => (
        <div className="auth-banner" key={c.oldPath}>
          <div>
            <b>
              이 폴더의 대화 {c.batonChats}개는 예전 위치({c.oldPath})에서 만들어졌어요. 새 위치로 옮기면 이어서 대화할 수 있어요.
            </b>
            <div className="muted small">
              Claude 기록 {c.claudeSessions}개 · Codex 기록 {c.codexSessions}개를 찾았어요
            </div>
          </div>
          <div className="auth-actions">
            <button className="btn btn-primary" disabled={busy} onClick={() => move(c)}>
              옮기기
            </button>
            <button className="btn" disabled={busy} onClick={() => dismiss(c)}>
              나중에
            </button>
          </div>
        </div>
      ))}
      {result && (
        <div className="auth-banner">
          <div className="muted small">{result}</div>
          <div className="auth-actions">
            <button className="btn" onClick={() => setResult(null)}>
              닫기
            </button>
          </div>
        </div>
      )}
    </>
  );
}
