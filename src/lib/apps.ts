// App rules (desktop): a rule of kind `process` sends the traffic of an app
// where the rule says. The value is what Xray's `process` matcher reads: an
// executable's name, its full path, or a folder ending in a slash.

import type { Rule, RuleAction, RunningApp } from "./api";

/** Windows' own and the other system processes: the picker hides them by default. */
const SYSTEM_PATH = /^(?:[a-z]:[\\/]windows[\\/]|\/usr\/|\/system\/|\/sbin\/|\/bin\/|\/library\/|\/opt\/homebrew\/sbin\/)/i;

/** A process without a path is one the system keeps to itself (System, Registry). */
export function isSystemApp(app: RunningApp): boolean {
  return !app.path || SYSTEM_PATH.test(app.path);
}

/** The apps that match the search (name or path); a chosen one stays whatever the filters say. */
export function visibleApps(apps: RunningApp[], query: string, showSystem: boolean, chosen: ReadonlySet<string>): RunningApp[] {
  const needle = query.trim().toLowerCase();
  return apps.filter(
    (app) =>
      (showSystem || !isSystemApp(app) || chosen.has(app.name.toLowerCase())) &&
      (!needle || app.name.toLowerCase().includes(needle) || (app.path?.toLowerCase().includes(needle) ?? false)),
  );
}

/** The app of a rule in words: the file name of a path, a folder as it is. */
export function appLabel(value: string): string {
  const trimmed = value.trim();
  if (/[\\/]$/.test(trimmed)) return trimmed;
  return trimmed.split(/[\\/]/).pop() || trimmed;
}

/** The app rules with the same app as `value` (names compare without case and `.exe`, as Windows does). */
function same(a: string, b: string): boolean {
  const key = (value: string) => value.trim().replace(/\\/g, "/").toLowerCase().replace(/\.exe$/, "");
  return key(a) === key(b);
}

/** The rules plus one rule per app that has none yet (the new ones go last, like any rule added by hand). */
export function withAppRules(rules: Rule[], names: string[], action: RuleAction, newId: () => string): Rule[] {
  const added: Rule[] = [];
  for (const name of names) {
    const value = name.trim();
    if (!value) continue;
    const known = [...rules, ...added].some((rule) => rule.kind === "process" && same(rule.value, value));
    if (!known) added.push({ id: newId(), kind: "process", value, action, enabled: true });
  }
  return added.length ? [...rules, ...added] : rules;
}

/** The names of the apps that already have a rule, for the picker to show them ticked. */
export function appsWithRules(rules: Rule[]): string[] {
  return rules.filter((rule) => rule.kind === "process").map((rule) => rule.value);
}
