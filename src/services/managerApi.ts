import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type {
  AncillaryRetryReport,
  AncillaryRetryRequest,
  ApiConfigKeyList,
  ApiConfigSession,
  ApiConfigWriteReport,
  CodexModelImportReport,
  AlignmentReport,
  AlignmentScan,
  AppSettings,
  CatalogSkin,
  CodexThemeStatusReport,
  StoreMigrationReport,
  CodexThemeSummary,
  CommandError,
  CodexUpdatePlatform,
  ConfigHealth,
  ConfigWhich,
  Diagnostics,
  HistoricalInstallSelection,
  HistoricalReleaseArchitecture,
  HistoricalReleaseCatalog,
  ImageGenerationRequest,
  InspectionReport,
  ImagePromptPage,
  LocalReleasePackage,
  MacInstallStatus,
  MacPerformReport,
  MacUninstallReport,
  MacUpdateReport,
  ManagerUpdateSnapshot,
  OperationKind,
  OperationSnapshot,
  OperationCompletion,
  OperationToken,
  OpenCodexStatus,
  TraeCodeImportReport,
  TraeCodeProbe,
  WinInstallStatus,
  WinPerformReport,
  WinStageReport,
  SkippedCodexUpdate,
  WindowMode,
  WindowModeReport,
  WinUninstallReport,
  WinUpdateReport,
} from "../shared/types";
import { BRAND } from "../app/brand";
import { DEFAULT_SETTINGS, emptyOperationOutcome } from "../shared/types";

const SETTINGS_LS = "cam.settings";
type CodexLaunchProxyCheck =
  | { status: "connected"; url: string }
  | { status: "invalidAddress" | "unreachable" };
export const SETTINGS_CHANGED_EVENT = "cam:settings-changed";
const DEFAULT_PERIODIC_CHECK_INTERVAL_SECONDS = 15 * 60;
const MIN_PERIODIC_CHECK_INTERVAL_SECONDS = 60;
const MAX_PERIODIC_CHECK_INTERVAL_SECONDS = 7 * 24 * 60 * 60;

export type ManagerUpdateCheck =
  | { kind: "development" }
  | { kind: "unavailable" }
  | { kind: "none" }
  | ManagerUpdateAvailable;

export interface ManagerUpdateAvailable {
  kind: "available";
  version: string;
  currentVersion: string;
  body?: string;
  installAndRelaunch: () => Promise<void>;
  discard: () => Promise<void>;
}

const MANAGER_UPDATE_STATE_EVENT = "manager://update-state";
export const IDLE_MANAGER_UPDATE_SNAPSHOT: ManagerUpdateSnapshot = {
  phase: "idle",
  version: null,
  downloaded: 0,
  total: null,
  code: null,
  updatedAtMs: 0,
};

export interface FrontendErrorPayload {
  kind: string;
  message: string;
  stack: string | null;
  componentStack: string | null;
}

export interface PackagedSmokeContext {
  runId: string;
  alignment: true;
}

export interface CodexLocaleApplyResult {
  mode: "official_catalog" | "compatibility_runtime" | "system_default";
  locale: string | null;
  translatedNodes: number;
  catalogEntries: number;
}

function packagedSmokeContext(raw: unknown): PackagedSmokeContext | null {
  if (raw === null) return null;
  if (!raw || typeof raw !== "object") {
    throw new Error("invalid packaged smoke context");
  }
  const value = raw as Record<string, unknown>;
  if (
    typeof value.runId !== "string" ||
    !/^[A-Za-z0-9_-]{1,64}$/.test(value.runId) ||
    value.alignment !== true
  ) {
    throw new Error("invalid packaged smoke context");
  }
  return { runId: value.runId, alignment: true };
}

function normalizedInterval(value: unknown): number {
  const n = Number(value);
  if (!Number.isFinite(n)) return DEFAULT_PERIODIC_CHECK_INTERVAL_SECONDS;
  return Math.max(
    MIN_PERIODIC_CHECK_INTERVAL_SECONDS,
    Math.min(MAX_PERIODIC_CHECK_INTERVAL_SECONDS, Math.floor(n)),
  );
}

function normalizedProxyMode(value: unknown): AppSettings["proxyMode"] {
  return value === "direct" || value === "custom" || value === "system" ? value : "system";
}

function normalizedSkippedCodexUpdate(value: unknown): SkippedCodexUpdate | null {
  if (!value || typeof value !== "object") return null;
  const raw = value as Partial<Record<keyof SkippedCodexUpdate, unknown>>;
  const platform = raw.platform;
  const target = typeof raw.target === "string" ? raw.target.trim() : "";
  const version = typeof raw.version === "string" ? raw.version.trim() : "";
  const skippedAt = Number(raw.skippedAt);
  const validPlatform = platform === "macos" || platform === "windows";
  if (!validPlatform || !target || !version || !Number.isFinite(skippedAt)) {
    return null;
  }
  return {
    platform: platform as CodexUpdatePlatform,
    target,
    version,
    skippedAt: Math.max(0, Math.floor(skippedAt)),
  };
}

/**
 * Codex UI locales the manager can apply through Chromium's `--lang` switch
 * and Codex's official `localeOverride`. `null` follows the system language.
 * Kept as the single source of truth so the
 * Toolbox picker and the settings sanitizer never drift apart; extend this list
 * to offer more languages (Codex ships native react-intl catalogs).
 */
export const CODEX_LOCALE_OPTIONS = ["zh-CN"] as const;
export type CodexLocaleOption = (typeof CODEX_LOCALE_OPTIONS)[number];

function normalizedCodexLocale(value: unknown): string | null {
  return typeof value === "string" &&
    (CODEX_LOCALE_OPTIONS as readonly string[]).includes(value)
    ? value
    : null;
}

function normalizeSettings(raw: Partial<AppSettings>): AppSettings {
  const legacyAuto = typeof raw.autoCheck === "boolean" ? raw.autoCheck : DEFAULT_SETTINGS.autoCheck;
  const periodic =
    typeof raw.periodicCheck === "boolean" ? raw.periodicCheck : legacyAuto;
  const customUrl = typeof raw.customUrl === "string" ? raw.customUrl.trim() : "";
  const customProxyUrl =
    typeof raw.customProxyUrl === "string" ? raw.customProxyUrl.trim() : "";
  // Empty custom modes are not a real runtime choice — fall back so UI, disk,
  // and update paths agree (mirror/auto for source, system proxy for network).
  let source = raw.source ?? DEFAULT_SETTINGS.source;
  if (source === "custom" && !customUrl) {
    source = "auto";
  }
  let proxyMode = normalizedProxyMode(raw.proxyMode);
  if (proxyMode === "custom" && !customProxyUrl) {
    proxyMode = "system";
  }
  return {
    ...DEFAULT_SETTINGS,
    ...raw,
    source,
    customUrl,
    autoCheck: periodic,
    checkOnStartup:
      typeof raw.checkOnStartup === "boolean" ? raw.checkOnStartup : legacyAuto,
    periodicCheck: periodic,
    periodicCheckIntervalSeconds: normalizedInterval(raw.periodicCheckIntervalSeconds),
    signedOnly: true,
    proxyMode,
    customProxyUrl,
    codexLaunchArguments: typeof raw.codexLaunchArguments === "string" ? raw.codexLaunchArguments : "",
    codexLaunchEnvironment: typeof raw.codexLaunchEnvironment === "string" ? raw.codexLaunchEnvironment : "",
    disableCodexSelfUpdates:
      typeof raw.disableCodexSelfUpdates === "boolean"
        ? raw.disableCodexSelfUpdates
        : DEFAULT_SETTINGS.disableCodexSelfUpdates,
    minimizeToTray:
      typeof raw.minimizeToTray === "boolean"
        ? raw.minimizeToTray
        : DEFAULT_SETTINGS.minimizeToTray,
    skippedCodexUpdate: normalizedSkippedCodexUpdate(raw.skippedCodexUpdate),
    codexTheme:
      typeof raw.codexTheme === "string" && raw.codexTheme.trim() ? raw.codexTheme : null,
    codexThemeDir:
      typeof raw.codexThemeDir === "string" && raw.codexThemeDir.trim()
        ? raw.codexThemeDir
        : null,
    codexThemeStoreDir:
      typeof raw.codexThemeStoreDir === "string" && raw.codexThemeStoreDir.trim()
        ? raw.codexThemeStoreDir
        : null,
    codexLocale: normalizedCodexLocale(raw.codexLocale),
  };
}

function emitSettingsChanged(settings: AppSettings) {
  if (typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent<AppSettings>(SETTINGS_CHANGED_EVENT, { detail: settings }));
}

function localSettings(): AppSettings {
  try {
    const raw = localStorage.getItem(SETTINGS_LS);
    if (raw) return normalizeSettings(JSON.parse(raw));
  } catch {
    // ignore
  }
  return { ...DEFAULT_SETTINGS };
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
  }
}

function hasTauriRuntime(): boolean {
  return typeof window !== "undefined" && Boolean(window.__TAURI_INTERNALS__);
}

// A failing Tauri command rejects with the serialized backend `CommandError`
// ({ code, message }). Narrow defensively — `cause` may also be a JS `Error`,
// a plain string, or some other thrown value — and surface the most useful text.
function isCommandError(cause: unknown): cause is CommandError {
  if (!cause || typeof cause !== "object") {
    return false;
  }
  const maybe = cause as Partial<Record<keyof CommandError, unknown>>;
  return typeof maybe.message === "string" || typeof maybe.code === "string";
}

export function errorMessage(cause: unknown): string {
  if (cause instanceof Error) {
    return cause.message;
  }
  if (typeof cause === "string") {
    return cause;
  }
  if (isCommandError(cause)) {
    if (typeof cause.message === "string" && cause.message.trim()) {
      return cause.message;
    }
    if (typeof cause.code === "string" && cause.code.trim()) {
      return cause.code;
    }
    try {
      return JSON.stringify(cause);
    } catch {
      // fall through
    }
  }
  return String(cause);
}

/** Stable machine code from a backend `CommandError`, or null for other throwables. */
export function errorCode(cause: unknown): string | null {
  if (isCommandError(cause) && typeof cause.code === "string" && cause.code.trim()) {
    return cause.code;
  }
  return null;
}

export function isDownloadCancelled(cause: unknown): boolean {
  return errorMessage(cause).toLowerCase().includes("download cancelled");
}

// Connectivity failures (DNS / TLS / timeout / curl transport) all surface here
// as opaque engine strings. Match transport-specific text, not the generic
// "curl failed for ..." wrapper: curl exit 22 also uses that wrapper for HTTP
// 404/500 responses, where the right guidance is "try later / switch source"
// rather than "check your connection".
const NETWORK_ERROR_MARKERS = [
  "could not resolve host",
  "connection timed out",
  "operation timed out",
  "failed to connect",
  "connection reset",
  "connection refused",
  "network is unreachable",
  "empty reply from server",
  "appcast are unreachable",
  "curl: (6)",
  "curl: (7)",
  "curl: (28)",
  "curl: (35)",
  "curl: (52)",
  "curl: (56)",
  "ssl/tls",
  "schannel",
];

/** Heuristic: does this surfaced error message describe a connectivity failure
 *  rather than a logic/verification error? Lets the UI show a calm "can't reach
 *  the update server, retry" instead of a raw curl diagnostic. */
export function isNetworkError(message: string): boolean {
  const m = message.toLowerCase();
  return NETWORK_ERROR_MARKERS.some((marker) => m.includes(marker));
}

// Browser-dev fallbacks (no Tauri runtime) so the UI renders meaningfully
// outside the desktop shell. macOS simulates an update; Windows simulates the
// up-to-date metadata view.
const FALLBACK_PLAN: MacUpdateReport = {
  appcastUrl: "https://persistent.oaistatic.com/codex-app-prod/appcast.xml",
  installed: null,
  simulatedBuild: 3511,
  latestPubDate: "Fri, 26 Jun 2026 10:10:00 GMT",
  plan: {
    upToDate: false,
    currentBuild: 3511,
    latestBuild: 3575,
    latestShortVersion: "26.602.30954",
    strategy: { kind: "delta", fromBuild: 3511 },
    downloadUrl:
      "https://persistent.oaistatic.com/codex-app-prod/Codex3575-3511-arm64.delta",
    downloadSize: 18260894,
    edSignature: "(browser-dev mock)",
    fullSize: 406581087,
    savingsPct: 95.5,
  },
};

const WIN_FALLBACK_INSTALLED = {
  path: "C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.623.5546.0_x64__2p2nqsd0c76g0",
  version: "26.623.42026",
  arch: "x64",
  source: "msix",
  packageFamilyName: "OpenAI.Codex_2p2nqsd0c76g0",
  installedAt: 1_782_489_000,
};

const WIN_FALLBACK_PLAN: WinUpdateReport = {
  manifestUrl: `${BRAND.sites.mirror}/latest/manifest`,
  checksumsUrl: `${BRAND.sites.mirror}/latest/checksums`,
  packageUrl: `${BRAND.sites.mirror}/latest/win`,
  release: {
    version: "26.623.42026",
    packageVersion: "26.623.5546.0",
    releasedAt: "Sat, 27 Jun 2026 05:28:48 GMT",
    packageMoniker: "OpenAI.Codex_26.623.5546.0_x64__2p2nqsd0c76g0",
    architecture: "x64",
    contentLength: 671037642,
    etag: '"4XJflSyTxVc59Sr2FfA4HAqFCD0="',
    storeProductId: "9PLM9XGG6VKS",
    packageIdentity: "OpenAI.Codex",
  },
  installed: WIN_FALLBACK_INSTALLED,
  capabilities: {
    addAppxPackage: { state: "available", detail: "browser-dev mock" },
    appxService: { state: "available", detail: "browser-dev mock" },
    sideloadPolicy: { state: "unknown", detail: "browser-dev mock" },
    appInstaller: { state: "available", detail: "browser-dev mock" },
    msixDeployment: { state: "available", detail: "browser-dev mock" },
    meteredNetwork: { state: "unknown", detail: "browser-dev mock" },
    recommendation: "msix-preferred",
    notes: ["Certificate trust is verified after the MSIX is staged."],
  },
  plan: {
    upToDate: true,
    currentVersion: "26.623.42026",
    latestVersion: "26.623.42026",
    packageMoniker: "OpenAI.Codex_26.623.5546.0_x64__2p2nqsd0c76g0",
    packageUrl: `${BRAND.sites.mirror}/latest/win`,
    downloadSize: 671037642,
    sha256: "6dc2e05ac2b760bbc77ce3f8a992efdb327363512c9c4744b9a146c41bc4d55a",
    route: "msix-sideload",
    portableFallbackReady: true,
    warnings: [],
  },
};

const WIN_FALLBACK_STAGE: WinStageReport = {
  upToDate: false,
  route: "msix-sideload",
  latestVersion: "26.602.3474.0",
  packageMoniker: "OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0",
  downloadSize: 566504666,
  stagedPath: "(browser-dev mock) …/OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0.msix",
  sha256: "6dc2e05ac2b760bbc77ce3f8a992efdb327363512c9c4744b9a146c41bc4d55a",
  hashVerified: true,
  authenticode: {
    trusted: true,
    publisherIsOpenai: true,
    status: "Valid",
    statusMessage: "browser-dev mock",
    subject: "CN=OpenAI OpCo, LLC",
    issuer: "browser-dev mock",
    thumbprint: "browser-dev mock",
  },
  identity: {
    name: "OpenAI.Codex",
    publisher: "CN=OpenAI OpCo, LLC",
    version: "26.602.3474.0",
    processorArchitecture: "x64",
  },
  identityVerified: true,
  installReady: true,
  portableFallbackReady: true,
  notes: ["Non-destructive staging only; install execution is the next guarded step."],
};

const WIN_FALLBACK_PERFORM: WinPerformReport = {
  success: true,
  action: "msix-sideload",
  message: "browser-dev mock: Add-AppxPackage succeeded",
  stage: WIN_FALLBACK_STAGE,
  sideload: {
    success: true,
    message: "browser-dev mock: Add-AppxPackage succeeded",
    installed: {
      path: "C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0",
      version: "26.602.3474.0",
      arch: "x64",
      source: "msix",
      packageFamilyName: "OpenAI.Codex_2p2nqsd0c76g0",
    },
    fallbackRecommended: false,
    rawError: null,
  },
  portable: null,
  msixHealth: { healthy: true, verified: true, packageRegistered: true, status: "Ok", statusOk: true, aumidResolved: true, missingDependencies: [], activationOk: true, failureKind: "", reason: "" },
  installed: {
    path: "C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.602.3474.0_x64__2p2nqsd0c76g0",
    version: "26.602.3474.0",
    arch: "x64",
    source: "msix",
    packageFamilyName: "OpenAI.Codex_2p2nqsd0c76g0",
  },
  fallbackAvailable: true,
  fallbackAttempted: false,
  relaunchFailed: false,
  notes: ["browser-dev mock: install path is simulated."],
  outcome: emptyOperationOutcome({
    primaryOk: true,
    appState: "present",
    installClass: "managed",
  }),
};

const WIN_FALLBACK_UNINSTALL: WinUninstallReport = {
  success: true,
  action: "remove-portable",
  message: "browser-dev mock: uninstall completed",
  installedBefore: WIN_FALLBACK_PERFORM.installed,
  msix: null,
  portable: {
    success: true,
    partial: false,
    installRoot: "%LOCALAPPDATA%\\Programs\\Codex",
    removedFiles: true,
    removedShortcut: true,
    removedUninstallEntry: true,
    purgedUserData: false,
    message: "browser-dev mock: portable uninstall completed",
    notes: ["browser-dev mock"],
  },
  purgedUserData: false,
  notes: ["User data was preserved."],
  outcome: emptyOperationOutcome({
    primaryOk: true,
    appState: "absent",
    installClass: "none",
  }),
};

const FALLBACK_CONFIG_HEALTH: ConfigHealth = {
  settingsStatus: "ok",
  provenanceStatus: "ok",
  unknownSource: null,
  detail: null,
  settingsBackupAvailable: false,
  provenanceBackupAvailable: false,
};

const FALLBACK_DIAGNOSTICS: Diagnostics = {
  appVersion: "0.0.0",
  os: "browser",
  arch: "unknown",
  locale: null,
  updateSource: "auto",
  customSourceHost: null,
  windowsInstallMode: null,
  installStatus: "browser preview",
  configHealth: { ...FALLBACK_CONFIG_HEALTH },
  logsDir: null,
  recentErrors: [],
  logTail: "",
  generatedAtUnix: Math.floor(Date.now() / 1000),
};

// Browser-preview stand-ins so the theme gallery can be developed and styled
// without a Tauri backend (mirrors guts-terminal / asuka-eva02 palettes).
const FALLBACK_THEME_META: import("../shared/types").CodexThemeMeta = {
  version: "1.0.0",
  author: "wangnov",
  codexVerified: "26.707.91948",
  appearance: "dual",
  tags: [],
  license: "personal-use",
  previews: [],
};

// Browser-preview mock corpus (dev only — never reached under Tauri, which
// always calls the backend). Enough varied items to exercise pagination, list
// view, selection and batch delete during layout work.
const MOCK_PALETTES = [
  { base: "#1a1d24", panel: "#232833", accent: "#d97e2a", ink: "#f2e9d8", line: "#3a4150" },
  { base: "#17131a", panel: "#241c26", accent: "#ff6a00", ink: "#f5ede4", line: "#453343" },
  { base: "#0f1420", panel: "#18203a", accent: "#3f7bd6", ink: "#e6eefb", line: "#26324f" },
  { base: "#1c1008", panel: "#2a180d", accent: "#e8a33d", ink: "#f7e8c2", line: "#4a2f16" },
  { base: "#120f16", panel: "#1e1826", accent: "#a86ee0", ink: "#efe7fb", line: "#332a44" },
  { base: "#0d1712", panel: "#152720", accent: "#46c077", ink: "#e2f5ea", line: "#20402f" },
];
const MOCK_SKINS = [
  ["asuka-eva02", "NERV EVA-02 Asuka Terminal", "碇真嗣与 EVA 初号机：以 CAGE-01 拘束机库、同步诊断和紫绿装甲构成的 NERV 素材化主题。"],
  ["caishen-jubao", "财神聚宝阁 · Fortune Pavilion", "金框红底玉字与元宝铜钱的招财主题。"],
  ["three-kingdoms", "赤壁风云 · Three Kingdoms", "原创三国演义主题：关羽、青龙偃月刀、赤壁火光、军阵沙盘与三方旌旗构成雄浑而富戏剧性的 Codex 皮肤。"],
  ["shinji-eva01", "NERV EVA-01 Shinji Synchronization Terminal", "碇真嗣与 EVA 初号机：以 CAGE-01 拘束机库、同步诊断和紫绿装甲构成的 NERV 素材化主题。"],
  ["dilraba-starlight", "迪丽热巴 · STARLIGHT 星蝶光廊", ""],
  ["luffy-onepiece", "Thousand Sunny — Dawn Adventure", "草帽一伙的黎明冒险配色。"],
  ["kakashi-naruto", "Konoha ANBU — Lightning Copy Ninja", ""],
  ["jensen-infinite-compute", "Jensen Infinite Compute", "皮革夹克与无尽算力的绿色矩阵。"],
  ["mai-shiranui", "Shiranui Dojo — Scarlet Flame", "不知火舞的绯红烈焰道场。"],
  ["ming-imperial", "大明宫阙 · Ming Imperial", ""],
  ["kaworu-mark06", "SEELE Mark.06 Kaworu Terminal", "渚薰与 Mark.06 的月白终端。"],
  ["jay-chou-inkstone", "周杰伦 · 墨键夜航", "水墨与钢琴键的夜航。"],
  ["luo-feng-domain", "银河领主 — 罗峰·陨墨星域", "吞噬星空罗峰的星域主题。"],
  ["rem-rezero", "Rem — Oni Maid Devotion", ""],
  ["western-pure-land", "西方极乐 · Pure Land", "金莲与祥云的极乐净土。"],
  ["trump-golden-order", "Golden Order", "描金秩序主题。"],
];
function mockTheme(index: number, origin: "dev" | "store"): CodexThemeSummary {
  const [id, name, description] = MOCK_SKINS[index % MOCK_SKINS.length];
  const p = MOCK_PALETTES[index % MOCK_PALETTES.length];
  return {
    id,
    name,
    description,
    dir: `/dev/themes/${id}`,
    hasNativeTheme: true,
    colors: { ...p },
    preview: null,
    meta: { ...FALLBACK_THEME_META, version: `1.${index % 3}.0` },
    origin,
  };
}
const BROWSER_FALLBACK_THEMES: CodexThemeSummary[] = MOCK_SKINS.map((_, i) =>
  mockTheme(i, i % 5 === 0 ? "dev" : "store"),
);
const MOCK_CATEGORIES = ["anime", "stars", "tech", "guofeng", "games"];
const MOCK_TAG_SETS = [
  ["dark", "terminal"],
  ["light", "minimal"],
  ["dark", "vibrant"],
];
const BROWSER_FALLBACK_CATALOG: CatalogSkin[] = MOCK_SKINS.map(([id, name, description], i) => ({
  id,
  name,
  description,
  version: "1.2.0",
  author: "Wangnov",
  appearance: "dual",
  license: "personal-use",
  tags: MOCK_TAG_SETS[i % MOCK_TAG_SETS.length],
  codexVerified: "26.715.21425",
  bytes: 3_000_000 + i * 100_000,
  sha256: "0".repeat(64),
  pack: `packs/${id}-1.2.0.codexskin`,
  preview: `previews/${id}.webp`,
  category: MOCK_CATEGORIES[i % MOCK_CATEGORIES.length],
}));

const BROWSER_FALLBACK_THEME_STATUS: CodexThemeStatusReport = {
  supported: true,
  activeTheme: null,
  daemon: null,
  cdpReady: false,
  codexRunning: false,
  nativeBackupPresent: false,
  storeDir: null,
  tryOnStash: false,
  recoveryRequired: false,
};

// ── Contract guards ──────────────────────────────────────────────────────────
// invoke<T>() is a bare type assertion: if the backend contract drifts (field
// renamed, made nullable), the UI would otherwise crash deep in a render with
// an unhelpful stack. Guard the load-bearing read paths — the report/status
// shapes every home-screen decision keys on — and fail them as a readable
// CommandError instead. Only structural keystones are checked, not every
// field: enough to catch a desynced engine, cheap enough to never drift far
// from the real types.

function contractError(what: string): CommandError {
  return {
    code: "contract_mismatch",
    message: `Backend returned an unexpected ${what} shape — the app and its engine may be out of sync. Reinstalling the manager usually fixes this.`,
  };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object";
}

function guardMacStatus(status: MacInstallStatus): MacInstallStatus {
  const s = status as unknown;
  if (
    !isRecord(s) ||
    typeof s.status !== "string" ||
    (s.installed !== null && !(isRecord(s.installed) && typeof s.installed.build === "number"))
  ) {
    throw contractError("macOS install status");
  }
  return status;
}

function guardMacReport(report: MacUpdateReport): MacUpdateReport {
  const r = report as unknown;
  if (
    !isRecord(r) ||
    (r.installed !== null && !(isRecord(r.installed) && typeof r.installed.build === "number")) ||
    (r.plan !== null && !(isRecord(r.plan) && typeof r.plan.upToDate === "boolean"))
  ) {
    throw contractError("macOS update report");
  }
  return report;
}

function guardWinStatus(status: WinInstallStatus): WinInstallStatus {
  const s = status as unknown;
  if (
    !isRecord(s) ||
    typeof s.status !== "string" ||
    (s.installed !== null && !(isRecord(s.installed) && typeof s.installed.version === "string"))
  ) {
    throw contractError("Windows install status");
  }
  return status;
}

function guardWinReport(report: WinUpdateReport): WinUpdateReport {
  const r = report as unknown;
  if (
    !isRecord(r) ||
    !(isRecord(r.plan) && typeof r.plan.upToDate === "boolean") ||
    (r.installed !== null && !(isRecord(r.installed) && typeof r.installed.version === "string"))
  ) {
    throw contractError("Windows update report");
  }
  return report;
}

const API_CONFIG_CONNECTIONS = new Set(["signed_out", "connected", "interrupted"]);
const API_CONFIG_KEY_STATUSES = new Set([
  "active",
  "inactive",
  "quota_exhausted",
  "expired",
]);
const API_CONFIG_WRITE_OUTCOMES = new Set([
  "committed",
  "failed_before_mutation",
  "restored",
  "recovery_required",
]);
const TRAECODE_IMPORT_OUTCOMES = new Set([
  "committed",
  "partial",
  "failed_before_mutation",
]);
const MAX_API_CONFIG_MODELS = 256;
const MAX_API_CONFIG_MODEL_ID_LENGTH = 512;
const ALIGNMENT_OUTCOMES = new Set([
  "committed",
  "no_changes",
  "stale_plan",
  "restored",
  "recovery_required",
]);

function nullableString(value: unknown): boolean {
  return value === null || typeof value === "string";
}

function isRasterImageData(value: unknown): value is string {
  return typeof value === "string" && /^data:image\/(?:png|jpeg|webp|gif);base64,[A-Za-z0-9+/]/.test(value);
}

function guardImagePromptPage(page: ImagePromptPage): ImagePromptPage {
  const strings = (values: unknown) => Array.isArray(values) && values.every((s) => typeof s === "string");
  if (!isRecord(page) || !Number.isSafeInteger(page.total) || page.total < 0 ||
      !strings(page.categories) || !Array.isArray(page.items) || !page.items.every(
        (item) => isRecord(item) && typeof item.id === "string" && typeof item.title === "string" &&
          typeof item.prompt === "string" && typeof item.category === "string" &&
          strings(item.tags) && nullableString(item.coverUrl),
      )) throw contractError("Image prompt catalog");
  return page;
}

function guardApiConfigSession(session: ApiConfigSession): ApiConfigSession {
  const value = session as unknown;
  if (
    !isRecord(value) ||
    typeof value.authenticated !== "boolean" ||
    !nullableString(value.email) ||
    typeof value.remembered !== "boolean" ||
    typeof value.connection !== "string" ||
    !API_CONFIG_CONNECTIONS.has(value.connection) ||
    !nullableString(value.warning)
  ) {
    throw contractError("API configuration session");
  }
  return session;
}

function guardApiConfigKeys(keys: ApiConfigKeyList): ApiConfigKeyList {
  const value = keys as unknown;
  if (
    !isRecord(value) ||
    !Array.isArray(value.items) ||
    (value.imageGroupsIncomplete !== undefined && typeof value.imageGroupsIncomplete !== "boolean") ||
    typeof value.stale !== "boolean" ||
    typeof value.fetchedAtUnix !== "number" ||
    !Number.isFinite(value.fetchedAtUnix)
  ) {
    throw contractError("API key list");
  }
  for (const item of value.items) {
    if (
      !isRecord(item) ||
      typeof item.id !== "number" ||
      !Number.isSafeInteger(item.id) ||
      item.id < 0 ||
      typeof item.name !== "string" ||
      typeof item.groupName !== "string" ||
      (item.isGptGroup !== undefined && typeof item.isGptGroup !== "boolean") ||
      typeof item.maskedKey !== "string" ||
      typeof item.status !== "string" ||
      !API_CONFIG_KEY_STATUSES.has(item.status) ||
      typeof item.quota !== "number" ||
      !Number.isFinite(item.quota) ||
      typeof item.quotaUsed !== "number" ||
      !Number.isFinite(item.quotaUsed) ||
      !nullableString(item.expiresAt) ||
      typeof item.actionable !== "boolean" ||
      typeof item.enabled !== "boolean"
    ) {
      throw contractError("API key list");
    }
  }
  return keys;
}

const inspectionStates = new Set(["match", "mismatch", "missing", "invalid", "unreadable", "locked", "unverified", "present"]);

function guardInspectionReport(report: InspectionReport): InspectionReport {
  const r: unknown = report;
  const state = (v: unknown) => typeof v === "string" && inspectionStates.has(v);
  if (!isRecord(r) || !["codexFiles", "traeProcess", "lastImport"].includes(String(r.source)) ||
      !Array.isArray(r.files) || !r.files.every(f => isRecord(f) && typeof f.path === "string" && state(f.state)) ||
      !Array.isArray(r.models) || !r.models.every(m => typeof m === "string") || !state(r.modelState) ||
      !nullableString(r.serviceUrl) || !state(r.serviceState) || !state(r.keyState) ||
      !(r.keySuffix === null || typeof r.keySuffix === "string" && [...r.keySuffix].length <= 4) ||
      !(r.recordedAtUnix === null || typeof r.recordedAtUnix === "number" && Number.isSafeInteger(r.recordedAtUnix) && r.recordedAtUnix >= 0) ||
      !Array.isArray(r.processes) || !r.processes.every(p => isRecord(p) && typeof p.name === "string" && Number.isSafeInteger(p.pid) && Number(p.pid) > 0)) {
    throw contractError("local configuration inspection");
  }
  return report;
}

function guardApiConfigWrite(report: ApiConfigWriteReport): ApiConfigWriteReport {
  const value = report as unknown;
  if (
    !isRecord(value) ||
    typeof value.outcome !== "string" ||
    !API_CONFIG_WRITE_OUTCOMES.has(value.outcome) ||
    !nullableString(value.backupDir) ||
    typeof value.configPath !== "string" ||
    typeof value.authPath !== "string" ||
    typeof value.codexWasRunning !== "boolean" ||
    typeof value.writeVerified !== "boolean" ||
    typeof value.rollbackVerified !== "boolean" ||
    !nullableString(value.errorCode)
  ) {
    throw contractError("API configuration write report");
  }
  return report;
}

function isModelId(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    value.length <= MAX_API_CONFIG_MODEL_ID_LENGTH &&
    value.trim() === value
  );
}

function modelIdsAreValid(value: unknown, allowEmpty: boolean): value is string[] {
  return (
    Array.isArray(value) &&
    value.length <= MAX_API_CONFIG_MODELS &&
    (allowEmpty || value.length > 0) &&
    value.every(isModelId) &&
    new Set(value).size === value.length
  );
}

function modelImportRequestError(
  keyId: number,
  models?: string[],
  defaultModel?: string,
): CommandError | null {
  if (!Number.isSafeInteger(keyId) || keyId < 0) {
    return { code: "provider_key_invalid", message: "invalid API key" };
  }
  if (models !== undefined && !modelIdsAreValid(models, false)) {
    return { code: "provider_models_invalid", message: "invalid model selection" };
  }
  if (defaultModel !== undefined && (!isModelId(defaultModel) || !models?.includes(defaultModel))) {
    return { code: "provider_default_not_selected", message: "default model is not selected" };
  }
  return null;
}

function guardApiConfigModels(models: string[]): string[] {
  if (!modelIdsAreValid(models, true)) throw contractError("API model list");
  return models;
}

function guardCodexModelImport(report: CodexModelImportReport): CodexModelImportReport {
  guardApiConfigWrite(report);
  const value = report as unknown;
  if (
    !isRecord(value) ||
    typeof value.catalogPath !== "string" ||
    !value.catalogPath ||
    !modelIdsAreValid(value.selectedModels, false) ||
    !isModelId(value.defaultModel) ||
    !value.selectedModels.includes(value.defaultModel)
  ) {
    throw contractError("Codex model import report");
  }
  return report;
}

function guardTraeCodeProbe(probe: TraeCodeProbe): TraeCodeProbe {
  const value = probe as unknown;
  if (
    !isRecord(value) ||
    typeof value.installed !== "boolean" ||
    typeof value.running !== "boolean" ||
    typeof value.cdpReady !== "boolean" ||
    typeof value.restartRequired !== "boolean"
  ) throw contractError("TraeCode probe");
  return probe;
}

function guardTraeCodeImport(report: TraeCodeImportReport): TraeCodeImportReport {
  const value = report as unknown;
  if (
    !isRecord(value) ||
    typeof value.outcome !== "string" ||
    !TRAECODE_IMPORT_OUTCOMES.has(value.outcome) ||
    !nonNegativeInteger(value.removedCount) ||
    !Array.isArray(value.addedModels) ||
    !modelIdsAreValid(value.addedModels, true) ||
    !Array.isArray(value.failedModels) ||
    !value.failedModels.every(
      (failure) =>
        isRecord(failure) && isModelId(failure.modelId) && typeof failure.errorCode === "string",
    ) ||
    typeof value.restarted !== "boolean" ||
    !nullableString(value.errorCode)
  ) throw contractError("TraeCode import report");
  return report;
}

function nonNegativeInteger(value: unknown): boolean {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function guardAlignmentScan(scan: AlignmentScan): AlignmentScan {
  const value = scan as unknown;
  if (
    !isRecord(value) ||
    typeof value.scanToken !== "string" ||
    !value.scanToken ||
    typeof value.activeProvider !== "string" ||
    !nonNegativeInteger(value.databaseCount) ||
    !nonNegativeInteger(value.threadCount) ||
    !nonNegativeInteger(value.mismatchedThreads) ||
    !nonNegativeInteger(value.rolloutCount) ||
    !nonNegativeInteger(value.mismatchedRollouts) ||
    !nonNegativeInteger(value.skippedRollouts) ||
    !Array.isArray(value.skipReasons) ||
    !value.skipReasons.every((reason) => typeof reason === "string") ||
    typeof value.desktopRunning !== "boolean" ||
    typeof value.cliRunning !== "boolean" ||
    typeof value.canExecute !== "boolean" ||
    !Array.isArray(value.warnings) ||
    !value.warnings.every((warning) => typeof warning === "string")
  ) {
    throw contractError("conversation alignment scan");
  }
  return scan;
}

function guardAlignmentReport(report: AlignmentReport): AlignmentReport {
  const value = report as unknown;
  if (
    !isRecord(value) ||
    typeof value.outcome !== "string" ||
    !ALIGNMENT_OUTCOMES.has(value.outcome) ||
    !nullableString(value.recoveryId) ||
    !nullableString(value.backupDir) ||
    !nonNegativeInteger(value.threadsUpdated) ||
    !nonNegativeInteger(value.rolloutsUpdated) ||
    !nonNegativeInteger(value.rolloutsSkipped) ||
    typeof value.writeVerified !== "boolean" ||
    typeof value.rollbackVerified !== "boolean" ||
    typeof value.codexWasRunning !== "boolean" ||
    typeof value.restartAllowed !== "boolean" ||
    typeof value.undoAllowed !== "boolean" ||
    typeof value.elevationRequired !== "boolean" ||
    !nullableString(value.errorCode)
  ) {
    throw contractError("conversation alignment report");
  }
  return report;
}

function desktopRequired(): Promise<never> {
  return Promise.reject({
    code: "desktop_required",
    message: "This action requires the desktop app.",
  } satisfies CommandError);
}

export const managerApi = {
  async traeCnInstalled(): Promise<boolean> {
    if (!hasTauriRuntime()) return desktopRequired();
    const installed = await invoke<unknown>("trae_cn_installed");
    if (typeof installed !== "boolean") throw new Error("Unexpected TRAE installation status");
    return installed;
  },
  async installTraeCn(): Promise<"installed" | "alreadyInstalled"> {
    if (!hasTauriRuntime()) return desktopRequired();
    const result = await invoke<unknown>("install_trae_cn");
    if (result !== "installed" && result !== "alreadyInstalled") throw new Error("Unexpected TRAE installation result");
    return result;
  },
  async listImagePrompts(query: { keyword: string; category: string; page: number; pageSize: number }): Promise<ImagePromptPage> {
    if (!hasTauriRuntime()) return desktopRequired();
    return guardImagePromptPage(await invoke<ImagePromptPage>("list_image_prompts", query));
  },
  async loadImagePromptCover(url: string): Promise<string> {
    if (!hasTauriRuntime()) return desktopRequired();
    const data = await invoke<string>("load_image_prompt_cover", { url });
    if (!isRasterImageData(data)) throw contractError("Image prompt cover");
    return data;
  },
  async imageStudioKeys(): Promise<ApiConfigKeyList> {
    if (!hasTauriRuntime()) return desktopRequired();
    return guardApiConfigKeys(await invoke<ApiConfigKeyList>("image_studio_keys"));
  },
  async tomatoImageModels(keyId: number): Promise<string[]> {
    if (!hasTauriRuntime()) return desktopRequired();
    const models = await invoke<unknown>("tomato_image_models", { keyId });
    if (!Array.isArray(models) || !models.every(isModelId)) throw contractError("Image model catalog");
    return [...new Set(models.filter((id) => /^gpt-image-[0-9]+(?:\.[0-9]+)*(?:-[a-z0-9]+)*$/.test(id)))];
  },
  async generateTomatoImage(request: ImageGenerationRequest): Promise<{ dataUrl: string }> {
    if (!hasTauriRuntime()) return desktopRequired();
    const result = await invoke<{ dataUrl: string }>("generate_tomato_image", { ...request });
    if (!isRecord(result) || !isRasterImageData(result.dataUrl)) throw contractError("Generated image");
    return { dataUrl: result.dataUrl };
  },
  async saveStudioImage(dataUrl: string): Promise<string | null> {
    if (!hasTauriRuntime()) return desktopRequired();
    if (!isRasterImageData(dataUrl)) throw contractError("Image to save");
    const saved = await invoke<unknown>("save_studio_image", { dataUrl });
    if (saved !== null && (typeof saved !== "string" || saved.length === 0)) throw contractError("Image save result");
    return saved;
  },
  beginTrackedOperation(kind: OperationKind): Promise<OperationToken> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(`browser-dev-token-${kind}`);
    }
    return invoke<OperationToken>("begin_operation", { kind });
  },
  apiConfigSession(): Promise<ApiConfigSession> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        authenticated: false,
        email: null,
        remembered: false,
        connection: "signed_out",
        warning: "desktop_required",
      });
    }
    return invoke<ApiConfigSession>("api_config_session").then(guardApiConfigSession);
  },
  apiConfigLogin(email: string, password: string, remember: boolean): Promise<ApiConfigSession> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<ApiConfigSession>("api_config_login", { email, password, remember }).then(
      guardApiConfigSession,
    );
  },
  apiConfigKeys(): Promise<ApiConfigKeyList> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<ApiConfigKeyList>("api_config_keys").then(guardApiConfigKeys);
  },
  apiConfigModels(keyId: number): Promise<string[]> {
    if (!hasTauriRuntime()) return desktopRequired();
    const invalid = modelImportRequestError(keyId);
    if (invalid) return Promise.reject(invalid);
    return invoke<string[]>("api_config_models", { keyId }).then(guardApiConfigModels);
  },
  apiConfigTraeCodeModels(keyId: number): Promise<string[]> {
    if (!hasTauriRuntime()) return desktopRequired();
    const invalid = modelImportRequestError(keyId);
    if (invalid) return Promise.reject(invalid);
    return invoke<string[]>("api_config_traecode_models", { keyId }).then(guardApiConfigModels);
  },
  apiConfigImportCodex(
    keyId: number,
    models: string[],
    defaultModel: string,
  ): Promise<CodexModelImportReport> {
    if (!hasTauriRuntime()) return desktopRequired();
    const invalid = modelImportRequestError(keyId, models, defaultModel);
    if (invalid) return Promise.reject(invalid);
    return invoke<CodexModelImportReport>("api_config_import_codex", {
      keyId,
      models,
      defaultModel,
    }).then(guardCodexModelImport);
  },
  apiConfigInspectLocal(keyId: number, destination: "codex" | "traecode"): Promise<InspectionReport> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<InspectionReport>("api_config_inspect_local", { keyId, destination }).then(guardInspectionReport);
  },
  apiConfigProbeTraeCode(): Promise<TraeCodeProbe> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<TraeCodeProbe>("api_config_probe_traecode").then(guardTraeCodeProbe);
  },
  apiConfigImportTraeCode(
    keyId: number,
    models: string[],
    restartIfNeeded: boolean,
  ): Promise<TraeCodeImportReport> {
    if (!hasTauriRuntime()) return desktopRequired();
    const invalid = modelImportRequestError(keyId, models);
    if (invalid) return Promise.reject(invalid);
    return invoke<TraeCodeImportReport>("api_config_import_traecode", {
      keyId,
      models,
      restartIfNeeded,
    }).then(guardTraeCodeImport);
  },
  apiConfigLogout(): Promise<ApiConfigSession> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<ApiConfigSession>("api_config_logout").then(guardApiConfigSession);
  },
  apiConfigImportCcs(keyId: number): Promise<void> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<void>("api_config_import_ccs", { keyId });
  },
  apiConfigWriteLocal(keyId: number): Promise<ApiConfigWriteReport> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<ApiConfigWriteReport>("api_config_write_local", { keyId }).then(
      guardApiConfigWrite,
    );
  },
  apiConfigRestartCodex(): Promise<void> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<void>("api_config_restart_codex");
  },
  apiConfigStopOpenCodex(): Promise<OpenCodexStatus> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<OpenCodexStatus>("api_config_stop_opencodex");
  },
  toolboxAlignmentScan(): Promise<AlignmentScan> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        scanToken: "browser-preview",
        activeProvider: "OpenAI",
        databaseCount: 1,
        threadCount: 24,
        mismatchedThreads: 3,
        rolloutCount: 8,
        mismatchedRollouts: 2,
        skippedRollouts: 0,
        skipReasons: [],
        desktopRunning: false,
        cliRunning: false,
        canExecute: false,
        warnings: ["desktop_required"],
      });
    }
    return invoke<AlignmentScan>("toolbox_alignment_scan").then(guardAlignmentScan);
  },
  toolboxAlignmentExecute(scanToken: string): Promise<AlignmentReport> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<AlignmentReport>("toolbox_alignment_execute", { scanToken }).then(
      guardAlignmentReport,
    );
  },
  toolboxAlignmentRestore(recoveryId: string): Promise<AlignmentReport> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<AlignmentReport>("toolbox_alignment_restore", { recoveryId }).then(
      guardAlignmentReport,
    );
  },
  toolboxAlignmentOpenBackup(recoveryId: string): Promise<void> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<void>("toolbox_alignment_open_backup", { recoveryId });
  },
  toolboxAlignmentRestart(): Promise<void> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<void>("toolbox_alignment_restart");
  },
  toolboxForceRestartCodex(confirmed: boolean): Promise<void> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<void>("toolbox_force_restart_codex", { confirmed });
  },
  toolboxApplyCodexLocale(confirmed: boolean): Promise<CodexLocaleApplyResult> {
    if (!hasTauriRuntime()) return desktopRequired();
    return invoke<CodexLocaleApplyResult>("toolbox_apply_codex_locale", { confirmed });
  },
  armDestructive(kind: OperationKind): Promise<OperationToken> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(`browser-dev-token-${kind}`);
    }
    return invoke<OperationToken>("arm_destructive", { kind });
  },
  /** Active install/update lease, or null when idle. Queried on mount to reattach. */
  getOperationSnapshot(): Promise<OperationSnapshot | null> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(null);
    }
    return invoke<OperationSnapshot | null>("get_operation_snapshot");
  },
  getPausedOperationSnapshot(): Promise<OperationSnapshot | null> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(null);
    }
    return invoke<OperationSnapshot | null>("get_paused_operation_snapshot");
  },
  /** Token-keyed terminal evidence retained after a renderer loses its invoke. */
  getOperationCompletion(token: OperationToken): Promise<OperationCompletion | null> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(null);
    }
    return invoke<OperationCompletion | null>("get_operation_completion", { token });
  },
  historicalReleaseCatalog(
    platform: "macos" | "windows",
    architecture: HistoricalReleaseArchitecture,
  ): Promise<HistoricalReleaseCatalog> {
    if (!hasTauriRuntime()) {
      const version = "26.727.51351";
      const packageVersion = "26.727.6591.0";
      return Promise.resolve({
        repository: "Wangnov/codex-app-mirror",
        platform,
        architecture,
        releases: [{
          tag: `codex-app-${version}`,
          version,
          publishedAt: "2026-08-01T00:17:13Z",
          assets: platform === "macos"
            ? [
                { name: `Codex-mac-${architecture}.dmg`, size: 560_000_000, architecture, format: "dmg" as const, packageVersion: null },
                { name: `Codex-darwin-${architecture}-${version}.zip`, size: 530_000_000, architecture, format: "zip" as const, packageVersion: null },
              ]
            : [{ name: `OpenAI.Codex_${packageVersion}_${architecture}__2p2nqsd0c76g0.Msix`, size: 755_000_000, architecture, format: "msix" as const, packageVersion }],
        }],
      });
    }
    return invoke<HistoricalReleaseCatalog>("historical_release_catalog", { architecture });
  },
  historicalPickLocalPackage(
    platform: "macos" | "windows",
    architecture: HistoricalReleaseArchitecture,
  ): Promise<LocalReleasePackage | null> {
    if (!hasTauriRuntime()) {
      const version = "26.727.51351";
      const packageVersion = platform === "windows" ? "26.727.6591.0" : null;
      const assetName = platform === "macos"
        ? `Codex-mac-${architecture}.dmg`
        : `OpenAI.Codex_${packageVersion}_${architecture}__2p2nqsd0c76g0.Msix`;
      return Promise.resolve({
        path: `/Users/example/Downloads/${assetName}`,
        fileName: assetName,
        size: platform === "macos" ? 560_000_000 : 755_000_000,
        releaseTag: `local-signed-${version}`,
        version,
        assetName,
        architecture,
        format: platform === "macos" ? "dmg" : "msix",
        packageVersion,
      });
    }
    return invoke<LocalReleasePackage | null>("historical_pick_local_package", { architecture });
  },
  async macInstallHistoricalRelease(
    selection: HistoricalInstallSelection,
    blockUpdates: boolean,
    expected: { path: string | null; build: number | null },
    operationToken?: OperationToken,
  ): Promise<MacInstallStatus> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        installed: { path: expected.path ?? "/Applications/Codex.app", build: 5813, shortVersion: selection.version, arch: selection.architecture === "x64" ? "x86_64" : "arm64" },
        status: "managed",
      });
    }
    const token = operationToken ?? (expected.path ? await managerApi.armDestructive("update") : await managerApi.beginTrackedOperation("install"));
    return invoke<MacInstallStatus>("mac_install_historical_release", {
      confirm: true, token, releaseTag: selection.releaseTag, assetName: selection.assetName, localPath: selection.localPath,
      architecture: selection.architecture, blockUpdates, expectedCurrentPath: expected.path, expectedCurrentBuild: expected.build,
    }).then(guardMacStatus);
  },
  async winInstallHistoricalRelease(
    selection: HistoricalInstallSelection,
    blockUpdates: boolean,
    expected: { currentPath: string | null; currentVersion: string | null; currentSource: string | null },
    operationToken?: OperationToken,
    installRoot?: string,
  ): Promise<WinPerformReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        ...WIN_FALLBACK_PERFORM,
        installed: WIN_FALLBACK_PERFORM.installed ? { ...WIN_FALLBACK_PERFORM.installed, version: selection.version } : null,
        stage: { ...WIN_FALLBACK_PERFORM.stage, latestVersion: selection.version, packageMoniker: selection.assetName.replace(/\.msix$/i, "") },
      });
    }
    const token = operationToken ?? (expected.currentPath ? await managerApi.armDestructive("update") : await managerApi.beginTrackedOperation("install"));
    return invoke<WinPerformReport>("win_install_historical_release", {
      confirm: true, token, releaseTag: selection.releaseTag, assetName: selection.assetName, localPath: selection.localPath,
      architecture: selection.architecture, blockUpdates, installRoot, expected,
    });
  },
  macPlanUpdate(simulatedBuild?: number): Promise<MacUpdateReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ ...FALLBACK_PLAN, simulatedBuild: simulatedBuild ?? null });
    }
    return invoke<MacUpdateReport>("mac_plan_update", {
      simulatedBuild: simulatedBuild ?? null,
    }).then(guardMacReport);
  },
  // Destructive: reconstruct + codesign-gate + atomic swap + relaunch (or
  // rollback). `confirm` must be true; the backend rejects it otherwise. Guarded
  // by a UI second confirmation before this is ever called. The expected target
  // (from/to build + install path the user confirmed) is sent so the backend can
  // refuse if reality drifted (appcast refresh / Codex self-update) since confirm.
  async macPerformUpdate(expected: {
    fromBuild: number;
    toBuild: number;
    path: string;
    fromVersion: string;
    toVersion: string;
  }): Promise<MacPerformReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        upToDate: false,
        fromBuild: expected.fromBuild,
        toBuild: expected.toBuild,
        strategy: "delta-from-3511",
        installedPath: expected.path,
        verified: true,
        relaunched: true,
        relaunchFailed: false,
        rolledBack: false,
        warning: null,
        message: "（浏览器开发态：真实替换仅在桌面 app 内执行）",
      });
    }
    const token = await managerApi.armDestructive("update");
    return invoke<MacPerformReport>("mac_perform_update", { confirm: true, token, expected });
  },
  // Local branded builds only update through a manually supplied installer.
  async checkManagerUpdate(): Promise<ManagerUpdateCheck> {
    return { kind: "unavailable" };
  },
  getManagerUpdateRuntime(): Promise<ManagerUpdateSnapshot> {
    if (!hasTauriRuntime()) return Promise.resolve(IDLE_MANAGER_UPDATE_SNAPSHOT);
    return invoke<ManagerUpdateSnapshot>("manager_get_update_runtime");
  },
  ackManagerUpdateRuntime(): Promise<ManagerUpdateSnapshot> {
    if (!hasTauriRuntime()) return Promise.resolve(IDLE_MANAGER_UPDATE_SNAPSHOT);
    return invoke<ManagerUpdateSnapshot>("manager_ack_update_runtime");
  },
  async relaunchManager(): Promise<void> {
    if (!hasTauriRuntime()) return;
    await invoke<void>("manager_relaunch");
  },
  async onManagerUpdateRuntime(
    onSnapshot: (snapshot: ManagerUpdateSnapshot) => void,
  ): Promise<UnlistenFn> {
    if (!hasTauriRuntime()) return () => {};
    try {
      return await listen<ManagerUpdateSnapshot>(MANAGER_UPDATE_STATE_EVENT, (event) => onSnapshot(event.payload));
    } catch {
      return () => {};
    }
  },
  macStatus(): Promise<MacInstallStatus> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ installed: null, status: "none" });
    }
    return invoke<MacInstallStatus>("mac_status").then(guardMacStatus);
  },
  macAdopt(): Promise<MacInstallStatus> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ installed: null, status: "managed" });
    }
    return invoke<MacInstallStatus>("mac_adopt");
  },
  macPickExistingInstall(): Promise<MacInstallStatus["installed"] | null> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        path: "/Users/example/Desktop/Codex.app",
        build: 4041,
        shortVersion: "26.623.31443",
        arch: "arm64",
      });
    }
    return invoke<MacInstallStatus["installed"] | null>("mac_pick_existing_install");
  },
  macAdoptPath(path: string): Promise<MacInstallStatus> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        installed: {
          path,
          build: 4041,
          shortVersion: "26.623.31443",
          arch: "arm64",
        },
        status: "managed",
      });
    }
    return invoke<MacInstallStatus>("mac_adopt_path", { path });
  },

  // Fresh-install the latest Codex (full package) into /Applications.
  macInstall(expected: { targetBuild: number; targetVersion: string }): Promise<MacInstallStatus> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        installed: {
          path: "/Applications/Codex.app",
          build: 3575,
          shortVersion: "26.602.30954",
          arch: "arm64",
        },
        status: "managed",
      });
    }
    return invoke<MacInstallStatus>("mac_install", {
      expectedTargetBuild: expected.targetBuild,
      expectedTargetVersion: expected.targetVersion,
    });
  },
  macPauseDownload(operationId: string): Promise<boolean> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(true);
    }
    return invoke<boolean>("mac_pause_download", { operationId });
  },
  macCancelDownload(operationId: string): Promise<boolean> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(true);
    }
    return invoke<boolean>("mac_cancel_download", { operationId });
  },
  // Discard a PAUSED download's cached partial (paused-state cancel).
  macDiscardDownload(): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("mac_discard_download");
  },
  // Open the installed Codex — explicit user action after install (we no longer
  // auto-launch).
  macLaunch(): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("mac_launch_codex");
  },
  // Open an external URL in the system browser (a webview <a target=_blank> is a
  // no-op under Tauri).
  openUrl(url: string): Promise<void> {
    if (!hasTauriRuntime()) {
      window.open(url, "_blank");
      return Promise.resolve();
    }
    return invoke<void>("open_url", { url });
  },
  getDiagnostics(): Promise<Diagnostics> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        ...FALLBACK_DIAGNOSTICS,
        generatedAtUnix: Math.floor(Date.now() / 1000),
      });
    }
    return invoke<Diagnostics>("get_diagnostics");
  },
  getHostArchitecture(): Promise<string> {
    if (!hasTauriRuntime()) {
      const platform = navigator.platform.toLowerCase();
      return Promise.resolve(platform.includes("arm") ? "aarch64" : "x86_64");
    }
    return invoke<string>("get_host_architecture");
  },
  openLogsDir(): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("open_logs_dir");
  },
  openCodexHome(): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("open_codex_home");
  },
  writeClipboardText(text: string): Promise<void> {
    if (!hasTauriRuntime()) {
      if (typeof navigator !== "undefined" && navigator.clipboard) {
        return navigator.clipboard.writeText(text);
      }
      return Promise.resolve();
    }
    return invoke<void>("write_clipboard_text", { text });
  },
  reportFrontendError(payload: FrontendErrorPayload): Promise<void> {
    if (!hasTauriRuntime()) {
      console.error("[frontend]", payload);
      return Promise.resolve();
    }
    return invoke<void>("log_frontend_error", { payload }).catch((cause) => {
      console.error("[frontend]", payload, cause);
    });
  },
  async frontendReady(
    lang: string,
    generation: number,
    token: string,
  ): Promise<PackagedSmokeContext | null> {
    if (!hasTauriRuntime()) {
      return null;
    }
    return packagedSmokeContext(
      await invoke<unknown>("frontend_ready", { lang, generation, token }),
    );
  },
  recordPackagedAlignmentSmokeResult(
    runId: string,
    status: "passed" | "failed",
    message: string | null,
  ): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.reject(new Error("packaged alignment smoke result IPC is unavailable"));
    }
    return invoke<void>("record_packaged_alignment_smoke_result", {
      runId,
      status,
      message,
    });
  },

  // Settings (update source + general). The backend persists them so the source
  // choice actually drives which appcast the update flow reads.
  async getSettings(): Promise<AppSettings> {
    if (!hasTauriRuntime()) {
      return localSettings();
    }
    try {
      return normalizeSettings(await invoke<AppSettings>("get_settings"));
    } catch {
      return localSettings();
    }
  },
  async getSettingsStrict(): Promise<AppSettings> {
    if (!hasTauriRuntime()) return localSettings();
    return normalizeSettings(await invoke<AppSettings>("get_settings_strict"));
  },
  async setSettings(next: AppSettings): Promise<AppSettings> {
    const safe = normalizeSettings(next);
    if (!hasTauriRuntime()) {
      localStorage.setItem(SETTINGS_LS, JSON.stringify(safe));
      emitSettingsChanged(safe);
      return safe;
    }
    const saved = normalizeSettings(await invoke<AppSettings>("set_settings", { settings: safe }));
    localStorage.setItem(SETTINGS_LS, JSON.stringify(saved));
    emitSettingsChanged(saved);
    return saved;
  },
  checkCodexLaunchProxy(url: string): Promise<CodexLaunchProxyCheck> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ status: "unreachable" });
    }
    return invoke<CodexLaunchProxyCheck>("check_codex_launch_proxy", { url });
  },
  // The user confirmed the close dialog — tell the backend to actually exit
  // (the window/exit guards otherwise hold the close to ask first).
  confirmQuit(): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("confirm_quit");
  },
  winPickInstallDir(): Promise<string | null> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(localSettings().installRoot);
    }
    return invoke<string | null>("win_pick_install_dir");
  },
  winDefaultInstallRoot(): Promise<string> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(DEFAULT_SETTINGS.installRoot);
    }
    return invoke<string>("win_default_install_root");
  },
  async winSetInstallRoot(path: string): Promise<AppSettings> {
    if (!hasTauriRuntime()) {
      const saved = { ...localSettings(), installRoot: path };
      localStorage.setItem(SETTINGS_LS, JSON.stringify(saved));
      emitSettingsChanged(saved);
      return saved;
    }
    const saved = normalizeSettings(await invoke<AppSettings>("win_set_install_root", { path }));
    localStorage.setItem(SETTINGS_LS, JSON.stringify(saved));
    emitSettingsChanged(saved);
    return saved;
  },
  async winResetInstallRoot(): Promise<AppSettings> {
    if (!hasTauriRuntime()) {
      const saved = { ...localSettings(), installRoot: DEFAULT_SETTINGS.installRoot };
      localStorage.setItem(SETTINGS_LS, JSON.stringify(saved));
      emitSettingsChanged(saved);
      return saved;
    }
    const saved = normalizeSettings(await invoke<AppSettings>("win_reset_install_root"));
    localStorage.setItem(SETTINGS_LS, JSON.stringify(saved));
    emitSettingsChanged(saved);
    return saved;
  },

  // Launch-at-login (off by default). Backed by tauri-plugin-autostart.
  getAutostart(): Promise<boolean> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(false);
    }
    return invoke<boolean>("get_autostart");
  },
  // ── Codex UI themes ────────────────────────────────────────────────────
  /** Locally installed theme packages (managed dir + optional dev dir). */
  codexThemeList(): Promise<CodexThemeSummary[]> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(BROWSER_FALLBACK_THEMES);
    }
    return invoke<CodexThemeSummary[]>("codex_theme_list");
  },
  codexThemeStatus(): Promise<CodexThemeStatusReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ ...BROWSER_FALLBACK_THEME_STATUS });
    }
    return invoke<CodexThemeStatusReport>("codex_theme_status");
  },
  /** Live try-on against an already-debuggable Codex. Not persisted. */
  codexThemeTryOn(themeRef: string): Promise<CodexThemeStatusReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ ...BROWSER_FALLBACK_THEME_STATUS, daemon: null });
    }
    return invoke<CodexThemeStatusReport>("codex_theme_try_on", { themeRef });
  },
  /** Try-on that restarts Codex into debug mode first; persists nothing. */
  codexThemeTryOnRestart(themeRef: string): Promise<CodexThemeStatusReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ ...BROWSER_FALLBACK_THEME_STATUS });
    }
    return invoke<CodexThemeStatusReport>("codex_theme_try_on_restart", { themeRef });
  },
  /** Persist the current try-on as the standing selection. */
  codexThemeKeep(themeRef: string): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("codex_theme_keep", { themeRef });
  },
  /** Delete a managed skin from the store dir (store copy only; refuses the
   *  active selection and never touches a dev checkout). */
  codexThemeDelete(themeRef: string): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("codex_theme_delete", { themeRef });
  },
  /** Full apply: restart Codex debuggable + native config sections + inject. */
  codexThemeApply(themeRef: string): Promise<CodexThemeStatusReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ ...BROWSER_FALLBACK_THEME_STATUS, activeTheme: themeRef });
    }
    return invoke<CodexThemeStatusReport>("codex_theme_apply", { themeRef });
  },
  /** Turn the theme off. `full` restores every managed native unit from the
   *  baseline and clears the selection; otherwise it only pauses the CSS
   *  injection for this session (native palette stays enabled). */
  codexThemeOff(full: boolean): Promise<CodexThemeStatusReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ ...BROWSER_FALLBACK_THEME_STATUS, activeTheme: null });
    }
    return invoke<CodexThemeStatusReport>("codex_theme_off", { full });
  },
  /** Cancel an unkept try-on: CSS off + restore the pre-try-on native
   *  settings from the stash. */
  codexThemeCancel(): Promise<CodexThemeStatusReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ ...BROWSER_FALLBACK_THEME_STATUS });
    }
    return invoke<CodexThemeStatusReport>("codex_theme_cancel");
  },
  /** Pick and install a .codexskin; null when the user cancels the picker. */
  codexThemeImport(): Promise<CodexThemeSummary | null> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(null);
    }
    return invoke<CodexThemeSummary | null>("codex_theme_import");
  },
  /** Install a .codexskin from an explicit path (drag-and-drop). */
  codexThemeImportPath(path: string): Promise<CodexThemeSummary> {
    if (!hasTauriRuntime()) {
      return Promise.reject(new Error("import requires the desktop app"));
    }
    return invoke<CodexThemeSummary>("codex_theme_import_path", { path });
  },
  /** Cover preview as a data URL; null when the package ships none. */
  codexThemePreview(themeRef: string): Promise<string | null> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(null);
    }
    return invoke<string | null>("codex_theme_preview", { themeRef });
  },
  /** Online skin catalog (skins.agentsmirror.com). */
  codexThemeCatalog(): Promise<CatalogSkin[]> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(BROWSER_FALLBACK_CATALOG);
    }
    return invoke<CatalogSkin[]>("codex_theme_catalog");
  },
  /** Catalog cover preview as a data URL. */
  codexThemeCatalogPreview(preview: string, version: string): Promise<string> {
    if (!hasTauriRuntime()) {
      return Promise.reject(new Error("catalog requires the desktop app"));
    }
    return invoke<string>("codex_theme_catalog_preview", { preview, version });
  },
  /** Pick a new skin-store directory and migrate skins; null on cancel. */
  codexThemePickStoreDir(): Promise<StoreMigrationReport | null> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(null);
    }
    return invoke<StoreMigrationReport | null>("codex_theme_pick_store_dir");
  },
  /** Reveal the current skin store in Finder/Explorer. */
  codexThemeOpenStore(): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("codex_theme_open_store");
  },
  /** Download, verify and install one catalog skin. */
  codexThemeInstallOnline(skinId: string): Promise<CodexThemeSummary> {
    if (!hasTauriRuntime()) {
      return Promise.reject(new Error("catalog requires the desktop app"));
    }
    return invoke<CodexThemeSummary>("codex_theme_install_online", { skinId });
  },
  /** Switch the native window between compact and expanded. `size` is the
   *  remembered expanded size (logical px); the report echoes what was applied
   *  after work-area clamping. The browser preview has no native window, so it
   *  echoes the request and the layout switches on CSS alone. */
  setWindowMode(
    mode: WindowMode,
    size?: { width: number; height: number },
  ): Promise<WindowModeReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        mode,
        width: size?.width ?? (mode === "expanded" ? 1440 : 400),
        height: size?.height ?? (mode === "expanded" ? 900 : 640),
      });
    }
    return invoke<WindowModeReport>("set_window_mode", {
      mode,
      width: size?.width,
      height: size?.height,
    });
  },
  setAutostart(enabled: boolean): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("set_autostart", { enabled });
  },

  // Destructive: remove the Codex app. keepCodexHome defaults to true so the
  // user's ~/.codex (sign-in, sessions, config) survives unless they opt out.
  async macUninstall(keepCodexHome: boolean): Promise<MacUninstallReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        removed: true,
        keptCodexHome: keepCodexHome,
        message: keepCodexHome ? "（浏览器开发态）已卸载,保留数据" : "（浏览器开发态）已卸载并清除数据",
        outcome: emptyOperationOutcome({
          primaryOk: true,
          appState: "absent",
          installClass: "none",
          cleanup: {
            state: keepCodexHome ? "skipped" : "ok",
            detail: keepCodexHome ? "kept user data" : null,
          },
        }),
      });
    }
    const token = await managerApi.armDestructive("uninstall");
    return invoke<MacUninstallReport>("mac_uninstall", { confirm: true, token, keepCodexHome });
  },
  getConfigHealth(): Promise<ConfigHealth> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ ...FALLBACK_CONFIG_HEALTH });
    }
    return invoke<ConfigHealth>("get_config_health");
  },
  restoreConfigBackup(which: ConfigWhich): Promise<ConfigHealth> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ ...FALLBACK_CONFIG_HEALTH });
    }
    return invoke<ConfigHealth>("restore_config_backup", { which });
  },
  resetConfig(which: ConfigWhich): Promise<ConfigHealth> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ ...FALLBACK_CONFIG_HEALTH });
    }
    return invoke<ConfigHealth>("reset_config", { which });
  },
  async retryAncillary(request: AncillaryRetryRequest): Promise<AncillaryRetryReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        message: "browser-dev mock: ancillary retry ok",
        outcome: emptyOperationOutcome({
          primaryOk: true,
          appState: "unknown",
          installClass: null,
        }),
      });
    }
    // purge_user_data is destructive — arm the same uninstall token as a full
    // uninstall so recovery cannot one-click wipe ~/.codex.
    const wantsPurge =
      Boolean(request.purgeUserData) &&
      request.actions.includes("purge_user_data");
    if (wantsPurge) {
      const token = await managerApi.armDestructive("uninstall");
      return invoke<AncillaryRetryReport>("retry_ancillary", {
        request,
        confirm: true,
        token,
      });
    }
    return invoke<AncillaryRetryReport>("retry_ancillary", {
      request,
      confirm: null,
      token: null,
    });
  },
  winPlanUpdate(): Promise<WinUpdateReport> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(WIN_FALLBACK_PLAN);
    }
    return invoke<WinUpdateReport>("win_plan_update").then(guardWinReport);
  },
  winPauseDownload(operationId: string): Promise<boolean> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(true);
    }
    return invoke<boolean>("win_pause_download", { operationId });
  },
  winCancelDownload(operationId: string): Promise<boolean> {
    if (!hasTauriRuntime()) {
      return Promise.resolve(true);
    }
    return invoke<boolean>("win_cancel_download", { operationId });
  },
  // Discard a PAUSED download's cached partial (paused-state cancel).
  winDiscardDownload(): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("win_discard_download");
  },
  async winPerformUpdate(
    confirm: boolean,
    expected?: {
      currentVersion: string | null;
      latestVersion: string;
      packageMoniker: string;
      route: string;
    },
    installRoot?: string,
    operationToken?: OperationToken,
    resumeKind: "install" | "perform" = "perform",
  ): Promise<WinPerformReport> {
    if (!hasTauriRuntime()) {
      return confirm
        ? Promise.resolve(WIN_FALLBACK_PERFORM)
        : Promise.reject(new Error("explicit confirmation is required"));
    }
    if (!confirm) {
      return Promise.reject(new Error("explicit confirmation is required"));
    }
    const token = operationToken ?? (await managerApi.armDestructive("update"));
    return invoke<WinPerformReport>("win_perform_update", {
      confirm,
      token,
      installRoot: installRoot ?? null,
      expected: expected ?? null,
      resumeKind,
    });
  },
  async winUninstall(confirm: boolean, purgeUserData: boolean): Promise<WinUninstallReport> {
    if (!hasTauriRuntime()) {
      return confirm
        ? Promise.resolve({ ...WIN_FALLBACK_UNINSTALL, purgedUserData: purgeUserData })
        : Promise.reject(new Error("explicit confirmation is required"));
    }
    if (!confirm) {
      return Promise.reject(new Error("explicit confirmation is required"));
    }
    const token = await managerApi.armDestructive("uninstall");
    return invoke<WinUninstallReport>("win_uninstall", { confirm, token, purgeUserData });
  },
  winStatus(): Promise<WinInstallStatus> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ installed: WIN_FALLBACK_INSTALLED, status: "managed" });
    }
    return invoke<WinInstallStatus>("win_status").then(guardWinStatus);
  },
  winAdopt(): Promise<WinInstallStatus> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({ installed: WIN_FALLBACK_PLAN.installed, status: "managed" });
    }
    return invoke<WinInstallStatus>("win_adopt");
  },
  winPickExistingInstall(): Promise<WinInstallStatus["installed"] | null> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        path: "E:\\Tools\\Codex",
        version: "26.623.31921",
        arch: "x64",
        source: "portable",
        packageFamilyName: null,
        installedAt: Math.floor(Date.now() / 1000),
      });
    }
    return invoke<WinInstallStatus["installed"] | null>("win_pick_existing_install");
  },
  winAdoptPath(path: string): Promise<WinInstallStatus> {
    if (!hasTauriRuntime()) {
      return Promise.resolve({
        installed: {
          path,
          version: "26.623.31921",
          arch: "x64",
          source: "portable",
          packageFamilyName: null,
          installedAt: Math.floor(Date.now() / 1000),
        },
        status: "managed",
      });
    }
    return invoke<WinInstallStatus>("win_adopt_path", { path });
  },
  // Open the installed Codex — explicit user action (mirrors macLaunch).
  winLaunch(): Promise<void> {
    if (!hasTauriRuntime()) {
      return Promise.resolve();
    }
    return invoke<void>("win_launch_codex");
  },
};
