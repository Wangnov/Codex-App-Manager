export type OperatingSystem = "windows" | "macos" | "linux" | "unknown";
export type Architecture = "x64" | "arm64" | "unknown";
export type OperationKind =
  | "install"
  | "trae-install"
  | "update"
  | "uninstall"
  | "set-install-root"
  | "adopt"
  | "manager-update"
  | "provider-write"
  | "conversation-alignment";
export type OperationToken = string;
/** Lifecycle phase of a backend operation lease (mirrors Rust `OperationPhase`). */
export type OperationPhase =
  | "idle"
  | "preparing"
  | "downloading"
  | "verifying"
  | "applying"
  | "committing"
  | "finishing";

/**
 * Active same-process operation, as reported by `get_operation_snapshot`.
 * Used to reattach the UI after a renderer reload while work continues.
 */
export interface OperationSnapshot {
  id: string;
  kind: OperationKind;
  phase: OperationPhase;
  progress: DownloadProgress | null;
  paused: boolean;
  historical?: {
    selection: HistoricalInstallSelection;
    blockUpdates: boolean;
    expectation: HistoricalResumeExpectation;
    installRoot?: string | null;
  } | null;
  resume?: OperationResumeContext | null;
  cancellable: boolean;
  interruptible: boolean;
}

/** Exact latest-channel target captured when the user started the transfer.
 * Resume reuses this snapshot even if a later check observes a newer release. */
export type OperationResumeExpectation =
  | {
      platform: "macos";
      currentBuild: number | null;
      targetBuild: number;
      installPath: string | null;
      currentVersion: string | null;
      targetVersion: string;
    }
  | {
      platform: "windows";
      currentVersion: string | null;
      targetVersion: string;
      packageMoniker: string;
      route: WinInstallRoute;
    };

export interface OperationResumeContext {
  kind: "install" | "perform";
  installRoot?: string | null;
  expectation: OperationResumeExpectation;
}

export type OperationCompletionState =
  "succeeded" | "failed-before-commit" | "rolled-back" | "outcome-unknown";

/** Terminal backend evidence retained after the active lease disappears. */
export interface OperationCompletion {
  id: string;
  kind: OperationKind;
  phase: OperationPhase;
  state: OperationCompletionState;
}

/**
 * Serialized error returned by failing Tauri commands. Mirrors the backend
 * `CommandError` struct (src-tauri/src/errors.rs), which serializes
 * `#[serde(rename_all = "camelCase")]` from `AppError`.
 */
export interface CommandError {
  /**
   * Stable machine code, e.g. "unsupported_platform" | "engine_error" |
   * "stale_expectation" | "internal_error". `stale_expectation` means reality
   * no longer matches the snapshot the user confirmed — re-check, re-confirm.
   */
  code: string;
  /** Human-facing message (the `Display` of the underlying `AppError`). */
  message: string;
}

export interface InstalledCodex {
  path: string;
  build: number;
  /** Human-facing version (CFBundleShortVersionString, e.g. 26.602.40724). */
  shortVersion: string;
  arch: string;
  /** Bundle file mtime as a Unix timestamp (seconds) — when this build landed
   *  on disk (install or in-place update). Reliable fallback for a date. */
  installedAt?: number | null;
}

export interface UpdateStrategy {
  kind: "delta" | "full";
  fromBuild?: number;
}

export interface UpdatePlan {
  upToDate: boolean;
  currentBuild: number;
  latestBuild: number;
  latestShortVersion: string;
  strategy: UpdateStrategy;
  downloadUrl: string;
  downloadSize: number;
  edSignature: string | null;
  fullSize: number;
  savingsPct: number;
}

export interface DownloadProgress {
  downloaded: number;
  total: number;
  /** Host the bytes come from, e.g. codexapp.agentsmirror.com. */
  source: string;
  /**
   * Backend operation id that produced this event. Present on live desktop
   * progress so a reloaded UI can reject late events from a previous op.
   */
  operationId?: string;
}

/** Phase of the Manager's own self-update, mirroring
 *  `manager_update_runtime::ManagerUpdatePhase` on the Rust side. */
export type ManagerUpdatePhase =
  | "idle"
  | "downloading"
  | "installing"
  | "installed"
  | "error";

/** Backend-owned snapshot of the Manager's self-update progress. Emitted on
 *  `manager://update-state` and readable via `manager_get_update_runtime`, so
 *  every open view (Home, WinHome, About) reflects the same in-flight
 *  download/install instead of each holding its own local guess. */
export interface ManagerUpdateSnapshot {
  phase: ManagerUpdatePhase;
  version: string | null;
  downloaded: number;
  total: number | null;
  /** Stable failure category while `phase` is "error" (same codes as
   *  `CommandError.code`); localize it via `errorCopy`, never show raw text. */
  code: string | null;
  updatedAtMs: number;
}

export type HistoricalReleasePlatform = "macos" | "windows";
export type HistoricalReleaseArchitecture = "arm64" | "x64";
export type HistoricalPackageFormat = "dmg" | "zip" | "msix";

export interface HistoricalReleaseAsset {
  name: string;
  size: number;
  architecture: HistoricalReleaseArchitecture;
  format: HistoricalPackageFormat;
  /** Four-part Appx identity version; Windows only. */
  packageVersion: string | null;
}

export interface HistoricalRelease {
  tag: string;
  /** Human-facing Codex app version. */
  version: string;
  publishedAt: string | null;
  assets: HistoricalReleaseAsset[];
}

export interface HistoricalReleaseCatalog {
  repository: "Wangnov/codex-app-mirror" | string;
  platform: HistoricalReleasePlatform;
  architecture: HistoricalReleaseArchitecture;
  releases: HistoricalRelease[];
}

export interface LocalReleasePackage {
  path: string;
  fileName: string;
  size: number;
  releaseTag: string;
  version: string;
  assetName: string;
  architecture: HistoricalReleaseArchitecture;
  format: HistoricalPackageFormat;
  packageVersion: string | null;
}

export interface HistoricalInstallSelection {
  releaseTag: string;
  version: string;
  assetName: string;
  architecture: HistoricalReleaseArchitecture;
  format: HistoricalPackageFormat;
  packageVersion: string | null;
  localPath: string | null;
  localFileName: string | null;
}

/** Frozen install snapshot from the original confirmation. Resume must reuse it
 * even if a renderer reload has since refreshed the visible installation. */
export type HistoricalResumeExpectation =
  | {
      platform: "macos";
      currentPath: string | null;
      currentBuild: number | null;
    }
  | {
      platform: "windows";
      currentPath: string | null;
      currentVersion: string | null;
      currentSource: string | null;
    };

export interface MacUpdateReport {
  appcastUrl: string;
  installed: InstalledCodex | null;
  simulatedBuild: number | null;
  plan: UpdatePlan | null;
  /** Sparkle <pubDate> of the appcast item matching the INSTALLED build (the
   *  true release date of the running version), when the feed publishes it. */
  installedPubDate?: string | null;
  /** Sparkle <pubDate> of the latest appcast item, used for update metadata. */
  latestPubDate?: string | null;
  compatibility?: {
    hostVersion: string;
    minimumSystemVersion: string;
    latestCompatibleVersion: string | null;
    unsupportedVersions?: string[];
  } | null;
}

export interface MacPerformReport {
  upToDate: boolean;
  fromBuild: number;
  toBuild: number;
  strategy: string;
  installedPath: string;
  verified: boolean;
  relaunched: boolean;
  /** Codex was running but the relaunch failed — the user must start it
   *  manually. Distinct from `!relaunched`, which also covers the clean case
   *  where Codex simply wasn't running (no action needed). */
  relaunchFailed: boolean;
  rolledBack: boolean;
  /** Non-fatal warning to surface on an otherwise successful update (e.g. a
   *  provenance save failure, or where the previous backup was kept). null when
   *  the update was fully clean. */
  warning: string | null;
  message: string;
}

export type InstallClass = "managed" | "external" | "none";

/** UI-facing install probe state — distinguishes a failed status query from
 *  "external" so we never mislabel probe errors as unmanaged installs. */
export type InstallProbeState =
  "loading" | "managed" | "external" | "none" | "error";

/** Ancillary step result inside a structured operation outcome. */
export interface StepOutcome {
  /** "ok" | "failed" | "skipped" | "not_applicable" */
  state: string;
  detail: string | null;
}

/**
 * Structured result of install/uninstall (and similar) ops.
 * Primary work can succeed while provenance/cleanup fail — the UI must show
 * disk truth and only retry the failed ancillary steps.
 */
export interface OperationOutcome {
  primaryOk: boolean;
  /** "present" | "absent" | "unknown" */
  appState: string;
  installClass: InstallClass | string | null;
  /** Install path context for targeted recovery (clear a specific record, etc.). */
  path?: string | null;
  provenance: StepOutcome;
  cleanup: StepOutcome;
  warnings: string[];
  /** Stable keys: record_provenance | clear_provenance | cleanup_metadata | purge_user_data */
  recoveryActions: string[];
}

export interface AncillaryRetryRequest {
  actions: string[];
  path?: string | null;
  purgeUserData?: boolean;
}

export interface AncillaryRetryReport {
  outcome: OperationOutcome;
  message: string;
}

export interface MacInstallStatus {
  installed: InstalledCodex | null;
  status: InstallClass;
  /** Present when several Codex-lineage installs coexist (e.g. an old
   *  Codex.app plus a hand-dragged post-rebrand ChatGPT.app); the user should
   *  adopt one explicitly. Absent when unambiguous. */
  ambiguousPaths?: string[];
  /** Present after install mutators that can partial-succeed. */
  outcome?: OperationOutcome | null;
}

export type UpdateSourceKind = "auto" | "mirror" | "official" | "custom";
export type WindowsInstallMode = "msix" | "portable";
export type ProxyMode = "system" | "direct" | "custom";
export type CodexUpdatePlatform = "macos" | "windows";

export interface SkippedCodexUpdate {
  platform: CodexUpdatePlatform;
  /** Stable per-release target: macOS build or Windows package moniker. */
  target: string;
  /** Human-facing version shown in Settings. */
  version: string;
  /** Unix timestamp in milliseconds. */
  skippedAt: number;
}

/** A user-defined grouping of local skins. */
export interface SkinGroup {
  id: string;
  name: string;
  skinIds: string[];
}

export interface AppSettings {
  source: UpdateSourceKind;
  customUrl: string;
  /** Legacy compatibility alias for automatic checks. */
  autoCheck: boolean;
  /** Check once when the manager home screen starts. */
  checkOnStartup: boolean;
  /** Keep checking while the manager is open. */
  periodicCheck: boolean;
  /** Periodic check cadence, in seconds. Defaults to 15 minutes. */
  periodicCheckIntervalSeconds: number;
  askBefore: boolean;
  /** Always true at the backend; surfaced read-only in the UI. */
  signedOnly: boolean;
  /** Ask for confirmation before closing (quitting) the window. */
  confirmClose: boolean;
  /** Hide the window in the system tray when it is closed. */
  minimizeToTray: boolean;
  /** Windows payload install preference. MSIX still falls back safely if blocked. */
  windowsInstallMode: WindowsInstallMode;
  /** Remembered portable install root for Windows. */
  installRoot: string;
  /** Network proxy behavior for update checks and downloads. */
  proxyMode: ProxyMode;
  /** Proxy URL used when proxyMode is custom. */
  customProxyUrl: string;
  /** Disable Codex App's own embedded update checks and silent downloads. */
  disableCodexSelfUpdates: boolean;
  codexLaunchArguments: string;
  codexLaunchEnvironment: string;
  /** One exact Codex app update the user chose not to be reminded about. */
  skippedCodexUpdate: SkippedCodexUpdate | null;
  /** Persistent Codex UI theme selection (theme id); null = stock. */
  codexTheme: string | null;
  /** Extra local directory scanned for theme packages (dev workflow). */
  codexThemeDir: string | null;
  /** Managed skin store; null = platform default. */
  codexThemeStoreDir: string | null;
  /** Codex UI locale applied through Chromium --lang and localeOverride. */
  codexLocale: string | null;
  /** User-defined local skin groups, in display order. */
  skinGroups: SkinGroup[];
}

export interface ConfigHealth {
  settingsStatus: string;
  provenanceStatus: string;
  unknownSource: string | null;
  detail: string | null;
  settingsBackupAvailable: boolean;
  provenanceBackupAvailable: boolean;
}

export type ApiConfigConnection = "signed_out" | "connected" | "interrupted";
export type ApiConfigKeyStatus = "active" | "inactive" | "quota_exhausted" | "expired";

export interface ApiConfigSession {
  authenticated: boolean;
  email: string | null;
  remembered: boolean;
  connection: ApiConfigConnection;
  warning: string | null;
}

export interface ApiConfigKey {
  id: number;
  name: string;
  groupName: string;
  isGptGroup?: boolean;
  maskedKey: string;
  status: ApiConfigKeyStatus;
  quota: number;
  quotaUsed: number;
  expiresAt: string | null;
  actionable: boolean;
  enabled: boolean;
}

export interface ApiConfigKeyList {
  items: ApiConfigKey[];
  imageGroupsIncomplete?: boolean;
  stale: boolean;
  fetchedAtUnix: number;
}

export interface ImagePrompt {
  id: string;
  title: string;
  prompt: string;
  category: string;
  tags: string[];
  coverUrl: string | null;
}

export interface ImagePromptPage {
  items: ImagePrompt[];
  categories: string[];
  total: number;
}

export type CheckState = "match" | "mismatch" | "missing" | "invalid" | "unreadable" | "locked" | "unverified" | "present";

export interface InspectionReport {
  files: { path: string; state: CheckState }[];
  models: string[];
  modelState: CheckState;
  serviceUrl: string | null;
  serviceState: CheckState;
  keySuffix: string | null;
  keyState: CheckState;
  processes: { name: string; pid: number }[];
  source: "codexFiles" | "traeProcess" | "lastImport";
  recordedAtUnix: number | null;
}

export interface ImageGenerationRequest {
  keyId: number;
  prompt: string;
  model: string;
  size: string;
  quality: string;
  referenceImage?: string;
  referenceImages?: string[];
}

export type ApiConfigWriteOutcome =
  | "committed"
  | "failed_before_mutation"
  | "restored"
  | "recovery_required";

export interface ApiConfigWriteReport {
  outcome: ApiConfigWriteOutcome;
  backupDir: string | null;
  configPath: string;
  authPath: string;
  codexWasRunning: boolean;
  writeVerified: boolean;
  rollbackVerified: boolean;
  errorCode: string | null;
}

export type ApiConfigDestination = "codex" | "traecode";

export interface CodexModelImportReport extends ApiConfigWriteReport {
  catalogPath: string;
  selectedModels: string[];
  defaultModel: string;
}

export interface OpenCodexStatus {
  running: boolean;
  ready: boolean;
  port: number;
  version: string;
}

export interface TraeCodeProbe {
  installed: boolean;
  running: boolean;
  cdpReady: boolean;
  restartRequired: boolean;
}

export interface TraeCodeImportFailure {
  modelId: string;
  errorCode: string;
}

export type TraeCodeImportOutcome =
  | "committed"
  | "partial"
  | "failed_before_mutation";

export interface TraeCodeImportReport {
  outcome: TraeCodeImportOutcome;
  removedCount: number;
  addedModels: string[];
  failedModels: TraeCodeImportFailure[];
  restarted: boolean;
  errorCode: string | null;
}

export type AlignmentOutcome =
  | "committed"
  | "no_changes"
  | "stale_plan"
  | "restored"
  | "recovery_required";

export interface AlignmentScan {
  scanToken: string;
  activeProvider: string;
  databaseCount: number;
  threadCount: number;
  mismatchedThreads: number;
  rolloutCount: number;
  mismatchedRollouts: number;
  skippedRollouts: number;
  skipReasons: string[];
  desktopRunning: boolean;
  cliRunning: boolean;
  canExecute: boolean;
  warnings: string[];
}

export interface AlignmentReport {
  outcome: AlignmentOutcome;
  recoveryId: string | null;
  backupDir: string | null;
  threadsUpdated: number;
  rolloutsUpdated: number;
  rolloutsSkipped: number;
  writeVerified: boolean;
  rollbackVerified: boolean;
  codexWasRunning: boolean;
  restartAllowed: boolean;
  undoAllowed: boolean;
  elevationRequired: boolean;
  errorCode: string | null;
}

export type ConfigWhich = "settings" | "provenance";

export interface Diagnostics {
  appVersion: string;
  os: string;
  arch: string;
  locale: string | null;
  updateSource: string;
  customSourceHost: string | null;
  windowsInstallMode: string | null;
  installStatus: string;
  configHealth: ConfigHealth;
  logsDir: string | null;
  recentErrors: string[];
  logTail: string;
  windowsRuntime?: string[];
  generatedAtUnix: number;
}

export const DEFAULT_SETTINGS: AppSettings = {
  source: "auto",
  customUrl: "",
  autoCheck: true,
  checkOnStartup: true,
  periodicCheck: true,
  periodicCheckIntervalSeconds: 15 * 60,
  askBefore: true,
  signedOnly: true,
  confirmClose: true,
  minimizeToTray: false,
  windowsInstallMode: "msix",
  installRoot: "%LOCALAPPDATA%\\Programs\\Codex",
  proxyMode: "system",
  customProxyUrl: "",
  disableCodexSelfUpdates: false,
  codexLaunchArguments: "",
  codexLaunchEnvironment: "",
  skippedCodexUpdate: null,
  codexTheme: null,
  codexThemeDir: null,
  codexThemeStoreDir: null,
  codexLocale: null,
  skinGroups: [],
};

export interface MacUninstallReport {
  removed: boolean;
  keptCodexHome: boolean;
  message: string;
  outcome: OperationOutcome;
}

export interface InstalledWindowsCodex {
  path: string;
  /** Human-facing Codex app version; falls back to the MSIX package version when unreadable. */
  version: string;
  arch: string | null;
  source: "msix" | "portable" | string;
  packageFamilyName: string | null;
  /** Install-dir / executable mtime as a Unix timestamp (seconds). */
  installedAt?: number | null;
}

export interface WindowsRelease {
  /** Human-facing Codex app version, e.g. 26.623.42026. */
  version: string;
  /** Four-part Windows MSIX package version, e.g. 26.623.5546.0. */
  packageVersion: string;
  /** Release/publish timestamp for this Windows package, when the manifest provides it. */
  releasedAt?: string | null;
  packageMoniker: string;
  architecture: string | null;
  contentLength: number | null;
  etag: string | null;
  storeProductId: string | null;
  packageIdentity: string | null;
}

export type CapabilityState = "available" | "unavailable" | "unknown";

export interface CapabilityCheck {
  state: CapabilityState;
  detail: string;
}

export type SideloadRecommendation = "msix-preferred" | "portable-fallback";

export interface WinCapabilityReport {
  addAppxPackage: CapabilityCheck;
  appxService: CapabilityCheck;
  sideloadPolicy: CapabilityCheck;
  appInstaller: CapabilityCheck;
  /** Can the WinRT PackageManager actually activate? Catches the "registered but
   * broken" machines where MSIX deploy dies with 0x80040154 (没有注册类). */
  msixDeployment: CapabilityCheck;
  meteredNetwork: CapabilityCheck;
  recommendation: SideloadRecommendation;
  notes: string[];
}

export type WinInstallRoute = "msix-sideload" | "portable-fallback";

export interface WindowsUpdatePlan {
  upToDate: boolean;
  currentVersion: string | null;
  latestVersion: string;
  packageMoniker: string;
  packageUrl: string;
  downloadSize: number | null;
  sha256: string;
  route: WinInstallRoute;
  portableFallbackReady: boolean;
  warnings: string[];
}

export interface WinUpdateReport {
  manifestUrl: string;
  checksumsUrl: string;
  packageUrl: string;
  release: WindowsRelease;
  installed: InstalledWindowsCodex | null;
  capabilities: WinCapabilityReport;
  plan: WindowsUpdatePlan;
}

export interface AuthenticodeReport {
  trusted: boolean;
  publisherIsOpenai: boolean;
  status: string;
  statusMessage: string;
  subject: string;
  issuer: string;
  thumbprint: string;
}

export interface MsixIdentity {
  name: string;
  publisher: string;
  version: string;
  processorArchitecture: string;
}

export interface WinStageReport {
  upToDate: boolean;
  route: WinInstallRoute;
  latestVersion: string;
  packageMoniker: string;
  downloadSize: number;
  stagedPath: string | null;
  sha256: string;
  hashVerified: boolean;
  authenticode: AuthenticodeReport | null;
  identity: MsixIdentity | null;
  identityVerified: boolean;
  installReady: boolean;
  portableFallbackReady: boolean;
  notes: string[];
}

export interface MsixSideloadReport {
  success: boolean;
  message: string;
  installed: InstalledWindowsCodex | null;
  fallbackRecommended: boolean;
  rawError: string | null;
}

export interface MsixHealthReport {
  healthy: boolean;
  /**
   * Whether the health probe actually ran. When false, `healthy` is a
   * conservative "keep the MSIX" default (the probe could not run), not an
   * observed clean bill of health. Use this to tell "verified healthy" apart
   * from "kept because unverifiable".
   */
  verified: boolean;
  packageRegistered: boolean;
  /** Raw Get-AppxPackage Status string (e.g. "Ok", "Modified"). */
  status: string;
  statusOk: boolean;
  aumidResolved: boolean;
  /** Declared framework dependencies missing on this machine. */
  missingDependencies: string[];
  /**
   * Real shell activation left a process under the package install location
   * for the liveness window. Registration alone is not enough.
   */
  activationOk?: boolean;
  /**
   * Machine-stable failure class for notes / routing. Empty when healthy.
   * Values: not-registered | status-bad | aumid-unresolved |
   * missing-dependencies | activation-failed | immediate-exit | startup-dialog | main-window-timeout | timeout |
   * probe-failed | policy.
   */
  failureKind?: string;
  /** Human-facing reason when unhealthy; empty when healthy. */
  reason: string;
}

/**
 * Outcome of `win_perform_update`. Enumerates the exact action strings the
 * backend sets in src-tauri/src/app/win_update.rs:
 *   - "none"                                   — already up to date.
 *   - "msix-sideload"                          — MSIX sideload succeeded.
 *   - "portable-fallback"                      — user chose portable mode.
 *   - "portable-fallback-after-msix-failure"   — sideload failed, fell back.
 *   - "portable-fallback-after-msix-unhealthy" — sideload registered but the
 *                                                package failed its health check.
 *   - "portable-fallback-missing-framework"    — staged MSIX declared framework
 *                                                dependencies absent locally.
 */
export type WinPerformAction =
  | "none"
  | "msix-sideload"
  | "portable-fallback"
  | "portable-fallback-after-msix-failure"
  | "portable-fallback-after-msix-unhealthy"
  | "portable-fallback-missing-framework";

export interface WinPerformReport {
  success: boolean;
  action: WinPerformAction;
  message: string;
  stage: WinStageReport;
  sideload: MsixSideloadReport | null;
  portable: PortableInstallReport | null;
  msixHealth: MsixHealthReport | null;
  installed: InstalledWindowsCodex | null;
  fallbackAvailable: boolean;
  fallbackAttempted: boolean;
  relaunchFailed?: boolean;
  notes: string[];
  outcome: OperationOutcome;
}

export interface PortableInstallReport {
  success: boolean;
  installRoot: string;
  executablePath: string | null;
  version: string;
  backupPath: string | null;
  shortcutCreated: boolean;
  uninstallEntryCreated: boolean;
  relaunched: boolean;
  message: string;
  notes: string[];
}

export interface MsixRemoveReport {
  success: boolean;
  message: string;
  rawError: string | null;
  notes: string[];
}

export interface PortableUninstallReport {
  success: boolean;
  partial: boolean;
  installRoot: string;
  removedFiles: boolean;
  removedShortcut: boolean;
  removedUninstallEntry: boolean;
  purgedUserData: boolean;
  message: string;
  notes: string[];
}

/**
 * Outcome of `win_uninstall`. Enumerates the exact action strings the backend
 * sets in src-tauri/src/app/win_update.rs:
 *   - "none"                 — nothing installed to remove.
 *   - "external-not-managed" — detected install isn't manager-managed; refused.
 *   - "remove-msix"          — removed the sideloaded MSIX package.
 *   - "remove-portable"      — removed the portable install.
 */
export type WinUninstallAction =
  "none" | "external-not-managed" | "remove-msix" | "remove-portable";

export interface WinUninstallReport {
  success: boolean;
  action: WinUninstallAction;
  message: string;
  installedBefore: InstalledWindowsCodex | null;
  msix: MsixRemoveReport | null;
  portable: PortableUninstallReport | null;
  purgedUserData: boolean;
  notes: string[];
  outcome: OperationOutcome;
}

export function emptyStepOutcome(state = "not_applicable"): StepOutcome {
  return { state, detail: null };
}

export function emptyOperationOutcome(
  overrides: Partial<OperationOutcome> = {},
): OperationOutcome {
  return {
    primaryOk: true,
    appState: "unknown",
    installClass: null,
    path: null,
    provenance: emptyStepOutcome("ok"),
    cleanup: emptyStepOutcome("ok"),
    warnings: [],
    recoveryActions: [],
    ...overrides,
  };
}

export function outcomeIsPartial(
  outcome: OperationOutcome | null | undefined,
): boolean {
  if (!outcome?.primaryOk) return false;
  return (
    outcome.provenance.state === "failed" || outcome.cleanup.state === "failed"
  );
}

export interface WinInstallStatus {
  installed: InstalledWindowsCodex | null;
  status: InstallClass;
}

/** Delivery metadata (optional schemaVersion-2 fields; packer enforces). */
export interface CodexThemeMeta {
  version: string | null;
  author: string | null;
  /** Codex version the theme was verified against at build time. */
  codexVerified: string | null;
  appearance: "dark" | "light" | "dual" | null;
  tags: string[];
  license: string | null;
  /** Package-relative preview images; first is the cover. */
  previews: string[];
}

/** A locally installed Codex UI theme package (codex-theme-engine). */
export interface CodexThemeSummary {
  id: string;
  name: string;
  description: string;
  dir: string;
  hasNativeTheme: boolean;
  /** Color tokens from theme.json — swatch/fallback card art. */
  colors: Record<string, string>;
  /** Absolute path of the cover preview when the package ships one. */
  preview: string | null;
  meta: CodexThemeMeta;
  /** Which root produced this entry. The list may carry the same id twice
   *  (dev checkout shadowing the store copy); dev entries come first. */
  origin: "dev" | "store";
}

export interface CodexThemeDaemonStatus {
  running: boolean;
  port: number;
  themeId: string | null;
  stamp: string | null;
  connectedTargets: number;
  lastError: string | null;
}

export interface CodexThemeStatusReport {
  /** Whether this platform can theme Codex (macOS and Windows). */
  supported: boolean;
  /** The persisted selection — what manager-launches will apply. */
  activeTheme: string | null;
  daemon: CodexThemeDaemonStatus | null;
  /** A CDP endpoint answers on the theme port right now. */
  cdpReady: boolean;
  codexRunning: boolean;
  /** A pristine config.toml appearance backup exists (full restore possible). */
  nativeBackupPresent: boolean;
  /** Where managed skins currently live (downloads/imports land here). */
  storeDir: string | null;
  /** A pre-try-on native settings stash exists (the try-on is undoable). */
  tryOnStash: boolean;
  /** An unresolved native transaction blocks native theme operations. */
  recoveryRequired: boolean;
}

/** Result of relocating the skin store. */
export interface StoreMigrationReport {
  from: string;
  to: string;
  moved: string[];
  /** Ids left untouched because the destination already had them. */
  skipped: string[];
}

/** One entry of the online skin catalog (skins.agentsmirror.com). */
export interface CatalogSkin {
  id: string;
  name: string;
  description: string;
  version: string;
  author: string;
  appearance: "dark" | "light" | "dual" | null;
  license: string | null;
  tags: string[];
  codexVerified: string | null;
  bytes: number;
  sha256: string;
  /** Catalog-relative paths, resolved backend-side against the pinned origin. */
  pack: string;
  preview: string;
  /** Theme category for store grouping (anime/stars/tech/guofeng/games);
   *  absent → grouped under "other". */
  category?: string | null;
}

/** Main-window form factor: `compact` is the fixed 400×640 dashboard,
 *  `expanded` the resizable desktop-sized workbench. */
export type WindowMode = "compact" | "expanded";

/** What the backend actually applied (post-clamp), echoed so the frontend
 *  persists reality instead of its request. Sizes are logical px. */
export interface WindowModeReport {
  mode: WindowMode;
  width: number;
  height: number;
}
