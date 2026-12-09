import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./global.css";
import { invoke } from "@tauri-apps/api/core";
import { notifyIfUpdated } from "./lib/updater";
import { initTelemetry } from "./telemetry";

// Anonymized telemetry (PostHog). Runs per webview load; Rust decides whether it's
// enabled and supplies the shared device distinct_id. No-ops when disabled.
void initTelemetry();

// Startup chores run from the always-loaded `popover` window only (so they
// happen once, not per overlay/settings webview). See src/lib/updater.ts +
// docs/RELEASING.md.
{
  const isPopoverHost = new URLSearchParams(window.location.search).get("window") === "popover";
  if (isPopoverHost) {
    // First run → show the onboarding window (welcome + permission requests).
    // Dev + prod (the dev binary has its own TCC identity to grant).
    void invoke("maybe_show_onboarding");
    // The "Updated to vX" notice only in release builds. The update check
    // itself (every 10 min, download-only) lives in Rust: src-tauri/src/updates.rs.
    if (!import.meta.env.DEV) {
      void notifyIfUpdated();
    }
  }
}

// No browser context menu anywhere — right-click → "Reload" on a fullscreen
// alarm is nonsense (CP1b-human feedback). Keep it in dev for devtools access.
if (!import.meta.env.DEV) {
  window.addEventListener("contextmenu", (e) => e.preventDefault());
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
