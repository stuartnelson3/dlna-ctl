// A long list. Only the rows on the screen are a part of the page, so 10,000
// tracks scroll as smoothly as 10.

import { visible } from "./rules.js";

/** More rows on both sides, so that the Tab key always finds the next one. */
const MORE = 8;

export class Rows {
  #scroller;
  #list;
  #kind;
  #items = [];
  /** The rows on the page, by key. */
  #rows = new Map();
  #isWaiting = false;

  /** `kind` has `key(item)`, `create()` and `fill(row, item, index)`. */
  constructor(scroller, kind) {
    this.#scroller = scroller;
    this.#list = scroller.querySelector("ul");
    this.#kind = kind;
    scroller.addEventListener("scroll", () => this.#drawSoon(), { passive: true });
    new ResizeObserver(() => this.#drawSoon()).observe(scroller);
  }

  show(items) {
    this.#items = items;
    this.draw();
  }

  isOnScreen() {
    return this.#scroller.clientHeight > 0;
  }

  top() {
    return this.#scroller.scrollTop;
  }

  scrollTo(top) {
    this.#scroller.scrollTop = top;
    this.draw();
  }

  /** Scrolls to this row. False if nobody can see the list now. */
  reveal(index) {
    const { clientHeight } = this.#scroller;
    if (clientHeight === 0) return false;
    this.scrollTo((index + 0.5) * this.#rowHeight() - clientHeight / 2);
    return true;
  }

  #drawSoon() {
    if (this.#isWaiting) return;
    this.#isWaiting = true;
    requestAnimationFrame(() => {
      this.#isWaiting = false;
      this.draw();
    });
  }

  /** The style has the height in rem, and the user chooses the size of the text. */
  #rowHeight() {
    const root = getComputedStyle(document.documentElement);
    return parseFloat(root.getPropertyValue("--row")) * parseFloat(root.fontSize);
  }

  draw() {
    const height = this.#rowHeight();
    const { length } = this.#items;
    this.#list.style.height = `${length * height}px`;
    const { scrollTop, clientHeight } = this.#scroller;
    const [from, to] = visible(scrollTop, clientHeight, height, length, MORE);
    const focus = document.activeElement;
    const old = this.#rows;
    this.#rows = new Map();
    const rows = [];
    for (let index = from; index < to; index++) {
      const item = this.#items[index];
      const key = this.#kind.key(item);
      const row = old.get(key) ?? this.#kind.create();
      row.item = item;
      row.style.top = `${index * height}px`;
      row.setAttribute("aria-setsize", length);
      row.setAttribute("aria-posinset", index + 1);
      this.#kind.fill(row, item, index);
      this.#rows.set(key, row);
      rows.push(row);
    }
    const isSame = rows.length === this.#list.childElementCount &&
      rows.every((row, index) => this.#list.children[index] === row);
    if (isSame) return;
    this.#list.replaceChildren(...rows);
    // A row that moves in the page loses the focus.
    if (focus !== document.activeElement && this.#list.contains(focus)) {
      focus.focus({ preventScroll: true });
    }
  }
}
