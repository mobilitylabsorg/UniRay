// A small Easter egg for friends: seven quick taps on the logo (or on the
// version in the settings) add a theme and a mascot to the lists. Nothing
// else depends on it; what was chosen stays chosen either way.

import { ref } from "vue";

const KEY = "uniray.zebra";
const TAPS = 7;
const WINDOW_MS = 3000;

function stored(): boolean {
  try {
    return localStorage.getItem(KEY) === "1";
  } catch {
    return false;
  }
}

/** Whether the hidden theme and mascot are in the lists. */
export const unlocked = ref(stored());

/** Counts taps: `TAPS` of them within `WINDOW_MS` are the key. */
export function tapCounter(taps = TAPS, windowMs = WINDOW_MS) {
  let times: number[] = [];
  return (now: number): boolean => {
    times = [...times.filter((time) => now - time < windowMs), now];
    if (times.length < taps) return false;
    times = [];
    return true;
  };
}

const counter = tapCounter();

/** A tap on a secret spot; true when this one opened the lists. */
export function secretTap(now = Date.now()): boolean {
  if (unlocked.value || !counter(now)) return false;
  unlocked.value = true;
  try {
    localStorage.setItem(KEY, "1");
  } catch {
    // Without storage it lasts until the app is closed.
  }
  return true;
}
