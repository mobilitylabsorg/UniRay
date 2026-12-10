// A hidden theme and mascot: they join the lists once a check passes,
// and stay there. Only a SHA-256 digest is kept here.
// Nothing else depends on it; what was chosen stays chosen either way.

import { ref } from "vue";

const DIGEST = "ca6d525753c4b89e95b26b57ab230f9b39ab7bc51c14db4ae2dd666fcd08c9a7";

const KEY = "uniray.zebra";

function stored(): boolean {
  try {
    return localStorage.getItem(KEY) === "1";
  } catch {
    return false;
  }
}

/** Whether the hidden theme and mascot are in the lists. */
export const unlocked = ref(stored());

/** The host and the domains above it, down to two labels: `a.b.c` gives `a.b.c` and `b.c`. */
export function suffixes(host: string): string[] {
  const labels = host.trim().toLowerCase().replace(/\.$/, "").split(".").filter(Boolean);
  // An address, not a name.
  if (labels.length < 2 || labels.every((label) => /^\d+$/.test(label)) || host.includes(":")) return [];
  return labels.slice(0, -1).map((_, index) => labels.slice(index).join("."));
}

async function sha256(text: string): Promise<string> {
  const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return [...new Uint8Array(bytes)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

/** Whether one of the hosts is in the domain with this digest. */
export async function opens(hosts: string[], digest = DIGEST): Promise<boolean> {
  for (const name of new Set(hosts.flatMap(suffixes))) {
    if ((await sha256(name)) === digest) return true;
  }
  return false;
}

/** The hosts of the work networks that are connected now; true when this
 * call opened the lists (once: they stay open from then on). */
export async function checkHosts(hosts: string[]): Promise<boolean> {
  if (unlocked.value || !(await opens(hosts).catch(() => false)) || unlocked.value) return false;
  unlocked.value = true;
  try {
    localStorage.setItem(KEY, "1");
  } catch {
    // Without storage it lasts until the app is closed.
  }
  return true;
}
