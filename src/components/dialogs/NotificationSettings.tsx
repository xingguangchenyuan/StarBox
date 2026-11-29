import { useState } from "react";
import { api, isDemo } from "@/lib/api";
import { useApp } from "@/stores/app";
import { toast } from "@/stores/toasts";

export function NotificationSettings() {
  const settings = useApp((s) => s.settings);
  const patch = useApp((s) => s.patchSettings);
  const [testing, setTesting] = useState(false);
  const enabled = settings?.achievementNotifications !== false;
  const overlay = settings?.achievementOverlay !== false;
  const test = async () => {
    setTesting(true);
    try {
      if (isDemo) { for (let i = 1; i <= 3; i++) toast.achievement(`测试成就 ${i} / 3`, "逐条显示，每条都有完整显示时长。"); }
      else await api.testAchievementNotifications();
    } catch (error) { toast.warn("测试通知失败", String(error)); }
    finally { setTesting(false); }
  };
  return <>
    <div className="settings-h1">成就通知<span className="desc">连续解锁会按顺序逐条显示，不再挤掉前面的成就。</span></div>
    <div className="setting-block">
      <div className="switch-row"><div><b>成就解锁通知</b><span>只影响提示，不会停止记录解锁进度。每条显示约 4.6 秒。</span></div>
        <button className={`switch${enabled ? " is-on" : ""}`} role="switch" aria-label="成就解锁通知" aria-checked={enabled}
          onClick={() => void patch({ achievementNotifications: !enabled })} /></div>
      <div className="switch-row"><div><b>独立游戏通知层</b><span>透明、鼠标穿透、不抢焦点；启动器最小化后仍可显示。</span></div>
        <button className={`switch${overlay ? " is-on" : ""}`} role="switch" aria-label="独立游戏通知层" aria-checked={overlay} disabled={!enabled}
          onClick={() => void patch({ achievementOverlay: !overlay })} /></div>
      <div className="action-row"><div><b>测试通知队列</b><span>连续发送 3 条测试提示，不会修改任何游戏成就。</span></div>
        <button className="btn-secondary" onClick={() => void test()} disabled={!enabled || testing}>{testing ? "正在发送…" : "发送 3 条测试通知"}</button></div>
    </div>
    <div className="setting-hint" data-overlay-compatibility>
      通知层支持窗口化和无边框全屏，显示在当前前台窗口所在屏幕的右下方。真正的独占全屏、受保护画面或反作弊限制下不保证可见；可以将游戏切换为无边框全屏。本功能不会注入或修改游戏进程。关闭主程序后通知层也会退出；最小化不会退出。通知层异常时回退到启动器内提示。
    </div>
    {isDemo && <div className="setting-hint">浏览器演示模式只显示页内通知；独立桌面通知层需要运行 Windows 版 StarBox。</div>}
  </>;
}
