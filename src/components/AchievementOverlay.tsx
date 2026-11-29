import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { IconAch } from "@/components/Icons";
import { assetUrl } from "@/lib/api";

interface Notice { id: string; name: string; description: string; gameTitle: string; iconUrl: string | null; durationMs: number }
export function AchievementOverlay() {
  const [notice, setNotice] = useState<Notice | null>(null);
  const [badIcon, setBadIcon] = useState(false);
  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    void listen<Notice | null>("overlay://show", (event) => {
      if (!cancelled) { setBadIcon(false); setNotice(event.payload); }
    }).then(async (dispose) => {
      if (cancelled) { dispose(); return; }
      unlisten = dispose;
      const current = await invoke<Notice | null>("overlay_ready");
      if (!cancelled && current) setNotice(current);
    }).catch((error) => {
      // This window never runs the launcher bootstrap, process controls or normal toast system.
      console.error("Overlay initialization failed", error);
    });
    return () => { cancelled = true; unlisten?.(); };
  }, []);
  useEffect(() => {
    if (notice) void invoke("overlay_presented", { id: notice.id }).catch(() => {});
  }, [notice]);
  if (!notice) return null;
  const icon = !badIcon ? assetUrl(notice.iconUrl) : null;
  return (
    <div className="desktop-achievement" key={notice.id} data-overlay-notice={notice.id} role="status" aria-live="polite">
      <div className="desktop-achievement-icon">
        {icon ? <img src={icon} alt="" onError={() => setBadIcon(true)} /> : <IconAch size={30} index={0} />}
      </div>
      <div className="desktop-achievement-body">
        <div className="desktop-achievement-kicker">成就解锁 <span>STARBOX</span></div>
        <div className="desktop-achievement-name">{notice.name}</div>
        <div className="desktop-achievement-description">{notice.description}</div>
        <div className="desktop-achievement-game">{notice.gameTitle}</div>
      </div>
    </div>
  );
}
