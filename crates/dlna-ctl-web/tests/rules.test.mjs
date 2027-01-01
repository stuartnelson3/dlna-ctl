// Run with: node --test crates/dlna-ctl-web/tests/rules.test.mjs

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import * as rules from "../files/rules.js";

const entry = { number: 7, title: "Lanterns", artist: null, album: null, duration: 60_000 };
const state = {
  playback: "playing", is_offline: false, current: null, queue_index: 0,
  coming: null, volume: 20, error: null, adding: 0,
};
const here = { is: "here" };

test("times are short", () => {
  assert.equal(rules.time(0), "0:00");
  assert.equal(rules.time(65_999), "1:05");
  assert.equal(rules.time(3_845_000), "1:04:05");
});

test("the position moves only while the player says so", () => {
  const at = (time, is_moving, duration = 60_000) => ({ duration, position: { time, is_moving } });
  assert.equal(rules.position(at(1_000, true), 5_000), 6_000);
  assert.equal(rules.position(at(1_000, false), 5_000), 1_000);
  assert.equal(rules.position(at(59_000, true), 5_000), 60_000);
  // Zero means that nobody knows the length.
  assert.equal(rules.position(at(59_000, true, 0), 5_000), 64_000);
  assert.equal(rules.position(at(59_000, true, null), 5_000), 64_000);
  assert.equal(rules.position({ position: null }, 5_000), null);
  assert.equal(rules.position(null, 5_000), null);
});

test("the status says where the music goes on", () => {
  const status = (position, seek_from) =>
    rules.status(here, { ...state, coming: { entry, position, seek_from } });
  assert.equal(rules.status(here, state), "Playing");
  assert.match(rules.status(here, { ...state, playback: "starting" }), /10 seconds/);
  assert.equal(rules.status({ is: "lost" }, state), "");
  assert.equal(status(0, null), "Soon: Lanterns");
  assert.equal(status(5_000, null), "Soon: Lanterns, 0:05");
  assert.equal(status(90_000, 60_000), "Soon: 1:30 (+0:30)");
  assert.equal(status(50_000, 60_000), "Soon: 0:50 (-0:10)");
});

test("the most important problem is shown", () => {
  const text = (link, changes = {}) => rules.notice(link, { ...state, ...changes })?.text;
  assert.equal(text(here), undefined);
  assert.match(text({ is: "lost" }, { error: "x" }), /connection is lost/);
  assert.equal(text({ is: "away", text: "The player does not run." }), "The player does not run.");
  assert.equal(text(here, { error: "It broke.", is_offline: true }), "It broke.");
  assert.match(text(here, { is_offline: true }), /does not answer/);
  assert.match(text(here, { playback: "other_app" }), /Another app/);
  assert.match(text(here, { playback: "waiting" }), /media server is away/);
  assert.match(text(here, { adding: 2 }), /Adding/);
});

test("only a request that stops something needs a question", () => {
  const ask = (ask, changes, length) =>
    rules.question(ask, { ...state, ...changes }, length)?.text ?? null;
  const other = { playback: "other_app" };
  const replace = { add: { ids: ["1"], mode: "replace" } };
  const append = { add: { ids: ["1"], mode: "append" } };
  assert.match(ask({ command: "clear" }, {}, 3), /Clear the queue/);
  assert.equal(ask(replace, {}, 0), null);
  assert.match(ask(replace, {}, 1), /queue of 1 track\./);
  assert.match(ask(replace, other, 0), /^Another app .* stops\. Go on\?$/);
  assert.match(ask(replace, other, 2), /Another app .* 2 tracks\./);
  assert.equal(ask(append, other, 2), null);
  for (const command of ["play", "next", "previous", { jump: { run: "a", entry: 1 } }]) {
    assert.equal(ask({ command }, {}, 2), null);
    assert.match(ask({ command }, other, 2), /Another app/);
  }
  for (const command of ["volume_down", "pause", { remove: { run: "a", entry: 1 } }]) {
    assert.equal(ask({ command }, other, 2), null);
  }
});

test("the page says what happened to the tracks", () => {
  const added = (tracks, left_out, is_full) => rules.added({ tracks, left_out, is_full });
  assert.equal(added(1, 0, false), "Added 1 track.");
  assert.match(added(0, 4, false), /^Nothing was added\. Left out 4:/);
  assert.match(added(9, 0, true), /The queue is full\.$/);
  assert.equal(rules.sentence("there is no ID"), "There is no ID.");
  assert.equal(rules.sentence("Done!"), "Done!");
});

test("albums and tracks become rows", () => {
  const track = {
    id: "a", title: "Song", artist: "Band", album: "Album", duration: 65_000, unplayable: null,
  };
  const row = rules.describe({ track }, false);
  assert.deepEqual(row, {
    id: "a", title: "Song", sub: "Band", isContainer: false, length: "1:05", problem: null,
  });
  assert.equal(rules.describe({ track }, true).sub, "Band · Album");
  assert.match(rules.describe({ track: { ...track, unplayable: "no_file" } }).problem, /no file/);
  const album = (child_count) =>
    rules.describe({ container: { id: "1", title: "Album", artist: "Band", child_count } });
  assert.equal(album(1).sub, "Band · 1 item");
  assert.equal(album(null).sub, "Band");
  assert.ok(album(0).isContainer);
});

test("the filter needs each word in the title or the artist", () => {
  const object = { container: { title: "Night Bus", artist: "Ida Vester" } };
  for (const filter of ["", " ", "bus", "BUS ida", "ves nig"]) {
    assert.ok(rules.matches(object, filter), filter);
  }
  assert.ok(!rules.matches(object, "bus tram"));
  assert.ok(!rules.matches({ track: { title: "Bus", artist: null } }, "null"));
});

test("only the rows on the screen are drawn", () => {
  assert.deepEqual(rules.visible(0, 500, 50, 10_000, 5), [0, 15]);
  assert.deepEqual(rules.visible(5_000, 500, 50, 10_000, 5), [95, 115]);
  assert.deepEqual(rules.visible(499_500, 500, 50, 10_000, 5), [9_985, 10_000]);
  assert.deepEqual(rules.visible(0, 500, 50, 3, 5), [0, 3]);
  // The list got shorter while the screen was at its end.
  assert.deepEqual(rules.visible(5_000, 500, 50, 3, 5), [3, 3]);
});

test("a reply without sense is no answer", () => {
  assert.deepEqual(rules.parse('{"added":{}}'), { added: {} });
  assert.equal(rules.parse("<html>"), null);
  assert.equal(rules.parse(""), null);
});

test("the progress bar is held only in its own track", () => {
  const held = { entry: 7, time: 50_000 };
  assert.equal(rules.heldTime(held, { entry }), 50_000);
  assert.equal(rules.heldTime(held, { entry: { ...entry, number: 8 } }), null);
  assert.equal(rules.heldTime(held, null), null);
  assert.equal(rules.heldTime(null, { entry }), null);
});

test("each arrow key moves the progress bar by some seconds", () => {
  assert.equal(rules.keyStep("ArrowRight"), 5_000);
  assert.equal(rules.keyStep("ArrowLeft"), -5_000);
  assert.equal(rules.keyStep("Tab"), 0);
});

test("each view has an address, and each address a view", () => {
  for (const view of [
    { view: "library", id: "0" },
    { view: "library", id: "albums$a/b?#%<>" },
    { view: "search", words: "" },
    { view: "search", words: "50% ferry/late" },
  ]) {
    assert.deepEqual(rules.route(rules.address(view)), view);
  }
  for (const hash of ["", "#", "#/queue", "#/nothing", "#/library/%"]) {
    assert.deepEqual(rules.route(hash), { view: "queue" }, hash);
  }
});

test("the arrow goes up through the lists that someone came through", () => {
  const top = { address: "#/library", route: { view: "library", id: "0" }, title: "Library", trail: [] };
  const artist = { address: "#/library/7", route: { view: "library", id: "7" }, title: "Ferry", trail: rules.trailBelow(top) };
  const album = { route: { view: "library", id: "8" }, trail: rules.trailBelow(artist) };
  assert.deepEqual(rules.above(album), { address: "#/library/7", title: "Ferry", trail: artist.trail });
  assert.deepEqual(rules.above(artist), { address: "#/library", title: "Library", trail: [] });
  // Someone opened the address of a list directly.
  for (const view of ["library", "search"]) {
    assert.deepEqual(rules.above({ route: { view }, trail: [] }), { address: `#/${view}`, title: null, trail: [] });
  }
});

// Titles come from strangers. The policy of the page is only the second line
// of defence.
test("no script makes HTML from text", () => {
  for (const name of ["app.js", "rows.js", "rules.js"]) {
    const script = readFileSync(new URL(`../files/${name}`, import.meta.url), "utf8");
    const bad = /innerHTML|outerHTML|insertAdjacentHTML|setHTML|document\.write|DOMParser|\beval\b|new Function/;
    assert.doesNotMatch(script, bad, name);
  }
  const page = readFileSync(new URL("../files/index.html", import.meta.url), "utf8");
  assert.doesNotMatch(page, /\son\w+=|\sstyle=|<script(?! type="module" src="\/app\.js"><\/script>)/);
});
