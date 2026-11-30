import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { JobHunterApp } from "./features/job-hunter/JobHunterApp";
import "./styles/hud.css";

const isJobHunterMode =
  typeof window !== "undefined" &&
  ((window as unknown as { __JH_WINDOW_MODE__?: boolean }).__JH_WINDOW_MODE__ === true ||
    new URLSearchParams(window.location.search).get("mode") === "job-hunter");

if (isJobHunterMode && typeof document !== "undefined") {
  document.documentElement.style.background = "#0b1120";
  document.body.style.background = "#0b1120";
  document.title = "Autonomous AI Job Hunter";
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    {isJobHunterMode ? <JobHunterApp /> : <App />}
  </React.StrictMode>
);
