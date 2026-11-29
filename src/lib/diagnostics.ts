import { invoke } from "@tauri-apps/api/core";

export function reportDiagnostic(level: "warning" | "error", message: string) {
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) return;
  // Logging failure must not cause a second rejected promise / notification loop.
  void invoke("report_client_diagnostic", { level, message: message.slice(0, 4000) }).catch(() => {});
}
export function installDiagnosticHandlers() {
  const error = (event: ErrorEvent) => reportDiagnostic("error", `${event.message}\n${event.error?.stack ?? ""}`);
  const rejection = (event: PromiseRejectionEvent) => {
    const reason = event.reason;
    reportDiagnostic("error", reason instanceof Error ? `${reason.message}\n${reason.stack ?? ""}` : String(reason));
  };
  window.addEventListener("error", error);
  window.addEventListener("unhandledrejection", rejection);
  return () => {
    window.removeEventListener("error", error);
    window.removeEventListener("unhandledrejection", rejection);
  };
}
