import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "pretendard/dist/web/variable/pretendardvariable.css";
import "@fontsource-variable/jetbrains-mono";
import "./styles.css";
import "./scrollbars.css";
import { detectPlatform } from "./platform";
import { applyCachedTheme } from "./extensions/themes";
import { AppErrorBoundary, ErrorScreen } from "./components/ErrorScreen";

document.documentElement.dataset.platform = detectPlatform(
  navigator.userAgent || navigator.platform,
);

applyCachedTheme();

const rootEl = document.getElementById("root") as HTMLElement;
const root = ReactDOM.createRoot(rootEl);
let fallbackShown = false;

// Errors outside render (module init, effects, promises): if nothing is on screen
// a few seconds later, show the error screen instead of a blank window.
function showIfBlank(error: unknown) {
  window.setTimeout(() => {
    if (fallbackShown || rootEl.childElementCount > 0) return;
    fallbackShown = true;
    root.render(<ErrorScreen error={error} />);
  }, 3000);
}
window.addEventListener("error", (e) => showIfBlank(e.error ?? e.message));
window.addEventListener("unhandledrejection", (e) => showIfBlank(e.reason));

root.render(
  <React.StrictMode>
    <AppErrorBoundary>
      <App />
    </AppErrorBoundary>
  </React.StrictMode>,
);
