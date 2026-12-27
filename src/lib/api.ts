// Typed bridge to the Rust backend. The shapes mirror `uniray-core::model`
// and `src-tauri/src/app.rs`.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface Server {
  id: string;
  name: string;
  protocol: string;
  address: string;
  port: number;
  transport: string;
  security: string;
  link: string | null;
  subscriptionId: string | null;
  /** Milliseconds; -1 when the test failed, null when not measured. */
  delayMs: number | null;
  warnings?: string[];
  /** What the server is built from; `outbound` is a plain Xray server. */
  source?: { kind: "outbound" | "config" | "wireGuard" | "naive"; value: unknown };
  /** Advanced node settings: the id of the server this one is reached through. */
  detour?: string | null;
}

/** What the node editor changes (src-tauri/src/nodes.rs); a field left out is kept. */
export interface NodeEdit {
  name?: string;
  address?: string;
  port?: number;
  /** The whole Xray outbound, without `tag`. */
  outbound?: unknown;
}

export interface UserInfo {
  upload: number;
  download: number;
  /** Bytes, 0 means unlimited. */
  total: number;
  /** Unix seconds, null means never. */
  expire: number | null;
}

export interface Subscription {
  id: string;
  name: string;
  url: string;
  updatedAt: number | null;
  updateIntervalHours: number | null;
  userInfo: UserInfo | null;
  hwidActive: boolean;
  supportUrl: string | null;
  webPageUrl: string | null;
  announce: string | null;
  lastError: string | null;
}

export type Mode = "proxy" | "tun";
export type RoutingPreset = "global" | "bypassLan" | "bypassRu" | "custom";
export type RouteAction = "direct" | "proxy" | "block";
/** What happens to each category of traffic. */
export interface Routes {
  local: RouteAction;
  ru: RouteAction;
  global: RouteAction;
}
export type ServiceAction = "default" | "proxy" | "direct" | "block";
export type RuleKind = "domain" | "ip" | "process";
/** A running app: an executable's name, the path of one of its processes, how many run. */
export interface RunningApp {
  name: string;
  path?: string;
  count: number;
}
export type RuleAction = "proxy" | "direct" | "block";
export type PerAppMode = "off" | "allow" | "disallow";
export type Theme = "classic" | "gamer" | "anime" | "zebra" | "custom";
/** The user's own theme (src/lib/customStyle.ts). */
export type CustomTint = "none" | "soft" | "strong";
export type CustomShape = "sharp" | "medium" | "round";
export interface CustomStyle {
  /** `#rrggbb`. */
  accent: string;
  tint: CustomTint;
  shape: CustomShape;
}
/** The illustration on the connection screen; "auto" goes with the theme. */
export type Mascot = "auto" | "none" | "cyber" | "chibi" | "zebra" | "custom";
export type ColorMode = "system" | "light" | "dark";
export type DelayTestMode = "http" | "tcp";

export interface Rule {
  id: string;
  kind: RuleKind;
  value: string;
  action: RuleAction;
  enabled: boolean;
  /** Advanced node settings: the server a `proxy` rule goes through; null is the main one. */
  target?: string | null;
}

/** Advanced node settings: the server each `proxy` category goes through. */
export interface RouteTargets {
  local: string | null;
  ru: string | null;
  global: string | null;
}

export interface Settings {
  mode: Mode;
  mixedPort: number;
  allowLan: boolean;
  proxyAuth: boolean;
  proxyUser: string;
  proxyPassword: string;
  routingPreset: RoutingPreset;
  /** The choices of the "custom" profile. */
  customRoutes: Routes;
  /** Advanced node settings: chains, target servers, node editing. */
  advancedNodes: boolean;
  routeTargets: RouteTargets;
  customRules: Rule[];
  /** Service id (`src/lib/services.ts`) -> action, for the custom profile. A missing id is `default`. */
  serviceRoutes: Record<string, ServiceAction>;
  remoteDns: string;
  directDns: string;
  /** Use the network's own (the provider's) DNS as the direct DNS. */
  directDnsFromNetwork: boolean;
  ipv6: boolean;
  sendHwid: boolean;
  logLevel: string;
  interfaceName: string;
  killSwitch: boolean;
  killSwitchLan: boolean;
  perApp: { mode: PerAppMode; packages: string[] };
  stealth: boolean;
  stealthRootTun: boolean;
  /** Android: keep the tunnel working with the screen off (a wake lock while connected). */
  keepAwake: boolean;
  blockAds: boolean;
  autoUpdateHours: number;
  selectedServer: string | null;
  locale: string | null;
  /** The colour set of the UI and day, night or the system's. */
  theme: Theme;
  /** Empty values until the user sets it: read it through `normalizeStyle`. */
  customStyle: CustomStyle;
  colorMode: ColorMode;
  mascot: Mascot;
  delayTestMode: DelayTestMode;
  probeUrl: string;
  tlsFragment: boolean;
  tlsFragmentLength: string;
  tlsFragmentInterval: string;
  tlsFragmentPackets: string;
  tlsFingerprint: string;
  userAgent: string;
  tcpFastOpen: boolean;
  allowInsecure: boolean;
  wgMtu: number;
  autoConnect: boolean;
  autoFailover: boolean;
  autoRecover: boolean;
  checkUpdates: boolean;
  /** MCP for AI agents on 127.0.0.1 (desktop), with its bearer token. */
  mcpEnabled: boolean;
  mcpPort: number;
  mcpToken: string;
}

/** Elevated access the device offers; only `root`/`shizukuRoot` can do stealth. */
export type PrivilegeLevel = "none" | "shizukuShell" | "shizukuRoot" | "root";

export interface PrivilegeState {
  level: PrivilegeLevel;
  shizukuAvailable: boolean;
  shizukuGranted: boolean;
  hasTproxy?: boolean;
}

export interface CmdError {
  code: string;
  message: string;
}

export type Status = "disconnected" | "connecting" | "connected" | "disconnecting";

export interface CheckResult {
  ok: boolean;
  /** One HTTPS request through the tunnel, connection setup included. */
  latencyMs: number | null;
  /** Exit address and its country code, as seen from the outside. */
  ip: string | null;
  country: string | null;
  /** The server a balancer group picked, with its real name. */
  server: string | null;
  error: string | null;
  /** Unix seconds. */
  at: number;
}

export interface Connection {
  status: Status;
  serverId: string | null;
  mode: Mode;
  since: number | null;
  error: CmdError | null;
  mixedPort: number | null;
  /** The last check of this connection; repeated every 5 minutes. */
  check: CheckResult | null;
  /** The corporate networks' tunnels in this connection, by network id. */
  corps: Record<string, CorpStatus>;
}

/** The way to the corporate server: straight, through the main server, or
 * through another server of the list. */
export type CorpVia = { kind: "direct" } | { kind: "main" } | { kind: "server"; id: string };

export interface CorpPushed {
  routes: string[];
  dns: string[];
  domains: string[];
}

/** How an OpenVPN login uses the one-time code (TOTP): none, in place of
 * the password, after it, or as the answer to the profile's static-challenge. */
export type OtpMode = "off" | "code" | "append" | "challenge";

/** What runs the corporate network. */
export type CorpKind = "openVpn" | "checkPoint" | "wireGuard";

/** How the UI names a corporate network's kind. */
export function corpKindName(kind: CorpKind): string {
  return kind === "checkPoint" ? "Check Point" : kind === "wireGuard" ? "WireGuard" : "OpenVPN";
}

/** The corporate network next to the VPN (src-tauri/src/corp.rs). */
export interface CorpNetwork {
  id: string;
  kind: CorpKind;
  enabled: boolean;
  name: string;
  info: {
    host: string;
    port: number;
    proto: "udp" | "tcp";
    needsCredentials: boolean;
    /** The profile's static-challenge prompt: it wants a one-time code too. */
    staticChallenge: string | null;
    /** The profile takes its key from a token (pkcs11-providers, pkcs11-id). */
    hardwareKey: boolean;
  } | null;
  /** Check Point: the gateway, the certificate's file name. */
  gateway: string;
  certName: string;
  hasCert: boolean;
  hasCertPassword: boolean;
  username: string;
  hasPassword: boolean;
  /** OpenVPN: how the one-time code is used, and whether its key is saved. */
  otpMode: OtpMode;
  hasOtpSecret: boolean;
  /** OpenVPN: the user's switch for a client certificate on a hardware key. */
  hardwareKey: boolean;
  usePushed: boolean;
  routes: string[];
  domains: string[];
  dns: string[];
  via: CorpVia;
  /** What the server pushed last time. */
  learned: CorpPushed;
}

export interface CorpUpdate {
  id: string;
  enabled: boolean;
  /** A new name; kept when blank. */
  name?: string;
  username: string;
  /** null keeps the saved one. */
  password: string | null;
  usePushed: boolean;
  routes: string[];
  domains: string[];
  dns: string[];
  via: CorpVia;
  /** Check Point; null (or left out) keeps the saved one. */
  gateway?: string | null;
  /** The certificate's file name and content in base64. */
  cert?: [string, string] | null;
  certPassword?: string | null;
  /** OpenVPN; the key is kept when null, removed when empty. */
  otpMode?: OtpMode;
  otpSecret?: string | null;
  /** OpenVPN: the client certificate is on a hardware key. */
  hardwareKey?: boolean;
}

/** A Check Point gateway as the user gives it; null keeps the saved one. */
export interface CheckPointSetup {
  /** The network to change; null adds one. */
  id: string | null;
  name: string;
  gateway: string;
  cert: [string, string] | null;
  certPassword: string | null;
  username: string;
  password: string | null;
}

/** What a connection asks the user to type: a one-time code or a hardware key's PIN. */
export interface CorpAsk {
  id: string;
  name: string;
  kind: "otp" | "pin";
}

export interface CorpStatus {
  state: "connecting" | "up" | "down";
  address: string | null;
  error: string | null;
}

export interface Snapshot {
  servers: Server[];
  subscriptions: Subscription[];
  settings: Settings;
  connection: Connection;
  device: { hwid: string; os: string; osVersion: string; model: string };
  version: string;
  platform: "linux" | "windows" | "macos" | "android" | "ios";
  /** Android TV / Google TV: the remote-control layout. */
  tv: boolean;
  testing: boolean;
  /** Progress of the delay test: servers done and servers in all. */
  testDone: number;
  testTotal: number;
  /** What this edition offers: the Google Play one has no stealth mode and
   * no ad blocking (src-tauri/src/edition.rs). */
  features: { stealth: boolean; adBlock: boolean; updates: boolean };
  corps: CorpNetwork[];
  /** This build can run corporate networks (desktop for now). */
  corpAvailable: boolean;
  killSwitchArmed: boolean;
  /** What it can run it with. */
  corpKinds: CorpKind[];
}

export interface Traffic {
  up: number;
  down: number;
  upSpeed: number;
  downSpeed: number;
}

export interface LogLine {
  id: number;
  time: number;
  level: "debug" | "info" | "warning" | "error" | "access";
  text: string;
  /** The app that made the connection (access lines, desktop): its process name. */
  app?: string;
}

export interface InstalledApp {
  package: string;
  label: string;
  system: boolean;
}

/** UI color tokens (`bg`, `surface`, `accent`, ...) as `#rrggbb`. */
export type ColorTokens = Record<string, string>;

export interface SystemColors {
  light?: ColorTokens;
  dark?: ColorTokens;
}

export interface ImportReport {
  added: number;
  errors: string[];
}

export interface ServiceProbeResult {
  ok: boolean;
  status: number;
  latencyMs: number;
  error: string | null;
}

export interface SpeedTestLatencyResult {
  pingMs: number | null;
  jitterMs: number | null;
}

export interface UnderlyingNetworkInfo {
  type: string;
  dns: string[];
  address?: string | null;
}

export interface SpeedTestResult {
  bytes: number;
  elapsedMs: number;
  mbps: number;
}

export type DpiVerdict = "clear" | "blocked" | "unknown";

export interface DpiFinding {
  id: "tcp" | "tls_sni" | "sustained" | "dns" | "udp";
  title: string;
  verdict: DpiVerdict;
  detail: string;
}

export interface DpiReport {
  findings: DpiFinding[];
  canApply: boolean;
}

/** A newer version in the GitHub releases (src-tauri/src/updater.rs). */
export interface UpdateInfo {
  version: string;
  current: string;
  /** The version's CHANGELOG.md section, Markdown. */
  notes: string;
  date: string | null;
  /** The app can install it itself; otherwise `url` is where to get it. */
  install: boolean;
  url: string;
}

export interface UpdateProgress {
  downloaded: number;
  total: number | null;
}

/** What a uniray:// link asks for (src-tauri/src/deeplink.rs). */
export type DeepLink =
  | { action: "connect" }
  | { action: "disconnect" }
  | { action: "toggle" }
  | { action: "import"; url: string };

export const api = {
  getState: () => invoke<Snapshot>("get_state"),
  /** The uniray:// links that arrived since the last call. */
  takeDeepLinks: () => invoke<DeepLink[]>("take_deep_links"),
  import: (text: string) => invoke<ImportReport>("import", { text }),
  /** TV: starts the import page for a phone; resolves its URL (for the QR code). */
  handoffStart: () => invoke<string>("handoff_start"),
  handoffStop: () => invoke<void>("handoff_stop"),
  deleteServers: (ids: string[]) => invoke<void>("delete_servers", { ids }),
  selectServer: (id: string) => invoke<void>("select_server", { id }),
  updateServer: (id: string, edit: NodeEdit) => invoke<void>("update_server", { id, edit }),
  cloneServer: (id: string, name: string) => invoke<string>("clone_server", { id, name }),
  setServerDetour: (id: string, detour: string | null) => invoke<void>("set_server_detour", { id, detour }),
  addSubscription: (url: string) => invoke<ImportReport>("add_subscription", { url }),
  updateSubscription: (id: string) => invoke<ImportReport>("update_subscription", { id }),
  updateAllSubscriptions: () => invoke<ImportReport[]>("update_all_subscriptions"),
  deleteSubscription: (id: string) => invoke<void>("delete_subscription", { id }),
  setKillSwitch: (enabled: boolean) => invoke<void>("set_kill_switch", { enabled }),
  saveSettings: (settings: Settings) => invoke<void>("save_settings", { settings }),
  /** An OpenVPN profile with the key files it names, as [name, text] pairs:
   * a new network, or the profile of network `id`. */
  corpImport: (files: [string, string][], id: string | null) => invoke<void>("corp_import", { files, id }),
  corpCheckPoint: (setup: CheckPointSetup) => invoke<void>("corp_checkpoint", { setup }),
  corpSave: (update: CorpUpdate) => invoke<void>("corp_save", { update }),
  corpDelete: (id: string) => invoke<void>("corp_delete", { id }),
  /** Turns a corporate network on or off now; with nothing running it comes
   * up alone, without the VPN. */
  corpSwitch: (id: string, on: boolean) => invoke<void>("corp_switch", { id, on }),
  /** A new session of a connected network's tunnel, the VPN untouched. */
  corpReconnect: (id: string) => invoke<void>("corp_reconnect", { id }),
  /** Whether the main switch brings the network up with the VPN. */
  corpWithVpn: (id: string, on: boolean) => invoke<void>("corp_with_vpn", { id, on }),
  /** The current one-time code, to compare with the authenticator. */
  /** The code or PIN typed for a connection waiting on `events.corpOtp`; `null` gives up. */
  corpOtpAnswer: (id: string, code: string | null) => invoke<void>("corp_otp_answer", { id, code }),
  corpOtpCode: (id: string) => invoke<{ code: string; remaining: number } | null>("corp_otp_code", { id }),
  connect: () => invoke<void>("connect"),
  disconnect: () => invoke<void>("disconnect"),
  /** Notices raised before the window listened ("killSwitchTun"), once. */
  takeNotices: () => invoke<string[]>("take_notices"),
  testDelays: (ids?: string[]) => invoke<void>("test_delays", { ids: ids ?? null }),
  cancelDelayTest: () => invoke<void>("cancel_delay_test"),
  checkConnection: () => invoke<CheckResult>("check_connection"),
  listApps: () => invoke<InstalledApp[]>("list_apps"),
  /** Desktop: the running apps, one per executable name (the app picker of the routing rules). */
  listProcesses: () => invoke<RunningApp[]>("list_processes"),
  systemColors: () => invoke<SystemColors | null>("system_colors"),
  privilegeState: () => invoke<PrivilegeState>("privilege_state"),
  requestShizuku: () => invoke<PrivilegeState>("request_shizuku"),
  /** Applies keepAwake to the running tunnel; turning it on asks for the battery exemption. */
  setKeepAwake: (enabled: boolean) => invoke<{ batteryExempt: boolean }>("set_keep_awake", { enabled }),
  getLogs: () => invoke<LogLine[]>("get_logs"),
  clearLogs: () => invoke<void>("clear_logs"),
  /** macOS menu bar panel: its window gets this height; the main window instead of it. */
  panelHeight: (height: number) => invoke<void>("panel_height", { height }),
  panelOpenMain: () => invoke<void>("panel_open_main"),
  /** Desktop: the window's content gets this size (logical pixels) and stays on the screen. */
  resizeWindow: (width: number, height: number) => invoke<void>("resize_window", { width, height }),
  exportBackup: () => invoke<string>("export_backup"),
  importBackup: (json: string, mode: "merge" | "replace") => invoke<void>("import_backup", { json, mode }),
  /** The user's own mascot: state -> data URL, for the pictures there are. */
  customMascot: () => invoke<Partial<Record<"offline" | "connecting" | "connected", string>>>("custom_mascot"),
  /** A null image removes the state's picture. */
  setCustomMascot: (state: string, image: string | null) => invoke<void>("set_custom_mascot", { state, image }),
  probeService: (url: string) => invoke<ServiceProbeResult>("probe_service", { url }),
  speedTestDownload: (bytes: number) => invoke<SpeedTestResult>("speed_test_download", { bytes }),
  speedTestUpload: (bytes: number) => invoke<SpeedTestResult>("speed_test_upload", { bytes }),
  speedTestMultiStreamDownload: (durationSec?: number, url?: string, bypassTunnel?: boolean) =>
    invoke<SpeedTestResult>("speed_test_multistream_download", { durationSec, url, bypassTunnel }),
  speedTestMultiStreamUpload: (durationSec?: number, url?: string, bypassTunnel?: boolean) =>
    invoke<SpeedTestResult>("speed_test_multistream_upload", { durationSec, url, bypassTunnel }),
  speedTestProbeLatency: (url: string, samples?: number, bypassTunnel?: boolean) =>
    invoke<SpeedTestLatencyResult>("speed_test_probe_latency", { url, samples, bypassTunnel }),
  getUnderlyingNetwork: () => invoke<UnderlyingNetworkInfo>("get_underlying_network"),
  runDpiProbe: () => invoke<DpiReport>("run_dpi_probe"),
  applyDpiFixes: () => invoke<void>("apply_dpi_fixes"),
  quit: () => invoke<void>("quit"),
  updateStatus: () => invoke<UpdateInfo | null>("update_status"),
  updateCheck: () => invoke<UpdateInfo | null>("update_check"),
  /** Downloads, installs and restarts into the new version. */
  updateInstall: () => invoke<void>("update_install"),
};

export interface FailoverNotice {
  kind: "switched" | "recovered" | "breaker" | "noCandidates";
  /** Server names: see the toasts in `failover.*` for which is which. */
  from: string;
  to: string;
}

export const events = {
  state: (handler: (snapshot: Snapshot) => void): Promise<UnlistenFn> =>
    listen<Snapshot>("state", (event) => handler(event.payload)),
  traffic: (handler: (traffic: Traffic) => void): Promise<UnlistenFn> =>
    listen<Traffic>("traffic", (event) => handler(event.payload)),
  log: (handler: (line: LogLine) => void): Promise<UnlistenFn> =>
    listen<LogLine>("log", (event) => handler(event.payload)),
  /** A line already sent got the sniffed domain in place of the IP. */
  logRenamed: (handler: (line: LogLine) => void): Promise<UnlistenFn> =>
    listen<LogLine>("log-renamed", (event) => handler(event.payload)),
  /** Something sent from a phone to the TV's import page was imported. */
  handoff: (handler: (report: ImportReport) => void): Promise<UnlistenFn> =>
    listen<ImportReport>("handoff", (event) => handler(event.payload)),
  /** Auto-failover switched the server, went back, stopped or found nothing. */
  failover: (handler: (notice: FailoverNotice) => void): Promise<UnlistenFn> =>
    listen<FailoverNotice>("failover", (event) => handler(event.payload)),
  /** A one-line notice for the user: "killSwitchTun" (the mode was switched to TUN). */
  notice: (handler: (kind: string) => void): Promise<UnlistenFn> =>
    listen<string>("notice", (event) => handler(event.payload)),
  /** A connection waits for the one-time code of an OpenVPN network without a
   * key, or for the PIN of its hardware key. */
  corpOtp: (handler: (request: CorpAsk) => void): Promise<UnlistenFn> =>
    listen<CorpAsk>("corp-otp", (event) => handler(event.payload)),
  /** A hardware key waits for a touch to sign (`on`), or has signed. */
  corpTouch: (handler: (request: { id: string; name: string; on: boolean }) => void): Promise<UnlistenFn> =>
    listen<{ id: string; name: string; on: boolean }>("corp-touch", (event) => handler(event.payload)),
  /** A uniray:// link arrived; take it with `api.takeDeepLinks`. */
  deepLink: (handler: () => void): Promise<UnlistenFn> => listen("deep-link", () => handler()),
  /** The user's own mascot changed. */
  customMascot: (handler: () => void): Promise<UnlistenFn> => listen("custom-mascot", () => handler()),
  /** A background check found a new version. */
  updateAvailable: (handler: (info: UpdateInfo) => void): Promise<UnlistenFn> =>
    listen<UpdateInfo>("update-available", (event) => handler(event.payload)),
  updateProgress: (handler: (progress: UpdateProgress) => void): Promise<UnlistenFn> =>
    listen<UpdateProgress>("update-progress", (event) => handler(event.payload)),
};

/** Commands reject with a `CmdError`; anything else is an unexpected failure. */
export function toCmdError(err: unknown): CmdError {
  if (typeof err === "object" && err !== null && "code" in err && "message" in err) {
    return err as CmdError;
  }
  return { code: "other", message: String(err) };
}
