import React from "react";
import { appStorageKeys, errorReport } from "../errorReport";

type Props = { error: unknown; componentStack?: string | null; onRetry?: () => void };

function resetUiSettings() {
  try {
    const keys: string[] = [];
    for (let i = 0; i < localStorage.length; i++) {
      const k = localStorage.key(i);
      if (k) keys.push(k);
    }
    for (const k of appStorageKeys(keys)) localStorage.removeItem(k);
  } catch {
    // Storage unavailable; reload anyway.
  }
  location.reload();
}

export function ErrorScreen({ error, componentStack, onRetry }: Props) {
  const report = errorReport(error, componentStack);
  const copy = () => {
    try {
      navigator.clipboard.writeText(report).catch(() => {});
    } catch {
      // Clipboard unavailable.
    }
  };
  return (
    <div className="error-screen">
      <h1>화면을 그리다 문제가 생겼어요</h1>
      <pre className="error-screen-report">{report}</pre>
      <div className="error-screen-actions">
        <button type="button" onClick={copy}>
          오류 내용 복사
        </button>
        {onRetry && (
          <button type="button" onClick={onRetry}>
            다시 시도
          </button>
        )}
        <button type="button" onClick={resetUiSettings}>
          화면 설정 초기화 후 다시 시작
        </button>
      </div>
      <p className="error-screen-note">
        대화 기록은 지워지지 않아요. 작업 폴더 목록·레이아웃·테마 같은 화면 설정만 초기화돼요.
      </p>
    </div>
  );
}

export class AppErrorBoundary extends React.Component<
  { children: React.ReactNode },
  { error: unknown; hasError: boolean; componentStack: string | null }
> {
  state = { error: null as unknown, hasError: false, componentStack: null as string | null };

  static getDerivedStateFromError(error: unknown) {
    return { error, hasError: true };
  }

  componentDidCatch(error: unknown, info: React.ErrorInfo) {
    this.setState({ componentStack: info.componentStack ?? null });
    console.error("render error", error, info.componentStack);
  }

  render() {
    if (this.state.hasError) {
      return (
        <ErrorScreen
          error={this.state.error}
          componentStack={this.state.componentStack}
          onRetry={() => this.setState({ error: null, hasError: false, componentStack: null })}
        />
      );
    }
    return this.props.children;
  }
}
