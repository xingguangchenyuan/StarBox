import { useEffect, useState } from "react";
import { api, isDemo } from "@/lib/api";
import type { DiagnosticStatus } from "@/lib/api";
import { toast } from "@/stores/toasts";

export function DiagnosticsSettings() {
  const [status, setStatus] = useState<DiagnosticStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const refresh = async () => {
    try { setStatus(await api.getDiagnosticStatus()); }
    catch (error) { toast.warn("读取诊断状态失败", String(error)); }
  };
  useEffect(() => { if (!isDemo) void refresh(); }, []);
  const open = async () => { try { await api.openDiagnosticDir(); } catch (error) { toast.warn("打开日志目录失败", String(error)); } };
  const exportLogs = async () => {
    setBusy(true);
    try {
      const directory = await api.pickFolder("选择诊断信息导出位置");
      if (!directory) return;
      const output = await api.exportDiagnostics(directory);
      toast.info("诊断信息已导出", output, "诊断");
      await refresh();
    } catch (error) { toast.warn("诊断信息导出失败", String(error)); }
    finally { setBusy(false); }
  };
  return <>
    <div className="settings-h1">诊断日志<span className="desc">记录启动异常、成就读取、通知显示和界面错误；仅保存在本机。</span></div>
    <div className="setting-block">
      <div className="setting-row-head"><div><b>日志目录</b><span className="diagnostic-path">{status?.logsDir ?? "%APPDATA%\\StarBox\\logs"}</span></div></div>
      <div className="diagnostic-status" role="status">
        {status ? `${status.logFiles} 个日志文件 · ${(status.logBytes / 1024).toFixed(1)} KB · 通知层${status.overlayReady ? "已就绪" : "未就绪（使用页内回退）"} · 通知队列 ${status.queuedNotifications} 项` : isDemo ? "浏览器演示模式不写入桌面日志。" : "正在读取诊断状态…"}
      </div>
      {status?.localAchievementCache && <div className="diagnostic-cache" data-scan-cache>
        本次运行：目录扫描 {status.localAchievementCache.directoryScans} 次 · 文件解析 {status.localAchievementCache.fileParses} 次 · 缓存复用 {status.localAchievementCache.readCacheHits + status.localAchievementCache.discoveryCacheHits} 次
      </div>}
      <div className="action-row"><div><b>查看与导出</b><span>导出日志及基础运行概况，方便排查问题。</span></div><div className="row-actions">
        <button className="btn-secondary sm" onClick={() => void refresh()} disabled={isDemo}>刷新状态</button>
        <button className="btn-secondary sm" onClick={() => void open()} disabled={isDemo}>打开日志目录</button>
        <button className="btn-secondary sm" onClick={() => void exportLogs()} disabled={isDemo || busy}>{busy ? "正在导出…" : "导出诊断信息"}</button>
      </div></div>
    </div>
    <div className="setting-hint">每个日志文件最多约 1 MB，保留当前文件与 3 份轮转文件。重复错误限频，避免每秒刷屏。诊断包不包含游戏库数据库、游戏存档、启动参数或 Steam Key；常见密钥、SteamID64 与本地绝对路径会自动脱敏。分享前仍建议自行检查日志内容。</div>
  </>;
}
