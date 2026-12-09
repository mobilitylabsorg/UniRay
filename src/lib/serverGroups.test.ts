import { describe, expect, it } from "vitest";

import {
  anyOpen,
  bestPing,
  isCollapsedByDefault,
  isOpen,
  loadCollapsed,
  MANUAL,
  prune,
  setAll,
  validChip,
  visibleGroups,
  withCollapsed,
  type GroupMeta,
  type OpenContext,
} from "./serverGroups";

const group = (id: string, matches = 2, total = 2): GroupMeta => ({ id, total, matches });
const ctx = (over: Partial<OpenContext> = {}): OpenContext => ({
  groupCount: 4,
  selectedGroup: "b",
  collapsed: {},
  chip: "all",
  filtering: false,
  ...over,
});

describe("bestPing", () => {
  it("ignores failed and unmeasured servers", () => {
    expect(bestPing([null, -1, 120, 48, 0])).toBe(48);
    expect(bestPing([null, -1])).toBeNull();
    expect(bestPing([])).toBeNull();
  });
});

describe("default state", () => {
  it("opens everything with one or two groups", () => {
    expect(isCollapsedByDefault(1, MANUAL, null)).toBe(false);
    expect(isCollapsedByDefault(2, "a", "b")).toBe(false);
  });
  it("opens only the selected server's group with three or more", () => {
    expect(isCollapsedByDefault(3, "a", "b")).toBe(true);
    expect(isCollapsedByDefault(3, "b", "b")).toBe(false);
    expect(isCollapsedByDefault(5, "a", null)).toBe(true);
  });
});

describe("isOpen", () => {
  it("follows the default, then the saved choice", () => {
    expect(isOpen(group("a"), ctx())).toBe(false);
    expect(isOpen(group("b"), ctx())).toBe(true);
    expect(isOpen(group("a"), ctx({ collapsed: { a: false } }))).toBe(true);
    expect(isOpen(group("b"), ctx({ collapsed: { b: true } }))).toBe(false);
  });
  it("a chip opens its group whatever was saved", () => {
    expect(isOpen(group("a"), ctx({ chip: "a", collapsed: { a: true } }))).toBe(true);
  });
  it("a search opens the groups with matches and ignores the saved choice", () => {
    const filtering = ctx({ filtering: true, collapsed: { b: true } });
    expect(isOpen(group("a", 1), filtering)).toBe(true);
    expect(isOpen(group("b", 1), filtering)).toBe(true);
    expect(isOpen(group("c", 0), filtering)).toBe(false);
  });
});

describe("visibleGroups", () => {
  const groups = [group("a"), group("b", 0), group("c")];
  it("shows all, or the chosen one", () => {
    expect(visibleGroups(groups, "all", false)).toHaveLength(3);
    expect(visibleGroups(groups, "c", false).map((g) => g.id)).toEqual(["c"]);
  });
  it("hides the groups without matches while filtering", () => {
    expect(visibleGroups(groups, "all", true).map((g) => g.id)).toEqual(["a", "c"]);
    expect(visibleGroups(groups, "b", true)).toEqual([]);
  });
});

describe("chips and saved choices", () => {
  it("a chip of a deleted group falls back to all", () => {
    expect(validChip("x", [group("a")])).toBe("all");
    expect(validChip("a", [group("a")])).toBe("a");
    expect(validChip("all", [])).toBe("all");
  });
  it("collapses and opens all", () => {
    const groups = [group("a"), group("b")];
    expect(setAll(groups, true)).toEqual({ a: true, b: true });
    expect(anyOpen(groups, ctx({ groupCount: 2, collapsed: setAll(groups, true) }))).toBe(false);
    expect(anyOpen(groups, ctx({ groupCount: 2, collapsed: setAll(groups, false) }))).toBe(true);
  });
  it("sets one without changing the others and prunes the gone", () => {
    expect(withCollapsed({ a: true }, "b", false)).toEqual({ a: true, b: false });
    expect(prune({ a: true, gone: false }, [{ id: "a" }])).toEqual({ a: true });
  });
  it("reads the saved state leniently", () => {
    expect(loadCollapsed(null)).toEqual({});
    expect(loadCollapsed("not json")).toEqual({});
    expect(loadCollapsed("[1]")).toEqual({});
    expect(loadCollapsed('{"a":true,"b":"x","c":false}')).toEqual({ a: true, c: false });
  });
});
