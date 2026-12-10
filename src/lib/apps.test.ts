import { describe, expect, it } from "vitest";

import type { Rule } from "./api";
import { appLabel, appsWithRules, isSystemApp, visibleApps, withAppRules } from "./apps";

const app = (name: string, path?: string, count = 1) => ({ name, path, count });
const rule = (value: string, kind: Rule["kind"] = "process"): Rule => ({ id: value, kind, value, action: "direct", enabled: true });

describe("system apps", () => {
  it("are those in the Windows folder or without a path", () => {
    expect(isSystemApp(app("svchost.exe", "C:\\Windows\\System32\\svchost.exe"))).toBe(true);
    expect(isSystemApp(app("System"))).toBe(true);
    expect(isSystemApp(app("chrome.exe", "C:\\Program Files\\Google\\Chrome\\chrome.exe"))).toBe(false);
  });
});

describe("visibleApps", () => {
  const apps = [app("chrome.exe", "C:\\Program Files\\Chrome\\chrome.exe"), app("svchost.exe", "C:\\Windows\\System32\\svchost.exe"), app("Steam.exe", "D:\\Steam\\Steam.exe")];
  it("hides the system ones, searches name and path", () => {
    expect(visibleApps(apps, "", false, new Set()).map((a) => a.name)).toEqual(["chrome.exe", "Steam.exe"]);
    expect(visibleApps(apps, "", true, new Set()).length).toBe(3);
    expect(visibleApps(apps, "d:\\steam", false, new Set()).map((a) => a.name)).toEqual(["Steam.exe"]);
  });
  it("keeps a chosen system app", () => {
    expect(visibleApps(apps, "", false, new Set(["svchost.exe"])).length).toBe(3);
  });
});

describe("appLabel", () => {
  it("is the file name of a path and a folder as it is", () => {
    expect(appLabel("C:/Program Files/App/app.exe")).toBe("app.exe");
    expect(appLabel("C:\\Games\\")).toBe("C:\\Games\\");
    expect(appLabel("chrome.exe")).toBe("chrome.exe");
  });
});

describe("withAppRules", () => {
  it("adds a rule for each new app and skips the ones that have it", () => {
    const rules = [rule("example.com", "domain"), rule("Chrome.exe")];
    let n = 0;
    const next = withAppRules(rules, ["chrome", "steam.exe", "steam", " "], "proxy", () => `id${++n}`);
    expect(next.map((r) => r.value)).toEqual(["example.com", "Chrome.exe", "steam.exe"]);
    expect(next[2]).toEqual({ id: "id1", kind: "process", value: "steam.exe", action: "proxy", enabled: true });
  });
  it("returns the same list when nothing is new", () => {
    const rules = [rule("a.exe")];
    expect(withAppRules(rules, ["A.EXE"], "block", () => "x")).toBe(rules);
  });
  it("lists the apps with rules", () => {
    expect(appsWithRules([rule("a.exe"), rule("x.com", "domain")])).toEqual(["a.exe"]);
  });
});
