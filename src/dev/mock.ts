// Development only (imported behind `import.meta.env.DEV` in main.ts, so it is
// never part of a production build): a stand-in for the Tauri backend, so the
// UI can be looked at in a plain browser. `?tv=1` shows the Android TV layout,
// `?empty=1` a first start without servers, `?theme=gamer|anime`, `?mode=light|dark`, `?lang=en`, `?off=1` disconnected, `?subs=4` four subscriptions and some servers of your own.
import { emit } from "@tauri-apps/api/event";
import { mockIPC } from "@tauri-apps/api/mocks";

import type { Settings, Snapshot } from "../lib/api";

const params = new URLSearchParams(location.search);
const now = () => Math.floor(Date.now() / 1000);

const SERVERS: Snapshot["servers"] = [
  ["ams", "🇳🇱 Нидерланды, Амстердам", "vless", "reality", 48],
  ["fra", "🇩🇪 Германия, Франкфурт", "vless", "reality", 61],
  ["hel", "🇫🇮 Финляндия, Хельсинки", "hysteria2", "tls", 132],
  ["nyc", "🇺🇸 США, Нью-Йорк", "trojan", "tls", -1],
].map(([id, name, protocol, security, delay]) => ({
  id: id as string,
  name: name as string,
  protocol: protocol as string,
  address: `${id}.example.test`,
  port: 443,
  transport: "tcp",
  security: security as string,
  link: null,
  subscriptionId: "sub",
  delayMs: delay as number,
}));

const SUBS = Number(params.get("subs") ?? 1);
const subscriptions: Snapshot["subscriptions"] = Array.from({ length: SUBS }, (_, n) => ({
  id: n === 0 ? "sub" : `sub${n}`,
  name: ["Моя подписка", "Резерв", "Работа", "Друзья", "Тест"][n] ?? `Подписка ${n + 1}`,
  url: "https://example.test/sub",
  updatedAt: now() - 600 * (n + 1),
  updateIntervalHours: 12,
  userInfo: { upload: 2e9, download: (18 - n * 4) * 1e9, total: 100e9, expire: now() + 86400 * (20 + n) },
  hwidActive: n === 0,
  supportUrl: null,
  webPageUrl: null,
  announce: null,
  lastError: null,
}));
const servers: Snapshot["servers"] = SUBS > 1
  ? [
      ...SERVERS.slice(0, 2).map((server) => ({ ...server, id: `own-${server.id}`, subscriptionId: null, name: `🇸🇪 Свой ${server.id}` })),
      ...subscriptions.flatMap((sub, n) =>
        SERVERS.map((server, k) => ({ ...server, id: n === 0 ? server.id : `${sub.id}-${server.id}`, subscriptionId: sub.id, delayMs: k === 3 ? -1 : 40 + n * 17 + k * 23 })),
      ),
    ]
  : SERVERS;

const settings = {
  mode: "tun",
  mixedPort: 10808,
  allowLan: false,
  proxyAuth: false,
  proxyUser: "uniray",
  proxyPassword: "x",
  routingPreset: "bypassRu",
  customRoutes: { local: "direct", ru: "proxy", global: "proxy" },
  serviceRoutes: params.has("svc") ? { youtube: "proxy", steam: "direct", telegram: "proxy" } : {},
  customRules: [{ id: "r1", kind: "domain", value: "example.com", action: "direct", enabled: true }],
  remoteDns: "https://1.1.1.1/dns-query",
  directDns: "https://8.8.8.8/dns-query",
  directDnsFromNetwork: false,
  ipv6: false,
  sendHwid: true,
  logLevel: "warning",
  interfaceName: "utun9",
  killSwitch: true,
  killSwitchLan: true,
  perApp: { mode: "off", packages: [] },
  stealth: false,
  stealthRootTun: false,
  keepAwake: false,
  blockAds: false,
  autoUpdateHours: 12,
  selectedServer: SUBS > 1 ? "sub2-hel" : "ams",
  locale: params.get("lang"),
  theme: params.get("theme") ?? "classic",
  colorMode: params.get("mode") ?? "system",
  customStyle: { accent: params.has("accent") ? `#${params.get("accent")}` : "", tint: params.get("tint") ?? "", shape: params.get("shape") ?? "" },
  mascot: params.get("mascot") ?? "auto",
  delayTestMode: "http",
  probeUrl: "http://cp.cloudflare.com/generate_204",
  tlsFragment: false,
  tlsFragmentLength: "100-200",
  tlsFragmentInterval: "10-20",
  tlsFragmentPackets: "tlshello",
  tlsFingerprint: "auto",
  userAgent: "",
  tcpFastOpen: false,
  allowInsecure: false,
  wgMtu: 1280,
  autoConnect: false,
  autoFailover: false,
  autoRecover: false,
  checkUpdates: true,
  mcpEnabled: false,
  mcpPort: 10819,
  mcpToken: "",
} as unknown as Settings;

const corp = (id: string, name: string) => ({
  id,
  kind: "openVpn",
  enabled: true,
  name,
  info: { host: "vpn.example.test", port: 1194, proto: "udp", needsCredentials: false, staticChallenge: null },
  gateway: "",
  certName: "",
  hasCert: false,
  hasCertPassword: false,
  username: "",
  hasPassword: false,
  otpMode: "off",
  hasOtpSecret: false,
  usePushed: true,
  routes: [],
  domains: [],
  dns: [],
  via: { kind: "direct" },
  learned: { routes: [id === "office" ? "10.8.0.0/16" : "172.20.0.0/16"], dns: [], domains: [] },
});

/** The user's own mascot. */
const pictures: Record<string, string> = {};

const connected = params.get("off") === null;
const snapshot = {
  servers: params.has("empty") ? [] : servers,
  subscriptions: params.has("empty") ? [] : subscriptions,
  settings,
  connection: {
    status: connected ? "connected" : "disconnected",
    serverId: connected ? (SUBS > 1 ? "sub2-hel" : "ams") : null,
    mode: "tun",
    since: connected ? now() - 2537 : null,
    error: null,
    mixedPort: null,
    check: { ok: true, latencyMs: 212, ip: "203.0.113.7", country: "NL", server: null, error: null, at: now() - 30 },
    corps: { office: { state: "up", address: "10.8.0.6" }, lab: { state: "up", address: "172.20.0.4" } },
  },
  device: { hwid: "dev", os: "macOS", osVersion: "15", model: "Mac" },
  version: "0.4.4",
  platform: params.has("phone") ? "android" : "macos",
  tv: params.has("tv"),
  testing: false,
  testDone: 0,
  testTotal: 0,
  features: { stealth: true, adBlock: true, updates: true },
  corps: [corp("office", "Офис"), corp("lab", "Тестовый стенд")],
  corpAvailable: true,
  killSwitchArmed: true,
  corpKinds: ["openVpn", "checkPoint"],
} as unknown as Snapshot;

function push() {
  void emit("state", structuredClone(snapshot));
}

export async function installMock() {
  mockIPC(
    (cmd, args) => {
      const a = (args ?? {}) as Record<string, any>;
      switch (cmd) {
        case "get_state":
          return structuredClone(snapshot);
        case "get_logs":
          return [
            ...[1, 2, 3].map((id) => ({ id, time: Date.now() - id * 1000, level: id === 2 ? "warning" : "info", text: `sample log line ${id}` })),
            ...[
              "from 127.0.0.1:51514 accepted tcp:www.youtube.com:443 [mixed -> proxy]",
              "from 127.0.0.1:51520 accepted tcp:example.com:443 [mixed -> direct]",
              "from 192.168.1.23:40112 accepted tcp:api.telegram.org:443 [mixed -> proxy]",
              "from 127.0.0.1:51533 accepted tcp:gosuslugi.ru:443 [mixed -> direct]",
              "from 192.168.1.23:40118 accepted udp:149.154.167.51:443 [mixed -> proxy]",
              "from 127.0.0.1:51540 accepted tcp:ads.tracker.test:443 [mixed -> block]",
              "from 127.0.0.1:51544 accepted tcp:git.office.test:22 [mixed -> corp-via]",
              "from 127.0.0.1:51551 accepted tcp:www.youtube.com:443 [mixed -> proxy]",
            ].map((text, index) => ({ id: 10 + index, time: Date.now() - (9 - index) * 4000, level: "access", text })),
          ];
        case "take_notices":
        case "take_deep_links":
          return [];
        case "save_settings":
          snapshot.settings = a.settings;
          push();
          return null;
        case "custom_mascot":
          return { ...pictures };
        case "set_custom_mascot":
          if (a.image) pictures[a.state] = a.image;
          else delete pictures[a.state];
          void emit("custom-mascot");
          return null;
        case "select_server":
          snapshot.settings.selectedServer = a.id;
          if (snapshot.connection.status === "connected") snapshot.connection.serverId = a.id;
          push();
          return null;
        case "connect":
          Object.assign(snapshot.connection, { status: "connected", serverId: snapshot.settings.selectedServer ?? "ams", since: now() });
          push();
          return null;
        case "disconnect":
          Object.assign(snapshot.connection, { status: "disconnected", serverId: null, since: null });
          push();
          return null;
        case "corp_switch": {
          const corps = snapshot.connection.corps as Record<string, unknown>;
          if (a.on) corps[a.id] = { state: "up", address: "10.0.0.2" };
          else delete corps[a.id];
          push();
          return null;
        }
        default:
          return null;
      }
    },
    { shouldMockEvents: true },
  );
  setInterval(() => {
    if (snapshot.connection.status !== "connected") return;
    const wave = 1 + Math.sin(Date.now() / 2000) * 0.4;
    void emit("traffic", { up: 31e6, down: 412e6, upSpeed: 0.6e6 * wave, downSpeed: 4.2e6 * wave });
  }, 1000);
}
