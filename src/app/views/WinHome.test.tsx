import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { listen } from "@tauri-apps/api/event";

import { managerApi, SETTINGS_CHANGED_EVENT } from "../../services/managerApi";
import type {
  AppSettings,
  CapabilityCheck,
  DownloadProgress,
  InstalledWindowsCodex,
  OperationSnapshot,
  OperationCompletion,
  WinCapabilityReport,
  WindowsUpdatePlan,
  WinInstallStatus,
  WinPerformReport,
  WinUpdateReport,
} from "../../shared/types";
import { DEFAULT_SETTINGS, emptyOperationOutcome } from "../../shared/types";
import { I18nProvider } from "../i18n";
import { ThemeProvider } from "../theme";
import { useManagerUpdatePrompt } from "../ManagerUpdatePrompt";
import { WinHome } from "./WinHome";

vi.mock("../motion", () => ({ useHomeMotion: () => {} }));

vi.mock("../../services/managerApi", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("../../services/managerApi")>();
  return {
    ...actual,
    managerApi: {
      beginTrackedOperation: vi.fn(),
      armDestructive: vi.fn(),
      checkManagerUpdate: vi.fn(),
      getManagerUpdateRuntime: vi
        .fn()
        .mockResolvedValue(actual.IDLE_MANAGER_UPDATE_SNAPSHOT),
      ackManagerUpdateRuntime: vi
        .fn()
        .mockResolvedValue(actual.IDLE_MANAGER_UPDATE_SNAPSHOT),
      onManagerUpdateRuntime: vi.fn().mockResolvedValue(() => {}),
      getSettings: vi.fn(),
      getSettingsStrict: vi.fn(),
      setSettings: vi.fn(),
      getOperationSnapshot: vi.fn(() => Promise.resolve(null)),
      getPausedOperationSnapshot: vi.fn(() => Promise.resolve(null)),
      getOperationCompletion: vi.fn(() => Promise.resolve(null)),
      historicalReleaseCatalog: vi.fn(
        (platform: "macos" | "windows", architecture: "arm64" | "x64") =>
          Promise.resolve({
            repository: "Wangnov/codex-app-mirror",
            platform,
            architecture,
            releases: [],
          }),
      ),
      historicalPickLocalPackage: vi.fn(),
      winStatus: vi.fn(),
      winPlanUpdate: vi.fn(),
      winPerformUpdate: vi.fn(),
      winInstallHistoricalRelease: vi.fn(),
      winAdopt: vi.fn(),
      winAdoptPath: vi.fn(),
      winLaunch: vi.fn(),
      winLaunchSkydive: vi.fn(),
      winPauseDownload: vi.fn(),
      winCancelDownload: vi.fn(),
      winDiscardDownload: vi.fn(),
      winPickExistingInstall: vi.fn(),
      winPickInstallDir: vi.fn(),
      winDefaultInstallRoot: vi.fn(),
    },
  };
});

const api = vi.mocked(managerApi);
const listenMock = vi.mocked(listen);

const ok: CapabilityCheck = { state: "available", detail: "" };
const unknown: CapabilityCheck = { state: "unknown", detail: "" };

const CAPS_OK: WinCapabilityReport = {
  addAppxPackage: ok,
  appxService: ok,
  sideloadPolicy: ok,
  appInstaller: ok,
  msixDeployment: ok,
  meteredNetwork: ok,
  recommendation: "msix-preferred",
  notes: [],
};

const INSTALLED: InstalledWindowsCodex = {
  path: "C:\\Program Files\\WindowsApps\\Codex",
  version: "1.0.0",
  arch: "x64",
  source: "msix",
  packageFamilyName: "OpenAI.Codex_x",
};

const PLAN_UPDATE: WindowsUpdatePlan = {
  upToDate: false,
  currentVersion: "1.0.0",
  latestVersion: "2.0.0",
  packageMoniker: "Codex_2.0.0_x64",
  packageUrl: "https://example.invalid/codex.msix",
  downloadSize: 2048,
  sha256: "deadbeef",
  route: "msix-sideload",
  portableFallbackReady: false,
  warnings: [],
};

function report(overrides: Partial<WinUpdateReport> = {}): WinUpdateReport {
  return {
    manifestUrl: "m",
    checksumsUrl: "c",
    packageUrl: "p",
    release: {
      version: "2.0.0",
      packageVersion: "2.0.0.0",
      packageMoniker: "Codex_2.0.0_x64",
      architecture: "x64",
      contentLength: 2048,
      etag: null,
      storeProductId: null,
      packageIdentity: null,
    },
    installed: INSTALLED,
    capabilities: CAPS_OK,
    plan: PLAN_UPDATE,
    ...overrides,
  };
}

const STATUS_MANAGED: WinInstallStatus = {
  installed: INSTALLED,
  status: "managed",
};
const ACTIVE_OPERATION: OperationSnapshot = {
  id: "op-active",
  kind: "update",
  phase: "downloading",
  progress: { downloaded: 10, total: 100, source: "mirror.example" },
  paused: false,
  cancellable: true,
  interruptible: true,
};

const PERFORM_OK: WinPerformReport = {
  success: true,
  action: "msix-sideload",
  message: "updated",
  stage: {
    upToDate: false,
    route: "msix-sideload",
    latestVersion: "2.0.0",
    packageMoniker: "Codex_2.0.0_x64",
    downloadSize: 2048,
    stagedPath: "s",
    sha256: "deadbeef",
    hashVerified: true,
    authenticode: null,
    identity: null,
    identityVerified: true,
    installReady: true,
    portableFallbackReady: false,
    notes: [],
  },
  sideload: null,
  portable: null,
  msixHealth: null,
  installed: INSTALLED,
  fallbackAvailable: false,
  fallbackAttempted: false,
  notes: [],
  outcome: emptyOperationOutcome({
    primaryOk: true,
    appState: "present",
    installClass: "managed",
  }),
};

function settings(overrides: Partial<AppSettings> = {}): AppSettings {
  return { ...DEFAULT_SETTINGS, ...overrides };
}

function WinHomeWithManagerPrompt() {
  const managerUpdatePrompt = useManagerUpdatePrompt();
  return <WinHome onOpenSettings={vi.fn()} managerUpdatePrompt={managerUpdatePrompt} />;
}

function renderWinHome(withManagerPrompt = false) {
  return render(
    <ThemeProvider>
      <I18nProvider>
        {withManagerPrompt ? <WinHomeWithManagerPrompt /> : <WinHome onOpenSettings={vi.fn()} />}
      </I18nProvider>
    </ThemeProvider>,
  );
}

function deferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("WinHome state machine", () => {
  beforeEach(() => {
    localStorage.setItem("cam.lang", "zh-CN");
    sessionStorage.clear();
    api.beginTrackedOperation.mockResolvedValue("win-install-op-1");
    api.armDestructive.mockResolvedValue("win-op-1");
    api.checkManagerUpdate.mockResolvedValue({ kind: "none" });
    api.getOperationCompletion.mockResolvedValue(null);
    api.getSettings.mockResolvedValue(settings());
    api.getSettingsStrict.mockImplementation(() => api.getSettings());
    api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
    api.winStatus.mockResolvedValue(STATUS_MANAGED);
    api.winPlanUpdate.mockResolvedValue(report());
    api.winPerformUpdate.mockResolvedValue(PERFORM_OK);
    api.winPauseDownload.mockResolvedValue(true);
    api.winCancelDownload.mockResolvedValue(true);
    api.winDiscardDownload.mockResolvedValue(undefined);
    api.getOperationSnapshot.mockResolvedValue(null);
    api.getPausedOperationSnapshot.mockResolvedValue(null);
    api.historicalReleaseCatalog.mockImplementation((platform, architecture) =>
      Promise.resolve({
        repository: "Wangnov/codex-app-mirror",
        platform,
        architecture,
        releases: [],
      }),
    );
    api.historicalPickLocalPackage.mockResolvedValue(null);
  });

  const portable = { ...INSTALLED, source: "portable", path: "D:\\Tools\\便携版", packageFamilyName: null };

  it("requires a successful local lookup before offering an update from a plan", async () => {
    api.winStatus.mockRejectedValueOnce(new Error("timeout"))
      .mockResolvedValue({ ...STATUS_MANAGED, status: "external" });
    renderWinHome();
    const retry = await screen.findByRole("button", { name: "重新检查" });
    expect(screen.queryByRole("button", { name: /立即更新/ })).toBeNull();
    await userEvent.setup().click(retry);
    expect(await screen.findByRole("button", { name: /开始管理/ })).toBeEnabled();
  });

  it("offers settings recovery before enabling any new install", async () => {
    api.getSettingsStrict.mockRejectedValueOnce(new Error("unavailable"))
      .mockResolvedValue(settings({ checkOnStartup: false, windowsInstallMode: "portable" }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    const user = userEvent.setup();
    renderWinHome();
    await screen.findByText(/无法读取设置/);
    expect(screen.queryByRole("button", { name: /安装 Codex/ })).not.toBeInTheDocument();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "重试" }));
    expect(await screen.findByRole("button", { name: /安装 Codex/ })).toBeEnabled();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
  });

  it.each([false, true])("waits for a settings writer's final startup preference (pending launch %s)", async (pendingLaunch) => {
    if (pendingLaunch) {
      const id = "skydive:" + crypto.randomUUID();
      sessionStorage.setItem("cam.win.skydive-request", id);
      api.getOperationCompletion.mockResolvedValue({
        id, kind: "launch-skydive", phase: "finishing", state: "succeeded",
      });
    }
    api.getSettingsStrict.mockResolvedValueOnce(settings({ checkOnStartup: true }))
      .mockResolvedValue(settings({ checkOnStartup: false, periodicCheck: false }));
    api.getOperationSnapshot.mockResolvedValueOnce({
      ...ACTIVE_OPERATION, kind: "set-install-root", progress: null, cancellable: false,
    });
    renderWinHome();
    await waitFor(() => expect(api.getSettingsStrict).toHaveBeenCalledTimes(2), { timeout: 3000 });
    await screen.findByTitle(INSTALLED.path);
    if (pendingLaunch) expect(screen.getByText(/完成 Skydive 设置后/)).toBeInTheDocument();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
  });

  it.each([true, false])("keeps saved preferences over a late startup read (success %s)", async (ok) => {
    const pending = deferred<AppSettings>();
    api.getSettingsStrict.mockReturnValueOnce(pending.promise);
    renderWinHome();
    await waitFor(() => expect(api.getSettingsStrict).toHaveBeenCalled());
    act(() => {
      window.dispatchEvent(new CustomEvent(SETTINGS_CHANGED_EVENT, {
        detail: settings({ checkOnStartup: false, periodicCheck: false, windowsInstallMode: "portable" }),
      }));
    });
    expect(await screen.findByTitle(INSTALLED.path)).toBeInTheDocument();
    await act(async () => {
      if (ok) pending.resolve(settings({ checkOnStartup: true }));
      else pending.reject(new Error("IPC timeout"));
    });
    expect(screen.getByTitle(INSTALLED.path)).toBeInTheDocument();
    expect(screen.queryByText(/无法读取设置/)).toBeNull();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
  });

  it("restores active transfer controls before settings arrive", async () => {
    const pending = deferred<AppSettings>();
    api.getSettingsStrict.mockReturnValueOnce(pending.promise);
    api.getOperationSnapshot.mockResolvedValue(ACTIVE_OPERATION);
    renderWinHome();
    expect(await screen.findByRole("button", { name: "取消" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "暂停" })).toBeEnabled();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
    await act(async () => { pending.resolve(settings()); await pending.promise; });
    expect(screen.getByRole("button", { name: "取消" })).toBeEnabled();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
  });

  it("still reattaches an active download after a settings failure", async () => {
    api.getSettingsStrict.mockRejectedValueOnce(new Error("unavailable"));
    api.getOperationSnapshot.mockResolvedValueOnce(ACTIVE_OPERATION);
    renderWinHome();
    expect(await screen.findByRole("button", { name: "取消" })).toBeInTheDocument();
    expect(await screen.findByText(/无法读取设置/, {}, { timeout: 3000 })).toBeInTheDocument();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
  });

  it("refreshes only local state after an uninstall overlaps a pending launch result", async () => {
    const id = "skydive:" + crypto.randomUUID();
    sessionStorage.setItem("cam.win.skydive-request", id);
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.getOperationSnapshot.mockResolvedValueOnce({ ...ACTIVE_OPERATION, kind: "uninstall", progress: null });
    api.getOperationCompletion.mockResolvedValue({
      id, kind: "launch-skydive", phase: "finishing", state: "succeeded",
    });
    const fresh = deferred<WinInstallStatus>();
    api.winStatus.mockResolvedValueOnce({ installed: portable, status: "managed", portableSkydive: true })
      .mockReturnValueOnce(fresh.promise);
    renderWinHome();
    await waitFor(() => expect(api.winStatus).toHaveBeenCalledTimes(2), { timeout: 3000 });
    expect(screen.queryByRole("button", { name: "打开 Skydive" })).toBeNull();
    expect(screen.queryByRole("button", { name: "切换到 MSIX" })).toBeNull();
    await act(async () => { fresh.resolve({ installed: null, status: "none" }); await fresh.promise; });
    await screen.findByText(/完成 Skydive 设置后/);
    expect(screen.getByRole("button", { name: /安装 Codex/ })).toBeEnabled();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
  });

  it("keeps the pending launch when Home unmounts before the invoke settles", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    const launch = deferred<void>();
    api.winLaunchSkydive.mockReturnValueOnce(launch.promise);
    const user = userEvent.setup();
    const view = renderWinHome();
    await user.click(await screen.findByRole("button", { name: "打开 Skydive" }));
    const id = sessionStorage.getItem("cam.win.skydive-request")!;
    expect(id).toMatch(/^skydive:/);
    view.unmount();
    await act(async () => { launch.resolve(); await launch.promise; });
    expect(sessionStorage.getItem("cam.win.skydive-request")).toBe(id);
    api.getOperationCompletion.mockResolvedValue({
      id, kind: "launch-skydive", phase: "finishing", state: "succeeded",
    });
    renderWinHome();
    expect(await screen.findByText(/完成 Skydive 设置后/)).toBeInTheDocument();
    expect(sessionStorage.getItem("cam.win.skydive-request")).toBeNull();
    expect(api.winLaunchSkydive).toHaveBeenCalledTimes(1);
  });

  it.each([false, true])("restores a finished Skydive launch respecting checkOnStartup=%s", async (checkOnStartup) => {
    const id = "skydive:" + crypto.randomUUID();
    sessionStorage.setItem("cam.win.skydive-request", id);
    api.getSettings.mockResolvedValue(settings({ checkOnStartup, windowsInstallMode: "portable" }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    api.winPlanUpdate.mockResolvedValue(report({ installed: portable }));
    api.getOperationSnapshot.mockResolvedValue(null);
    api.getOperationCompletion.mockResolvedValue({
      id, kind: "launch-skydive", phase: "preparing", state: "failed-before-commit",
      errorCode: "skydive_signature",
    });
    renderWinHome();
    expect(await screen.findByText(/无法验证本机 Skydive 或 Codex CLI 的签名/)).toBeInTheDocument();
    expect(api.getOperationCompletion).toHaveBeenCalledWith(id);
    expect(sessionStorage.getItem("cam.win.skydive-request")).toBeNull();
    expect(api.winLaunchSkydive).not.toHaveBeenCalled();
    expect(api.winPlanUpdate).toHaveBeenCalledTimes(checkOnStartup ? 1 : 0);
  });

  it.each([
    ["succeeded", undefined, /完成 Skydive 设置后/],
    ["succeeded", "skydive_cleanup", /Skydive 已启动.*重新打开 Manager/],
    ["failed-before-commit", "skydive_signature", /无法验证本机 Skydive 或 Codex CLI 的签名/],
  ] as const)("recovers a Skydive launch after reload (%s, %s)", async (state, errorCode, message) => {
    const id = "skydive:" + crypto.randomUUID();
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: true, windowsInstallMode: "portable" }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    api.winPlanUpdate.mockResolvedValue(report({ installed: portable }));
    api.getOperationSnapshot.mockResolvedValue({
      ...ACTIVE_OPERATION, id, kind: "launch-skydive", phase: "preparing", cancellable: false, progress: null,
    });
    api.getOperationCompletion.mockResolvedValue({
      id, kind: "launch-skydive", phase: "preparing",
      state, errorCode,
    });
    renderWinHome();
    const button = await screen.findByRole("button", { name: "打开 Skydive" });
    await waitFor(() => expect(button).toBeDisabled());
    api.getOperationSnapshot.mockResolvedValue(null);
    expect(await screen.findByText(message, {}, { timeout: 3000 })).toBeInTheDocument();
    expect(api.getOperationCompletion).toHaveBeenCalledWith(id);
    expect(api.winLaunchSkydive).not.toHaveBeenCalled();
  });

  it.each(["inventory", "plan"])("releases the recovered launcher when its %s reply is lost", async (lost) => {
    const id = "skydive:" + crypto.randomUUID();
    const ready = { installed: portable, status: "managed" as const, portableSkydive: true };
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: true, periodicCheck: false }));
    api.winStatus.mockResolvedValue(ready);
    api.winPlanUpdate.mockResolvedValue(report({ installed: portable }));
    api.getOperationSnapshot.mockResolvedValue({
      ...ACTIVE_OPERATION, id, kind: "launch-skydive", progress: null, cancellable: false,
    });
    api.getOperationCompletion.mockResolvedValue({
      id, kind: "launch-skydive", phase: "finishing", state: "succeeded",
    });
    vi.useFakeTimers();
    try {
      renderWinHome();
      await act(async () => { await vi.advanceTimersByTimeAsync(1); });
      expect(screen.getByRole("button", { name: "打开 Skydive" })).toBeDisabled();
      if (lost === "inventory") api.winStatus.mockReturnValueOnce(deferred<WinInstallStatus>().promise);
      else api.winPlanUpdate.mockReturnValueOnce(deferred<WinUpdateReport>().promise);
      api.getOperationSnapshot.mockResolvedValue(null);
      await act(async () => { await vi.advanceTimersByTimeAsync(365_000); });
      expect(api.winPlanUpdate).toHaveBeenCalledTimes(1);
      expect(screen.getByRole("button", { name: "重新检查" })).toBeEnabled();
      expect(api.winLaunchSkydive).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(["launch-codex", "launch-skydive"] as const)(
    "restores both disabled launchers across a reload during %s",
    async (kind) => {
      api.getSettings.mockResolvedValue(settings({ checkOnStartup: true, windowsInstallMode: "portable" }));
      api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
      api.winPlanUpdate.mockResolvedValue(report({ installed: portable }));
      api.getOperationSnapshot.mockResolvedValue({
        ...ACTIVE_OPERATION, kind, phase: "preparing", cancellable: false, progress: null,
      });
      renderWinHome();
      const skydive = await screen.findByRole("button", { name: "打开 Skydive" });
      expect(skydive).toBeDisabled();
      expect(screen.getByRole("button", {
        name: kind === "launch-codex" ? "正在启动…" : "启动 Codex",
      })).toBeDisabled();
      expect(api.winPlanUpdate).not.toHaveBeenCalled();
      expect(api.winLaunch).not.toHaveBeenCalled();
      expect(api.winLaunchSkydive).not.toHaveBeenCalled();
      api.getOperationSnapshot.mockResolvedValue(null);
      await waitFor(() => expect(
        screen.getByRole("button", { name: "打开 Skydive" }),
      ).toBeEnabled(), { timeout: 3000 });
      expect(api.getPausedOperationSnapshot).toHaveBeenCalledOnce();
    },
  );

  it("retains a launch error while reconciling an earlier installation", async () => {
    const id = "skydive:" + crypto.randomUUID();
    sessionStorage.setItem("cam.win.skydive-request", id);
    sessionStorage.setItem("cam.win.provenance-recovery", JSON.stringify({ state: "unknown", token: "old-op" }));
    const completion = deferred<OperationCompletion | null>();
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.getOperationCompletion.mockImplementation((token) => token === id ? Promise.resolve({
      id, kind: "launch-skydive" as const, phase: "preparing" as const,
      state: "failed-before-commit" as const, errorCode: "skydive_signature",
    }) : completion.promise);
    renderWinHome();
    expect(await screen.findByText(/无法验证本机 Skydive 或 Codex CLI 的签名/)).toBeInTheDocument();
    await act(async () => { completion.resolve(null); await completion.promise; });
    await waitFor(() => expect(api.winPlanUpdate).toHaveBeenCalled());
    expect(screen.getByText(/无法验证本机 Skydive 或 Codex CLI 的签名/)).toBeInTheDocument();
  });

  it.each(["launch-skydive", "update"] as const)("allows manual retry after losing contact with %s", async (kind) => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.getOperationSnapshot.mockResolvedValueOnce({ ...ACTIVE_OPERATION, kind })
      .mockRejectedValue(new Error("connection lost"));
    const user = userEvent.setup();
    renderWinHome();
    const retry = await screen.findByRole("button", { name: "重试" }, { timeout: 4000 });
    expect(screen.getByRole("alert")).toHaveTextContent("无法确认是否有操作正在进行");
    api.getOperationSnapshot.mockResolvedValue(null);
    await user.click(retry);
    await waitFor(() => expect(screen.queryByText(/无法确认是否有操作正在进行/)).not.toBeInTheDocument());
    expect(api.winLaunchSkydive).not.toHaveBeenCalled();
  });

  it("unlocks an idle home if only the launch result is unavailable", async () => {
    const id = "skydive:" + crypto.randomUUID();
    sessionStorage.setItem("cam.win.skydive-request", id);
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    api.getOperationSnapshot.mockResolvedValueOnce({
      ...ACTIVE_OPERATION, id, kind: "launch-skydive", phase: "preparing", progress: null,
      interruptible: false, cancellable: false,
    });
    api.getOperationCompletion.mockRejectedValue(new Error("unavailable"));
    renderWinHome();
    expect(await screen.findByRole("button", { name: "打开 Skydive" })).toBeDisabled();
    expect(await screen.findByText(/无法确认 Skydive 是否启动/, {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "打开 Skydive" })).toBeEnabled();
    expect(sessionStorage.getItem("cam.win.skydive-request")).toBe(id);
    expect(api.winLaunchSkydive).not.toHaveBeenCalled();
  });

  it("shows a retry action and keeps launch and installation locked after repeated snapshot errors", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false, windowsInstallMode: "msix" }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    api.getOperationSnapshot.mockRejectedValue(new Error("IPC unavailable"));
    const user = userEvent.setup();
    renderWinHome();
    const retry = await screen.findByRole("button", { name: "重试" }, { timeout: 3500 });
    expect(screen.getByRole("alert")).toHaveTextContent("无法确认是否有操作正在进行");
    expect(screen.queryByRole("button", { name: "打开 Skydive" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "切换到 MSIX" })).not.toBeInTheDocument();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
    api.getOperationSnapshot.mockResolvedValue(null);
    await user.click(retry);
    expect(await screen.findByRole("button", { name: "打开 Skydive" })).toBeEnabled();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("ignores a late pre-uninstall status until a fresh local probe finishes", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    const old = deferred<WinInstallStatus>();
    const fresh = deferred<WinInstallStatus>();
    api.winStatus.mockReturnValueOnce(old.promise).mockReturnValueOnce(fresh.promise);
    api.getOperationSnapshot.mockResolvedValueOnce({
      ...ACTIVE_OPERATION, kind: "uninstall", progress: null,
    });
    renderWinHome();
    await waitFor(() => expect(api.winStatus).toHaveBeenCalledTimes(2), { timeout: 3000 });
    await act(async () => {
      old.resolve({ installed: portable, status: "managed", portableSkydive: true });
      await old.promise;
    });
    expect(screen.queryByRole("button", { name: "打开 Skydive" })).not.toBeInTheDocument();
    fresh.resolve({ installed: null, status: "none" });
    expect(await screen.findByRole("button", { name: /安装 Codex/ })).toBeEnabled();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
  });

  it("waits for the active operation before allowing changes to the installed version", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false, windowsInstallMode: "msix" }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    const snapshot = deferred<OperationSnapshot | null>();
    api.getOperationSnapshot.mockReturnValueOnce(snapshot.promise);
    renderWinHome();
    await waitFor(() => expect(api.getOperationSnapshot).toHaveBeenCalled());
    expect(screen.queryByRole("button", { name: "切换到 MSIX" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "选择安装版本…" })).not.toBeInTheDocument();
    snapshot.resolve(null);
    expect(await screen.findByRole("button", { name: "切换到 MSIX" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "选择安装版本…" })).toBeEnabled();
  });

  it("follows a slow Skydive launch to completion if its invoke never replies", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false, windowsInstallMode: "portable" }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    api.winLaunchSkydive.mockReturnValueOnce(deferred<void>().promise);
    renderWinHome();
    const button = await screen.findByRole("button", { name: "打开 Skydive" });
    vi.useFakeTimers();
    try {
      await act(async () => button.click());
      expect(button.querySelector(".spinicon")).toHaveClass("chev");
      const id = sessionStorage.getItem("cam.win.skydive-request")!;
      api.getOperationSnapshot.mockResolvedValueOnce({
        ...ACTIVE_OPERATION, id, kind: "launch-skydive", phase: "preparing", progress: null,
      });
      await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
      expect(button).toBeDisabled();
      api.getOperationCompletion.mockResolvedValueOnce({
        id, kind: "launch-skydive", phase: "finishing", state: "succeeded",
      });
      await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
      expect(screen.getByText(/完成 Skydive 设置后/)).toBeInTheDocument();
      expect(button).toBeEnabled();
      expect(sessionStorage.getItem("cam.win.skydive-request")).toBeNull();
      expect(api.winLaunchSkydive).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("launches only the displayed portable Skydive and excludes duplicate or concurrent launches", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false, windowsInstallMode: "portable" }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    const launch = deferred<void>();
    api.winLaunchSkydive.mockReturnValueOnce(launch.promise);
    const user = userEvent.setup();
    renderWinHome();
    const button = await screen.findByRole("button", { name: "打开 Skydive" });
    expect(api.winLaunchSkydive).not.toHaveBeenCalled();
    await user.dblClick(button);
    expect(api.winLaunchSkydive).toHaveBeenCalledExactlyOnceWith(portable.path, portable.version, expect.any(String));
    expect(sessionStorage.getItem("cam.win.skydive-request")).toMatch(/^skydive:/);
    expect(button).toHaveAttribute("aria-busy", "true");
    expect(button).toBeDisabled();
    expect(screen.getByRole("button", { name: "启动 Codex" })).toBeDisabled();
    expect(api.winLaunch).not.toHaveBeenCalled();
    await act(async () => launch.resolve());
    expect(await screen.findByText(/Ctrl\+Shift\+Space/)).toBeInTheDocument();
    expect(button).toBeEnabled();
    await user.click(screen.getByRole("button", { name: "启动 Codex" }));
    expect(api.winLaunch).toHaveBeenCalledTimes(1);
    expect(api.winLaunchSkydive).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["MSIX", { installed: INSTALLED, status: "managed", portableSkydive: true }],
    ["external", { installed: portable, status: "external", portableSkydive: true }],
    ["missing helpers", { installed: portable, status: "managed", portableSkydive: false }],
  ] as const)("hides standalone Skydive for %s", async (_, state) => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue(state);
    renderWinHome();
    expect(await screen.findByTitle(state.installed.path)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "打开 Skydive" })).not.toBeInTheDocument();
  });

  it("keeps standalone Skydive independent of the selected future format and localizes a conflict", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false, windowsInstallMode: "msix" }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    api.winLaunchSkydive.mockRejectedValueOnce({ code: "skydive_environment", message: "conflict" });
    const user = userEvent.setup();
    renderWinHome();
    const button = await screen.findByRole("button", { name: "打开 Skydive" });
    expect(screen.getByRole("button", { name: "切换到 MSIX" })).toBeInTheDocument();
    await user.click(button);
    expect(await screen.findByText(/CODEX_HOME 和 CODEX_CLI_PATH/)).toBeInTheDocument();
    expect(button).toBeEnabled();
    expect(api.winInstallHistoricalRelease).not.toHaveBeenCalled();
  });

  it.each([
    ["skydive_session", /SKYDIVE_SETTINGS_SOCKET/],
    ["skydive_environment_access", /Windows 用户环境/],
    ["skydive_cleanup", /Skydive 已启动.*重新打开 Manager/],
  ])("offers specific remediation for %s without showing proxy values", async (code, copy) => {
    api.getSettings.mockResolvedValue(settings({
      checkOnStartup: false, codexLaunchEnvironment: "HTTPS_PROXY=http://example.invalid:8080",
    }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    api.winLaunchSkydive.mockRejectedValueOnce({ code, message: "failure" });
    const user = userEvent.setup();
    renderWinHome();
    const button = await screen.findByRole("button", { name: "打开 Skydive" });
    expect(button).toHaveAccessibleDescription(/代理和证书/);
    expect(screen.queryByText(/example\.invalid/)).not.toBeInTheDocument();
    await user.click(button);
    expect(await screen.findByText(copy)).toBeInTheDocument();
  });

  it("distinguishes installed helper signature failures from update downloads", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: true });
    api.winLaunchSkydive.mockRejectedValueOnce({ code: "skydive_signature", message: "failure" });
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: "打开 Skydive" }));
    expect(await screen.findByText(/无法验证本机 Skydive 或 Codex CLI 的签名/)).toBeInTheDocument();
    expect(screen.queryByText(/更新包签名/)).not.toBeInTheDocument();
  });

  it("rechecks a stale Skydive target without launching the replacement", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValueOnce({ installed: portable, status: "managed", portableSkydive: true });
    api.winLaunchSkydive.mockRejectedValueOnce({ code: "stale_expectation" });
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: "打开 Skydive" }));
    expect(await screen.findByTitle(INSTALLED.path)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "打开 Skydive" })).not.toBeInTheDocument();
    expect(api.winLaunchSkydive).toHaveBeenCalledTimes(1);
  });

  it("discards a slow focus probe after a stale Skydive launch rechecks the installation", async () => {
    let onFocus: (() => void) | undefined;
    vi.mocked(listen).mockImplementation((event: string, cb: unknown) => {
      if (event === "tauri://focus") onFocus = cb as () => void;
      return Promise.resolve(() => {});
    });
    const old: WinInstallStatus = { installed: portable, status: "managed", portableSkydive: true };
    const probe = deferred<WinInstallStatus>();
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValueOnce(old).mockReturnValueOnce(probe.promise);
    api.winLaunchSkydive.mockRejectedValueOnce({ code: "stale_expectation" });
    const user = userEvent.setup();
    renderWinHome();
    const launch = await screen.findByRole("button", { name: "打开 Skydive" });
    act(() => onFocus!());
    expect(api.winStatus).toHaveBeenCalledTimes(2);
    await user.click(launch);
    expect(await screen.findByTitle(INSTALLED.path)).toBeInTheDocument();
    await act(async () => { probe.resolve(old); await probe.promise; });
    expect(screen.getByTitle(INSTALLED.path)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "打开 Skydive" })).not.toBeInTheDocument();
  });

  it("applies the replacement status even when a periodic plan starts during detection", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      const fresh = deferred<WinInstallStatus>();
      api.getSettings.mockResolvedValue(settings({
        checkOnStartup: false, periodicCheck: true, periodicCheckIntervalSeconds: 60,
      }));
      api.winStatus.mockResolvedValueOnce({ installed: portable, status: "managed", portableSkydive: true })
        .mockReturnValueOnce(fresh.promise);
      api.winLaunchSkydive.mockRejectedValueOnce({ code: "stale_expectation" });
      renderWinHome();
      const launch = await screen.findByRole("button", { name: "打开 Skydive" });
      await act(async () => launch.click());
      expect(api.winStatus).toHaveBeenCalledTimes(2);
      await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
      expect(api.winPlanUpdate).toHaveBeenCalledTimes(1);
      await act(async () => { fresh.resolve(STATUS_MANAGED); await fresh.promise; });
      expect(screen.getByTitle(INSTALLED.path)).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it("hides a stale Skydive target on reattach until detection finishes", async () => {
    const id = "skydive:" + crypto.randomUUID();
    sessionStorage.setItem("cam.win.skydive-request", id);
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false, windowsInstallMode: "portable" }));
    const ready = { installed: portable, status: "managed" as const, portableSkydive: true };
    const status = deferred<typeof ready>();
    api.winStatus.mockResolvedValueOnce(ready).mockReturnValueOnce(status.promise);
    api.getOperationCompletion.mockResolvedValue({
      id, kind: "launch-skydive", phase: "preparing", state: "failed-before-commit",
      errorCode: "stale_expectation",
    });
    renderWinHome();
    await waitFor(() => expect(api.winStatus).toHaveBeenCalledTimes(2));
    expect(screen.queryByRole("button", { name: "打开 Skydive" })).toBeNull();
    await act(async () => { status.resolve(ready); await status.promise; });
    expect(await screen.findByRole("button", { name: "打开 Skydive" })).toBeEnabled();
    expect(api.winLaunchSkydive).not.toHaveBeenCalled();
  });

  it("redetects Skydive on a manual check after a stale target", async () => {
    const user = userEvent.setup();
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false, windowsInstallMode: "portable" }));
    const ready = { installed: portable, status: "managed" as const, portableSkydive: true };
    api.winStatus.mockResolvedValueOnce(ready).mockRejectedValueOnce(new Error("busy")).mockResolvedValue(ready);
    api.winPlanUpdate.mockResolvedValue(report({ installed: portable }));
    api.winLaunchSkydive.mockRejectedValueOnce({ code: "stale_expectation" });
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: "打开 Skydive" }));
    expect(screen.queryByRole("button", { name: "打开 Skydive" })).toBeNull();
    await user.click(await screen.findByRole("button", { name: "重新检查" }));
    expect(await screen.findByRole("button", { name: "打开 Skydive" })).toBeEnabled();
    expect(api.winLaunchSkydive).toHaveBeenCalledTimes(1);
  });

  it("offers install when nothing is detected", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    renderWinHome();
    expect(
      await screen.findByRole("button", { name: /安装 Codex/ }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: /选择安装版本/ }),
    ).toBeInTheDocument();
  });

  it("waits for a slow local AppX probe even when the portable plan is ready", async () => {
    const inventory = deferred<WinInstallStatus>();
    api.winStatus.mockReturnValueOnce(inventory.promise);
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    vi.useFakeTimers();
    try {
      renderWinHome();
      await act(async () => { await vi.advanceTimersByTimeAsync(44_000); });
      expect(api.winPlanUpdate).toHaveBeenCalledTimes(1);
      expect(screen.queryByText("检查失败")).toBeNull();
      expect(screen.queryByRole("button", { name: /安装 Codex/ })).toBeNull();
      await act(async () => inventory.resolve({ installed: null, status: "none" }));
      expect(screen.getByRole("button", { name: /安装 Codex/ })).toBeEnabled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("offers a retry when the initial inventory reply is lost", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockReturnValueOnce(deferred<WinInstallStatus>().promise);
    vi.useFakeTimers();
    try {
      renderWinHome();
      await act(async () => { await vi.advanceTimersByTimeAsync(120_001); });
      expect(screen.getByRole("button", { name: "重新检查" })).toBeEnabled();
      expect(screen.queryByRole("button", { name: "打开 Skydive" })).not.toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it("unlocks manual checks when the helper inventory reply is lost", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    renderWinHome();
    const recheck = await screen.findByRole("button", { name: "重新检查" });
    api.winStatus.mockReturnValueOnce(deferred<WinInstallStatus>().promise);
    vi.useFakeTimers();
    try {
      await act(async () => recheck.click());
      await act(async () => { await vi.advanceTimersByTimeAsync(120_001); });
      expect(screen.getByRole("button", { name: "重新检查" })).toBeEnabled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("manually checks Codex and Manager with automatic checks disabled", async () => {
    const user = userEvent.setup();
    const manualOnly = settings({ checkOnStartup: false, periodicCheck: false });
    api.getSettings.mockResolvedValue(manualOnly);
    api.getSettingsStrict.mockResolvedValue(manualOnly);
    api.checkManagerUpdate.mockResolvedValue({
      kind: "available", version: "0.5.5", currentVersion: "0.5.4",
      installAndRelaunch: vi.fn(), discard: vi.fn(),
    });
    renderWinHome(true);
    const recheck = await screen.findByRole("button", { name: "重新检查" });
    expect(api.winPlanUpdate).not.toHaveBeenCalled();
    expect(api.checkManagerUpdate).not.toHaveBeenCalled();
    await user.click(recheck);
    expect(await screen.findByText("发现管理器新版本 0.5.5")).toBeInTheDocument();
    expect(await screen.findByText("有新版本", { selector: ".headline" })).toBeInTheDocument();
    expect(api.winPlanUpdate).toHaveBeenCalledTimes(1);
    expect(api.checkManagerUpdate).toHaveBeenCalledTimes(1);
  });

  it("finds a Manager update even when the parallel Codex check fails", async () => {
    const user = userEvent.setup();
    renderWinHome(true);
    await screen.findByRole("button", { name: "重新检查" });
    api.winPlanUpdate.mockRejectedValue(new Error("Codex feed offline"));
    api.checkManagerUpdate.mockResolvedValue({
      kind: "available", version: "0.5.5", currentVersion: "0.5.4",
      installAndRelaunch: vi.fn(), discard: vi.fn(),
    });
    await user.click(screen.getByRole("button", { name: "重新检查" }));
    expect(await screen.findByText("发现管理器新版本 0.5.5")).toBeInTheDocument();
    expect(api.checkManagerUpdate).toHaveBeenCalledTimes(2);
    expect(api.winPlanUpdate).toHaveBeenCalledTimes(2);
  });

  it("does not let a failed Manager check hide a successful Codex check", async () => {
    const user = userEvent.setup();
    renderWinHome(true);
    await screen.findByRole("button", { name: "重新检查" });
    api.checkManagerUpdate.mockResolvedValue({ kind: "unavailable" });
    await user.click(screen.getByRole("button", { name: "重新检查" }));
    expect(await screen.findByText("有新版本", { selector: ".headline" })).toBeInTheDocument();
    expect(api.checkManagerUpdate).toHaveBeenCalledTimes(2);
    expect(api.winPlanUpdate).toHaveBeenCalledTimes(2);
  });

  it("signs the perform expectation from the SAME report snapshot it shows", async () => {
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));
    await user.click(await screen.findByRole("button", { name: "更新" }));
    await waitFor(() =>
      expect(api.winPerformUpdate).toHaveBeenCalledWith(
        true,
        {
          currentPath: INSTALLED.path,
          currentSource: INSTALLED.source,
          currentVersion: "1.0.0",
          latestVersion: "2.0.0",
          packageMoniker: "Codex_2.0.0_x64",
          route: "msix-sideload",
        },
        undefined,
        "win-op-1",
        "perform",
      ),
    );
  });

  it("shows a recovered Skydive result on the retained pause screen", async () => {
    const id = "skydive:" + crypto.randomUUID();
    sessionStorage.setItem("cam.win.skydive-request", id);
    api.getPausedOperationSnapshot.mockResolvedValue({ ...ACTIVE_OPERATION, paused: true });
    api.getOperationCompletion.mockResolvedValue({
      id, kind: "launch-skydive", phase: "finishing", state: "succeeded",
    });
    renderWinHome();
    expect(await screen.findByText("下载已暂停")).toBeInTheDocument();
    expect(screen.getByText(/完成 Skydive 设置后/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "继续" })).toBeEnabled();
    expect(api.winLaunchSkydive).not.toHaveBeenCalled();
  });

  it("does not run periodic checks while a paused transfer is waiting for the user", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      api.getSettings.mockResolvedValue(settings({
        checkOnStartup: false, periodicCheck: true, periodicCheckIntervalSeconds: 60,
      }));
      api.getPausedOperationSnapshot.mockResolvedValue({ ...ACTIVE_OPERATION, paused: true });
      sessionStorage.setItem("cam.win.provenance-recovery", JSON.stringify({
        state: "unknown", token: ACTIVE_OPERATION.id,
      }));
      await act(async () => { renderWinHome(); });
      expect(screen.getByText("下载已暂停")).toBeInTheDocument();
      await act(async () => { await vi.advanceTimersByTimeAsync(120_000); });
      expect(api.winPlanUpdate).not.toHaveBeenCalled();
      expect(screen.getByRole("button", { name: "继续" })).toBeEnabled();
    } finally {
      vi.useRealTimers();
    }
  });

  it.each([false, true])("resumes the confirmed root without a competing startup check (after launch %s)", async (afterLaunch) => {
    if (afterLaunch) {
      api.getSettings.mockResolvedValue(settings({ checkOnStartup: true }));
      api.getOperationSnapshot.mockResolvedValueOnce({
        ...ACTIVE_OPERATION, kind: "launch-skydive", phase: "preparing", cancellable: false, progress: null,
      });
    }
    api.getPausedOperationSnapshot.mockResolvedValue({
      id: "ordinary-win-pause",
      kind: "update",
      phase: "downloading",
      progress: {
        downloaded: 1024,
        total: 2048,
        source: "github.com",
      },
      paused: true,
      cancellable: true,
      interruptible: true,
      resume: {
        kind: "install",
        installRoot: "D:\\Selected\\Codex",
        expectation: {
          platform: "windows",
          currentPath: null,
          currentSource: null,
          currentVersion: null,
          targetVersion: "1.5.0",
          packageMoniker: "Codex_1.5.0_x64",
          route: "portable-fallback",
        },
      },
    });
    api.armDestructive.mockResolvedValueOnce("resumed-ordinary-win");

    const user = userEvent.setup();
    renderWinHome();
    expect(await screen.findByText("下载已暂停", {}, { timeout: 3000 })).toBeInTheDocument();
    expect(api.winPlanUpdate).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "继续" }));
    await waitFor(() =>
      expect(api.winPerformUpdate).toHaveBeenCalledWith(
        true,
        {
          currentPath: null,
          currentSource: null,
          currentVersion: null,
          latestVersion: "1.5.0",
          packageMoniker: "Codex_1.5.0_x64",
          route: "portable-fallback",
        },
        "D:\\Selected\\Codex",
        "resumed-ordinary-win",
        "install",
      ),
    );
  });

  it.each(["portable", "msix"] as const)("requires confirmation before reinstalling %s as the same MSIX version", async (source) => {
    const portable = {
      ...INSTALLED,
      source: "portable" as const,
      path: "D:\\Portable\\Codex",
      packageFamilyName: null,
    };
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false, windowsInstallMode: "msix" }));
    const current = source === "portable" ? portable : INSTALLED;
    api.winStatus.mockResolvedValue({ installed: current, status: "managed" });
    api.historicalReleaseCatalog.mockResolvedValue({
      repository: "Wangnov/codex-app-mirror",
      platform: "windows",
      architecture: "x64",
      releases: [{
        tag: "codex-app-1.0.0",
        version: "1.0.0",
        publishedAt: "2026-01-01T00:00:00Z",
        assets: [{
          name: "OpenAI.Codex_1.0.0.0_x64__2p2nqsd0c76g0.Msix",
          size: 2048,
          architecture: "x64",
          format: "msix",
          packageVersion: "1.0.0.0",
        }],
      }],
    });
    api.winInstallHistoricalRelease.mockResolvedValue(PERFORM_OK);
    const user = userEvent.setup();
    renderWinHome();
    if (source === "portable") {
      await user.click(await screen.findByRole("button", { name: "切换到 MSIX" }));
      await user.click(await screen.findByRole("button", { name: /1\.0\.0.*切换到 MSIX/ }));
      expect(screen.getByText(/通过启动检查后才会移除旧程序/)).toBeInTheDocument();
    } else {
      await user.click(await screen.findByRole("button", { name: /选择安装版本/ }));
      await user.click(await screen.findByRole("button", { name: /1\.0\.0.*可重新安装修复/ }));
      expect(screen.getByText(/重新安装当前版本并检查/)).toBeInTheDocument();
    }
    const keep = screen.getByRole("switch", { name: /保留 MSIX 安装包/ });
    expect(keep).not.toBeChecked();
    await user.click(keep);
    expect(api.winInstallHistoricalRelease).not.toHaveBeenCalled();
    await user.click(within(screen.getByRole("dialog")).getByRole("button", {
      name: source === "portable" ? "切换到 MSIX" : "重新下载并修复",
    }));
    await waitFor(() =>
      expect(api.winInstallHistoricalRelease).toHaveBeenCalledWith(
        expect.objectContaining({ version: current.version }),
        false,
        {
          currentPath: current.path,
          currentVersion: current.version,
          currentSource: current.source,
          targetMode: "msix",
          keepInstaller: true,
        },
        "win-op-1",
        undefined,
      ),
    );
    expect(api.winPerformUpdate).not.toHaveBeenCalled();
  });

  it("confirms a change to Portable for a local MSIX without offering to save it again", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false, windowsInstallMode: "portable" }));
    const fileName = "OpenAI.Codex_1.0.0.0_x64__2p2nqsd0c76g0.Msix";
    const path = "D:\\Downloads\\" + fileName;
    api.historicalPickLocalPackage.mockResolvedValue({
      path, fileName, assetName: fileName, size: 2048,
      releaseTag: "local-signed-1.0.0", version: "1.0.0",
      architecture: "x64", format: "msix", packageVersion: "1.0.0.0",
    });
    api.winInstallHistoricalRelease.mockResolvedValue(PERFORM_OK);
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /选择安装版本/ }));
    await user.click(screen.getByRole("button", { name: /从本地安装包安装/ }));
    expect(await screen.findByText(/通过启动检查后会移除 MSIX/)).toBeInTheDocument();
    expect(screen.queryByRole("switch", { name: /保留 MSIX 安装包/ })).not.toBeInTheDocument();
    expect(api.winInstallHistoricalRelease).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "改用免安装版" }));
    expect(await screen.findByText("选择安装位置")).toBeInTheDocument();
    expect(api.winInstallHistoricalRelease).not.toHaveBeenCalled();
    api.winPickInstallDir.mockResolvedValueOnce("D:\\Selected\\Codex");
    await user.click(screen.getByRole("button", { name: /浏览/ }));
    await waitFor(() =>
      expect(api.winInstallHistoricalRelease).toHaveBeenCalledWith(
        expect.objectContaining({ localPath: path }),
        false,
        expect.objectContaining({ currentSource: "msix", targetMode: "portable" }),
        "win-op-1",
        "D:\\Selected\\Codex",
      ),
    );
  });

  it("offers an explicit portable alternative after a fresh MSIX administrator denial", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.getOperationCompletion.mockResolvedValue({
      id: "win-op-1", kind: "update", phase: "committing", state: "msix-admin-denied",
    });
    api.winPerformUpdate.mockRejectedValue({
      code: "msix_admin_required", message: "0x80073D28",
    });
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));
    expect(await screen.findByText(/以管理员身份运行/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "改用免安装版" })).toBeEnabled();
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toBeNull();
    expect(api.winPerformUpdate).toHaveBeenCalledTimes(1);

    const persisted = settings({ checkOnStartup: false, periodicCheck: !DEFAULT_SETTINGS.periodicCheck });
    api.getSettingsStrict.mockResolvedValueOnce(persisted);
    api.setSettings.mockImplementationOnce(async (next: AppSettings) => next);
    api.winPlanUpdate.mockResolvedValue(report({
      installed: null, plan: { ...PLAN_UPDATE, currentVersion: null, route: "portable-fallback" },
    }));
    api.winPerformUpdate.mockResolvedValue(PERFORM_OK);
    await user.click(screen.getByRole("button", { name: "改用免安装版" }));
    expect(api.setSettings).toHaveBeenCalledWith({ ...persisted, windowsInstallMode: "portable" });
    expect(await screen.findByRole("dialog")).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));
    await user.click(await screen.findByRole("button", { name: /安装到默认位置/ }));
    await waitFor(() => expect(api.winPerformUpdate).toHaveBeenLastCalledWith(
      true, expect.objectContaining({ route: "portable-fallback" }),
      DEFAULT_SETTINGS.installRoot, "win-op-1", "install",
    ));
  });

  it.each([true, false])("recovers an administrator denial after reload with an empty probe, online=%s", async (online) => {
    sessionStorage.setItem("cam.win.provenance-recovery", JSON.stringify({ state: "unknown", token: "denied" }));
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    if (online) api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    else api.winPlanUpdate.mockRejectedValue(new Error("offline"));
    api.getOperationCompletion.mockResolvedValue({
      id: "denied", kind: "update", phase: "committing", state: "msix-admin-denied",
    });
    renderWinHome();
    expect(await screen.findByRole("button", { name: "改用免安装版" })).toBeEnabled();
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toBeNull();
    if (!online) {
      api.setSettings.mockImplementationOnce(async (next: AppSettings) => next);
      api.historicalReleaseCatalog.mockRejectedValueOnce(new Error("offline"));
      const user = userEvent.setup();
      await user.click(screen.getByRole("button", { name: "改用免安装版" }));
      // With neither host metadata nor an online plan, choose the CPU first.
      await user.click(await screen.findByRole("button", { name: "x64" }));
      await user.click(screen.getByRole("button", { name: /从本地安装包安装/ }));
      expect(api.historicalPickLocalPackage).toHaveBeenCalledWith("windows", "x64");
      expect(api.winInstallHistoricalRelease).not.toHaveBeenCalled();
    }
  });

  it("keeps the retry guard if an administrator denial could not rule out MSIX registration", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.getOperationCompletion.mockResolvedValue({
      id: "win-op-1", kind: "update", phase: "committing", state: "outcome-unknown",
    });
    api.winPerformUpdate.mockRejectedValue({
      code: "msix_admin_required", message: "0x80073D28",
    });
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));
    expect(await screen.findByText(/以管理员身份运行/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "改用免安装版" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /安装 Codex/ })).not.toBeInTheDocument();
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toContain("win-op-1");
  });

  it("routes a selected GitHub MSIX through the tracked downgrade installer", async () => {
    api.historicalReleaseCatalog.mockResolvedValue({
      repository: "Wangnov/codex-app-mirror",
      platform: "windows",
      architecture: "x64",
      releases: [
        {
          tag: "codex-app-0.9.0",
          version: "0.9.0",
          publishedAt: "2026-01-01T00:00:00Z",
          assets: [
            {
              name: "OpenAI.Codex_0.9.0.0_x64__2p2nqsd0c76g0.Msix",
              size: 2048,
              architecture: "x64",
              format: "msix",
              packageVersion: "0.9.0.0",
            },
          ],
        },
      ],
    });
    api.winInstallHistoricalRelease.mockResolvedValue({
      ...PERFORM_OK,
      installed: { ...INSTALLED, version: "0.9.0" },
      stage: {
        ...PERFORM_OK.stage,
        latestVersion: "0.9.0",
        packageMoniker: "OpenAI.Codex_0.9.0.0_x64__2p2nqsd0c76g0",
      },
    });
    const user = userEvent.setup();
    renderWinHome();

    await user.click(
      await screen.findByRole("button", { name: /选择安装版本/ }),
    );
    await user.click(await screen.findByRole("button", { name: /0\.9\.0/ }));
    await user.click(screen.getByRole("button", { name: /下载并安装/ }));

    await waitFor(() =>
      expect(api.winInstallHistoricalRelease).toHaveBeenCalledWith(
        expect.objectContaining({
          releaseTag: "codex-app-0.9.0",
          assetName: "OpenAI.Codex_0.9.0.0_x64__2p2nqsd0c76g0.Msix",
          format: "msix",
          packageVersion: "0.9.0.0",
        }),
        true,
        {
          currentPath: INSTALLED.path,
          currentVersion: INSTALLED.version,
          currentSource: INSTALLED.source,
          targetMode: "msix",
        },
        "win-op-1",
        undefined,
      ),
    );
    expect(api.armDestructive).toHaveBeenCalledWith("update");
  });

  it("collects a fallback destination and uses an install token for a fresh historical MSIX", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.historicalReleaseCatalog.mockResolvedValue({
      repository: "Wangnov/codex-app-mirror",
      platform: "windows",
      architecture: "x64",
      releases: [
        {
          tag: "codex-app-0.9.0",
          version: "0.9.0",
          publishedAt: "2026-01-01T00:00:00Z",
          assets: [
            {
              name: "OpenAI.Codex_0.9.0.0_x64__2p2nqsd0c76g0.Msix",
              size: 2048,
              architecture: "x64",
              format: "msix",
              packageVersion: "0.9.0.0",
            },
          ],
        },
      ],
    });
    api.winInstallHistoricalRelease.mockResolvedValue({
      ...PERFORM_OK,
      installed: { ...INSTALLED, version: "0.9.0" },
    });
    const user = userEvent.setup();
    renderWinHome();

    await user.click(
      await screen.findByRole("button", { name: /选择安装版本/ }),
    );
    await user.click(screen.getByRole("button", { name: "x64" }));
    await user.click(await screen.findByRole("button", { name: /0\.9\.0/ }));
    await user.click(screen.getByRole("button", { name: /下载并安装/ }));

    expect(await screen.findByText("选择安装位置")).toBeInTheDocument();
    expect(api.winInstallHistoricalRelease).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: /安装到默认位置/ }));

    await waitFor(() =>
      expect(api.beginTrackedOperation).toHaveBeenCalledWith("install"),
    );
    expect(api.armDestructive).not.toHaveBeenCalledWith("install");
    expect(api.winInstallHistoricalRelease).toHaveBeenCalledWith(
      expect.objectContaining({ releaseTag: "codex-app-0.9.0" }),
      true,
      { currentPath: null, currentVersion: null, currentSource: null, targetMode: "msix" },
      "win-install-op-1",
      DEFAULT_SETTINGS.installRoot,
    );
  });

  it("keeps a paused historical install and its original expectation when lease acquisition fails", async () => {
    const confirmedExpectation = {
      platform: "windows" as const,
      currentPath: "D:\\Confirmed\\Codex",
      currentVersion: "0.8.0",
      currentSource: "portable",
      targetMode: "msix" as const,
      keepInstaller: true,
    };
    const selection = {
      releaseTag: "codex-app-0.9.0",
      version: "0.9.0",
      assetName: "OpenAI.Codex_0.9.0.0_x64__2p2nqsd0c76g0.Msix",
      architecture: "x64" as const,
      format: "msix" as const,
      packageVersion: "0.9.0.0",
      localPath: null,
      localFileName: null,
    };
    api.getPausedOperationSnapshot.mockResolvedValue({
      id: "historical-win-pause",
      kind: "update",
      phase: "downloading",
      progress: {
        downloaded: 1024,
        total: 2048,
        source: "github.com",
        operationId: "historical-win-pause",
      },
      paused: true,
      cancellable: true,
      interruptible: true,
      historical: {
        selection,
        blockUpdates: true,
        expectation: confirmedExpectation,
        installRoot: "D:\\Fallback\\Codex",
      },
    });
    api.winStatus.mockResolvedValue(STATUS_MANAGED);
    let rejectLease: ((cause: unknown) => void) | undefined;
    api.armDestructive
      .mockImplementationOnce(
        () =>
          new Promise((_resolve, reject) => {
            rejectLease = reject;
          }),
      )
      .mockResolvedValueOnce("resumed-historical-win");
    api.winInstallHistoricalRelease.mockResolvedValue({
      ...PERFORM_OK,
      installed: { ...INSTALLED, version: "0.9.0" },
    });

    const user = userEvent.setup();
    renderWinHome();
    expect(await screen.findByText("下载已暂停")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "继续" }));
    await waitFor(() => expect(rejectLease).toBeDefined());
    expect(
      screen.queryByRole("button", { name: "继续" }),
    ).not.toBeInTheDocument();
    expect(api.winDiscardDownload).not.toHaveBeenCalled();
    await act(async () => {
      rejectLease?.(new Error("another operation owns the lease"));
      await Promise.resolve();
    });
    expect(await screen.findByRole("alert")).toHaveTextContent("操作未完成");
    expect(screen.getByText("下载已暂停")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "继续" })).toBeEnabled();

    api.winInstallHistoricalRelease.mockRejectedValueOnce({ code: "cancelled", message: "download cancelled" });
    await user.click(screen.getByRole("button", { name: "继续" }));
    expect(await screen.findByText("下载已暂停")).toBeInTheDocument();
    expect(api.winDiscardDownload).not.toHaveBeenCalled();
    api.armDestructive.mockResolvedValueOnce("resumed-after-folder-cancel");
    await user.click(screen.getByRole("button", { name: "继续" }));
    await waitFor(() =>
      expect(api.winInstallHistoricalRelease).toHaveBeenCalledWith(
        selection,
        true,
        {
          currentPath: confirmedExpectation.currentPath,
          currentVersion: confirmedExpectation.currentVersion,
          currentSource: confirmedExpectation.currentSource,
          targetMode: "msix",
          keepInstaller: true,
        },
        "resumed-after-folder-cancel",
        "D:\\Fallback\\Codex",
      ),
    );
  });

  it("asks for a destination before a fresh portable historical install", async () => {
    api.getSettings.mockResolvedValue(
      settings({ checkOnStartup: false, windowsInstallMode: "portable" }),
    );
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.historicalReleaseCatalog.mockResolvedValue({
      repository: "Wangnov/codex-app-mirror",
      platform: "windows",
      architecture: "x64",
      releases: [
        {
          tag: "codex-app-0.9.0",
          version: "0.9.0",
          publishedAt: "2026-01-01T00:00:00Z",
          assets: [
            {
              name: "OpenAI.Codex_0.9.0.0_x64__2p2nqsd0c76g0.Msix",
              size: 2048,
              architecture: "x64",
              format: "msix",
              packageVersion: "0.9.0.0",
            },
          ],
        },
      ],
    });
    api.winInstallHistoricalRelease.mockResolvedValue({
      ...PERFORM_OK,
      installed: { ...INSTALLED, version: "0.9.0" },
    });
    const user = userEvent.setup();
    renderWinHome();

    await user.click(
      await screen.findByRole("button", { name: /选择安装版本/ }),
    );
    await user.click(screen.getByRole("button", { name: "x64" }));
    await user.click(await screen.findByRole("button", { name: /0\.9\.0/ }));
    await user.click(screen.getByRole("button", { name: /下载并安装/ }));

    expect(await screen.findByText("选择安装位置")).toBeInTheDocument();
    expect(api.winInstallHistoricalRelease).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: /安装到默认位置/ }));
    await waitFor(() =>
      expect(api.winInstallHistoricalRelease).toHaveBeenCalledWith(
        expect.objectContaining({ releaseTag: "codex-app-0.9.0" }),
        true,
        { currentPath: null, currentVersion: null, currentSource: null, targetMode: "portable" },
        "win-install-op-1",
        DEFAULT_SETTINGS.installRoot,
      ),
    );
  });

  it("installs a local MSIX without consulting the failed online plan again", async () => {
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockRejectedValue(new Error("manifest unreachable"));
    api.historicalReleaseCatalog.mockRejectedValue(
      new Error("github unreachable"),
    );
    const assetName = "OpenAI.Codex_26.727.6591.0_x64__2p2nqsd0c76g0.Msix";
    api.historicalPickLocalPackage.mockResolvedValue({
      path: `C:\\Downloads\\${assetName}`,
      fileName: assetName,
      size: 755_000_000,
      releaseTag: "local-signed-26.727.51351",
      version: "26.727.51351",
      assetName,
      architecture: "x64",
      format: "msix",
      packageVersion: "26.727.6591.0",
    });
    api.winInstallHistoricalRelease.mockResolvedValue({
      ...PERFORM_OK,
      installed: { ...INSTALLED, version: "26.727.51351" },
    });
    const user = userEvent.setup();
    renderWinHome();

    expect(await screen.findByText("检查失败")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /选择安装版本/ }));
    await user.click(screen.getByRole("button", { name: "x64" }));
    expect(
      await screen.findByRole("button", { name: /从本地安装包安装/ }),
    ).toBeEnabled();
    expect(api.winPlanUpdate).toHaveBeenCalledTimes(1);

    await user.click(screen.getByRole("button", { name: /从本地安装包安装/ }));
    await user.click(await screen.findByRole("button", { name: /验证并安装/ }));

    expect(await screen.findByText("选择安装位置")).toBeInTheDocument();
    expect(api.winPlanUpdate).toHaveBeenCalledTimes(1);
    expect(api.winInstallHistoricalRelease).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: /安装到默认位置/ }));
    await waitFor(() =>
      expect(api.winInstallHistoricalRelease).toHaveBeenCalledWith(
        expect.objectContaining({
          releaseTag: "local-signed-26.727.51351",
          localPath: `C:\\Downloads\\${assetName}`,
        }),
        true,
        { currentPath: null, currentVersion: null, currentSource: null, targetMode: "msix" },
        "win-install-op-1",
        DEFAULT_SETTINGS.installRoot,
      ),
    );
  });

  it("settles on up-to-date", async () => {
    api.winPlanUpdate.mockResolvedValue(
      report({
        plan: { ...PLAN_UPDATE, upToDate: true, latestVersion: "1.0.0" },
      }),
    );
    renderWinHome();
    expect(
      await screen.findByText("已是最新", { selector: ".headline" }),
    ).toBeInTheDocument();
  });

  it("gates an external install behind adopt", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({
      installed: INSTALLED,
      status: "external",
    });
    api.winAdopt.mockResolvedValue(STATUS_MANAGED);
    const user = userEvent.setup();
    renderWinHome();
    const adopt = await screen.findByRole("button", { name: /开始管理/ });
    expect(
      screen.queryByRole("button", { name: /选择安装版本/ }),
    ).not.toBeInTheDocument();
    await user.click(adopt);
    await waitFor(() => expect(api.winAdopt).toHaveBeenCalledTimes(1));
    expect(await screen.findByRole("button", { name: /选择安装版本/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /开始管理/ })).not.toBeInTheDocument();
  });

  it.each([false, true])("keeps fallback diagnostics collapsed and cleanup guidance visible (cleanup failed: %s)", async (cleanupFailed) => {
    api.getSettings.mockResolvedValue(settings({ askBefore: false }));
    api.winPerformUpdate.mockResolvedValue({
      ...PERFORM_OK,
      action: "portable-fallback-after-msix-failure",
      fallbackAttempted: true,
      message: "Portable Codex install completed.",
      notes: ["MSIX sideload failed: 0x80073D28 管理员权限", "raw setup diagnostics"],
      outcome: emptyOperationOutcome({
        primaryOk: true,
        appState: "present",
        installClass: "managed",
        cleanup: cleanupFailed ? { state: "failed", detail: "old MSIX remains" } : { state: "ok", detail: null },
      }),
    });
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));
    expect(await screen.findByText("已安装便携版 Codex", { selector: ".rb-title" })).toBeInTheDocument();
    expect(screen.getByText(cleanupFailed ? /旧 MSIX 未清理完成/ : /已自动切换为便携版并验证启动/, { selector: ".rb-detail" })).toBeInTheDocument();
    expect(screen.queryByText(/0x80073D28/, { selector: ".rb-detail" })).not.toBeInTheDocument();
    const diagnostics = screen.getByText(/0x80073D28/, { selector: ".errdetails" }).closest("details");
    expect(diagnostics).not.toHaveAttribute("open");
    await user.click(screen.getByText("查看详情", { selector: "summary" }));
    expect(diagnostics).toHaveAttribute("open");
  });

  it.each([
    ["retry", /过几分钟再从 Manager/],
    ["reselect", /重新选择本地官方安装包/],
    ["copy-local", /将官方安装包复制到本机普通文件夹/],
  ] as const)("keeps the Skydive receipt retry until the record is present (%s)", async (skydiveRepair, hint) => {
    api.getSettings.mockResolvedValue(settings({
      askBefore: false, portableSkydiveControls: true, windowsInstallMode: "portable",
    }));
    const ready = { installed: portable, status: "managed" as const, portableSkydive: true };
    api.winStatus.mockResolvedValue(ready);
    api.winPlanUpdate.mockResolvedValueOnce(report({ installed: portable })).mockResolvedValue(
      report({ installed: portable, plan: { ...PLAN_UPDATE, upToDate: true, latestVersion: portable.version } }),
    );
    api.winPerformUpdate.mockResolvedValue({
      ...PERFORM_OK, action: "portable-fallback", installed: portable, skydiveRepair,
      skydiveExpectedReceiptId: "a".repeat(64),
    });
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));
    expect(await screen.findByText(hint)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "打开 Skydive" })).toBeInTheDocument();
    expect(screen.getByText(/已更新|已安装/, { selector: ".rb-title" })).toBeInTheDocument();
    if (skydiveRepair === "reselect") {
      const result = screen.getByText(/已更新|已安装/, { selector: ".rb-title" }).closest(".resultbar");
      await user.click(within(result as HTMLElement).getByTitle("关闭"));
      await waitFor(() => expect(screen.queryByText(/已更新|已安装/, { selector: ".rb-title" })).not.toBeInTheDocument());
      expect(screen.getByText(hint)).toBeInTheDocument();
    }
    const launch = await screen.findByRole("button", { name: "启动 Codex" });
    await user.click(launch);
    expect(screen.getByText(hint)).toBeInTheDocument();
    api.winStatus.mockRejectedValueOnce(new Error("temporary inventory failure"));
    await user.click(launch);
    expect(screen.getByText(hint)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "打开 Skydive" })).not.toBeInTheDocument();
    await user.click(await screen.findByRole("button", { name: "重新检查" }));
    expect(await screen.findByRole("button", { name: "打开 Skydive" })).toBeInTheDocument();
    expect(screen.getByText(hint)).toBeInTheDocument();
    api.winStatus.mockResolvedValueOnce({ installed: null, status: "none" });
    await user.click(await screen.findByRole("button", { name: "启动 Codex" }));
    await waitFor(() => expect(screen.queryByText(hint)).not.toBeInTheDocument());
    await user.click(await screen.findByRole("button", { name: "重新检查" }));
    expect(await screen.findByRole("button", { name: "打开 Skydive" })).toBeInTheDocument();
    expect(screen.getByText(hint)).toBeInTheDocument();
    api.winStatus.mockResolvedValueOnce({
      ...ready, installed: { ...portable, version: "26.1218.6710.0" },
    });
    await user.click(await screen.findByRole("button", { name: "启动 Codex" }));
    expect(screen.getByText(hint)).toBeInTheDocument();
    await user.click(await screen.findByRole("button", { name: "重新检查" }));
    expect(await screen.findByRole("button", { name: "打开 Skydive" })).toBeInTheDocument();
    expect(screen.getByText(hint)).toBeInTheDocument();
    api.winStatus.mockResolvedValueOnce({ ...ready, skydiveReceiptId: "b".repeat(64) });
    await user.click(await screen.findByRole("button", { name: "启动 Codex" }));
    expect(screen.getByText(hint)).toBeInTheDocument();
    api.winStatus.mockResolvedValue({ ...ready, skydiveReceiptId: "a".repeat(64) });
    await user.click(await screen.findByRole("button", { name: "启动 Codex" }));
    await waitFor(() => expect(screen.queryByText(hint)).not.toBeInTheDocument());
  });

  it("distinguishes a redirected installation from a package that only needs a local copy", async () => {
    api.getSettings.mockResolvedValue(settings({
      askBefore: false, portableSkydiveControls: true, windowsInstallMode: "portable",
    }));
    api.winStatus.mockResolvedValue({ installed: portable, status: "managed", portableSkydive: false });
    api.winPlanUpdate.mockResolvedValue(report({ installed: portable }));
    api.winPerformUpdate.mockResolvedValue({
      ...PERFORM_OK, action: "portable-fallback", installed: portable, skydiveRepair: "move-install",
    });
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));
    expect(await screen.findByText(/当前安装位置不支持 Skydive/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "打开 Skydive" })).not.toBeInTheDocument();
    expect(screen.queryByText(/过几分钟再从 Manager|将官方安装包复制到本机/)).not.toBeInTheDocument();
    api.winPerformUpdate.mockResolvedValueOnce({
      ...PERFORM_OK, action: "none", stage: { ...PERFORM_OK.stage, upToDate: true },
    });
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));
    expect(api.winPerformUpdate).toHaveBeenCalledTimes(2);
    expect(screen.getByText(/当前安装位置不支持 Skydive/)).toBeInTheDocument();
  });

  it("keeps the installation successful when reopening with launch variables fails", async () => {
    api.getSettings.mockResolvedValue(settings({ askBefore: false }));
    api.winPerformUpdate.mockResolvedValue({ ...PERFORM_OK, relaunchFailed: true });
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));
    expect(await screen.findByText(/未能带启动环境变量重新打开/)).toBeInTheDocument();
    expect(screen.getByText(/已更新|已安装 Codex/, { selector: ".rb-title" })).toBeInTheDocument();
  });

  it("keeps partial-install guidance aligned with the rendered recovery action", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false, portableSkydiveControls: true }));
    api.winStatus
      .mockResolvedValueOnce({ installed: null, status: "none" })
      .mockResolvedValue({ installed: INSTALLED, status: "external" });
    api.winPlanUpdate
      .mockResolvedValueOnce(report({ installed: null }))
      .mockResolvedValue(
        report({
          plan: { ...PLAN_UPDATE, upToDate: true, latestVersion: "1.0.0" },
        }),
      );
    api.winPerformUpdate.mockResolvedValue({
      ...PERFORM_OK,
      skydiveRepair: "retry",
      message: "installed; managed record failed",
      outcome: emptyOperationOutcome({
        primaryOk: true,
        appState: "present",
        installClass: "external",
        provenance: { state: "failed", detail: "write failed" },
        recoveryActions: ["record_provenance"],
      }),
    });

    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));

    expect(
      await screen.findByText(/请点「开始管理」，勿重复安装/),
    ).toBeInTheDocument();
    expect(screen.queryByText(/Skydive 图标的校验记录暂时不可用/)).not.toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "开始管理" }),
    ).toBeInTheDocument();
    expect(
      screen.getByText("已安装 Codex", { selector: ".rb-title" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("installed; managed record failed", {
        selector: ".rb-detail",
      }),
    ).not.toBeInTheDocument();
    const diagnostics = screen
      .getByText("installed; managed record failed", {
        selector: ".errdetails",
      })
      .closest("details");
    expect(diagnostics).not.toHaveAttribute("open");
  });

  it.each(["managed", "external"] as const)("lets the user keep the %s MSIX if the failed handoff directory is gone", async (status) => {
    api.winStatus.mockResolvedValue({ installed: INSTALLED, status });
    sessionStorage.setItem("cam.win.provenance-recovery", JSON.stringify({
      state: "present", token: "failed-switch", portable: { path: "D:\\Gone", version: "2.0.0" },
    }));
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: "继续使用 MSIX" }));
    await waitFor(() => expect(sessionStorage.getItem("cam.win.provenance-recovery")).toBeNull());
    expect(await screen.findByText(/D:\\Gone.*快捷方式/)).toBeInTheDocument();
    expect(await screen.findByRole("button", {
      name: status === "managed" ? /立即更新/ : "开始管理",
    })).toBeEnabled();
    expect(api.winAdopt).not.toHaveBeenCalled();
    expect(api.winAdoptPath).not.toHaveBeenCalled();
    expect(api.winPerformUpdate).not.toHaveBeenCalled();
  });

  it("keeps recovery when a different managed build occupies the same portable path", async () => {
    const path = "D:\\Codex";
    const installed = { ...INSTALLED, source: "portable", path };
    sessionStorage.setItem("cam.win.provenance-recovery", JSON.stringify({
      state: "present", token: "replaced", portable: { path, version: "2.0.0" },
    }));
    api.winStatus.mockResolvedValue({ installed, status: "managed" });
    api.winPlanUpdate.mockResolvedValue(report({ installed }));
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: "重新检查" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "开始管理" })).toBeEnabled());
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toContain("replaced");
    expect(api.winAdoptPath).not.toHaveBeenCalled();
    expect(api.winPerformUpdate).not.toHaveBeenCalled();
  });

  it("only dismisses a missing portable handoff after a second confirmed absence", async () => {
    const user = userEvent.setup();
    const path = "D:\\Gone";
    sessionStorage.setItem("cam.win.provenance-recovery", JSON.stringify({
      state: "present", token: "missing-handoff", portable: { path, version: "2.0.0" },
    }));
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none", missingRecoveryPath: path });
    renderWinHome();
    const finish = await screen.findByRole("button", { name: "结束恢复" });
    expect(api.winStatus).toHaveBeenCalledWith("missing-handoff");
    expect(screen.queryByRole("button", { name: /安装 Codex/ })).not.toBeInTheDocument();
    api.winStatus.mockResolvedValueOnce({ installed: null, status: "none" });
    await user.click(finish);
    expect(await screen.findByRole("button", { name: "重新检查" })).toBeEnabled();
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).not.toBeNull();
    await user.click(screen.getByRole("button", { name: "重新检查" }));
    await user.click(await screen.findByRole("button", { name: "结束恢复" }));
    expect(await screen.findByRole("button", { name: /安装 Codex/ })).toBeEnabled();
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toBeNull();
    expect(api.winPerformUpdate).not.toHaveBeenCalled();
  });

  it.each([false, true])("uses the adopted portable receipt, ignoring the previous MSIX (%s)", async (hasSkydiveReceipt) => {
    const target = { ...INSTALLED, path: "D:\\Codex", source: "portable" as const, version: "2.0.0" };
    api.getSettings.mockResolvedValue(settings({ askBefore: false, portableSkydiveControls: true }));
    api.winPerformUpdate.mockResolvedValue({
      ...PERFORM_OK, installed: target, action: "portable-fallback", skydiveRepair: "copy-local",
      outcome: emptyOperationOutcome({
        primaryOk: true, appState: "present", installClass: "external",
        provenance: { state: "failed", detail: "write failed" },
        cleanup: { state: "failed", detail: "kept MSIX" },
        recoveryActions: ["record_provenance"],
      }),
    });
    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));
    await user.click(await screen.findByRole("button", { name: "开始管理" }));
    const hint = /将官方安装包复制到本机普通文件夹/;
    expect(screen.queryByText(hint)).not.toBeInTheDocument();
    const adopted = { installed: target, status: "managed" as const, msixRegistered: true, skydiveReceiptId: hasSkydiveReceipt ? "a".repeat(64) : null };
    api.winAdoptPath.mockResolvedValue(adopted);
    api.winStatus.mockResolvedValue(adopted);
    api.winPlanUpdate.mockResolvedValue(report({ installed: target }));
    await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "接管并检查" }));
    expect(await screen.findByText(/开始菜单可能仍指向旧版/)).toBeInTheDocument();
    expect(Boolean(screen.queryByText(hint))).toBe(!hasSkydiveReceipt);
    if (!hasSkydiveReceipt) {
      api.winStatus.mockResolvedValue({ ...adopted, skydiveReceiptId: "a".repeat(64) });
      act(() => {
        window.dispatchEvent(new CustomEvent(SETTINGS_CHANGED_EVENT, {
          detail: settings({ portableSkydiveControls: true, codexLaunchArguments: "--lang=zh-CN" }),
        }));
      });
      await waitFor(() => expect(screen.queryByText(hint)).not.toBeInTheDocument());
    }
  });

  it("offers to manage the new portable path when the old MSIX is still registered", async () => {
    const portable = {
      ...INSTALLED, path: "D:\\Codex", source: "portable" as const, version: "2.0.0",
    };
    api.getSettings.mockResolvedValue(settings({ askBefore: false }));
    api.winPerformUpdate.mockResolvedValue({
      ...PERFORM_OK, installed: portable, action: "portable-fallback",
      outcome: emptyOperationOutcome({
        primaryOk: true, appState: "present", installClass: "external",
        provenance: { state: "failed", detail: "write failed" },
        cleanup: { state: "failed", detail: "kept original MSIX" },
        recoveryActions: ["record_provenance"],
      }),
    });
    api.winAdoptPath.mockResolvedValue({ installed: portable, status: "managed", msixRegistered: true });
    const user = userEvent.setup();
    const first = renderWinHome();
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));
    expect(await screen.findByText(/请点「开始管理」，勿重复安装/)).toBeInTheDocument();
    expect(screen.queryByText(/手动移除/)).not.toBeInTheDocument();
    first.unmount();
    // A renderer replaced mid-install knows only its token. Recovery must
    // also work without the original JS invocation returning a report.
    sessionStorage.setItem("cam.win.provenance-recovery", JSON.stringify({ state: "unknown", token: "win-op-1" }));
    api.getOperationCompletion.mockResolvedValue({
      id: "win-op-1", kind: "update", phase: "finishing", state: "succeeded",
      portableRecovery: { path: portable.path, version: portable.version },
    });
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: "开始管理" }));
    const dialog = within(screen.getByRole("dialog"));
    expect(dialog.getAllByText(portable.path).length).toBeGreaterThan(0);
    await user.click(dialog.getByRole("button", { name: "接管并检查" }));
    expect(api.winAdoptPath).toHaveBeenCalledWith(portable.path, portable.version);
    expect(api.winAdopt).not.toHaveBeenCalled();
    expect(await screen.findByText(/开始菜单可能仍指向旧版/)).toBeInTheDocument();
  });

  it("keeps English backend prose collapsed in a non-English partial-install UI", async () => {
    localStorage.setItem("cam.lang", "fr");
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus
      .mockResolvedValueOnce({ installed: null, status: "none" })
      .mockResolvedValue({ installed: INSTALLED, status: "external" });
    api.winPlanUpdate
      .mockResolvedValueOnce(report({ installed: null }))
      .mockResolvedValue(
        report({
          plan: { ...PLAN_UPDATE, upToDate: true, latestVersion: "1.0.0" },
        }),
      );
    api.winPerformUpdate.mockResolvedValue({
      ...PERFORM_OK,
      message: "installed; managed record failed",
      outcome: emptyOperationOutcome({
        primaryOk: true,
        appState: "present",
        installClass: "external",
        provenance: { state: "failed", detail: "write failed" },
        recoveryActions: ["record_provenance"],
      }),
    });

    const user = userEvent.setup();
    renderWinHome();
    await user.click(
      await screen.findByRole("button", { name: /Installer Codex/ }),
    );

    expect(
      screen.getByText("Codex installé", { selector: ".rb-title" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("installed; managed record failed", {
        selector: ".rb-detail",
      }),
    ).not.toBeInTheDocument();
    const diagnostics = screen
      .getByText("installed; managed record failed", {
        selector: ".errdetails",
      })
      .closest("details");
    expect(diagnostics).not.toHaveAttribute("open");
  });

  it("does not let a pre-update managed snapshot clear a new partial-outcome guard", async () => {
    api.getSettings.mockResolvedValue(settings({ askBefore: false }));
    api.winStatus
      .mockResolvedValueOnce(STATUS_MANAGED)
      .mockResolvedValue({ installed: INSTALLED, status: "external" });
    api.winPlanUpdate.mockResolvedValueOnce(report()).mockResolvedValue(
      report({
        plan: { ...PLAN_UPDATE, upToDate: true, latestVersion: "2.0.0" },
      }),
    );
    api.winPerformUpdate.mockResolvedValue({
      ...PERFORM_OK,
      message: "updated; managed record failed",
      outcome: emptyOperationOutcome({
        primaryOk: true,
        appState: "present",
        installClass: "external",
        provenance: { state: "failed", detail: "write failed" },
        recoveryActions: ["record_provenance"],
      }),
    });

    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));

    expect(
      await screen.findByText(/请点「开始管理」，勿重复安装/),
    ).toBeInTheDocument();
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toContain(
      "win-op-1",
    );
  });

  it("requires re-detection instead of offering reinstall when a partial install is not found", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus
      .mockResolvedValueOnce({ installed: null, status: "none" })
      .mockResolvedValueOnce({ installed: null, status: "none" })
      .mockResolvedValue({ installed: INSTALLED, status: "external" });
    api.winPlanUpdate
      .mockResolvedValueOnce(report({ installed: null }))
      .mockResolvedValueOnce(report({ installed: null }))
      .mockResolvedValue(
        report({
          plan: { ...PLAN_UPDATE, upToDate: true, latestVersion: "1.0.0" },
        }),
      );
    api.winPerformUpdate.mockResolvedValue({
      ...PERFORM_OK,
      installed: null,
      message: "installed but not detected for managed record",
      outcome: emptyOperationOutcome({
        primaryOk: true,
        appState: "unknown",
        installClass: null,
        provenance: { state: "failed", detail: "install not detected" },
        recoveryActions: ["record_provenance"],
      }),
    });

    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));

    expect(
      await screen.findByText(/暂时无法确认 Codex 是否已写入磁盘/),
    ).toHaveTextContent("请点「重新检查」重新检测；确认前请勿重复安装");
    expect(
      screen.queryByRole("button", { name: /安装 Codex/ }),
    ).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "重新检查" }));

    expect(
      await screen.findByText(/请点「开始管理」，勿重复安装/),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "开始管理" }),
    ).toBeInTheDocument();
  });

  it("keeps the partial-install recovery lock across a renderer reload", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.winPerformUpdate.mockReturnValue(
      new Promise<WinPerformReport>(() => {}),
    );

    const user = userEvent.setup();
    const firstRenderer = renderWinHome();
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));
    await waitFor(() => expect(api.winPerformUpdate).toHaveBeenCalledTimes(1));

    firstRenderer.unmount();
    renderWinHome();

    expect(
      await screen.findByText(/暂时无法确认 Codex 是否已写入磁盘/),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "重新检查" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /安装 Codex/ }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /选择安装版本/ }),
    ).not.toBeInTheDocument();
  });

  it("keeps reinstall blocked when invoke rejects after commit with an unknown outcome", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.getOperationCompletion.mockResolvedValue({
      id: "win-op-1",
      kind: "update",
      phase: "finishing",
      state: "outcome-unknown",
    });
    api.winPerformUpdate.mockRejectedValue({
      code: "internal_error",
      message: "install-root settings save failed after install",
    });

    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));

    expect(
      await screen.findByText(/暂时无法确认 Codex 是否已写入磁盘/),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /安装 Codex/ }),
    ).not.toBeInTheDocument();
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toContain(
      "win-op-1",
    );
  });

  it("releases the guard after a backend-proven pre-commit failure and allows retry", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.getOperationCompletion.mockResolvedValue({
      id: "win-op-1",
      kind: "update",
      phase: "downloading",
      state: "failed-before-commit",
    });
    api.winPerformUpdate
      .mockRejectedValueOnce({
        code: "network_error",
        message: "download failed",
      })
      .mockResolvedValueOnce(PERFORM_OK);

    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));

    const retry = await screen.findByRole("button", { name: /安装 Codex/ });
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toBeNull();
    await user.click(retry);
    await waitFor(() => expect(api.winPerformUpdate).toHaveBeenCalledTimes(2));
  });

  it("releases the guard after a backend-proven rollback and allows retry", async () => {
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.getOperationCompletion.mockResolvedValue({
      id: "win-op-1",
      kind: "update",
      phase: "finishing",
      state: "rolled-back",
    });
    api.winPerformUpdate
      .mockRejectedValueOnce({
        code: "internal_error",
        message: "portable health check failed; absent state restored",
      })
      .mockResolvedValueOnce(PERFORM_OK);

    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));

    const retry = await screen.findByRole("button", { name: /安装 Codex/ });
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toBeNull();
    await user.click(retry);
    await waitFor(() => expect(api.winPerformUpdate).toHaveBeenCalledTimes(2));
  });

  it("releases a reloaded guard after backend proves the install failed before commit", async () => {
    sessionStorage.setItem(
      "cam.win.provenance-recovery",
      JSON.stringify({ state: "unknown", token: "failed-op" }),
    );
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.getOperationCompletion.mockImplementation((token) =>
      Promise.resolve(
        token === "failed-op"
          ? {
              id: "failed-op",
              kind: "update",
              phase: "downloading",
              state: "failed-before-commit",
            }
          : null,
      ),
    );
    api.armDestructive.mockResolvedValue("retry-op");

    const user = userEvent.setup();
    renderWinHome();
    const install = await screen.findByRole("button", { name: /安装 Codex/ });
    await user.click(install);

    await waitFor(() => expect(api.winPerformUpdate).toHaveBeenCalled());
  });

  it("does not let an old reconciliation clear a newer token", async () => {
    const oldCompletion = deferred<OperationCompletion | null>();
    const newCompletion = deferred<OperationCompletion | null>();
    const oldStatusProbe = deferred<WinInstallStatus>();
    sessionStorage.setItem(
      "cam.win.provenance-recovery",
      JSON.stringify({ state: "unknown", token: "old-op" }),
    );
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus
      .mockResolvedValueOnce({ installed: null, status: "none" })
      .mockReturnValueOnce(oldStatusProbe.promise)
      .mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.getOperationCompletion.mockImplementation((token) =>
      token === "old-op" ? oldCompletion.promise : newCompletion.promise,
    );

    renderWinHome();
    await waitFor(() =>
      expect(api.getOperationCompletion).toHaveBeenCalledWith("old-op"),
    );

    sessionStorage.setItem(
      "cam.win.provenance-recovery",
      JSON.stringify({ state: "unknown", token: "new-op" }),
    );
    await act(async () => {
      oldCompletion.resolve({
        id: "old-op",
        kind: "update",
        phase: "downloading",
        state: "failed-before-commit",
      });
      await oldCompletion.promise;
    });

    // Clearing old-op adopts the replacement marker into React state. Keep its
    // reconciliation pending while the old status probe and old finally settle:
    // neither is allowed to release the newer generation's busy state.
    await waitFor(() =>
      expect(api.getOperationCompletion).toHaveBeenCalledWith("new-op"),
    );
    await act(async () => {
      oldStatusProbe.resolve({ installed: null, status: "none" });
      await oldStatusProbe.promise;
    });

    await waitFor(() =>
      expect(sessionStorage.getItem("cam.win.provenance-recovery")).toContain(
        "new-op",
      ),
    );
    expect(
      screen.getByText("正在检查…", { selector: ".headline" }),
    ).toBeInTheDocument();

    await act(async () => {
      newCompletion.resolve(null);
      await newCompletion.promise;
    });
    expect(
      await screen.findByText(/暂时无法确认 Codex 是否已写入磁盘/),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /安装 Codex/ }),
    ).not.toBeInTheDocument();
  });

  it("keeps recovery busy until both status and plan probes settle", async () => {
    const statusProbe = deferred<WinInstallStatus>();
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus
      .mockResolvedValueOnce({ installed: null, status: "none" })
      .mockReturnValueOnce(statusProbe.promise);
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.getOperationCompletion.mockResolvedValue({
      id: "win-op-1",
      kind: "update",
      phase: "finishing",
      state: "outcome-unknown",
    });
    api.winPerformUpdate.mockRejectedValue({
      code: "internal_error",
      message: "invoke returned after commit",
    });

    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));
    // Target freezing adds one plan read before the existing recovery probes.
    await waitFor(() => expect(api.winPlanUpdate).toHaveBeenCalledTimes(3));

    // The plan probe has completed, but the status probe still owns this
    // recovery generation. Reinstall must remain unavailable.
    expect(
      screen.queryByRole("button", { name: /安装 Codex/ }),
    ).not.toBeInTheDocument();
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toContain(
      "win-op-1",
    );

    await act(async () => {
      statusProbe.resolve({ installed: null, status: "none" });
      await statusProbe.promise;
    });
    expect(
      await screen.findByRole("button", { name: "重新检查" }),
    ).toBeInTheDocument();
  });

  it("does not let an old perform finally release a newer recovery generation", async () => {
    const oldCompletion = deferred<OperationCompletion | null>();
    const newCompletion = deferred<OperationCompletion | null>();
    const oldStatusProbe = deferred<WinInstallStatus>();
    api.getSettings.mockResolvedValue(settings({ checkOnStartup: false }));
    api.winStatus
      .mockResolvedValueOnce({ installed: null, status: "none" })
      .mockReturnValueOnce(oldStatusProbe.promise)
      .mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockResolvedValue(report({ installed: null }));
    api.winPerformUpdate.mockRejectedValue({
      code: "network_error",
      message: "late failure",
    });
    api.getOperationCompletion.mockImplementation((token) =>
      token === "win-op-1" ? oldCompletion.promise : newCompletion.promise,
    );

    const user = userEvent.setup();
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));
    await waitFor(() =>
      expect(api.getOperationCompletion).toHaveBeenCalledWith("win-op-1"),
    );

    sessionStorage.setItem(
      "cam.win.provenance-recovery",
      JSON.stringify({ state: "unknown", token: "new-op" }),
    );
    await act(async () => {
      oldCompletion.resolve({
        id: "win-op-1",
        kind: "update",
        phase: "downloading",
        state: "failed-before-commit",
      });
      await oldCompletion.promise;
    });
    await waitFor(() =>
      expect(api.getOperationCompletion).toHaveBeenCalledWith("new-op"),
    );

    await act(async () => {
      oldStatusProbe.resolve({ installed: null, status: "none" });
      await oldStatusProbe.promise;
    });
    // The old run has now unwound through its finally. Its generation no longer
    // owns busy/resetStop, so the newer reconciliation remains visibly active.
    expect(
      screen.getByText("正在检查…", { selector: ".headline" }),
    ).toBeInTheDocument();
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toContain(
      "new-op",
    );

    await act(async () => {
      newCompletion.resolve(null);
      await newCompletion.promise;
    });
    expect(
      await screen.findByRole("button", { name: "重新检查" }),
    ).toBeInTheDocument();
  });

  it("treats a stale expectation as a notice and re-checks", async () => {
    const user = userEvent.setup();
    api.getSettings.mockResolvedValue(settings({ askBefore: false }));
    api.winPerformUpdate.mockRejectedValue({
      code: "stale_expectation",
      message: "stale",
    });
    api.winPlanUpdate.mockResolvedValueOnce(report()).mockResolvedValue(
      report({
        plan: { ...PLAN_UPDATE, upToDate: true, latestVersion: "1.0.0" },
      }),
    );
    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));
    expect(await screen.findByText(/安装状态已变化/)).toBeInTheDocument();
    expect(
      await screen.findByText("已是最新", { selector: ".headline" }),
    ).toBeInTheDocument();
    expect(sessionStorage.getItem("cam.win.provenance-recovery")).toBeNull();
  });

  it("warns when MSIX is planned but App Installer is missing, and flips to portable", async () => {
    const user = userEvent.setup();
    api.winPlanUpdate.mockResolvedValue(
      report({ capabilities: { ...CAPS_OK, appInstaller: unknown } }),
    );
    api.setSettings.mockImplementation((next: AppSettings) =>
      Promise.resolve(next),
    );
    renderWinHome();

    const switchBtn = await screen.findByRole("button", {
      name: /改用免安装版/,
    });
    await user.click(switchBtn);
    await waitFor(() =>
      expect(api.setSettings).toHaveBeenCalledWith(
        expect.objectContaining({ windowsInstallMode: "portable" }),
      ),
    );
    // Switching re-plans so the route (and the banner) can settle.
    await waitFor(() =>
      expect(api.winPlanUpdate.mock.calls.length).toBeGreaterThanOrEqual(2),
    );
  });

  it("closes the install-dir sheet when a focus re-check finds the install drifted", async () => {
    const user = userEvent.setup();
    // Capture the focus-recheck listener so the test can fire it.
    let onFocus: (() => void) | undefined;
    vi.mocked(listen).mockImplementation((event: string, cb: unknown) => {
      if (event === "tauri://focus") onFocus = cb as () => void;
      return Promise.resolve(() => {});
    });
    // Portable fresh-install: no install yet, so clicking install opens the
    // install-dir sheet instead of running straight away.
    api.getSettings.mockResolvedValue(
      settings({ windowsInstallMode: "portable" }),
    );
    api.winStatus.mockResolvedValue({ installed: null, status: "none" });
    api.winPlanUpdate.mockResolvedValue(
      report({
        installed: null,
        plan: { ...PLAN_UPDATE, route: "portable-fallback" },
      }),
    );
    renderWinHome();

    await user.click(await screen.findByRole("button", { name: /安装 Codex/ }));
    // The location sheet is up (fresh portable install needs a target).
    expect(await screen.findByText("选择安装位置")).toBeInTheDocument();

    // Codex appears out-of-band; the focus probe now sees a managed install —
    // an identity change from the null snapshot the sheet was built against.
    api.winStatus.mockResolvedValue(STATUS_MANAGED);
    await waitFor(() => expect(onFocus).toBeDefined());
    await act(async () => {
      onFocus?.();
      await Promise.resolve();
    });

    // The stale install-dir sheet must be gone — otherwise its 使用当前位置 /
    // 浏览 buttons could still run install against the vanished snapshot,
    // bypassing the external→adopt boundary.
    await waitFor(() =>
      expect(screen.queryByText("选择安装位置")).not.toBeInTheDocument(),
    );
  });

  it("closes the version picker when a focus re-check finds the install drifted", async () => {
    const user = userEvent.setup();
    let onFocus: (() => void) | undefined;
    vi.mocked(listen).mockImplementation((event: string, cb: unknown) => {
      if (event === "tauri://focus") onFocus = cb as () => void;
      return Promise.resolve(() => {});
    });
    renderWinHome();

    await user.click(
      await screen.findByRole("button", { name: /选择安装版本/ }),
    );
    expect(
      await screen.findByRole("dialog", { name: "选择安装版本" }),
    ).toBeInTheDocument();

    api.winStatus.mockResolvedValue({
      installed: INSTALLED,
      status: "external",
    });
    await waitFor(() => expect(onFocus).toBeDefined());
    await act(async () => {
      onFocus?.();
      await Promise.resolve();
    });

    await waitFor(() =>
      expect(
        screen.queryByRole("dialog", { name: "选择安装版本" }),
      ).not.toBeInTheDocument(),
    );
  });

  it("can cancel verification after downloading all bytes but cannot pause it", async () => {
    const user = userEvent.setup();
    api.getOperationSnapshot.mockResolvedValue({
      ...ACTIVE_OPERATION,
      phase: "verifying",
      progress: { downloaded: 100, total: 100, source: "mirror.example" },
    });
    renderWinHome();
    await screen.findByText("正在验证安装包…");
    expect(screen.getByRole("button", { name: "暂停" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "取消" }));
    expect(api.winCancelDownload).toHaveBeenCalledWith(ACTIVE_OPERATION.id);
  });

  it("stops offering cancellation when verification hands off to installation", async () => {
    const completed = { ...ACTIVE_OPERATION, progress: { downloaded: 100, total: 100, source: "mirror.example" } };
    api.getOperationSnapshot.mockResolvedValue(completed);
    renderWinHome();
    await screen.findByText("正在验证安装包…");
    api.getOperationSnapshot.mockResolvedValue({ ...completed, phase: "applying", cancellable: false });
    await waitFor(() => expect(screen.getByRole("button", { name: "取消" })).toBeDisabled(), { timeout: 3000 });
  });

  it.each([
    { intent: "pause" as const, outcome: "false" as const },
    { intent: "pause" as const, outcome: "reject" as const },
    { intent: "cancel" as const, outcome: "false" as const },
    { intent: "cancel" as const, outcome: "reject" as const },
  ])(
    "keeps the Windows progress flow recoverable when $intent returns $outcome",
    async ({ intent, outcome }) => {
      const user = userEvent.setup();
      api.getSettings.mockResolvedValue(settings({ askBefore: false }));
      api.winPerformUpdate.mockImplementationOnce(
        () => new Promise<WinPerformReport>(() => {}),
      );

      let onProgress:
        ((event: { payload: DownloadProgress }) => void) | undefined;
      listenMock.mockImplementation((event: string, cb: unknown) => {
        if (event === "win://download-progress")
          onProgress = cb as typeof onProgress;
        return Promise.resolve(() => {});
      });

      const stop =
        intent === "pause" ? api.winPauseDownload : api.winCancelDownload;
      if (outcome === "false") {
        stop.mockResolvedValue(false);
      } else {
        stop.mockRejectedValue(new Error("invoke bridge unavailable"));
      }

      renderWinHome();
      await user.click(await screen.findByRole("button", { name: /立即更新/ }));
      if (intent === "pause") {
        await waitFor(() => expect(onProgress).toBeDefined());
        act(() =>
          onProgress?.({
            payload: { downloaded: 10, total: 100, source: "mirror.example" },
          }),
        );
      }

      const action = intent === "pause" ? "暂停" : "取消";
      const button = await screen.findByRole("button", { name: action });
      await waitFor(() => expect(button).toBeEnabled());
      api.getOperationSnapshot.mockResolvedValue(ACTIVE_OPERATION);
      await user.click(button);

      const expected =
        outcome === "false"
          ? `${action}请求被后端拒绝。任务仍在继续，可重试。`
          : `${action}请求未送达。任务仍在继续，可重试。`;
      expect(await screen.findByRole("alert")).toHaveTextContent(expected);
      expect(screen.getByText("正在更新…")).toBeInTheDocument();
      expect(screen.getByRole("button", { name: action })).toBeEnabled();

      await user.click(screen.getByRole("button", { name: action }));
      await waitFor(() => expect(stop).toHaveBeenCalledTimes(2));
    },
  );

  it("keeps the Windows paused screen and both recovery actions when discard rejects", async () => {
    const user = userEvent.setup();
    api.getSettings.mockResolvedValue(settings({ askBefore: false }));
    api.winDiscardDownload.mockRejectedValueOnce(new Error("cache locked"));

    let rejectPerform: ((cause: unknown) => void) | undefined;
    let onProgress:
      ((event: { payload: DownloadProgress }) => void) | undefined;
    listenMock.mockImplementation((event: string, cb: unknown) => {
      if (event === "win://download-progress")
        onProgress = cb as typeof onProgress;
      return Promise.resolve(() => {});
    });
    api.winPerformUpdate.mockImplementationOnce(
      () =>
        new Promise<WinPerformReport>(
          (_resolve, reject) => (rejectPerform = reject),
        ),
    );

    renderWinHome();
    await user.click(await screen.findByRole("button", { name: /立即更新/ }));
    await waitFor(() => expect(onProgress).toBeDefined());
    act(() =>
      onProgress?.({
        payload: {
          downloaded: 10,
          total: 100,
          source: "s",
          operationId: "op-active",
        },
      }),
    );
    await user.click(await screen.findByRole("button", { name: /^暂停$/ }));
    act(() => rejectPerform?.(new Error("download cancelled")));
    await screen.findByText("下载已暂停");

    await user.click(screen.getByRole("button", { name: "取消" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "取消未完成。下载仍处于暂停状态；你可以继续下载或重试取消。",
    );
    expect(screen.getByText("下载已暂停")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "继续" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "取消" })).toBeEnabled();

    await user.click(screen.getByRole("button", { name: "取消" }));
    await waitFor(() =>
      expect(api.winDiscardDownload).toHaveBeenCalledTimes(2),
    );
    expect(await screen.findByText("下载已取消。")).toBeInTheDocument();
  });
});
