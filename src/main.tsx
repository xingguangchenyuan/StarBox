import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "@/App";
import { AchievementOverlay } from "@/components/AchievementOverlay";
import { installDiagnosticHandlers } from "@/lib/diagnostics";
import "@/styles/app.css";

installDiagnosticHandlers();
const isOverlay = new URLSearchParams(window.location.search).get("overlay") === "achievements";
if (isOverlay) document.documentElement.dataset.overlay = "true";
createRoot(document.getElementById("root")!).render(
  isOverlay ? <AchievementOverlay /> : <StrictMode><App /></StrictMode>,
);
