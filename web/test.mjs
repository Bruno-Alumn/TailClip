// Checks what index.html does with the hub's events, with stand-ins for the browser.
// Run by `cargo test` in hub-rust/, or by hand: node web/test.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const html = readFileSync(new URL("./index.html", import.meta.url), "utf8");
const script = /<script>\n([\s\S]*?)<\/script>/.exec(html)[1];
const settle = () => new Promise((r) => setTimeout(r, 5));

// Takes any property, call or assignment, and keeps what was assigned.
function anything() {
  const kept = { dataset: {}, hidden: false, [Symbol.iterator]: () => [][Symbol.iterator]() };
  return new Proxy(function () {}, {
    get: (_, k) => (k in kept ? kept[k] : k === Symbol.toPrimitive ? () => "" : k === "then" ? undefined : (kept[k] = anything())),
    set: (_, k, v) => { kept[k] = v; return true; },
    apply: () => anything(),
    construct: () => anything(),
  });
}

// Opens the page. `history` holds the answers still to be given to /api/history, in order.
async function open({ pageVersion = "1.0.0", hubVersion = "1.0.0", items = [], storage = () => ({ getItem: () => null, setItem() {} }) } = {}) {
  const page = { reloads: 0, history: [], sources: [], draft: { value: "", addEventListener() {}, focus() {} }, later: 0, answer: null, on: {} };
  class EventSource {
    static OPEN = 1;
    static CLOSED = 2;
    constructor() { this.on = {}; this.readyState = 0; page.sources.push(this); }
    addEventListener(name, f) { this.on[name] = f; }
    close() {}
    say(name, data) { this.readyState = 1; this.on[name]({ data: JSON.stringify(data) }); }
  }
  const reply = (body) => ({ status: 200, ok: true, json: async () => body });
  const elements = { "#draft": page.draft };
  const world = {
    console, setTimeout, clearTimeout, setInterval(f) { page.tick = f; }, URL, Intl, EventSource,
    requestAnimationFrame() {}, addEventListener() {},
    matchMedia: () => ({ matches: true }),
    Date: class extends Date { static now() { return Date.now() + page.later; } },
    get localStorage() { return storage(); },
    location: { reload() { page.reloads++; } },
    navigator: { userAgent: "Linux", maxTouchPoints: 0 },
    HTMLDialogElement: { prototype: { closedBy: "" } },
    document: { querySelector: (s) => (elements[s] ??= anything()), querySelectorAll: () => [], addEventListener(name, f) { page.on[name] = f; }, createElement: () => anything(), execCommand: () => true },
    fetch: (path) => path === "/api/info"
      ? Promise.resolve(reply({ url: "", pair_url: "http://x/?token=t", peers: [], version: hubVersion }))
      : path === "/api/clip" ? new Promise((give) => { page.answer = () => give(reply({})); if (!page.slow) page.answer(); })
      : path.startsWith("/api/files/") ? Promise.resolve({ ok: true, blob: async () => "picture" })
      : new Promise((give) => page.history.push((list) => give(reply({ items: list })))),
  };
  world.window = world;
  vm.runInNewContext(script.replace("__HUB_VERSION__", pageVersion) + "\n;globalThis.shown = () => state.items.map((x) => x.id);", world);
  page.history.shift()(items);
  await settle();
  page.hub = page.sources[0];
  Object.assign(page, { elements, send: () => world.send(), copy: (text) => world.copyText(text), world });
  page.shown = () => [...world.shown()];
  return page;
}
const clip = (id) => ({ id, kind: "text", text: id, device: "d", platform: "web", created_at: "2026-01-01T00:00:00Z" });

// The page is from before an update, although everything the hub says is from after it.
let page = await open({ pageVersion: "1.0.0", hubVersion: "1.1.0" });
page.hub.say("hello", { version: "1.1.0", ids: [] });
assert.equal(page.reloads, 1, "an old page stayed");
page = await open();
page.hub.say("hello", { version: "1.0.0", ids: [] });
assert.equal(page.reloads, 0, "the right page was loaded again");
// An older hub leaves the page's version open: then what counts is the hub it started with.
page = await open({ pageVersion: "__HUB_VERSION__" });
page.hub.say("hello", { version: "1.0.0", ids: [] });
assert.equal(page.reloads, 0, "an older hub's page is loaded over and over");
page.hub.say("hello", { version: "1.1.0", ids: [] });
assert.equal(page.reloads, 1);
// What someone was typing isn't thrown away: the new page comes once it is sent.
page = await open();
page.draft.value = "half a sentence";
page.hub.say("hello", { version: "1.1.0", ids: [] });
assert.deepEqual([page.reloads, page.draft.value], [0, "half a sentence"], "a draft was lost in an update");
await page.send();
assert.equal(page.reloads, 1);
// Nor is a text that is on its way to the hub: loading the page again would stop it.
page = await open();
page.slow = true;
page.draft.value = "on its way";
const sent = page.send();
await settle();
page.hub.say("hello", { version: "1.1.0", ids: [] });
assert.equal(page.reloads, 0, "a text was cut off while it was being sent");
page.answer();
await sent;
assert.equal(page.reloads, 1);
// A draft that is deleted, or a file that is no longer wanted, doesn't keep the old page for ever.
page = await open();
page.draft.value = "never mind";
page.hub.say("hello", { version: "1.1.0", ids: [] });
page.tick();
assert.equal(page.reloads, 0);
page.draft.value = "";
page.tick();
assert.equal(page.reloads, 1, "the old page stayed after its draft was deleted");
// But not while the hub is away: the browser's error page would take its place.
page = await open();
page.draft.value = "never mind";
page.hub.say("hello", { version: "1.1.0", ids: [] });
page.draft.value = "";
page.hub.readyState = 0;
page.tick();
assert.equal(page.reloads, 0, "loaded again without a hub to load it from");
page.hub.say("hello", { version: "1.1.0", ids: [] });
assert.equal(page.reloads, 1);

// The arrow keys scroll an open row. With Cmd they go to the end of the page, as everywhere.
const line = { scrollTop: 0, clientHeight: 300 };
const row = { closest: () => row, querySelector: () => line };
const press = (more) => page.on.keydown({ target: row, key: "ArrowDown", preventDefault() {}, ...more });
press({ metaKey: true });
assert.equal(line.scrollTop, 0, "Cmd+Down scrolled the row");
press();
assert.equal(line.scrollTop, 40);

// The computer slept: the old connection may be dead without a word. Otherwise it stays.
page = await open();
page.later = 30_000;
page.tick();
assert.equal(page.sources.length, 1);
page.later += 3_600_000;
page.tick();
assert.equal(page.sources.length, 2, "no new connection after sleep");

// Storage can be off or refused.
for (const storage of [() => null, () => { throw new Error("denied"); }]) {
  page = await open({ storage, items: [clip("a")] });
  assert.deepEqual(page.shown(), ["a"]);
}

// On plain HTTP a copy is made from a field, and with a dialog open only one inside it works.
let inDialog = 0;
page.elements["dialog[open]"] = { append() { inDialog++; } };
assert.equal(await page.copy("curl"), true);
assert.equal(inDialog, 1, "copied from behind the dialog");

// A picture is handed over before it has arrived, but Chrome before 98 only takes one that has.
for (const takesPromises of [true, false]) {
  const copied = [];
  page.world.ClipboardItem = class {
    constructor(data) {
      if (!takesPromises && typeof data["image/png"] !== "string") throw new TypeError("not a Blob");
      this.data = data;
    }
  };
  page.world.navigator.clipboard = { write: async ([item]) => { copied.push(await item.data["image/png"]); } };
  await page.world.copyImage({ id: "a", mime: "image/png" });
  assert.deepEqual(copied, ["picture"]);
}

// Safari 16 and Firefox 115 don't know it, and would show the page without any colours.
assert.ok(!/light-dark\([^)]/.test(html));

// Back after a while: a list it has isn't asked for again, one with something new is.
page = await open({ items: [clip("c"), clip("b"), clip("a")] });
page.hub.say("hello", { version: "1.0.0", ids: ["c", "a"] });
assert.deepEqual(page.shown(), ["c", "a"]);
assert.equal(page.history.length, 0, "the list was asked for without need");
page.hub.say("hello", { version: "1.0.0", ids: ["d", "c", "a"] });
assert.equal(page.history.length, 1);

// What happens while that list is on its way isn't in it, or already is.
page.hub.say("clip", clip("e"));
page.hub.say("clip", clip("f"));
page.hub.say("delete", { id: "c" });
page.history.shift()([clip("e"), clip("d"), clip("c"), clip("a")]);
await settle();
assert.deepEqual(page.shown(), ["f", "e", "d", "a"], "a change was lost while the list was loading");
page.hub.say("hello", { version: "1.0.0", ids: ["g", "f", "e", "d", "a"] });
page.hub.say("clear", {});
page.hub.say("clip", clip("h"));
page.history.shift()([clip("g"), clip("f")]);
await settle();
assert.deepEqual(page.shown(), ["h"]);

// A clip that couldn't be deleted comes back to its place, next to what arrived meanwhile.
const at = (id, day) => ({ ...clip(id), created_at: `2026-01-0${day}T00:00:00Z` });
page = await open({ items: [at("c", 3), at("b", 2), at("a", 1)] });
let fail;
page.world.fetch = () => new Promise((_, no) => { fail = () => no(new Error("no hub")); });
const deleted = page.world.commitDelete("b");
page.hub.say("clip", at("d", 4));
assert.deepEqual(page.shown(), ["d", "c", "a"]);
fail();
await deleted;
assert.deepEqual(page.shown(), ["d", "c", "b", "a"], "a clip was lost with a delete that failed");

// An upload that fails is said aloud, and can be tried again also after signing in.
for (const [status, end] of [[500, "onload"], [401, "onload"], [413, "onload"], [0, "onerror"]]) {
  let xhr;
  page.world.XMLHttpRequest = class { constructor() { xhr = this; this.upload = {}; this.status = status; } open() {} setRequestHeader() {} send() {} };
  const said = [], entry = { file: { name: "report.pdf", type: "", size: 1 } };
  page.world.announce = (what) => said.push(what);
  const over = page.world.upload(entry);
  xhr[end]();
  await over;
  assert.ok(entry.error, `nothing to try again after ${status}`);
  assert.deepEqual(said, [`report.pdf: ${entry.error}`]);
}

// Each file that isn't added is named, and why. What was typed stays.
page = await open();
page.draft.value = "half a sentence";
page.world.URL.createObjectURL = () => "";
page.world.stage([{ name: "empty.txt", size: 0, type: "" }, { name: "film.mov", size: 1e9, type: "" }, { name: "ok.txt", size: 1500, type: "" }]);
assert.equal(page.elements["#composerError"].textContent, "“film.mov” is larger than the hub accepts (250\u00a0MB). “empty.txt” is empty.");
assert.deepEqual([...vm.runInContext("state.staged.map((s) => s.file.name)", page.world)], ["ok.txt"]);
assert.equal(page.draft.value, "half a sentence");
// Sizes count like those in the apps.
assert.deepEqual([1500, 1_840_000_000].map((n) => page.world.fmtSize(n).replace("\u00a0", " ")), ["1.5 KB", "1.8 GB"]);

// The list of files on their way is drawn anew: the keyboard stays on the same button, or the next one.
{
  const doc = page.world.document;
  let buttons = [], focused = null;
  const make = (act, key) => { const one = { dataset: { act, key }, closest: (s) => (s === "#sendingList button" ? one : null), focus() { focused = one; } }; return one; };
  doc.querySelectorAll = (s) => (s === "#sendingList button" ? buttons : []);
  page.draft.focus = () => { focused = "draft"; };
  const redraw = (on, after) => { focused = null; doc.activeElement = on; page.world.keepPlace("#sendingList", () => { buttons = after; doc.activeElement = null; }); return focused; };
  buttons = [make("cancel", "1"), make("cancel", "2")];
  let after = [make("cancel", "1"), make("cancel", "2")];
  assert.equal(redraw(buttons[1], after), after[1], "the focus left the button");
  after = [make("retry", "1"), make("dismiss", "1"), make("cancel", "2")];
  assert.equal(redraw(buttons[0], after), after[0], "it failed: from Stop to Try again");
  after = [make("cancel", "2")];
  assert.equal(redraw(buttons[1], after), after[0], "dismissed: on to the next file");
  assert.equal(redraw(buttons[0], []), "draft", "the last one is gone");
  assert.equal(redraw(null, [make("cancel", "3")]), null, "the focus was somewhere else");
}

// News about an update: the keyboard stays on its button, and what was said isn't said again.
{
  const doc = page.world.document;
  let drawn = 0, focused = null, inside = [];
  const make = (tag) => ({ matches: (s) => s === tag, focus() { focused = tag; } });
  const card = page.elements["#updateCard"] = {
    dataset: {}, contains: (x) => inside.includes(x), focus() { focused = "card"; },
    set innerHTML(html) { drawn++; inside = ["a", "button"].filter((tag) => html.includes(`<${tag} `)).map(make); },
    querySelector: (s) => inside.find((x) => x.matches(s)) ?? null,
  };
  const news = { available: true, can_install: true, latest: "2.0.0", current: "1.0.0", state: "idle", url: "https://example.com" };
  const say = (more, on) => { focused = null; doc.activeElement = inside.find((x) => x.matches(on)); page.world.setUpdate({ ...news, ...more }); return focused; };
  say({});
  assert.equal(say({}, "button"), null);
  assert.equal(drawn, 1, "read out again without anything new");
  assert.equal(say({ latest: "2.0.1" }, "a"), "a", "the link lost the focus");
  assert.equal(say({ state: "installing" }, "button"), "card", "nothing has the focus while it updates");
  doc.activeElement = card; inside.push(card);
  focused = null; card.matches = () => false;
  page.world.setUpdate({ ...news, error: "No space" });
  assert.equal(focused, "button", "it failed: from the card to Try again");
  // A button that is disabled loses the focus.
  page.world.setUpdate({ available: false, state: "checking" });
  assert.equal(page.elements["#checkUpdate"].disabled, false);
  doc.activeElement = null;
}

// A name that no header can hold: that would throw, and the file would be gone without a word.
let asked;
page.world.XMLHttpRequest = class {
  constructor() { this.upload = {}; }
  open(_, path) { asked = path; }
  setRequestHeader(_, value) { assert.match(value, /^[\x20-\x7e]*$/); }
  send() { this.status = 200; this.onload(); }
};
vm.runInContext("myName = 'Bruno’s laptop'", page.world);
await page.world.upload({ file: { name: "Résumé.pdf", type: "", size: 1 } });
assert.equal(asked, `/api/clip?device=${encodeURIComponent("Bruno’s laptop")}`);

// No more clips than the hub has: the files of the others are gone.
page = await open({ items: [clip("b"), clip("a")] });
page.hub.say("hello", { version: "1.0.0", ids: ["b", "a"], keeps: 2 });
page.hub.say("clip", clip("c"));
assert.deepEqual(page.shown(), ["c", "b"]);

// The token has changed: what was typed is still there, also after signing in with the new one.
page = await open();
const answers = page.world.fetch;
page.world.fetch = async (path) => ({ status: path === "/api/login" ? 200 : 401, ok: path === "/api/login" });
page.draft.value = "not sent yet";
await page.send();
assert.equal(page.draft.value, "not sent yet");
page.world.fetch = (path) => (path === "/api/login" ? Promise.resolve({ ok: true }) : answers(path));
const before = page.sources.length;
let typing = 0;
page.draft.focus = () => typing++;
await page.world.signedIn();
assert.deepEqual([page.reloads, page.draft.value, page.sources.length], [0, "not sent yet", before + 1]);
assert.equal(typing, 1, "the keyboard is nowhere after signing in");
page.draft.value = "";
await page.world.signedIn();
assert.equal(page.reloads, 1);
process.exit();
