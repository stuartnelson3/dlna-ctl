// The page. It shows what the player says, and never what someone pressed.
//
// Titles come from strangers. They become text with `textContent` only. Never
// build HTML from a string here.

import * as rules from "./rules.js";
import { Rows } from "./rows.js";

const $ = (id) => document.getElementById(id);

/** The player sends a state at least every 10 seconds. */
const SILENCE = 25_000;
/** How long to wait before a new connection. */
const PAUSE = 2_000;
const REQUEST_LIMIT = 30_000;
const NOTE_TIME = 5_000;
/** The filter is for lists that do not fit on a screen. */
const LONG_LIST = 12;

const NO_STATE = {
  playback: "idle", is_offline: false, current: null, queue_index: null,
  coming: null, volume: null, error: null, adding: 0,
};

// --- What the page knows

let link = { is: "connecting" };
let run = null;
let state = NO_STATE;
let stateAt = 0;
let entries = [];
/** Something that the page itself says for a short time. */
let note = null;
let noteTimer = 0;

// --- The connection

let source = null;
let heardAt = 0;
let retry = 0;

function connect() {
  disconnect();
  heardAt = performance.now();
  source = new EventSource("/events");
  const on = (name, act) =>
    source.addEventListener(name, (event) => {
      heardAt = performance.now();
      act(JSON.parse(event.data));
    });
  on("player", (hello) => (run = hello.run));
  on("queue", (queue) => {
    entries = queue.entries;
    showQueue();
  });
  on("state", (news) => {
    state = news;
    stateAt = performance.now();
    setLink({ is: "here" });
  });
  on("away", ({ text }) => setLink({ is: "away", text }));
  source.onerror = () => {
    // The browser would try again by itself, but not after each error.
    disconnect();
    setLink({ is: "lost" });
    retry = setTimeout(connect, PAUSE);
  };
}

function disconnect() {
  clearTimeout(retry);
  source?.close();
  source = null;
}

// A browser has only a few connections for one server, and a phone stops the
// page when it sleeps. So a page that nobody sees has no connection.
function followVisibility() {
  if (document.hidden) {
    disconnect();
    setLink({ is: "connecting" });
  } else if (!source) {
    connect();
  }
}
document.addEventListener("visibilitychange", followVisibility);
addEventListener("pagehide", disconnect);
addEventListener("pageshow", followVisibility);
setInterval(() => {
  // A connection can break without a word, for example in another Wi-Fi.
  if (source && performance.now() - heardAt > SILENCE) {
    setLink({ is: "lost" });
    connect();
  }
}, 5_000);

let lastFocus = null;

function setLink(now) {
  const [was, is] = [link.is === "here", now.is === "here"];
  link = now;
  if (was !== is) {
    // A control that is off loses the focus. It gets it back.
    if (was) lastFocus = document.activeElement;
    for (const set of document.querySelectorAll(".needs-player")) set.disabled = !is;
    if (is && document.activeElement === document.body) lastFocus?.focus({ preventScroll: true });
    if (is) retryListing();
  }
  showPlayer();
}

// --- Requests

/** The answer of the player. An error has a text for a person. */
async function request(ask) {
  let response, text;
  try {
    response = await fetch("/request", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(ask),
      signal: AbortSignal.timeout(REQUEST_LIMIT),
    });
    text = await response.text();
  } catch (error) {
    const isSlow = error.name === "TimeoutError";
    throw new Error(isSlow ? "The answer takes too long." : "The connection is lost.");
  }
  const answer = rules.parse(text);
  if (!answer) throw new Error("The server refused this request.");
  if (answer.failed) throw new Error(rules.sentence(answer.failed.text));
  return answer;
}

// A browser has only about six connections to one server. So additions go one
// after the other, as in the player, and a pause always finds a free one.
let line = Promise.resolve();
/** The additions that did not leave yet. */
let waiting = new Set();

/** Null if a clear or a new queue came first, or if the page went away. */
function inLine(ask) {
  const mine = waiting.add(ask);
  const turn = line.then(() => (mine.delete(ask) ? request(ask) : null));
  line = turn.catch(() => {});
  return turn;
}

function ordered(ask) {
  if (ask.add && ask.add.mode !== "replace") return inLine(ask);
  const answer = request(ask);
  if (ask.add || ask.command === "clear") {
    waiting.clear();
    // What someone adds after this must also arrive after it.
    line = answer.catch(() => {});
  }
  return answer;
}

// Without this, an addition that waits would be lost with the page.
addEventListener("pagehide", () => {
  for (const ask of waiting) {
    fetch("/request", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(ask),
      keepalive: true,
    }).catch(() => {});
  }
  waiting.clear();
});

/** Sends something that a person pressed, after a question if it needs one. */
async function send(ask) {
  const question = rules.question(ask, state, entries.length);
  if (question && !(await confirm(question))) return;
  try {
    const answer = await ordered(ask);
    if (answer?.added) say(rules.added(answer.added));
  } catch (error) {
    say(error.message, true);
  }
}

const command = (command) => send({ command });
const forEntry = (name, entry) => command({ [name]: { run, entry: entry.number } });

function say(text, isError = false) {
  note = { text, isError };
  clearTimeout(noteTimer);
  noteTimer = setTimeout(() => {
    note = null;
    showPlayer();
  }, NOTE_TIME);
  showPlayer();
}

// --- Dialogs

for (const dialog of document.querySelectorAll("dialog")) {
  // A press next to the dialog closes it.
  dialog.addEventListener("click", (event) => {
    if (event.target !== dialog) return;
    const box = dialog.getBoundingClientRect();
    const isInside = event.clientX >= box.left && event.clientX <= box.right &&
      event.clientY >= box.top && event.clientY <= box.bottom;
    if (!isInside) dialog.close("");
  });
}

let lastAnswer = Promise.resolve();

/** The browser says late that a dialog closed. So a question waits for the end of the last one. */
function confirm(question) {
  lastAnswer = lastAnswer.then(() => openQuestion(question));
  return lastAnswer;
}

function openQuestion({ text, yes }) {
  const dialog = $("question");
  $("question-text").textContent = text;
  $("yes").textContent = yes;
  dialog.returnValue = "";
  dialog.showModal();
  return new Promise((answer) => {
    dialog.addEventListener("close", () => answer(dialog.returnValue === "yes"), { once: true });
  });
}

/** The entry of the queue that the menu is for. */
let menuEntry = null;

/** `actions` has `[label, act, isOff, staysOpen]`. */
function openMenu(title, text, actions) {
  $("menu-title").textContent = title;
  $("menu-text").textContent = text;
  const buttons = actions.map(([label, act, isOff = false, staysOpen = false]) => {
    const button = document.createElement("button");
    button.textContent = label;
    button.disabled = isOff;
    button.onclick = () => {
      if (!staysOpen) $("menu").close();
      act();
    };
    return button;
  });
  const list = $("menu").querySelector(".actions");
  const pressed = [...list.children].indexOf(document.activeElement);
  list.replaceChildren(...buttons);
  if (!$("menu").open) $("menu").showModal();
  else if (pressed >= 0) buttons.find((button, i) => i >= pressed && !button.disabled)?.focus();
}
$("menu").addEventListener("close", () => {
  // It can be open again already.
  if (!$("menu").open) menuEntry = null;
});

function openEntryMenu(entry) {
  menuEntry = entry.number;
  const index = entries.findIndex(({ number }) => number === entry.number);
  if (index < 0) return $("menu").close();
  const place = `${index + 1} of ${entries.length}`;
  openMenu(entry.title, [entry.artist, entry.album, place].filter(Boolean).join(" · "), [
    ["Move up", () => forEntry("move_up", entry), index === 0, true],
    ["Move down", () => forEntry("move_down", entry), index === entries.length - 1, true],
    ["Remove from the queue", () => forEntry("remove", entry)],
  ]);
}

function openObjectMenu({ id, title, sub, problem }) {
  const add = (mode) => () => send({ add: { ids: [id], mode } });
  openMenu(title, problem ?? sub, [
    ["Play now", add("replace"), problem !== null],
    ["Play next", add("next"), problem !== null],
    ["Add to the end of the queue", add("append"), problem !== null],
  ]);
}

// --- The player

const set = (id, text) => {
  // A screen reader says a text again after each change.
  if ($(id).textContent !== text) $(id).textContent = text;
};

function showPlayer() {
  const { current, volume } = state;
  const shown = (link.is === "here" && note) || rules.notice(link, state);
  set("notice", shown?.text ?? "");
  $("notice").classList.toggle("is-error", shown?.isError ?? false);

  const entry = current?.entry;
  set("title", entry?.title ?? "Nothing plays");
  set("artist", [entry?.artist, entry?.album].filter(Boolean).join(" · "));
  set("status", rules.status(link, state));
  document.title = entry ? `${entry.title} - dlna-ctl` : "dlna-ctl";
  showCover(current?.cover ?? null);

  const isActive = rules.isActive(state);
  $("play").setAttribute("aria-label", isActive ? "Pause" : "Play");
  $("play").querySelector("use").setAttribute("href", isActive ? "#icon-pause" : "#icon-play");
  $("play").disabled = !isActive && entries.length === 0;
  $("quieter").disabled = $("louder").disabled = volume === null;
  set("volume", volume === null ? "" : String(volume));
  $("volume").setAttribute("aria-label", volume === null ? "" : `Volume ${volume}`);

  showPosition();
  markQueue();
}

function showCover(url) {
  const cover = $("cover");
  if (cover.dataset.url === String(url)) return;
  cover.dataset.url = String(url);
  cover.hidden = true;
  if (url) cover.src = url;
  else cover.removeAttribute("src");
}
$("cover").addEventListener("load", () => ($("cover").hidden = false));

// The policy of the page names the media server. If the player was away when
// the page loaded, it does not, and only a new page can have the covers.
document.addEventListener("securitypolicyviolation", ({ effectiveDirective, blockedURI }) => {
  if (effectiveDirective !== "img-src" || sessionStorage.blockedCover === blockedURI) return;
  sessionStorage.blockedCover = blockedURI;
  location.reload();
});

/** Where someone holds the progress bar, or where they let go: `{entry, time}`. */
let held = null;
/** The track in which a finger took the bar. */
let grip = null;
let seekTimer = 0;

function showPosition() {
  const now = rules.position(state.current, performance.now() - stateAt);
  const length = rules.length(state.current?.duration ?? null);
  const bar = $("position");
  bar.disabled = now === null || length === null;
  bar.max = length ?? 1;
  const place = bar.matches(":disabled") ? null : rules.heldTime(held, state.current);
  if (place === null) {
    held = null;
    clearTimeout(seekTimer);
  }
  bar.value = place ?? now ?? 0;
  set("time", now === null ? "" : rules.time(place ?? now));
  set("length", length === null ? "" : rules.time(length));
  const text = `${rules.time(place ?? now ?? 0)} of ${rules.time(length ?? 0)}`;
  // A screen reader must not read each second.
  if (place !== null || document.activeElement !== bar) bar.setAttribute("aria-valuetext", text);
}
setInterval(() => {
  if (link.is === "here" && state.current?.position?.is_moving) showPosition();
}, 500);

function hold(time) {
  clearTimeout(seekTimer);
  const entry = state.current?.entry.number;
  // The track changed under the finger. It must let go first.
  held = grip === null || grip === entry ? { entry, time } : null;
  showPosition();
}

function letGo() {
  // The arrow keys change it many times.
  clearTimeout(seekTimer);
  seekTimer = setTimeout(() => {
    const time = rules.heldTime(held, state.current);
    if (time !== null) command({ seek_to: Math.round(time) });
    held = null;
    showPosition();
  }, 300);
}

$("position").addEventListener("pointerdown", () => (grip = state.current?.entry.number ?? null));
for (const end of ["pointerup", "pointercancel"]) addEventListener(end, () => (grip = null));
$("position").addEventListener("input", (event) => hold(event.target.valueAsNumber));
$("position").addEventListener("change", letGo);
$("position").addEventListener("keydown", (event) => {
  const step = rules.keyStep(event.key);
  if (!step || event.altKey || event.ctrlKey || event.metaKey) return;
  event.preventDefault();
  const bar = event.target;
  hold(Math.min(Math.max(bar.valueAsNumber + step, 0), Number(bar.max)));
  letGo();
});

$("previous").onclick = () => command("previous");
$("next").onclick = () => command("next");
$("play").onclick = () => command(rules.isActive(state) ? "pause" : "play");
$("quieter").onclick = () => command("volume_down");
$("louder").onclick = () => command("volume_up");
$("clear").onclick = () => command("clear");

// --- The queue

const copy = (template) => $(template).content.firstElementChild.cloneNode(true);

const queueRows = new Rows(document.querySelector("#queue .scroller"), {
  key: (entry) => entry.number,
  create() {
    const row = copy("queue-row");
    row.querySelector(".main").onclick = () => forEntry("jump", row.item);
    row.querySelector(".more").onclick = () => openEntryMenu(row.item);
    return row;
  },
  fill(row, entry, index) {
    row.querySelector(".title").textContent = entry.title;
    row.querySelector(".sub").textContent = [entry.artist, entry.album].filter(Boolean).join(" · ");
    row.querySelector(".length").textContent =
      rules.length(entry.duration) ? rules.time(entry.duration) : "";
    row.querySelector(".more").setAttribute("aria-label", `More for ${entry.title}`);
    const isCurrent = index === state.queue_index;
    row.toggleAttribute("aria-current", isCurrent);
    const isComing = !isCurrent && entry.number === state.coming?.entry.number;
    row.querySelector(".badge").textContent = isComing ? "Soon" : "";
  },
});

function showQueue() {
  $("queue-count").textContent = entries.length ? rules.count(entries.length, "track", "tracks") : "";
  $("clear").hidden = entries.length === 0;
  const empty = document.querySelector("#queue .empty");
  empty.hidden = entries.length > 0;
  empty.textContent = "The queue is empty. Add something from the library.";
  queueRows.show(entries);
  if (menuEntry !== null) {
    const entry = entries.find(({ number }) => number === menuEntry);
    if (entry) openEntryMenu(entry);
    else $("menu").close();
  }
}

let marked = "";
let hasScrolled = false;

/** Draws the rows again only if the marks moved. */
function markQueue() {
  const now = `${state.queue_index} ${state.coming?.entry.number}`;
  if (now !== marked) {
    marked = now;
    queueRows.draw();
  }
  // The first time, the track that plays must be on the screen.
  if (!hasScrolled && state.queue_index !== null) {
    hasScrolled = queueRows.reveal(state.queue_index);
  }
}

// --- The library and the search

/** The lists that the back button can come to, by address. */
const lists = new Map();
const MAX_LISTS = 20;
/** What the library side shows: `{address, route, title, trail, objects, isComplete, error, filter, top}`. */
let list = null;

const libraryRows = new Rows(document.querySelector("#library .scroller"), {
  // Two objects can have the same ID, if the media server is strange.
  key: (row) => row.key,
  create() {
    const row = copy("library-row");
    row.querySelector(".main").onclick = () => {
      const { id, title, isContainer } = row.item;
      if (isContainer) go(rules.address({ view: "library", id }), title, rules.trailBelow(list));
      else openObjectMenu(row.item);
    };
    row.querySelector(".add").onclick = () =>
      send({ add: { ids: [row.item.id], mode: "append" } });
    row.querySelector(".more").onclick = () => openObjectMenu(row.item);
    return row;
  },
  fill(row, item) {
    row.querySelector(".title").textContent = item.title;
    row.querySelector(".sub").textContent = item.sub;
    row.querySelector(".length").textContent = item.length;
    row.querySelector(".add").setAttribute("aria-label", `Add ${item.title}`);
    row.querySelector(".add").disabled = item.problem !== null;
    row.querySelector(".more").setAttribute("aria-label", `More for ${item.title}`);
    row.classList.toggle("is-dead", item.problem !== null);
  },
});

/** How many lists can be on their way. Each one has a connection, and a place in the player. */
const MAX_LOADING = 2;
let loading = 0;

async function load(target) {
  target.error = null;
  target.objects = null;
  showList();
  // The end of another one looks for the list that is on the screen then.
  if (target.isLoading || loading >= MAX_LOADING) return;
  target.isLoading = true;
  loading += 1;
  const { view, id, words } = target.route;
  const ask = view === "library" ? { list: { container: id } } : { search: { words: rules.words(words) } };
  try {
    const { listing } = await request(ask);
    target.isComplete = listing.is_complete;
    target.objects = listing.objects.map((object, key) => ({
      ...rules.describe(object, view === "search"),
      object,
      key,
    }));
  } catch (error) {
    target.error = error.message;
  }
  target.isLoading = false;
  loading -= 1;
  if (target === list) showList();
  else if (!list.objects && !list.error && hasQuery(list.route)) load(list);
}

const hasQuery = (route) => route.view === "library" || route.words !== "";

function retryListing() {
  if (list?.error) load(list);
}
$("again").onclick = retryListing;

function showList() {
  const { route, title, objects, error, filter, isComplete } = list;
  const isSearch = route.view === "search";
  const isRoot = route.view === "library" && route.id === "0";
  $("library-title").textContent = title;
  $("back").hidden = isRoot || (isSearch && !route.words);
  $("container-more").hidden = isRoot || isSearch;
  $("search").hidden = !isSearch;
  $("filter-line").hidden = isSearch || !objects || objects.length <= LONG_LIST;
  $("filter").value = filter;
  $("again").hidden = !error;

  const shown = (objects ?? []).filter(({ object }) => rules.matches(object, filter));
  libraryRows.show(shown);
  const text = error ?? (!hasQuery(route) ? "" : !objects ? "Loading..." : !shown.length ? "Nothing was found."
    : !isComplete ? "The list is too long. Some of it is missing." : "");
  const empty = document.querySelector("#library .empty");
  empty.hidden = text === "";
  empty.textContent = text;
}

$("filter").addEventListener("input", (event) => {
  list.filter = event.target.value;
  showList();
  libraryRows.scrollTo(0);
});
$("container-more").onclick = () =>
  openObjectMenu({ id: list.route.id, title: list.title, sub: "", problem: null });

$("search").addEventListener("submit", (event) => {
  event.preventDefault();
  const words = rules.words($("words").value).join(" ");
  // The keyboard of the phone covers the results.
  $("words").blur();
  if (words) go(rules.address({ view: "search", words }), null, rules.trailBelow(list));
});

// --- Navigation. The address says what to show, so the back button works.

const isWide = matchMedia("(min-width: 56.25rem)");

/** The address of the page, in the form that the lists have. */
const here = () => rules.address(rules.route(location.hash));

function go(address, title = null, trail = []) {
  // A new visit gets a new list. Only the way back uses an old one.
  lists.delete(address);
  visit({ address, title, trail });
}

function visit({ address, title, trail }) {
  history.pushState({ title, trail, before: here() }, "", address);
  navigate();
}

$("back").onclick = () => {
  const above = rules.above(list);
  // The entry before can be the queue, after a look at it.
  if (history.state?.before === above.address && here() === list.address) history.back();
  else visit(above);
};

function navigate() {
  // A list that is not on the screen has no place.
  if (list && libraryRows.isOnScreen()) list.top = libraryRows.top();
  const route = rules.route(location.hash);
  document.body.dataset.view = route.view;
  // On a wide screen, the library is next to the queue.
  if (route.view !== "queue") openList(route);
  else if (!list) openList({ view: "library", id: "0" });
  const side = isWide.matches && route.view === "queue" ? list.route.view : route.view;
  for (const view of ["queue", "library", "search"]) {
    const tab = $(`tab-${view}`);
    if (view === side) tab.setAttribute("aria-current", "page");
    else tab.removeAttribute("aria-current");
  }
  queueRows.draw();
}

function openList(route) {
  const address = rules.address(route);
  const known = lists.get(address);
  // The newest is always the last one.
  lists.delete(address);
  const isRoot = route.view === "library" && route.id === "0";
  const name = route.view === "search" ? "Search" : isRoot ? "Library" : "List";
  list = known ?? {
    address, route, title: history.state?.title ?? name, trail: [],
    objects: null, isComplete: true, error: null, filter: "", top: 0,
  };
  list.trail = history.state?.trail ?? list.trail;
  lists.set(address, list);
  if (lists.size > MAX_LISTS) lists.delete(lists.keys().next().value);
  if (route.view === "search") $("words").value = route.words;

  if (list.objects || !hasQuery(route)) showList();
  else load(list);
  libraryRows.scrollTo(list.top);
}

for (const view of ["queue", "library", "search"]) {
  $(`tab-${view}`).addEventListener("click", (event) => {
    if (event.ctrlKey || event.metaKey || event.shiftKey) return;
    event.preventDefault();
    const isHere = rules.route(location.hash).view === view;
    // The first press goes to the last place, and the second one to the top.
    const last = [...lists.values()].findLast(({ route }) => route.view === view);
    if (isHere || !last) {
      const top = `#/${view}`;
      if (location.hash !== top) go(top);
    } else {
      visit(last);
    }
    if (view === "search" && !$("words").value) $("words").focus();
  });
}
addEventListener("popstate", navigate);
isWide.addEventListener("change", navigate);

// --- Start

for (const set of document.querySelectorAll(".needs-player")) set.disabled = true;
showQueue();
document.querySelector("#queue .empty").hidden = true;
showPlayer();
navigate();
if (!document.hidden) connect();
