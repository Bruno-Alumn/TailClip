#!/usr/bin/env node
// Opens the web app in Chrome, light and dark, on a phone and on a computer, and looks for what
// a person would notice: text that is hard to read, things that stick out of the page, controls
// too small for a finger, and errors.
//
//     node scripts/web-check.mjs <tailclip-rs> [folder for screenshots]
//
// The hub runs on 127.0.0.1 with folders of its own. Needs Node 22 and Chrome (or CHROME=…).
import { spawn, execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const [hubPath, shots] = process.argv.slice(2).map((p) => resolve(p));
if (!hubPath) { console.error("usage: node scripts/web-check.mjs <tailclip-rs> [folder for screenshots]"); process.exit(2); }
const onPath = (name) => { try { return execFileSync("which", [name], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim(); } catch { return ""; } };
const chrome = [process.env.CHROME, onPath("google-chrome"), onPath("chromium"), "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"].find((p) => p && existsSync(p));
if (!chrome) { console.error("web-check: there is no Chrome. Say where it is with CHROME=…"); process.exit(2); }

const dir = mkdtempSync(join(tmpdir(), "tailclip-web-check-"));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(what, done, ms = 15_000) {
  for (const end = Date.now() + ms; Date.now() < end; await sleep(50)) {
    const r = await done();
    if (r) return r;
  }
  throw new Error(`never happened: ${what}`);
}
const freePort = () => new Promise((give) => { const s = createServer().listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => give(port)); }); });

const running = [];
function start(path, args, options) {
  const p = spawn(path, args, options);
  running.push(p);
  p.on("error", (e) => giveUp(`${path} doesn't start: ${e.message}`));
  return p;
}
function stop() {
  for (const p of running) p.kill("SIGKILL");
  rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
// Whatever is still being waited for, this is the end.
function giveUp(why) {
  console.error(`web-check: ${why}`);
  try { stop(); } finally { process.exit(1); }
}
for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) process.on(signal, () => giveUp("stopped"));
setTimeout(() => giveUp("not done after 3 minutes"), 180_000).unref();

const port = await freePort();
const url = `http://127.0.0.1:${port}`;
async function startHub() {
  const folders = Object.fromEntries(["CONFIG", "DATA", "DOWNLOAD"].map((n) => [`TAILCLIP_${n}_DIR`, join(dir, n)]));
  const hub = start(hubPath, [], { stdio: ["ignore", "ignore", "inherit"], env: { ...process.env, ...folders, XDG_RUNTIME_DIR: dir, TMPDIR: dir, TAILCLIP_HOST: "127.0.0.1", TAILCLIP_PORT: String(port), TAILCLIP_NO_AGENT: "1", TAILCLIP_UPDATE_CHECK: "0", TAILCLIP_AUTO_UPDATE: "0" } });
  await until("the hub answers", () => fetch(url + "/api/health").then((r) => r.ok, () => false));
  return hub;
}

const send = async (device, platform, body, headers) => {
  const token = readFileSync(join(dir, "CONFIG", "token"), "utf8").trim();
  const r = await fetch(url + "/api/clip", { method: "POST", body, headers: { "X-TailClip-Token": token, "X-TailClip-Device": device, "X-TailClip-Platform": platform, ...headers } });
  if (!r.ok) throw new Error(`the hub turned a clip down: ${r.status}`);
};
const text = (device, platform, t) => send(device, platform, JSON.stringify({ text: t }), { "Content-Type": "application/json" });
const file = (device, platform, name, mime, bytes) => send(device, platform, bytes, { "Content-Type": mime, "X-TailClip-Filename": encodeURIComponent(name) });

// ------------------------------------------------------------------------------- the browser

async function startChrome() {
  const p = start(chrome, ["--headless=new", "--remote-debugging-port=0", `--user-data-dir=${join(dir, "chrome")}`, "--no-first-run", "--hide-scrollbars", ...(process.env.CI ? ["--no-sandbox"] : []), "about:blank"], { stdio: ["ignore", "ignore", "pipe"] });
  let said = "";
  p.stderr.on("data", (d) => { said += d; });
  const at = await until("Chrome starts", () => /ws:\/\/\S+/.exec(said)?.[0], 30_000);
  const socket = new WebSocket(at);
  socket.onclose = socket.onerror = () => giveUp("Chrome is gone");
  await new Promise((r) => { socket.onopen = r; });
  const waiting = new Map(), listeners = [];
  let last = 0;
  socket.onmessage = ({ data }) => {
    const m = JSON.parse(data);
    if (!m.id) return listeners.forEach((f) => f(m));
    const [give, fail] = waiting.get(m.id);
    waiting.delete(m.id);
    if (m.error) fail(new Error(m.error.message)); else give(m.result);
  };
  const call = (method, params = {}, sessionId) => new Promise((give, fail) => { waiting.set(++last, [give, fail]); socket.send(JSON.stringify({ id: last, method, params, sessionId })); });
  return { call, listen: (f) => listeners.push(f) };
}

// Runs in the page: what is wrong with how it looks right now.
function look(finger) {
  const wrong = new Set(), page = document.documentElement;
  const canvas = Object.assign(document.createElement("canvas"), { width: 1, height: 1 }).getContext("2d", { willReadFrequently: true });
  const rgba = (css) => { canvas.clearRect(0, 0, 1, 1); canvas.fillStyle = css; canvas.fillRect(0, 0, 1, 1); const d = canvas.getImageData(0, 0, 1, 1).data; return [d[0], d[1], d[2], d[3] / 255]; };
  const over = (a, b) => [0, 1, 2].map((i) => a[i] * a[3] + b[i] * (1 - a[3])).concat(1);
  const light = (c) => { const [r, g, b] = c.map((v) => (v /= 255) <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4); return 0.2126 * r + 0.7152 * g + 0.0722 * b; };
  const name = (e) => `<${e.tagName.toLowerCase()}${e.id ? "#" + e.id : e.classList[0] ? "." + e.classList[0] : ""}>`;
  const behind = (e) => {
    const layers = [];
    for (; e; e = e.parentElement) {
      const c = rgba(getComputedStyle(e).backgroundColor);
      layers.push(c);
      if (c[3] === 1) break;
    }
    return layers.reduceRight((below, c) => over(c, below), rgba("Canvas"));
  };
  const top = document.querySelector("dialog[open]") ?? document.body;
  const seen = (e) => e.checkVisibility({ opacityProperty: true, visibilityProperty: true }) && !e.closest(".sr-only") && e.getClientRects().length > 0;
  if (page.scrollWidth > page.clientWidth) wrong.add(`the page is ${page.scrollWidth} px wide on a screen of ${page.clientWidth}`);
  for (const e of top.querySelectorAll("*")) {
    if (e.closest("svg") || !seen(e)) continue;
    const s = getComputedStyle(e), box = e.getBoundingClientRect();
    const says = [...e.childNodes].some((n) => n.nodeType === 3 && n.data.trim()) || (e.matches("input, textarea") && (e.value || e.placeholder));
    if (says && !e.matches(":disabled")) {
      const empty = e.matches("input, textarea") && !e.value;
      let faint = 1;
      for (let p = e; p; p = p.parentElement) faint *= Number(getComputedStyle(p).opacity);
      const back = behind(e), ink = rgba(empty ? getComputedStyle(e, "::placeholder").color : s.color);
      ink[3] *= faint;
      const [a, b] = [light(over(ink, back)), light(back)], contrast = (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
      const px = parseFloat(s.fontSize), needs = px >= 24 || (px >= 18.66 && s.fontWeight >= 700) ? 3 : 4.5;
      if (contrast < needs) wrong.add(`${name(e)} “${(e.value || e.placeholder || e.textContent).trim().slice(0, 30)}” has a contrast of ${contrast.toFixed(2)}`);
    }
    const scrolls = (() => { for (let p = e.parentElement; p; p = p.parentElement) if (/auto|scroll|hidden|clip/.test(getComputedStyle(p).overflowX)) return true; return false; })();
    if (!scrolls && box.width && (box.right > page.clientWidth + 1 || box.left < -1)) wrong.add(`${name(e)} sticks out of the page`);
    if (s.overflowX !== "visible" && s.textOverflow !== "ellipsis" && e.scrollWidth > e.clientWidth + 1) wrong.add(`what is in ${name(e)} is ${e.scrollWidth} px wide and has ${e.clientWidth}`);
    if (e.matches("[role=tab][aria-selected=true]") && light(behind(e)) <= light(behind(e.parentElement))) wrong.add(`${name(e)} is the chosen tab, but not the bright one`);
    if (finger && e.matches("button, a.btn, [role=tab], input:not([type=file]), textarea") && (box.height < 24 || box.width < 24)) wrong.add(`${name(e)} “${(e.ariaLabel || e.textContent).trim().slice(0, 30)}” is ${Math.round(box.width)} × ${Math.round(box.height)} px, too small for a finger`);
    if (e.matches("button, a, input:not([type=file]), textarea") && !(e.ariaLabel || e.textContent.trim() || e.labels?.length || e.title || e.getAttribute("aria-labelledby"))) wrong.add(`${name(e)} has no name for a screen reader`);
  }
  return [...wrong];
}

let bad = 0;
const say = (where, what) => { bad++; console.log(`${process.env.CI ? "::error::" : ""}web-check: ${where}: ${what}`); };

async function open(browser, { mode, screen, path = "/" }) {
  const [width, height, phone] = { phone: [360, 740, true], computer: [1180, 860, false] }[screen];
  const { browserContextId } = await browser.call("Target.createBrowserContext");
  const { targetId } = await browser.call("Target.createTarget", { url: "about:blank", browserContextId });
  const { sessionId } = await browser.call("Target.attachToTarget", { targetId, flatten: true });
  const call = (method, params) => browser.call(method, params, sessionId);
  const where = `${screen}, ${mode}`;
  browser.listen(({ sessionId: from, method, params: { exceptionDetails: thrown, type, args, entry } }) => {
    if (from !== sessionId) return;
    if (method === "Runtime.exceptionThrown") say(where, thrown.exception?.description ?? thrown.text);
    if (method === "Runtime.consoleAPICalled" && type === "error") say(where, args.map((a) => a.description ?? a.value).join(" "));
    // The wrong token is turned down, and the hub goes away for a moment: both are meant to happen.
    if (method === "Log.entryAdded" && entry.level === "error" && !/status of 401|net::ERR_/.test(entry.text)) say(where, `${entry.text} ${entry.url ?? ""}`);
  });
  await call("Runtime.enable");
  await call("Log.enable");
  await call("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: phone ? 2 : 1, mobile: phone });
  await call("Emulation.setTouchEmulationEnabled", { enabled: phone });
  await call("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: mode }, { name: "prefers-reduced-motion", value: "reduce" }] });
  await call("Page.navigate", { url: url + path });
  const run = async (js) => {
    const r = await call("Runtime.evaluate", { expression: js, awaitPromise: true, returnByValue: true, userGesture: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text);
    return r.result.value;
  };
  return {
    run,
    shows: (what, js) => until(`${where}: ${what}`, () => run(js).catch(() => false)),
    async check(name) {
      await sleep(400); // Pictures, and what moves in.
      for (const w of await run(`(${look})(${phone})`)) say(`${where}, ${name}`, w);
      if (!shots) return;
      mkdirSync(shots, { recursive: true });
      const { data } = await call("Page.captureScreenshot", { format: "png" });
      writeFileSync(join(shots, `web ${name}, ${screen}, ${mode}.png`), Buffer.from(data, "base64"));
    },
    close: () => browser.call("Target.disposeBrowserContext", { browserContextId }),
  };
}

const visible = (selector) => `document.querySelector(${JSON.stringify(selector)})?.checkVisibility()`;
const everywhere = (f) => Promise.all(["light", "dark"].flatMap((mode) => ["phone", "computer"].map((screen) => f({ mode, screen }))));

try {
  let hub = await startHub();
  const browser = await startChrome();
  const path = "/?token=" + encodeURIComponent(readFileSync(join(dir, "CONFIG", "token"), "utf8").trim());

  await everywhere(async (o) => {
    const p = await open(browser, o);
    await p.shows("the sign-in", visible("#login"));
    await p.check("sign-in");
    await p.run(`document.querySelector("#token").value = "wrong"; document.querySelector("#loginForm").requestSubmit()`);
    await p.shows("that the token is wrong", visible("#loginError"));
    await p.check("sign-in failed");
    await p.close();
    const e = await open(browser, { ...o, path });
    await e.shows("that there is nothing yet", visible("#empty"));
    await e.check("empty");
    await e.close();
  });

  const icon = readFileSync(new URL("../web/icons/icon-192.png", import.meta.url));
  await text("Desk", "windows", "https://example.com/a/rather/long/path/to/a/page?with=a&query=that-goes-on-and-on-and-on-without-any-place-to-break");
  await text("Phone", "android", "Bring the blue folder on Friday, please.\nAnd the keys.");
  await text("Phone", "android", "שלום");
  await file("Laptop", "macos", "holiday.png", "image/png", icon);
  await file("A computer with quite a long name in the basement", "linux", "The quarterly numbers, final version with comments from everyone (2).pdf", "application/pdf", "%PDF-1.4 not really");
  await text("Laptop", "macos", "A longer text that is cut off somewhere sensible. ".repeat(30));

  const pages = await everywhere(async (o) => {
    const p = await open(browser, { ...o, path });
    await p.shows("the clips", `document.querySelectorAll("#earlier img, #earlier .row-main").length > 0`);
    await p.check("clips");
    await p.run(`const d = document.querySelector("#draft"); d.value = "Something new"; d.dispatchEvent(new Event("input", { bubbles: true })); window.scrollTo(0, document.body.scrollHeight)`);
    await p.check("clips, further down");
    const row = `[...document.querySelectorAll("#earlier .item")].find((e) => e.textContent.includes("שלום"))`;
    await p.run(`${row}.querySelector(".row-main").click()`);
    await p.shows("the whole text", `!!${row}.querySelector(".row-text")`);
    await p.run(`${row}.scrollIntoView({ block: "center" })`);
    const gap = await p.run(`(() => { const t = ${row}.querySelector(".row-text"), r = document.createRange(); r.selectNodeContents(t); return t.getBoundingClientRect().right - r.getBoundingClientRect().right; })()`);
    if (gap > 2) say(`${o.screen}, ${o.mode}`, `an opened Hebrew text ends ${Math.round(gap)} px from the right`);
    await p.check("an opened text");
    await p.run(`${row}.querySelector(".row-main").click()`);
    await p.run(`window.scrollTo(0, 0); document.querySelector("#devicesBtn").click()`);
    await p.shows("the devices", `document.querySelector("#devices").open`);
    await p.check("devices");
    for (const tab of ["win", "phone"]) {
      await p.run(`document.querySelector("#tab-${tab}").click(); document.querySelector("#addTitle").scrollIntoView()`);
      await p.check(`add a device, ${tab}`);
    }
    await p.run(`document.querySelector("#devices").close()`);
    return p;
  });

  // The hub goes away and comes back.
  hub.kill("SIGKILL");
  await Promise.all(pages.map(async (p) => { await p.shows("that the hub is gone", visible("#offline")); await p.check("no hub"); }));
  hub = await startHub();
  await Promise.all(pages.map((p) => p.shows("that the hub is back", `!${visible("#offline")}`)));
} catch (e) {
  say("stopped", e.message);
} finally {
  stop();
}
console.log("web-check: " + (bad ? `${bad} wrong` : "all ok"));
process.exit(bad ? 1 : 0);
