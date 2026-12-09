// How the server list is cut into groups (the servers added by hand and one
// group per subscription), which of them are open, and what a chip or a
// search shows. Pure functions; the list component keeps the state.

/** The id of the group of servers added by hand. */
export const MANUAL = "manual";

export interface GroupMeta {
  id: string;
  /** Servers in the group, whatever the filters. */
  total: number;
  /** Servers that pass the search and the protocol filter. */
  matches: number;
}

/** Whether a group is collapsed: true, open: false; a missing id is the default. */
export type Collapsed = Record<string, boolean>;

/** The lowest ping of a group, ignoring failed and unmeasured servers. */
export function bestPing(delays: (number | null)[]): number | null {
  const alive = delays.filter((delay): delay is number => delay !== null && delay > 0);
  return alive.length ? Math.min(...alive) : null;
}

/**
 * The default: with one or two groups all are open; with three or more only
 * the group holding the selected server (all closed when it is in none).
 */
export function isCollapsedByDefault(groupCount: number, id: string, selectedGroup: string | null): boolean {
  return groupCount >= 3 && id !== selectedGroup;
}

export interface OpenContext {
  groupCount: number;
  selectedGroup: string | null;
  collapsed: Collapsed;
  /** The chip chosen: a group id, or "all". */
  chip: string;
  /** A search or a protocol filter is on. */
  filtering: boolean;
}

/**
 * Whether a group shows its servers. A chip opens its group; a search or a
 * filter opens the groups that have matches, without touching what the user
 * chose; otherwise the user's choice, else the default.
 */
export function isOpen(group: GroupMeta, ctx: OpenContext): boolean {
  if (ctx.chip !== "all") return group.id === ctx.chip;
  if (ctx.filtering) return group.matches > 0;
  const chosen = ctx.collapsed[group.id];
  return !(chosen ?? isCollapsedByDefault(ctx.groupCount, group.id, ctx.selectedGroup));
}

/** The groups the chip and the filters leave: a chip shows its group only, a
 * filter drops the groups without matches. */
export function visibleGroups<T extends GroupMeta>(groups: T[], chip: string, filtering: boolean): T[] {
  const chosen = chip === "all" ? groups : groups.filter((group) => group.id === chip);
  return filtering ? chosen.filter((group) => group.matches > 0) : chosen;
}

/** A chip whose group has gone (a deleted subscription) falls back to "all". */
export function validChip(chip: string, groups: { id: string }[]): string {
  return chip === "all" || groups.some((group) => group.id === chip) ? chip : "all";
}

/** The saved choices with one group set. */
export function withCollapsed(collapsed: Collapsed, id: string, value: boolean): Collapsed {
  return { ...collapsed, [id]: value };
}

/** Every group collapsed, or every group open. */
export function setAll(groups: { id: string }[], value: boolean): Collapsed {
  return Object.fromEntries(groups.map((group) => [group.id, value]));
}

/** Whether "collapse all" is the next step: something is open now. */
export function anyOpen(groups: GroupMeta[], ctx: OpenContext): boolean {
  return groups.some((group) => isOpen(group, ctx));
}

/** Choices of groups that no longer exist are dropped. */
export function prune(collapsed: Collapsed, groups: { id: string }[]): Collapsed {
  const ids = new Set(groups.map((group) => group.id));
  return Object.fromEntries(Object.entries(collapsed).filter(([id]) => ids.has(id)));
}

export function loadCollapsed(raw: string | null): Collapsed {
  try {
    const value = JSON.parse(raw ?? "{}");
    if (typeof value !== "object" || value === null || Array.isArray(value)) return {};
    return Object.fromEntries(Object.entries(value).filter(([, flag]) => typeof flag === "boolean")) as Collapsed;
  } catch {
    return {};
  }
}
