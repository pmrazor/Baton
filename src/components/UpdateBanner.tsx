import { useEffect, useState } from "react";
import type { Update } from "@tauri-apps/plugin-updater";
import { currentUpdateMode, formatVersion, installUpdate, openReleasesPage, type UpdateMode } from "../update";

/** Offers a newer release found at startup. */
export default function UpdateBanner({ update, onDismiss }: { update: Update; onDismiss: () => void }) {
  const [progress, setProgress] = useState<number | null | undefined>(undefined);
  const [error, setError] = useState<string | null>(null);
  const [mode, setMode] = useState<UpdateMode | null>(null);
  const installing = progress !== undefined;

  useEffect(() => {
    currentUpdateMode().then(setMode);
  }, []);

  if (mode === "notify") {
    return (
      <div className="update-banner">
        <div className="grow">
          새 버전 <b>v{formatVersion(update.version)}</b>가 있어요. 설치한 패키지로 업데이트해 주세요.
          {update.body && <div className="muted small update-notes">{update.body}</div>}
        </div>
        <button className="btn small-btn" onClick={onDismiss}>
          나중에
        </button>
        <button className="btn btn-primary small-btn" onClick={() => openReleasesPage()}>
          릴리스 페이지 열기
        </button>
      </div>
    );
  }

  return (
    <div className="update-banner">
      <div className="grow">
        <b>새 버전 {formatVersion(update.version)}</b>이 있어요
        {update.body && <div className="muted small update-notes">{update.body}</div>}
        {error && <div className="error-text small">업데이트하지 못했어요: {error}</div>}
      </div>
      {installing ? (
        <span className="muted small">{progress === null ? "내려받는 중…" : `내려받는 중 ${progress}%`}</span>
      ) : (
        <>
          <button className="btn small-btn" onClick={onDismiss}>
            나중에
          </button>
          <button
            className="btn btn-primary small-btn"
            disabled={mode === null}
            onClick={() => {
              setError(null);
              setProgress(null);
              installUpdate(update, setProgress).catch((e) => {
                setProgress(undefined);
                setError(String(e));
              });
            }}
          >
            업데이트 후 다시 시작
          </button>
        </>
      )}
    </div>
  );
}
