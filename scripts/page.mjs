#!/usr/bin/env node
// Tests the web page in a real browser, with the fake devices. It needs
// Chromium or Chrome, tmux and Node 22 or newer. It installs nothing.
//
//   scripts/page.mjs [DIRECTORY]   test the page, and put pictures there
//   scripts/page.mjs pictures      make the pictures in the README again
//   scripts/page.mjs serve         run the page until Ctrl-C, to try it by hand

import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { networkInterfaces, tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

process.chdir(new URL("..", import.meta.url).pathname);
const PORT = 18204;
const name = "dlna-ctl-page";
const directory = join(tmpdir(), `${name}-${process.getuid()}`);
const isPrivate = (address) => /^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(address);
const address = Object.values(networkInterfaces()).flat().map((i) => i.address).find(isPrivate);
assert(address, "this computer has no private address");
const url = `http://${address}:${PORT}/`;

const player = (...words) =>
  execFileSync("scripts/tui.sh", words, { env: { ...process.env, DLNA_CTL_TUI: name }, encoding: "utf8" });

/** Starts the player again. The first start is a part of `tui.sh service`. */
function startPlayer() {
  const again = spawn("target/debug/dlna-ctld",
    ["--config", `${directory}/fakes.toml`, "--queue-file", `${directory}/queue`],
    { env: { ...process.env, XDG_RUNTIME_DIR: `${directory}/run` }, stdio: "ignore" });
  writeFileSync(`${directory}/service.pid`, String(again.pid));
}

let web = null;
async function startWeb() {
  const environment = { ...process.env, XDG_RUNTIME_DIR: `${directory}/run` };
  web = spawn("target/debug/dlna-ctl-web", ["--config", `${directory}/web.toml`],
    { env: environment, stdio: ["ignore", "ignore", "inherit"] });
  for (let i = 0; i < 100; i++) {
    if (await fetch(url).then(() => true, () => false)) return;
    await sleep(50);
  }
  throw new Error("dlna-ctl-web does not answer");
}
async function endWeb() {
  const ended = new Promise((resolve) => web.once("exit", resolve));
  web.kill();
  await ended;
}

/** The smallest part of the DevTools protocol that the tests need. */
class Browser {
  static async start() {
    const programs = ["chromium", "google-chrome", "google-chrome-stable", "chromium-browser"];
    const program = programs.find((name) => {
      try { return execFileSync("which", [name], { stdio: "pipe" }); } catch { return false; }
    });
    assert(program, "there is no Chromium or Chrome");
    const browser = new Browser();
    browser.profile = mkdtempSync(join(tmpdir(), "dlna-ctl-browser-"));
    browser.process = spawn(program, [
      "--headless=new", "--remote-debugging-port=0", `--user-data-dir=${browser.profile}`,
      "--no-first-run", "--no-default-browser-check", "--disable-background-networking", "about:blank",
      // It must not start the helpers of a desktop.
    ], { stdio: ["ignore", "ignore", "pipe"], env: { ...process.env, DBUS_SESSION_BUS_ADDRESS: "disabled:" } });
    const socket = await new Promise((resolve, reject) => {
      let text = "";
      browser.process.stderr.on("data", (data) => {
        const found = /DevTools listening on (\S+)/.exec((text += data));
        if (found) resolve(found[1]);
      });
      browser.process.once("exit", () => reject(new Error(text)));
    });
    browser.socket = new WebSocket(socket);
    browser.waiting = new Map();
    browser.pages = new Map();
    browser.number = 0;
    browser.socket.onmessage = ({ data }) => {
      const message = JSON.parse(data);
      if (message.id) browser.waiting.get(message.id)(message);
      else browser.pages.get(message.sessionId)?.hear(message);
    };
    await new Promise((resolve) => (browser.socket.onopen = resolve));
    return browser;
  }

  async send(method, params = {}, sessionId = undefined) {
    const id = ++this.number;
    this.socket.send(JSON.stringify({ id, method, params, sessionId }));
    const { result, error } = await new Promise((resolve) => this.waiting.set(id, resolve));
    if (error) throw new Error(`${method}: ${error.message}`);
    return result;
  }

  /** Each page has its own profile, like another phone. */
  async open(width, height, isDark = false) {
    const { browserContextId } = await this.send("Target.createBrowserContext");
    const { targetId } = await this.send("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await this.send("Target.attachToTarget", { targetId, flatten: true });
    const page = new Page(this, sessionId);
    this.pages.set(sessionId, page);
    for (const part of ["Page", "Runtime", "Log", "Network"]) await page.send(`${part}.enable`);
    await page.size(width, height);
    const scheme = { name: "prefers-color-scheme", value: isDark ? "dark" : "light" };
    await page.send("Emulation.setEmulatedMedia", { features: [scheme] });
    await page.send("Page.navigate", { url });
    return page;
  }

  async end() {
    const ended = new Promise((resolve) => this.process.once("exit", resolve));
    await this.send("Browser.close").catch(() => {});
    await ended;
    // This script made the directory.
    rmSync(this.profile, { recursive: true, force: true, maxRetries: 5 });
  }
}

class Page {
  /** Everything in the console that must not be there. */
  problems = [];

  constructor(browser, session) {
    Object.assign(this, { browser, session });
  }

  send(method, params) {
    return this.browser.send(method, params, this.session);
  }

  hear({ method, params }) {
    if (method === "Runtime.exceptionThrown") {
      const { text, exception } = params.exceptionDetails;
      this.problems.push(`${text} ${exception?.description}`);
    }
    if (method === "Runtime.consoleAPICalled") this.problems.push(JSON.stringify(params.args));
    if (method === "Log.entryAdded") this.problems.push(`${params.entry.text} ${params.entry.url ?? ""}`);
    if (method === "Page.javascriptDialogOpening") this.problems.push("a dialog opened");
  }

  size(width, height) {
    const mobile = width < 900;
    return this.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 2, mobile });
  }

  async run(code) {
    const { result, exceptionDetails } =
      await this.send("Runtime.evaluate", { expression: code, awaitPromise: true, returnByValue: true });
    if (exceptionDetails) throw new Error(`${code}: ${exceptionDetails.exception?.description}`);
    return result.value;
  }

  /** Waits until this is true on the page. */
  async until(code, limit = 12_000) {
    const end = Date.now() + limit;
    for (;;) {
      const value = await this.run(code).catch(() => false);
      if (value) return value;
      if (Date.now() > end) {
        const seen = await this.run("document.body.innerText");
        throw new Error(`this never became true: ${code}\n${seen}`);
      }
      await sleep(40);
    }
  }

  /** Presses with a real finger or mouse, in the middle of the element. */
  async press(code) {
    const { x, y } = await this.until(`(() => {
      const element = ${code};
      if (!element || element.matches(":disabled")) return false;
      const box = element.getBoundingClientRect();
      const [x, y] = [box.x + box.width / 2, box.y + box.height / 2];
      return element.contains(document.elementFromPoint(x, y)) && { x, y };
    })()`);
    for (const type of ["mousePressed", "mouseReleased"]) {
      await this.send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
    }
  }

  async key(key, code = key) {
    const text = key === "Enter" ? "\r" : undefined;
    const windowsVirtualKeyCode = { Enter: 13, Tab: 9, Escape: 27, ArrowRight: 39 }[key];
    await this.send("Input.dispatchKeyEvent", { type: "keyDown", key, code, text, windowsVirtualKeyCode });
    await this.send("Input.dispatchKeyEvent", { type: "keyUp", key, code, windowsVirtualKeyCode });
  }

  type(text) {
    return this.send("Input.insertText", { text });
  }

  async picture(name) {
    if (!pictures) return;
    const { data } = await this.send("Page.captureScreenshot", { format: "png" });
    writeFileSync(join(pictures, `${name}.png`), data, "base64");
  }
}

const row = (list, title) =>
  `[...document.querySelectorAll("#${list} li")].find((row) => row.querySelector(".title").textContent === ${JSON.stringify(title)})`;
const text = (id) => `document.getElementById("${id}").textContent`;
const button = (label) =>
  `[...document.querySelectorAll("dialog[open] button")].find((button) => button.textContent === "${label}")`;
const titles = `[...document.querySelectorAll("#queue li .title")].map((title) => title.textContent).join("|")`;

// --- The tests. They share one player, so their order matters.

const tests = {
  async "an album plays from a phone, and the other one sees it"() {
    await phone.press(`document.getElementById("tab-library")`);
    await phone.until(row("library", "Harbour at Low Tide"));
    await phone.picture("phone-library");
    await phone.press(`${row("library", "Harbour at Low Tide")}.querySelector(".main")`);
    await phone.until(`${text("library-title")} === "Harbour at Low Tide" && ${row("library", "Lanterns")}`);
    await phone.press(`document.getElementById("container-more")`);
    await phone.picture("phone-menu");
    // The queue is empty, so there is no question.
    await phone.press(button("Play now"));
    for (const page of [phone, other]) {
      await page.until(`${text("title")} === "Slack Water" && ${text("status")} === "Playing"`);
      await page.until(`!document.getElementById("cover").hidden`);
      assert.equal(await page.run(`document.getElementById("play").ariaLabel`), "Pause");
    }
    await phone.press(`document.getElementById("back")`);
    await phone.until(row("library", "Night Bus"));
    assert.equal(await phone.run("location.hash"), "#/library");
  },

  async "a skip shows what comes, and the queue marks it"() {
    await phone.press(`document.getElementById("tab-queue")`);
    await phone.until(`${row("queue", "Slack Water")}.hasAttribute("aria-current")`);
    await phone.press(`document.getElementById("next")`);
    await other.until(`${text("status")} === "Soon: Rope and Tar"`);
    assert.equal(await other.run(text("title")), "Slack Water");
    await phone.until(`${row("queue", "Rope and Tar")}.querySelector(".badge").textContent === "Soon"`);
    await phone.picture("phone-queue");
    await phone.until(`${row("queue", "Rope and Tar")}.hasAttribute("aria-current")`);
    assert.equal(await phone.run(text("title")), "Rope and Tar");
  },

  async "a press on the progress bar seeks"() {
    await phone.press(`document.getElementById("position")`);
    await phone.until(`/^Soon: 1:.* [(][+]/.test(${text("status")})`);
    await phone.until(`document.getElementById("position").value > 25_000`);
    assert.equal(await phone.run(text("title")), "Rope and Tar");
  },

  async "an arrow key seeks by some seconds"() {
    await phone.run(`document.getElementById("play").click()`);
    await phone.until(`${text("status")} === "Paused"`);
    const position = `document.getElementById("position").valueAsNumber`;
    const before = await phone.run(position);
    await phone.run(`document.getElementById("position").focus()`);
    for (let i = 0; i < 2; i++) await phone.key("ArrowRight");
    await other.until(`Math.abs(${position} - ${before} - 10_000) < 1_500`);
    await phone.run(`document.getElementById("play").click()`);
    await phone.until(`${text("status")} === "Playing"`);
  },

  async "a drag that began in the track before does nothing"() {
    const bar = await phone.run(`(({ x, y, width, height }) => ({ x, y: y + height / 2, width }))
      (document.getElementById("position").getBoundingClientRect())`);
    const mouse = (type, part) => phone.send("Input.dispatchMouseEvent",
      { type, x: bar.x + bar.width * part, y: bar.y, button: "left", buttons: 1, clickCount: 1 });
    await mouse("mousePressed", 0.5);
    await mouse("mouseMoved", 0.8);
    assert(await phone.run(`document.getElementById("position").value / document.getElementById("position").max > 0.7`));
    await other.press(`document.getElementById("previous")`);
    await phone.until(`${text("title")} === "Slack Water"`);
    await mouse("mouseMoved", 0.9);
    await mouse("mouseReleased", 0.9);
    await sleep(600);
    assert(await phone.run(`document.getElementById("position").valueAsNumber < 20_000 && !${text("status")}.startsWith("Soon")`));
    await other.press(`document.getElementById("next")`);
    await phone.until(`${text("title")} === "Rope and Tar"`);
  },

  async "the library keeps its place during a look at the queue"() {
    await phone.size(360, 420);
    await phone.press(`document.getElementById("tab-library")`);
    await phone.until(row("library", "Night Bus"));
    const top = `document.querySelector("#library .scroller").scrollTop`;
    await phone.run(`${top} = 60`);
    assert.equal(await phone.run(top), 60);
    await phone.press(`document.getElementById("tab-queue")`);
    await phone.press(`document.getElementById("tab-library")`);
    await phone.until(row("library", "Night Bus"));
    assert.equal(await phone.run(top), 60);
    await phone.press(`document.getElementById("tab-queue")`);
    await phone.size(360, 640);
  },

  async "the arrow goes up in the library, also after a look at the queue"() {
    const open = (title) => phone.press(`${row("library", title)}.querySelector(".main")`);
    const look = async () => {
      await phone.press(`document.getElementById("tab-queue")`);
      await phone.press(`document.getElementById("tab-library")`);
      await phone.until(row("library", "Lanterns"));
    };
    await phone.press(`document.getElementById("tab-library")`);
    await phone.run(`document.querySelector("#library .scroller").scrollTop = 0`);
    await open("Harbour at Low Tide");
    await phone.until(row("library", "Lanterns"));
    await look();
    await phone.press(`document.getElementById("back")`);
    await phone.until(`location.hash === "#/library" && ${row("library", "Night Bus")}`, 3_000);

    // An album from the search goes back to the results, and then to the empty search.
    await phone.run(`location.hash = "#/search"`);
    await phone.run(`document.getElementById("words").focus()`);
    await phone.type("paper");
    await phone.key("Enter");
    await open("Harbour at Low Tide");
    await phone.until(row("library", "Lanterns"));
    await look();
    await phone.press(`document.getElementById("back")`);
    await phone.until(`location.hash === "#/search/paper" && ${row("library", "Paper Moon Motel")}`, 3_000);
    await phone.press(`document.getElementById("back")`);
    await phone.until(`location.hash === "#/search"`, 3_000);

    // A press that only goes back leaves nothing behind for the button of the phone.
    await phone.press(`document.getElementById("tab-library")`);
    await phone.press(`document.getElementById("tab-library")`);
    await phone.until(row("library", "Night Bus"));
    const entries = await phone.run("history.length");
    await open("Harbour at Low Tide");
    await phone.until(row("library", "Lanterns"));
    await phone.press(`document.getElementById("back")`);
    await phone.until(row("library", "Night Bus"));
    await open("Harbour at Low Tide");
    await phone.until(row("library", "Lanterns"));
    assert.equal(await phone.run("history.length"), entries + 1);

    // The page can load again in the middle.
    await look();
    await phone.send("Page.reload");
    await phone.until(`performance.getEntriesByType("navigation")[0].type === "reload" && ${row("library", "Lanterns")}`);
    await phone.press(`document.getElementById("back")`);
    await phone.until(`location.hash === "#/library" && ${row("library", "Night Bus")}`, 3_000);
    await phone.press(`document.getElementById("tab-queue")`);
  },

  async "the arrow works at the first press next to the queue"() {
    await wide.press(`${row("library", "Harbour at Low Tide")}.querySelector(".main")`);
    await wide.until(row("library", "Lanterns"));
    await wide.press(`document.getElementById("back")`);
    await wide.until(row("library", "Night Bus"), 3_000);
  },

  async "the queue changes by its menu"() {
    await phone.press(`${row("queue", "Lanterns")}.querySelector(".more")`);
    await phone.press(button("Move up"));
    await other.until(`${titles} === "Slack Water|Rope and Tar|Lanterns|The Ferry Is Late|Out Past the Wall"`);
    // The menu stays open, and knows the new place.
    await phone.until(`${text("menu-text")}.endsWith("3 of 5")`);
    await phone.press(button("Remove from the queue"));
    await other.until(`!${titles}.includes("Lanterns")`);
    assert.equal(await phone.run(`document.querySelector("dialog[open]")`), null);
  },

  async "the volume and the pause"() {
    const volume = Number(await phone.until(text("volume")));
    await phone.press(`document.getElementById("louder")`);
    await other.until(`Number(${text("volume")}) > ${volume}`);
    await phone.press(`document.getElementById("quieter")`);
    await other.until(`Number(${text("volume")}) === ${volume}`);
    await phone.press(`document.getElementById("play")`);
    await other.until(`${text("status")} === "Paused"`);
    await phone.press(`document.getElementById("play")`);
    await other.until(`${text("status")} === "Playing"`);
  },

  async "a hostile title is only text"() {
    const hostile = "<img src=x onerror=alert(1)>";
    await phone.press(`document.getElementById("tab-search")`);
    await phone.until(`document.activeElement.id === "words"`);
    await phone.type("onerror");
    await phone.key("Enter");
    await phone.press(`${row("library", hostile)}.querySelector(".main")`);
    await phone.until(`${text("menu-title")} === ${JSON.stringify(hostile)}`);
    await phone.picture("phone-hostile");
    // The queue is not empty, so there is a question.
    await phone.press(button("Play now"));
    await phone.until(`${text("question-text")}.includes("replaces the queue of 4 tracks")`);
    await phone.press(button("Play now"));
    for (const page of [phone, other]) {
      await page.until(`${text("title")} === ${JSON.stringify(hostile)}`);
      assert.equal(await page.run(`document.querySelectorAll("img").length`), 1);
    }
  },

  async "the search keeps its results for the way back"() {
    await other.run(`location.hash = "#/search/paper"`);
    await other.press(`${row("library", "Harbour at Low Tide")}.querySelector(".main")`);
    await other.until(row("library", "Lanterns"));
    await other.run("history.back()");
    await other.until(`${row("library", "Paper Moon Motel")} && document.getElementById("words").value === "paper"`);
  },

  async "nothing is wider than a small phone, and each button is large"() {
    for (const view of ["queue", "library", "search/paper"]) {
      await phone.run(`location.hash = "#/${view}"`);
      await phone.until("document.querySelector('section li')");
      const small = await phone.run(`(() => {
        const shown = [...document.querySelectorAll("button, a, input")].filter((e) => e.offsetParent);
        return shown.map((e) => [e.id || e.className, e.getBoundingClientRect()])
          .filter(([, box]) => box.width < 44 || box.height < 44 || box.left < 0 || box.right > innerWidth)
          .map(([name, box]) => name + " " + box.width + "x" + box.height);
      })()`);
      assert.deepEqual(small, [], view);
      assert.equal(await phone.run("document.documentElement.scrollWidth"), 360);
    }
    await phone.size(740, 360);
    await phone.run(`location.hash = "#/library"`);
    await phone.until(row("library", "Night Bus"));
    const height = await phone.run(`document.querySelector("#library .scroller").clientHeight`);
    await phone.picture("phone-on-its-side");
    assert(height >= 100, `the list has only ${height} px on a phone on its side`);
    await phone.size(360, 640);
  },

  async "a wide screen shows the queue and the library, and the keyboard works"() {
    await wide.until(`${row("queue", "<img src=x onerror=alert(1)>")} && ${row("library", "Moss Garden")}`);
    await wide.until(`!document.getElementById("cover").hidden`);
    await wide.run(`${row("library", "Harbour at Low Tide")}.querySelector(".main").focus()`);
    await wide.key("Tab");
    assert.equal(await wide.run("document.activeElement.ariaLabel"), "Add Harbour at Low Tide");
    await wide.key("Enter");
    await wide.until(`${text("notice")} === "Added 5 tracks."`);
    await phone.run(`location.hash = "#/queue"`);
    await phone.until(row("queue", "Lanterns"));
    await wide.key("Tab");
    await wide.key("Enter");
    await wide.until(`document.querySelector("#menu[open]")`);
    await wide.key("Escape");
    await wide.until(`!document.querySelector("dialog[open]")`);
    assert.equal(await wide.run("document.activeElement.ariaLabel"), "More for Harbour at Low Tide");
    await wide.picture("wide");
  },

  async "a phone that wakes up connects again"() {
    const see = (hidden) => phone.run(`Object.defineProperty(document, "hidden", { value: ${hidden}, configurable: true });
      document.dispatchEvent(new Event("visibilitychange"))`);
    await see(true);
    assert(await phone.run(`document.getElementById("next").matches(":disabled")`));
    await wide.press(`document.getElementById("louder")`);
    const volume = await wide.until(`${text("volume")} !== "20" && ${text("volume")}`);
    assert.equal(await phone.run(text("volume")), "20");
    await see(false);
    await phone.until(`${text("volume")} === "${volume}" && !document.getElementById("next").matches(":disabled")`);
  },

  async "additions that wait leave a connection for a pause"() {
    // The library says nothing for now, and the page itself does the rest.
    await phone.run(`(() => {
      const real = window.fetch;
      window.sent = [];
      window.silent = [];
      window.fetch = (path, options) => {
        window.sent.push(options.body);
        const isSlow = /"add"|"list"/.test(options.body) && !options.keepalive;
        if (!isSlow) return real(path, options);
        return new Promise((resolve) => window.silent.push(() => resolve(real(path, options))));
      };
    })()`);
    await phone.press(`document.getElementById("tab-library")`);
    const tracks = await other.run(text("queue-count"));
    for (let i = 0; i < 3; i++) await phone.press(`${row("library", "Night Bus")}.querySelector(".add")`);
    assert.equal(await phone.run("window.sent.length"), 1);
    // Only two lists are on their way, and the last one still comes.
    for (const id of ["1", "2", "3", "10"]) await phone.run(`location.hash = "#/library/${id}"`);
    await phone.until(`window.sent.length === 3`);
    await phone.press(`document.getElementById("play")`);
    await other.until(`${text("status")} === "Paused"`);
    await phone.until(`window.silent.length === 3`);
    await phone.run("window.silent[1]()");
    await phone.until(`window.sent.at(-1).includes('"10"')`);
    await phone.run("window.silent[3]()");
    await phone.until(`document.querySelector("#library li")`);
    // Two additions wait, and leave with the page. The first one never arrives.
    assert.equal(await other.run(text("queue-count")), tracks);
    await phone.send("Page.reload");
    await other.until(`parseInt(${text("queue-count")}) === ${parseInt(tracks)} + 2 * 2`);
    await phone.until(`!window.sent && ${text("status")} === "Paused"`);
    await phone.press(`document.getElementById("play")`);
    await other.until(`${text("status")} === "Playing"`);
    await phone.press(`document.getElementById("tab-queue")`);
  },

  async "a page from before the player started gets its covers"() {
    process.kill(Number(readFileSync(`${directory}/service.pid`, "utf8")));
    await phone.until(`!${text("notice")}.includes("Connecting") && ${text("notice")}`);
    await phone.send("Page.reload");
    await phone.until(`${text("notice")} === "The player does not run."`);
    await phone.picture("phone-away");
    startPlayer();
    await phone.until(`!document.getElementById("cover").hidden && ${text("status")} === "Paused"`, 25_000);
    // The first page asked for the library without a player. Its policy did
    // not allow the cover, so it loaded again.
    phone.problems = phone.problems.filter((text) => !/Content Security Policy|503/.test(text));
    await other.until(`${text("status")} === "Paused"`, 25_000);
    await wide.until(`${text("status")} === "Paused"`, 25_000);
  },

  async "10,000 tracks scroll"() {
    // One request has at most 1,000 IDs. Each album has 5 tracks.
    const add = `fetch("/request", { method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ add: { ids: Array(1000).fill("1"), mode: "append" } }) }).then((r) => r.json())`;
    await phone.run(add);
    const last = await phone.run(add);
    assert(last.added.is_full, JSON.stringify(last));
    await phone.until(`${text("queue-count")} === "10000 tracks"`);
    const { slowest, rows, end } = await phone.run(`(async () => {
      const scroller = document.querySelector("#queue .scroller");
      const frame = () => new Promise(requestAnimationFrame);
      let slowest = 0;
      for (let i = 0; i <= 60; i++) {
        const start = performance.now();
        scroller.scrollTop = scroller.scrollHeight * i / 60;
        await frame(); await frame();
        slowest = Math.max(slowest, performance.now() - start);
      }
      const last = document.querySelector("#queue li:last-child");
      return { slowest, rows: document.querySelectorAll("#queue li").length, end: last.ariaPosInSet };
    })()`);
    console.log(`     two frames took at most ${Math.round(slowest)} ms`);
    assert(rows < 60, `${rows} rows`);
    assert.equal(end, "10000");
    assert(slowest < 200, `${slowest} ms`);
  },

  async "the page says that the connection is lost, and comes back"() {
    await endWeb();
    await phone.until(`${text("notice")}.includes("connection is lost")`);
    assert(await phone.run(`document.getElementById("play").matches(":disabled")`));
    await phone.picture("phone-lost");
    // The page tries to connect, and the browser writes that to the console.
    await startWeb();
    await phone.until(`!${text("notice")}.includes("onnect") && !document.getElementById("play").matches(":disabled")`);
    for (const page of pages) page.problems = page.problems.filter((text) => !/ERR_/.test(text));
  },

  async "clear asks first"() {
    // The next question must not take the answer of the one before.
    for (let i = 0; i < 10; i++) {
      await phone.press(`document.getElementById("clear")`);
      await phone.press(button("Cancel"));
    }
    assert.equal(await phone.run(text("queue-count")), "10000 tracks");
    await phone.press(`document.getElementById("clear")`);
    await phone.press(button("Clear"));
    await other.until(`${text("title")} === "Nothing plays"`);
    await phone.until(`!document.querySelector("#queue .empty").hidden`);
  },

  async "another website can neither read nor send"() {
    // This page has another port, so it is another origin.
    const { createServer } = await import("node:http");
    const server = createServer((_, reply) => reply.setHeader("Content-Type", "text/html").end("<p>evil"));
    await new Promise((resolve) => server.listen(0, address, resolve));
    const evil = await browser.open(360, 640);
    await evil.send("Page.navigate", { url: `http://${address}:${server.address().port}/` });
    await evil.until(`document.body.innerText === "evil"`);
    const attempts = `Promise.all([
      fetch("${url}request", { method: "POST", headers: { "Content-Type": "application/json" }, body: '{"command":"play"}' }),
      fetch("${url}request", { method: "POST", body: '"state"' }),
      fetch("${url}"),
    ].map((attempt) => attempt.then(() => "read", () => "refused")))`;
    assert.deepEqual(await evil.run(attempts), ["refused", "refused", "refused"]);
    const events = `new Promise((resolve) => {
      const source = new EventSource("${url}events");
      source.addEventListener("state", () => resolve("read"));
      source.onerror = () => resolve("refused");
    })`;
    assert.equal(await evil.run(events), "refused");
    server.close();
  },

  async "the console has no error"() {
    for (const page of pages) assert.deepEqual(page.problems, []);
  },
};

// --- The start and the end

/** For the README, with music that nobody made. */
async function makePictures() {
  const send = (ask) => phone.run(`fetch("/request", { method: "POST",
    headers: { "Content-Type": "application/json" }, body: '${JSON.stringify(ask)}' }).then((r) => r.json())`);
  await phone.until(`!document.getElementById("clear").closest("fieldset").disabled`);
  await send({ add: { ids: ["1", "2"], mode: "replace" } });
  await phone.until(`${text("status")} === "Playing" && document.getElementById("position").value > 1000`);
  await send({ command: "next" });
  await phone.until(`${text("title")} === "Rope and Tar"`);
  await send({ command: { seek_to: 95_000 } });
  for (const page of [phone, wide]) {
    await page.until(`document.getElementById("position").value > 95_000 && ${text("status")} === "Playing"`);
    await page.until(`!document.getElementById("cover").hidden && ${text("notice")} === ""`);
  }
  await phone.picture("page-phone");
  await wide.picture("page");
}

const mode = process.argv[2];
const isServe = mode === "serve";
const pictures = isServe ? null : mode === "pictures" ? "docs" : mode;
if (pictures) mkdirSync(pictures, { recursive: true });
let browser, phone, other, wide, pages;
let isOk = true;
execFileSync("cargo", ["build", "--quiet", "-p", "dlna-ctl-web"], { stdio: "inherit" });
try {
  player("service");
  writeFileSync(`${directory}/web.toml`, `address = "${address}"\nport = ${PORT}\n`);
  await startWeb();
  if (isServe) {
    console.log(`${url} until Ctrl-C`);
    await new Promise((resolve) => process.once("SIGINT", resolve));
  } else {
    browser = await Browser.start();
    phone = await browser.open(360, 640);
    other = await browser.open(412, 915, true);
    wide = await browser.open(1280, 800, true);
    pages = [phone, other, wide];
    if (mode === "pictures") await makePictures();
    else for (const [name, test] of Object.entries(tests)) {
      await test();
      console.log(`ok   ${name}`);
    }
  }
} catch (error) {
  isOk = false;
  console.error(`FAILED ${error.stack}`);
  for (const page of pages ?? []) console.error(page.problems);
  if (mode !== "pictures") {
    await phone?.picture("failed-phone").catch(() => {});
    await wide?.picture("failed-wide").catch(() => {});
  }
} finally {
  await browser?.end();
  web?.kill();
  player("end");
}
process.exit(isOk ? 0 : 1);
