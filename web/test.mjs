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
async function open({ pageVersion = "1.0.0", hubVersion = "1.0.0", items = [] } = {}) {
  const page = { reloads: 0, history: [], sources: [] };
  class EventSource {
    static CLOSED = 2;
    constructor() { this.on = {}; page.sources.push(this); }
    addEventListener(name, f) { this.on[name] = f; }
    close() {}
    say(name, data) { this.on[name]({ data: JSON.stringify(data) }); }
  }
  const reply = (body) => ({ status: 200, ok: true, json: async () => body });
  const elements = {};
  const world = {
    console, setTimeout, clearTimeout, setInterval() {}, URL, Intl, EventSource,
    requestAnimationFrame() {}, addEventListener() {},
    matchMedia: () => ({ matches: true }),
    localStorage: { getItem: () => null, setItem() {} },
    location: { reload() { page.reloads++; } },
    navigator: { userAgent: "Linux", maxTouchPoints: 0 },
    HTMLDialogElement: { prototype: { closedBy: "" } },
    document: { querySelector: (s) => (elements[s] ??= anything()), querySelectorAll: () => [], addEventListener() {} },
    fetch: (path) => path === "/api/info"
      ? Promise.resolve(reply({ url: "", pair_url: "http://x/?token=t", peers: [], version: hubVersion }))
      : new Promise((give) => page.history.push((list) => give(reply({ items: list })))),
  };
  world.window = world;
  vm.runInNewContext(script.replace("__HUB_VERSION__", pageVersion) + "\n;globalThis.shown = () => state.items.map((x) => x.id);", world);
  page.history.shift()(items);
  await settle();
  page.hub = page.sources[0];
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
process.exit();
