// Packaged-app smoke check. Uses fresh APPDATA/WebView profiles and never opens a game.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import net from "node:net";
const executable = process.argv[2] ?? process.env.STARBOX_QA_EXE;
assert.ok(executable && existsSync(executable), "Usage: node scripts/check-desktop-notifications.mjs <StarBox.exe>");
const scratch = await mkdtemp(path.join(tmpdir(), "starbox-desktop-qa-"));
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const port = await new Promise((resolve) => { const listener = net.createServer(); listener.listen(0, "127.0.0.1", () => { const p = listener.address().port; listener.close(() => resolve(p)); }); });
const connections = [];
let child;
let fixtureDb;
let stopFixture;
let passed = 0;
async function waitFor(read, label, timeout = 25000) {
  const deadline = Date.now() + timeout;
  let lastError;
  while (Date.now() < deadline) {
    try { const value = await read(); if (value) return value; } catch (error) { lastError = error; }
    await sleep(100);
  }
  throw new Error(`Timeout: ${label}; ${lastError?.message ?? ""}`);
}
async function connect(target) {
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  const pending = new Map(); let sequence = 0;
  socket.addEventListener("message", (event) => {
    const message = JSON.parse(event.data); const request = pending.get(message.id);
    if (!request) return; pending.delete(message.id);
    if (message.error) request.reject(new Error(message.error.message)); else request.resolve(message.result);
  });
  await new Promise((resolve, reject) => { socket.addEventListener("open", resolve, { once: true }); socket.addEventListener("error", reject, { once: true }); });
  const send = (method, params = {}) => new Promise((resolve, reject) => {
    const id = ++sequence;
    const timer = setTimeout(() => { pending.delete(id); reject(new Error(`CDP timeout: ${method}`)); }, 15000);
    pending.set(id, { resolve: (value) => { clearTimeout(timer); resolve(value); }, reject: (error) => { clearTimeout(timer); reject(error); } });
    socket.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async (expression) => {
    const result = await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
    if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
    return result.result.value;
  };
  connections.push(socket); return { socket, send, evaluate };
}
function pass(label) { console.log(`PASS ${++passed}: ${label}`); }
try {
  await mkdir(path.join(scratch, "roaming"));
  child = spawn(executable, [], { windowsHide: true, stdio: "ignore", env: { ...process.env,
    APPDATA: path.join(scratch, "roaming"), WEBVIEW2_USER_DATA_FOLDER: path.join(scratch, "webview"),
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --remote-allow-origins=http://localhost:${port}` } });
  child.on("error", (error) => console.error(error));
  const targets = await waitFor(async () => {
    const pages = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
    return pages.some(page => page.url.includes("overlay=achievements")) && pages.some(page => page.type === "page" && page.url !== "about:blank" && !page.url.includes("overlay=achievements")) ? pages : null;
  }, "main and overlay WebViews");
  const overlayTarget = targets.find((page) => page.url.includes("overlay=achievements"));
  const mainTarget = targets.find((page) => page.type === "page" && !page.url.includes("overlay=achievements"));
  assert.ok(overlayTarget && mainTarget);
  const main = await connect(mainTarget); const overlay = await connect(overlayTarget);
  await waitFor(() => main.evaluate('!!document.querySelector(".rail")'), "launcher ready");
  const invoke = (command, args = {}) => main.evaluate(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${JSON.stringify(args)})`);
  const status = await waitFor(async () => { const s = await invoke("get_diagnostic_status"); return s.overlayReady ? s : null; }, "overlay listener registration");
  assert.ok(path.resolve(status.logsDir).startsWith(path.resolve(scratch) + path.sep), "must never touch real application data");
  pass("isolated data directory and independent overlay WebView ready");
  const nativeCode = `using System; using System.Text; using System.Runtime.InteropServices;
    public static class StarBoxQA {
      public delegate bool EnumProc(IntPtr h, IntPtr p);
      [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc callback, IntPtr p);
      [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
      [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
      [DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr h, int n);
      [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int n);
      [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
      [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint message, IntPtr w, IntPtr l);
    }`;
  const inspect = execFileSync("powershell", ["-NoProfile", "-Command", `
    Add-Type -TypeDefinition '${nativeCode}';
    $items = [System.Collections.Generic.List[object]]::new();
    [StarBoxQA]::EnumWindows({ param($h, $p) $ownerId = 0; [void][StarBoxQA]::GetWindowThreadProcessId($h,[ref]$ownerId); if ($ownerId -eq ${child.pid}) {
      $title = [System.Text.StringBuilder]::new(256); [void][StarBoxQA]::GetWindowText($h,$title,256);
      if ($title.ToString() -eq 'StarBox 成就通知') { $items.Add(@{ kind='overlay'; style=[StarBoxQA]::GetWindowLong($h,-20) }) }
      elseif ($title.ToString() -like '*StarBox*') { [void][StarBoxQA]::ShowWindow($h,6); $items.Add(@{ kind='main'; minimized=$true }) }
    }; return $true },[IntPtr]::Zero) | Out-Null;
    ConvertTo-Json -Compress -InputObject @($items.ToArray())
  `], { windowsHide: true, encoding: "utf8" });
  const native = JSON.parse(inspect.trim());
  const styles = native.find((item) => item.kind === "overlay")?.style;
  assert.ok(typeof styles === "number", "native overlay handle");
  assert.ok((styles & 0x8) !== 0, "WS_EX_TOPMOST");
  assert.ok((styles & 0x20) !== 0, "WS_EX_TRANSPARENT click-through");
  assert.ok((styles & 0x08000000) !== 0, "WS_EX_NOACTIVATE");
  assert.ok(native.some((item) => item.kind === "main" && item.minimized));
  pass("native overlay topmost/click-through/non-activating; main window minimized");
  await invoke("test_achievement_notifications");
  const observed = [];
  let last = "";
  const end = Date.now() + 20000;
  while (Date.now() < end && observed.length < 3) {
    const notice = await overlay.evaluate('document.querySelector(".desktop-achievement-name")?.textContent ?? null');
    if (notice && notice !== last) { observed.push({ name: notice, time: Date.now() }); last = notice; }
    await sleep(80);
  }
  assert.deepEqual(observed.map((item) => item.name), ["测试成就 1 / 3", "测试成就 2 / 3", "测试成就 3 / 3"]);
  for (let i = 1; i < observed.length; i++) assert.ok(observed[i].time - observed[i-1].time >= 4400, "full display duration for every item");
  pass("three desktop notifications appear FIFO for full duration while launcher minimized");
  const visible = execFileSync("powershell", ["-NoProfile", "-Command", `
    Add-Type -TypeDefinition '${nativeCode}'; $items=[System.Collections.Generic.List[bool]]::new();
    [StarBoxQA]::EnumWindows({param($h,$p) $ownerId=0; [void][StarBoxQA]::GetWindowThreadProcessId($h,[ref]$ownerId);
      if($ownerId -eq ${child.pid}) { $title=[System.Text.StringBuilder]::new(256); [void][StarBoxQA]::GetWindowText($h,$title,256);
        if($title.ToString() -eq 'StarBox 成就通知') {$items.Add([StarBoxQA]::IsWindowVisible($h))} }; return $true
    },[IntPtr]::Zero) | Out-Null; if($items.Contains($true)) {Write-Output 'visible'}
  `], {windowsHide:true,encoding:"utf8"});
  assert.equal(visible.trim(), "visible", "native window must actually be visible, not just rendered in a hidden WebView");
  const shot = await overlay.send("Page.captureScreenshot", { format: "png" });
  await mkdir(".qa", { recursive: true });
  await writeFile(".qa/desktop-achievement.png", Buffer.from(shot.data, "base64"));
  await waitFor(async () => (await invoke("get_diagnostic_status")).queuedNotifications === 0, "queue drain");
  await waitFor(() => overlay.evaluate('!document.querySelector(".desktop-achievement")'), "overlay hidden after final notice");
  pass("queue drains and overlay clears");
  await invoke("save_settings", { patch: { achievementOverlay: false } });
  await invoke("test_achievement_notifications");
  await waitFor(() => main.evaluate('document.querySelector(".toast.is-ach .toast-t")?.textContent === "测试成就 1 / 3"'), "inline mode");
  assert.equal(await overlay.evaluate('!!document.querySelector(".desktop-achievement")'), false);
  pass("disabling desktop layer selects inline notification path");
  await invoke("save_settings", { patch: { achievementNotifications: false } });
  await waitFor(async () => (await invoke("get_diagnostic_status")).queuedNotifications === 0, "disabled queue cleanup");
  pass("disabling notifications drains queued native delivery");
  const sentinel = "key=abcdef1234567890abcdef1234567890&steamid=76561198012345678 token=private-test-token\nD:\\Private Game\\save.dat";
  await invoke("report_client_diagnostic", { level: "error", message: sentinel });
  await invoke("report_client_diagnostic", { level: "error", message: sentinel });
  const output = await invoke("export_diagnostics", { parentDir: scratch });
  const files = await readdir(output);
  assert.ok(files.includes("report.json"));
  assert.ok(!files.some((name) => /\.db$|\.sqlite|\.exe$/i.test(name)));
  const records = [];
  for (const name of files.filter((name) => name.endsWith(".jsonl"))) {
    const text = await readFile(path.join(output, name), "utf8");
    for (const secret of ["abcdef1234567890abcdef1234567890", "76561198012345678", "private-test-token", "Private Game"]) assert.ok(!text.includes(secret));
    records.push(...text.trim().split("\n").filter(Boolean).map((line) => JSON.parse(line)));
  }
  assert.equal(records.filter((record) => record.category === "frontend" && record.message.includes("<redacted>")).length, 1);
  assert.ok(records.filter((record) => record.category === "notification.display" && record.message.includes("target=desktop")).length >= 3);
  pass("export includes events, masks secrets, throttles duplicates and excludes DB/saves");
  await main.send("Page.reload");
  await waitFor(() => main.evaluate('!!document.querySelector(".rail")'), "reloaded launcher");
  await main.evaluate('location.hash = "?dialog=settings"');
  await waitFor(() => main.evaluate('!!document.querySelector(".settings-nav")'), "settings dialog");
  for (const [label, name] of [["成就通知", "notifications"], ["诊断日志", "diagnostics"]]) {
    await main.evaluate(`Array.from(document.querySelectorAll('.settings-nav-item')).find(button => button.querySelector('.lbl')?.textContent === '${label}').click()`);
    await sleep(200);
    for (const [width, height] of [[1440, 900], [900, 600]]) {
      await main.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
      await sleep(100);
      const fits = await main.evaluate(`(() => { const content=document.querySelector('.settings-content'); return { width:content.clientWidth, scroll:content.scrollWidth }; })()`);
      assert.ok(fits.scroll <= fits.width + 1, `${label} must not overflow horizontally at ${width}x${height}: ${JSON.stringify(fits)}`);
      const screenshot = await main.send("Page.captureScreenshot", { format:"png" });
      await writeFile(`.qa/desktop-${name}-${width}.png`, Buffer.from(screenshot.data, "base64"));
    }
    if (name === "notifications") {
      assert.equal(await main.evaluate('document.querySelector(".settings-content [role=switch]").getAttribute("aria-checked")'), "false");
      assert.ok(await main.evaluate('document.querySelector("[data-overlay-compatibility]").textContent.includes("独占全屏")'));
    } else {
      assert.ok(await main.evaluate('document.querySelector(".diagnostic-status").textContent.includes("已就绪")'));
    }
    pass(`${label} panel loads, persists settings and fits normal/minimum window sizes`);
  }
  // Run a harmless sleep process as a local-game fixture; all DB/files stay under scratch.
  const { DatabaseSync } = await import("node:sqlite");
  fixtureDb = new DatabaseSync(path.join(scratch, "roaming", "StarBox", "starbox.db"));
  fixtureDb.exec("PRAGMA busy_timeout=5000");
  const gameId = "scan-cache-qa";
  const appid = 999999991;
  const gameRoot = path.join(scratch, "cache-game");
  await mkdir(gameRoot);
  const sleepExe = path.join(process.env.SystemRoot ?? "C:\\Windows", "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
  assert.ok(existsSync(sleepExe));
  const sleepArgs = '-NoProfile -NonInteractive -Command "Start-Sleep -Seconds 60"';
  fixtureDb.prepare("INSERT INTO games (id,title,appid,platform,exe_path,work_dir,args,added_at) VALUES (?,?,?,'local',?,?,?,?)")
    .run(gameId, "Scan-cache test fixture (not a game)", appid, sleepExe, gameRoot, sleepArgs, new Date().toISOString());
  const beforeCache = (await invoke("get_diagnostic_status")).localAchievementCache;
  assert.ok(beforeCache);
  const launched = await invoke("launch_game", { gameId });
  assert.ok(launched.pid > 0);
  stopFixture = () => invoke("stop_game", { gameId });
  await sleep(3200);
  const cachedMissing = (await invoke("get_diagnostic_status")).localAchievementCache;
  assert.equal(cachedMissing.directoryScans - beforeCache.directoryScans, 1, "baseline plus three live polls must perform just one missing-directory scan");
  assert.equal(cachedMissing.fileParses - beforeCache.fileParses, 0, "absent files must not be opened/parsed");
  assert.ok(cachedMissing.readCacheHits > beforeCache.readCacheHits);
  pass("live one-second watcher reuses negative discovery/file caches instead of rescanning");

  const settingsFolder = path.join(gameRoot, "steam_settings");
  await mkdir(settingsFolder);
  await writeFile(path.join(settingsFolder, "achievements.json"), JSON.stringify([
    { name: "CACHE_UNLOCK_1", displayName: "Cache test 1", description: "fixture" },
    { name: "CACHE_UNLOCK_2", displayName: "Cache test 2", description: "fixture" },
  ]));
  const stateFolder = path.join(scratch, "roaming", "GSE Saves", String(appid));
  await mkdir(stateFolder, { recursive: true });
  const statePath = path.join(stateFolder, "achievements.json");
  await writeFile(statePath, JSON.stringify({ CACHE_UNLOCK_1: false, CACHE_UNLOCK_2: false }));
  await waitFor(async () => fixtureDb.prepare("SELECT COUNT(*) AS n FROM achievements WHERE game_id=?").get(gameId).n === 2, "new definition/state files during cooldown", 6000);
  const imported = (await invoke("get_diagnostic_status")).localAchievementCache;
  assert.equal(imported.directoryScans - cachedMissing.directoryScans, 1);
  assert.equal(imported.fileParses - cachedMissing.fileParses, 2, "definitions and initial state parsed exactly once");
  await sleep(3100);
  const stable = (await invoke("get_diagnostic_status")).localAchievementCache;
  assert.equal(stable.directoryScans, imported.directoryScans);
  assert.equal(stable.fileParses, imported.fileParses);
  pass("new files bypass negative cooldown, then unchanged files are not reparsed on live ticks");

  await writeFile(statePath, JSON.stringify({ CACHE_UNLOCK_1: true, CACHE_UNLOCK_2: false }));
  await waitFor(async () => fixtureDb.prepare("SELECT unlocked FROM achievements WHERE game_id=? AND api_name='CACHE_UNLOCK_1'").get(gameId)?.unlocked === 1, "changed state unlock recorded", 6000);
  const changed = (await invoke("get_diagnostic_status")).localAchievementCache;
  assert.equal(changed.fileParses - stable.fileParses, 1);
  assert.equal(changed.directoryScans, stable.directoryScans);
  assert.equal(fixtureDb.prepare("SELECT unlocked FROM achievements WHERE game_id=? AND api_name='CACHE_UNLOCK_2'").get(gameId).unlocked, 0);
  pass("file changes still unlock the correct achievement promptly, without directory traversal");

  const manual = await invoke("sync_achievements", { gameId, mode: "local" });
  assert.equal(manual.unlocked, 1);
  const forced = (await invoke("get_diagnostic_status")).localAchievementCache;
  assert.equal(forced.fileParses - changed.fileParses, 1);
  pass("explicit sync bypasses unchanged-file caching and preserves unlock state");

  const movedRoot = path.join(scratch, "cache-relocated");
  await mkdir(movedRoot);
  await invoke("update_game_paths", { gameId, exePath: sleepExe, workDir: movedRoot, args: sleepArgs });
  await waitFor(async () => (await invoke("get_diagnostic_status")).localAchievementCache.fileParses > forced.fileParses, "path-change invalidation", 6000);
  pass("editing game paths invalidates the live session cache");
  await stopFixture();
  await waitFor(async () => !(await invoke("list_games")).find((game) => game.id === gameId)?.running, "fixture stopped");
  stopFixture = undefined;
  fixtureDb.close(); fixtureDb = undefined;

  execFileSync("powershell", ["-NoProfile", "-Command", `
    Add-Type -TypeDefinition '${nativeCode}';
    [StarBoxQA]::EnumWindows({param($h,$p) $ownerId=0; [void][StarBoxQA]::GetWindowThreadProcessId($h,[ref]$ownerId);
      if($ownerId -eq ${child.pid}) { $title=[System.Text.StringBuilder]::new(256); [void][StarBoxQA]::GetWindowText($h,$title,256);
        if($title.ToString() -like '*StarBox*' -and $title.ToString() -ne 'StarBox 成就通知') {[void][StarBoxQA]::PostMessage($h,16,[IntPtr]::Zero,[IntPtr]::Zero)} }; return $true
    },[IntPtr]::Zero) | Out-Null
  `], {windowsHide:true,encoding:"utf8"});
  await waitFor(async () => child.exitCode !== null, "closing main window exits process and hidden overlay");
  pass("closing main window exits the app instead of leaving an invisible notification process");
  console.log(`All ${passed} packaged desktop checks passed. No real game or real library was used.`);
} finally {
  if (stopFixture) await stopFixture().catch(() => {});
  fixtureDb?.close();
  for (const socket of connections) socket.close();
  if (child && child.exitCode === null) {
    const exited = new Promise((resolve) => child.once("exit", resolve)); child.kill();
    await Promise.race([exited, sleep(3000)]);
  }
  const relative = path.relative(path.resolve(tmpdir()), path.resolve(scratch));
  assert.ok(relative.startsWith("starbox-desktop-qa-") && !relative.includes(path.sep));
  await rm(scratch, { recursive: true, force: true, maxRetries: 25, retryDelay: 300 });
}
