// Real browser hit-testing: CSS overlays cannot be caught by JSX-only unit tests.
// Requires Node.js with WebSocket support and a Chromium browser (or STARBOX_QA_BROWSER).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const root = fileURLToPath(new URL("../", import.meta.url));
const browserPath = [
  process.env.STARBOX_QA_BROWSER,
  "C:/Program Files/Google/Chrome/Application/chrome.exe",
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
].find((candidate) => candidate && existsSync(candidate));
assert.ok(browserPath, "Set STARBOX_QA_BROWSER to a Chromium executable.");
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const profile = await mkdtemp(path.join(tmpdir(), "starbox-card-"));
const server = await createServer({ root, server: { host: "127.0.0.1", port: 0, open: false } });
let browser;
let socket;
const pending = new Map();
let seq = 0;
let passed = 0;

async function waitUntil(read, label) {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    try {
      const value = await read();
      if (value) return value;
    } catch {
      // Startup/navigation may not have created the file or execution context yet.
    }
    await sleep(100);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

function send(method, params = {}) {
  return new Promise((resolve, reject) => {
    const id = ++seq;
    const timeout = setTimeout(() => {
      pending.delete(id);
      reject(new Error(`CDP timeout: ${method}`));
    }, 15_000);
    pending.set(id, {
      resolve: (value) => { clearTimeout(timeout); resolve(value); },
      reject: (error) => { clearTimeout(timeout); reject(error); },
    });
    socket.send(JSON.stringify({ id, method, params }));
  });
}

async function evaluate(expression) {
  const result = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
  return result.result.value;
}

async function click(x, y, button = "left") {
  await send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
  await sleep(200); // Let the cover hover transform settle before hit-testing.
  await send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button, clickCount: 1 });
  await send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button, clickCount: 1 });
  await sleep(50);
}

async function expectCalls(label, expected) {
  assert.deepEqual(await evaluate("window.__cardQA.calls.splice(0)"), expected, label);
  console.log(`PASS ${++passed}: ${label}`);
}

async function press(key, code, virtualKeyCode, modifiers = 0) {
  const params = { key, code, windowsVirtualKeyCode: virtualKeyCode, nativeVirtualKeyCode: virtualKeyCode, modifiers };
  const text = key === "Enter" ? "\r" : key === " " ? " " : undefined;
  await send("Input.dispatchKeyEvent", { ...params, type: "keyDown", text });
  await send("Input.dispatchKeyEvent", { ...params, type: "keyUp" });
  await sleep(50);
}

try {
  await server.listen();
  const address = server.httpServer.address();
  assert.ok(address && typeof address !== "string");
  browser = spawn(browserPath, [
    "--headless=new", "--disable-gpu", "--no-first-run", "--no-default-browser-check",
    "--remote-debugging-port=0", `--user-data-dir=${profile}`, "about:blank",
  ], { windowsHide: true, stdio: "ignore" });
  let spawnError;
  browser.on("error", (error) => { spawnError = error; });
  const port = await waitUntil(async () => {
    if (spawnError) throw spawnError;
    return Number((await readFile(path.join(profile, "DevToolsActivePort"), "utf8")).split("\n")[0]);
  }, "Chromium debugging port");
  const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  const target = targets.find((item) => item.type === "page");
  assert.ok(target, "Chromium page target");
  socket = new WebSocket(target.webSocketDebuggerUrl);
  socket.addEventListener("message", (event) => {
    const message = JSON.parse(event.data);
    const request = pending.get(message.id);
    if (!request) return;
    pending.delete(message.id);
    if (message.error) request.reject(new Error(message.error.message));
    else request.resolve(message.result);
  });
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  await send("Page.enable");
  await send("Page.navigate", { url: `http://127.0.0.1:${address.port}/` });
  await waitUntil(() => evaluate('document.querySelector("[data-game-card]") !== null'), "game wall");
  await evaluate(`(async () => {
    const { useApp } = await import('/src/stores/app.ts');
    window.__cardQA = { useApp, originalSelect: useApp.getState().select, calls: [] };
    const game = { ...useApp.getState().games[0], id: 'card-qa-game', title: 'Card interaction fixture',
      titleEn: null, platform: 'local', coverPath: null, bannerPath: null, running: false,
      favorite: false, hidden: false, achTotal: 10, achUnlocked: 2, tags: [] };
    useApp.setState({ games: [game], sessions: {}, selectedId: null, query: '', platform: 'all',
      view: 'all', viewMode: 'grid', cardSize: 'standard',
      select: (id) => window.__cardQA.calls.push(['select', id]),
      launch: async (id) => { window.__cardQA.calls.push(['launch', id]); return { ok: true }; } });
  })()`);
  const card = '[data-game-card="card-qa-game"]';
  await waitUntil(() => evaluate(`!!document.querySelector('${card}')`), "test card");

  for (const [width, height, size] of [[1440, 900, "standard"], [900, 600, "standard"], [1440, 900, "large"]]) {
    await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    await evaluate(`window.__cardQA.useApp.setState({ cardSize: '${size}' }); document.querySelector('${card}').scrollIntoView({ block: 'center' });`);
    await sleep(250);
    const box = await evaluate(`(() => { const r = document.querySelector('${card} .cover').getBoundingClientRect(); return { x:r.x, y:r.y, w:r.width, h:r.height }; })()`);
    for (const [label, fx, fy] of [["top-left", .15, .15], ["top-right", .85, .15], ["left-center", .15, .5], ["bottom-right", .85, .85]]) {
      await click(box.x + box.w * fx, box.y + box.h * fy);
      await expectCalls(`${width}x${height} ${size} ${label} opens details, never launches`, [["select", "card-qa-game"]]);
    }
    const button = await evaluate(`(() => { const b = document.querySelector('${card} .play-hint'); const r = b.getBoundingClientRect(); return { tag:b.tagName, w:r.width, h:r.height, x:r.x+r.width/2, y:r.y+r.height/2 }; })()`);
    assert.equal(button.tag, "BUTTON", "play control is a native button");
    assert.ok(button.w <= 41 && button.h <= 41, "launch hit area stays inside the visible 40px button");
    await click(button.x, button.y);
    await expectCalls(`${width}x${height} ${size} play button launches exactly once, never selects`, [["launch", "card-qa-game"]]);
  }

  await evaluate(`document.activeElement?.blur()`);
  await send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 0, y: 0 });
  await evaluate(`document.querySelector('${card}').focus()`);
  await sleep(200);
  assert.equal(await evaluate(`getComputedStyle(document.querySelector('${card} .play-hint')).opacity`), "1", "keyboard focus reveals play control");
  await press("Enter", "Enter", 13);
  await expectCalls("card Enter opens details", [["select", "card-qa-game"]]);
  await press("Enter", "Enter", 13, 2);
  await expectCalls("card Ctrl+Enter keeps the launch shortcut", [["launch", "card-qa-game"]]);
  await press("Tab", "Tab", 9);
  assert.equal(await evaluate(`document.activeElement === document.querySelector('${card} .play-hint')`), true, "play button is reachable by Tab");
  await press("Enter", "Enter", 13);
  await expectCalls("play button Enter launches once without selecting", [["launch", "card-qa-game"]]);
  await press(" ", "Space", 32);
  await expectCalls("play button Space launches once without selecting", [["launch", "card-qa-game"]]);

  await evaluate(`window.__cardQA.useApp.setState(s => ({ games: s.games.map(g => ({ ...g,
    coverPath: 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="200" height="300"><rect width="200" height="300" fill="slateblue"/></svg>') })) }))`);
  await sleep(100);
  const imageBox = await evaluate(`(() => { const r = document.querySelector('${card} .cover').getBoundingClientRect(); return { x:r.x, y:r.y, w:r.width, h:r.height }; })()`);
  await click(imageBox.x + imageBox.w * .85, imageBox.y + imageBox.h * .25);
  await expectCalls("actual cover image opens details without launching", [["select", "card-qa-game"]]);
  const footer = await evaluate(`(() => { const r = document.querySelector('${card} .card-meta').getBoundingClientRect(); return { x:r.x+r.width/2, y:r.y+r.height/2 }; })()`);
  await click(footer.x, footer.y);
  await expectCalls("card footer opens details without launching", [["select", "card-qa-game"]]);

  // The running-state action must still use the same isolated button.
  await evaluate(`window.__cardQA.useApp.setState(s => ({ games: s.games.map(g => ({ ...g, running: true })) }))`);
  await sleep(100);
  const button = await evaluate(`(() => { const r = document.querySelector('${card} .play-hint').getBoundingClientRect(); return { x:r.x+r.width/2, y:r.y+r.height/2 }; })()`);
  await click(button.x, button.y);
  await expectCalls("running game's play button uses launch/refocus exactly once", [["launch", "card-qa-game"]]);
  await click(button.x, button.y, "right");
  await expectCalls("right-click never launches or selects", []);
  await press("Escape", "Escape", 27);
  const shot = await send("Page.captureScreenshot", { format: "png" });
  await mkdir(path.join(root, ".qa"), { recursive: true });
  await writeFile(path.join(root, ".qa", "card-click-fixed.png"), Buffer.from(shot.data, "base64"));
  await evaluate(`window.__cardQA.useApp.setState({ select: (id) => {
    window.__cardQA.calls.push(['select', id]); window.__cardQA.originalSelect(id);
  } })`);
  const finalBox = await evaluate(`(() => { const r = document.querySelector('${card} .cover').getBoundingClientRect(); return { x:r.x+r.width*.85, y:r.y+r.height*.25 }; })()`);
  await click(finalBox.x, finalBox.y);
  await waitUntil(() => evaluate('!!document.querySelector(".game-view")'), "actual game detail view");
  assert.equal(await evaluate('window.__cardQA.useApp.getState().selectedId'), "card-qa-game");
  await expectCalls("cover click navigates to the real detail view without launching", [["select", "card-qa-game"]]);
  console.log(`All ${passed} real-browser interaction checks passed. No real game was launched.`);
} finally {
  for (const request of pending.values()) request.reject(new Error("QA cleanup"));
  pending.clear();
  socket?.close();
  if (browser && browser.exitCode === null) {
    const exited = new Promise((resolve) => browser.once("exit", resolve));
    browser.kill();
    await Promise.race([exited, sleep(3000)]);
  }
  await server.close();
  // Only remove the exact, uniquely-created profile inside the system temp directory.
  const relative = path.relative(path.resolve(tmpdir()), path.resolve(profile));
  assert.ok(relative.startsWith("starbox-card-") && !relative.includes(path.sep));
  await rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}
