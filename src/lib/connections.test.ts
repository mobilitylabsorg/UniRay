import { describe, expect, it } from "vitest";

import type { LogLine, Rule } from "./api";
import { appsIn, connectionsOf, groupByApp, NO_APP, ofApp, parseAccess, routeOf, ruleFor, sortByApp, withRule } from "./connections";

const line = (id: number, text: string, level: LogLine["level"] = "access"): LogLine => ({ id, time: 1000 + id, level, text });

describe("parseAccess", () => {
  it("reads a proxy's line", () => {
    expect(parseAccess("from 192.168.1.7:51514 accepted tcp:Example.com:443 [mixed -> proxy]")).toEqual({
      source: "192.168.1.7",
      network: "tcp",
      host: "example.com",
      port: 443,
      outbound: "proxy",
    });
  });

  it("reads a prefixed source, an IPv6 target, a balancer's pick and a user", () => {
    expect(parseAccess("from tcp:10.0.0.2:5 accepted udp:[2a00:1450::8a]:443 [tun >> proxy-3] email: me")).toEqual({
      source: "10.0.0.2",
      network: "udp",
      host: "2a00:1450::8a",
      port: 443,
      outbound: "proxy-3",
    });
  });

  it("reads a plain-HTTP proxy request, logged as a URL", () => {
    expect(parseAccess("from 127.0.0.1:33524 accepted http://Example.com/ [mixed >> proxy]")).toEqual({
      source: "127.0.0.1",
      network: "tcp",
      host: "example.com",
      port: 80,
      outbound: "proxy",
    });
    expect(parseAccess("from 127.0.0.1:1 accepted http://a.example:8080/x?y=1 [mixed -> direct]")?.port).toBe(8080);
    expect(parseAccess("from 127.0.0.1:1 accepted //Example.com:443 [mixed >> proxy]")).toMatchObject({
      network: "tcp",
      host: "example.com",
      port: 443,
    });
    expect(parseAccess("from 127.0.0.1:1 accepted garbage [mixed -> direct]")).toBeNull();
  });

  it("skips what is not an accepted connection", () => {
    expect(parseAccess("from 1.2.3.4:5 rejected  proxy/vless: bad user")).toBeNull();
    expect(parseAccess("sample log line")).toBeNull();
  });
});

describe("routeOf", () => {
  it("names the outbound", () => {
    expect(["proxy", "proxy-7", "direct", "block", "corp-via", "something"].map(routeOf)).toEqual([
      "proxy",
      "proxy",
      "direct",
      "block",
      "corp",
      "other",
    ]);
  });
});

describe("connectionsOf", () => {
  it("groups by host, the latest first, and leaves the core's own lines out", () => {
    const list = connectionsOf([
      line(1, "from 127.0.0.1:1 accepted tcp:a.example:443 [mixed -> proxy]"),
      line(2, "from 127.0.0.1:2 accepted tcp:10.1.2.3:22 [mixed -> direct]"),
      line(3, "from 192.168.1.9:3 accepted tcp:a.example:80 [mixed -> direct]"),
      line(4, "from 127.0.0.1:4 accepted udp:1.1.1.1:53 [mixed -> dns-out]"),
      line(5, "from 127.0.0.1:1 accepted tcp:b.example:443 [mixed -> proxy]", "info"),
    ]);
    expect(list.map((item) => item.host)).toEqual(["a.example", "10.1.2.3"]);
    expect(list[0]).toMatchObject({ count: 2, port: 80, route: "direct", kind: "domain", sources: ["127.0.0.1", "192.168.1.9"] });
    expect(list[1]).toMatchObject({ kind: "ip", route: "direct" });
  });
});

describe("withRule", () => {
  const rules: Rule[] = [{ id: "r1", kind: "domain", value: "A.example", action: "direct", enabled: false }];

  it("changes the host's rule in place and turns it on", () => {
    const host = { host: "a.example", kind: "domain" as const };
    expect(ruleFor(rules, host)?.id).toBe("r1");
    expect(withRule(rules, host, "block", "new")).toEqual([{ ...rules[0], action: "block", enabled: true }]);
  });

  it("puts a new rule first", () => {
    const next = withRule(rules, { host: "10.1.2.3", kind: "ip" }, "proxy", "new");
    expect(next[0]).toEqual({ id: "new", kind: "ip", value: "10.1.2.3", action: "proxy", enabled: true });
    expect(next).toHaveLength(2);
  });
});

describe("apps", () => {
  const withApp = (id: number, text: string, app?: string): LogLine => ({ ...line(id, text), app });
  const rows = connectionsOf([
    withApp(1, "from 127.0.0.1:1 accepted tcp:a.com:443 [mixed -> proxy]", "chrome.exe"),
    withApp(2, "from 127.0.0.1:2 accepted tcp:b.com:443 [mixed -> direct]", "Telegram"),
    withApp(3, "from 127.0.0.1:3 accepted tcp:c.com:443 [mixed -> direct]"),
    withApp(4, "from 127.0.0.1:4 accepted tcp:a.com:443 [mixed -> proxy]", "Telegram"),
    withApp(5, "from 127.0.0.1:5 accepted tcp:a.com:443 [mixed -> proxy]", "chrome.exe"),
  ]);

  it("collects the apps of a host without repeats", () => {
    expect(rows.find((row) => row.host === "a.com")?.apps).toEqual(["chrome.exe", "Telegram"]);
    expect(rows.find((row) => row.host === "c.com")?.apps).toEqual([]);
  });

  it("counts, filters, sorts and groups by app", () => {
    expect(appsIn(rows)).toEqual([
      { app: "Telegram", count: 2 },
      { app: "chrome.exe", count: 1 },
    ].sort((a, b) => b.count - a.count || a.app.localeCompare(b.app)));
    expect(ofApp(rows, "Telegram").map((row) => row.host).sort()).toEqual(["a.com", "b.com"]);
    expect(ofApp(rows, NO_APP).map((row) => row.host)).toEqual(["c.com"]);
    expect(ofApp(rows, null)).toHaveLength(3);
    expect(sortByApp(rows).map((row) => row.host)).toEqual(["a.com", "b.com", "c.com"]);
    const groups = groupByApp(rows);
    expect(groups.map((group) => group.app)).toEqual(["chrome.exe", "Telegram", NO_APP]);
    expect(groups[1].items.map((row) => row.host).sort()).toEqual(["a.com", "b.com"]);
  });

  it("matches an app's rule regardless of case", () => {
    const rule: Rule = { id: "r", kind: "process", value: "Telegram", action: "proxy", enabled: true };
    expect(ruleFor([rule], { host: "telegram", kind: "process" })).toBe(rule);
    expect(withRule([rule], { host: "Telegram", kind: "process" }, "direct", "n")[0].action).toBe("direct");
  });
});
