// The desktop window: narrow for the connection screen, as it has always
// been, and wide while a page that wants the room is open (the routes, the
// connections, the log, the settings). It goes back only if nobody resized it
// in between.

import type { Router } from "vue-router";

import { api } from "./api";

/** Below this the pages are laid out as on a phone (the `nav` breakpoint). */
const WIDE_FROM = 900;
const WIDE = { width: 1040, height: 720 };

interface Size {
  width: number;
  height: number;
}

/** What to do with the window on the way to a page; `grown` is what the last
 * widening did, `null` if the window is as the user left it. */
export function planResize(home: boolean, now: Size, grown: { from: Size; to: Size } | null): { size: Size | null; grown: { from: Size; to: Size } | null } {
  if (!home) {
    if (now.width >= WIDE_FROM) return { size: null, grown };
    const to = { width: WIDE.width, height: Math.max(now.height, WIDE.height) };
    return { size: to, grown: { from: now, to } };
  }
  if (!grown) return { size: null, grown: null };
  const same = (a: Size, b: Size) => Math.abs(a.width - b.width) <= 2 && Math.abs(a.height - b.height) <= 2;
  // Still the old size: the widening has not landed yet, and must not stay.
  const untouched = same(now, grown.to) || same(now, grown.from);
  return { size: untouched ? grown.from : null, grown: null };
}

export function installWindowFit(router: Router, desktop: () => boolean) {
  let grown: { from: Size; to: Size } | null = null;
  router.afterEach((to) => {
    // The menu bar panel is a window of its own, sized by what it shows.
    if (!desktop() || to.name === "panel") return;
    const plan = planResize(to.name === "connect", { width: window.innerWidth, height: window.innerHeight }, grown);
    grown = plan.grown;
    if (!plan.size) return;
    const mine = grown;
    // A small screen gives less than asked for, and not at once (the window
    // is fitted to the screen after the resize): what the window became is
    // what "nobody touched it" is compared with.
    const settle = () => {
      if (mine && grown === mine) mine.to = { width: window.innerWidth, height: window.innerHeight };
    };
    void api
      .resizeWindow(plan.size.width, plan.size.height)
      .then(() => {
        for (const delay of [200, 600, 1500]) setTimeout(settle, delay);
      })
      .catch(() => {});
  });
}
