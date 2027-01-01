// What the page shows and asks. These are pure functions: they touch no page
// and no network, so Node can test them.

/** `4:05`, or `1:04:05` from an hour on. */
export function time(millis) {
  const seconds = Math.floor(millis / 1000);
  const two = (number) => String(number).padStart(2, "0");
  const [h, m, s] = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60];
  return h > 0 ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`;
}

/** The length of a track, or null. Some media servers say zero if they do not know it. */
export const length = (millis) => millis || null;

export const count = (number, one, many) => `${number} ${number === 1 ? one : many}`;

/**
 * The position in the current track, some time after the state came. It moves
 * only while the player says so, and not past the end.
 */
export function position(current, elapsed) {
  if (!current?.position) return null;
  const { time, is_moving } = current.position;
  const now = is_moving ? time + Math.max(0, elapsed) : time;
  return Math.min(now, length(current.duration) ?? Infinity);
}

/**
 * Where someone holds the progress bar, or null. `held` is `{entry, time}`. A
 * place in one track means nothing in the next one.
 */
export const heldTime = (held, current) =>
  held && held.entry === current?.entry.number ? held.time : null;

/** How far a key moves the progress bar, or 0. Firefox moves it by only 1 ms. */
export const keyStep = (key) =>
  ({ ArrowLeft: -5_000, ArrowDown: -5_000, ArrowRight: 5_000, ArrowUp: 5_000 })[key] ?? 0;

/** Where the music goes on soon. */
export function coming(place) {
  if (place.position === 0) return `Soon: ${place.entry.title}`;
  if (place.seek_from === null) return `Soon: ${place.entry.title}, ${time(place.position)}`;
  const sign = place.position < place.seek_from ? "-" : "+";
  return `Soon: ${time(place.position)} (${sign}${time(Math.abs(place.position - place.seek_from))})`;
}

const PLAYBACK = {
  idle: "",
  starting: "Starting. This can take 10 seconds.",
  waiting: "Waiting for the media server",
  playing: "Playing",
  paused: "Paused",
  stopped: "Stopped",
  other_app: "",
};

/** One line about the music. Without a connection, nobody knows what plays. */
export function status(link, state) {
  if (link.is !== "here") return "";
  return state.coming ? coming(state.coming) : PLAYBACK[state.playback];
}

/**
 * What a person must know now, or null. `link` is the connection:
 * `{is: "connecting" | "lost" | "here"}`, or `{is: "away", text}`.
 */
export function notice(link, state) {
  const error = (text) => ({ text, isError: true });
  const note = (text) => ({ text, isError: false });
  if (link.is === "connecting") return note("Connecting...");
  if (link.is === "lost") return error("The connection is lost. Trying again...");
  if (link.is === "away") return error(link.text);
  if (state.error) return error(state.error);
  if (state.is_offline) return error("The amplifier does not answer.");
  if (state.playback === "other_app") return note("Another app uses the amplifier.");
  if (state.adding > 0) return note("Adding tracks...");
  if (state.playback === "waiting") {
    return note("The media server is away. The music goes on when it is back.");
  }
  return null;
}

/** Whether the button must pause. Two phones can press at once, so the page never sends "toggle". */
export const isActive = (state) => ["starting", "waiting", "playing"].includes(state.playback);

const STARTS_MUSIC = ["play", "next", "previous", "jump"];

/** What to ask before this request, or null. */
export function question(ask, state, queueLength) {
  const name = typeof ask.command === "object" ? Object.keys(ask.command)[0] : ask.command;
  if (name === "clear") {
    return { text: "Clear the queue? The music stops.", yes: "Clear" };
  }
  const replaces = ask.add?.mode === "replace";
  const takesOver = state.playback === "other_app" && (replaces || STARTS_MUSIC.includes(name));
  const losesQueue = replaces && queueLength > 0;
  if (!takesOver && !losesQueue) return null;
  const parts = [
    takesOver && "Another app uses the amplifier. Its music stops.",
    losesQueue && `This replaces the queue of ${count(queueLength, "track", "tracks")}.`,
  ];
  return { text: `${parts.filter(Boolean).join(" ")} Go on?`, yes: "Play now" };
}

/** What happened to the tracks. */
export function added({ tracks, left_out, is_full }) {
  const parts = [tracks > 0 ? `Added ${count(tracks, "track", "tracks")}.` : "Nothing was added."];
  if (left_out > 0) {
    parts.push(`Left out ${left_out}: the amplifier cannot play them, or they are lists.`);
  }
  if (is_full) parts.push("The queue is full.");
  return parts.join(" ");
}

/** The answer in this text, or null if there is none. */
export function parse(text) {
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

/** An error of the player as a sentence. */
export function sentence(text) {
  const end = /[.!?]$/.test(text) || text === "" ? "" : ".";
  return text.charAt(0).toUpperCase() + text.slice(1) + end;
}

const UNPLAYABLE = {
  no_file: "This track has no file that the amplifier can get.",
  unsafe_address: "The address of this file is not safe, so it is not used.",
};

/** An album or a track in one form, for the rows of the library and the search. */
export function describe(object, showsAlbum) {
  const { container, track } = object;
  const { id, title, artist } = container ?? track;
  const songs = container?.child_count == null ? null : count(container.child_count, "item", "items");
  const parts = container ? [artist, songs] : [artist, showsAlbum && track.album];
  return {
    id,
    title,
    sub: parts.filter(Boolean).join(" · "),
    isContainer: container !== undefined,
    length: track && length(track.duration) ? time(track.duration) : "",
    problem: track?.unplayable ? UNPLAYABLE[track.unplayable] : null,
  };
}

/** Whether each word of the filter is in the title or the artist. */
export function matches(object, filter) {
  const { title, artist } = object.container ?? object.track;
  const text = `${title}\n${artist ?? ""}`.toLowerCase();
  return words(filter.toLowerCase()).every((word) => text.includes(word));
}

export const words = (text) => text.split(/\s+/).filter(Boolean);

/** The rows to draw, as `[from, to)`, with some more on both sides. */
export function visible(top, height, row, total, more) {
  const inside = (index) => Math.min(Math.max(index, 0), total);
  return [inside(Math.floor(top / row) - more), inside(Math.ceil((top + height) / row) + more)];
}

/** The view that the part of the address after `#` names. */
export function route(hash) {
  const [, view, rest = ""] = /^#\/(library|search)\/?(.*)$/.exec(hash) ?? [];
  try {
    const name = decodeURIComponent(rest);
    if (view === "library") return { view, id: name || "0" };
    if (view === "search") return { view, words: name };
  } catch {
    // Someone wrote the address by hand.
  }
  return { view: "queue" };
}

export function address({ view, id, words }) {
  const name = view === "library" ? (id === "0" ? "" : id) : words;
  return `#/${view}${name ? `/${encodeURIComponent(name)}` : ""}`;
}

/** The lists that someone came through to a list below this one, as `{address, title}`. */
export const trailBelow = ({ address, title, trail }) => [...trail, { address, title }];

/** Where the arrow goes: the list that someone came from, or the top of the view. */
export function above({ route: { view }, trail }) {
  const { address, title } = trail.at(-1) ?? { address: `#/${view}`, title: null };
  return { address, title, trail: trail.slice(0, -1) };
}
