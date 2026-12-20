// The connections the core has made lately, read from its access log:
// `from 192.168.1.7:51514 accepted tcp:example.com:443 [mixed -> proxy]`.
// Xray keeps no list of live connections, so this is what was opened, not
// what is still open.

import type { LogLine, Rule, RuleAction, RuleKind } from "./api";

/** Where a connection went. */
export type ConnectionRoute = "proxy" | "direct" | "block" | "corp" | "other";

export interface AccessEntry {
  /** The device that asked: an address without the port. */
  source: string;
  network: "tcp" | "udp";
  host: string;
  port: number;
  /** The outbound's tag, as the core logs it. */
  outbound: string;
}

export interface Connection {
  host: string;
  kind: RuleKind;
  /** The latest one's. */
  port: number;
  network: "tcp" | "udp";
  route: ConnectionRoute;
  outbound: string;
  /** How many times it was opened. */
  count: number;
  /** Unix milliseconds of the latest. */
  last: number;
  /** The devices that asked for it. */
  sources: string[];
  /** The apps that made it, when the system told (desktop); else empty. */
  apps: string[];
}

/** The key of connections with no known app in a filter. */
export const NO_APP = "";

/** `host:port` or `[v6]:port` -> the two parts. */
function splitPort(value: string): [string, number] | null {
  const at = value.lastIndexOf(":");
  if (at <= 0) return null;
  const port = Number(value.slice(at + 1));
  if (!Number.isInteger(port) || port < 0 || port > 65535) return null;
  const host = value.slice(0, at).replace(/^\[|\]$/g, "");
  return host ? [host, port] : null;
}

/** The target of a plain-HTTP proxy request, which xray logs as a URL. */
function splitUrl(value: string): [string, number] | null {
  const match = /^(https?):\/\/(\[[^\]]+\]|[^/:?#]+)(?::(\d+))?/i.exec(value);
  if (!match) return null;
  const port = match[3] ? Number(match[3]) : match[1].toLowerCase() === "https" ? 443 : 80;
  const host = match[2].replace(/^\[|\]$/g, "");
  return host && port <= 65535 ? [host, port] : null;
}

export function parseAccess(text: string): AccessEntry | null {
  const match = /^from (?:(?:tcp|udp):)?(\S+) accepted (?:(?:\/\/)?(tcp|udp):)?(\S+) \[([^\]]*)\]/.exec(text.trim());
  if (!match) return null;
  const source = splitPort(match[1]);
  // Through the HTTP proxy the target has no network: `//host:port` for
  // CONNECT, a whole URL for plain HTTP.
  const target = match[2] || match[3].startsWith("//") ? splitPort(match[3].replace(/^\/\//, "")) : splitUrl(match[3]);
  if (!target) return null;
  // `inbound -> outbound`, or `inbound >> outbound` when a balancer picked it.
  const outbound = match[4].split(/\s(?:->|>>)\s/).pop()?.trim() ?? "";
  if (!outbound) return null;
  return {
    source: source ? source[0] : match[1],
    network: (match[2] ?? "tcp") as "tcp" | "udp",
    host: target[0].toLowerCase(),
    port: target[1],
    outbound,
  };
}

/** The outbound's tag in a word: `proxy` and the servers of chains and rules
 * (`proxy-…`) are the VPN, `corp…` a work network. */
export function routeOf(outbound: string): ConnectionRoute {
  if (outbound === "direct") return "direct";
  if (outbound === "block") return "block";
  if (outbound === "proxy" || outbound.startsWith("proxy-") || outbound === "fragment") return "proxy";
  if (outbound.startsWith("corp")) return "corp";
  return "other";
}

export function isIp(host: string): boolean {
  return /^\d{1,3}(\.\d{1,3}){3}$/.test(host) || host.includes(":");
}

/** The core's own lookups and counters are not the user's connections. */
function own(entry: AccessEntry): boolean {
  return entry.outbound === "dns-out" || entry.outbound === "metrics" || entry.outbound === "dns";
}

/** One row per host, the latest first. */
export function connectionsOf(lines: LogLine[]): Connection[] {
  const byHost = new Map<string, Connection>();
  for (const line of lines) {
    if (line.level !== "access") continue;
    const entry = parseAccess(line.text);
    if (!entry || own(entry)) continue;
    const known = byHost.get(entry.host);
    if (known) {
      known.count += 1;
      if (!known.sources.includes(entry.source)) known.sources.push(entry.source);
      if (line.app && !known.apps.includes(line.app)) known.apps.push(line.app);
      if (line.time >= known.last) {
        Object.assign(known, { last: line.time, port: entry.port, network: entry.network, outbound: entry.outbound, route: routeOf(entry.outbound) });
      }
    } else {
      byHost.set(entry.host, {
        host: entry.host,
        kind: isIp(entry.host) ? "ip" : "domain",
        port: entry.port,
        network: entry.network,
        route: routeOf(entry.outbound),
        outbound: entry.outbound,
        count: 1,
        last: line.time,
        sources: [entry.source],
        apps: line.app ? [line.app] : [],
      });
    }
  }
  return [...byHost.values()].sort((a, b) => b.last - a.last);
}

/** The apps in the rows with how many rows each has, most first. */
export function appsIn(rows: Connection[]): { app: string; count: number }[] {
  const counts = new Map<string, number>();
  for (const row of rows) for (const app of row.apps) counts.set(app, (counts.get(app) ?? 0) + 1);
  return [...counts].map(([app, count]) => ({ app, count })).sort((a, b) => b.count - a.count || a.app.localeCompare(b.app));
}

/** The rows of one app; `NO_APP` is the rows without one. An empty `app` means all. */
export function ofApp(rows: Connection[], app: string | null): Connection[] {
  if (app === null) return rows;
  return rows.filter((row) => (app === NO_APP ? row.apps.length === 0 : row.apps.includes(app)));
}

/** The rows sorted by app (those without one last), the latest first within an app. */
export function sortByApp(rows: Connection[]): Connection[] {
  const key = (row: Connection) => (row.apps.length ? [...row.apps].sort((a, b) => a.localeCompare(b))[0].toLowerCase() : null);
  return [...rows].sort((a, b) => {
    const [x, y] = [key(a), key(b)];
    if (x === y) return b.last - a.last;
    if (x === null) return 1;
    if (y === null) return -1;
    return x.localeCompare(y);
  });
}

export interface AppGroup {
  /** `NO_APP` for the connections whose app is unknown. */
  app: string;
  items: Connection[];
}

/** The rows in groups by app, groups by name with the unknown last. A row made
 * by several apps is in each of their groups. */
export function groupByApp(rows: Connection[]): AppGroup[] {
  const groups = new Map<string, Connection[]>();
  for (const row of rows) {
    for (const app of row.apps.length ? row.apps : [NO_APP]) {
      const group = groups.get(app);
      if (group) group.push(row);
      else groups.set(app, [row]);
    }
  }
  return [...groups]
    .map(([app, items]) => ({ app, items }))
    .sort((a, b) => (a.app === NO_APP ? 1 : b.app === NO_APP ? -1 : a.app.localeCompare(b.app, undefined, { sensitivity: "base" })));
}

/** The rule made for this host from the list, if there is one. */
export function ruleFor(rules: Rule[], connection: Pick<Connection, "host" | "kind">): Rule | undefined {
  return rules.find((rule) => rule.kind === connection.kind && rule.value.trim().toLowerCase() === connection.host.toLowerCase());
}

/** The rules with this host sent to `action`: its rule changed in place, or a
 * new one put first, where it wins over the others. */
export function withRule(rules: Rule[], connection: Pick<Connection, "host" | "kind">, action: RuleAction, id: string): Rule[] {
  const existing = ruleFor(rules, connection);
  if (existing) return rules.map((rule) => (rule.id === existing.id ? { ...rule, action, enabled: true } : rule));
  return [{ id, kind: connection.kind, value: connection.host, action, enabled: true }, ...rules];
}
