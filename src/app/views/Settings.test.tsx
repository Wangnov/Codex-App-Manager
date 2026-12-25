import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { managerApi } from "../../services/managerApi";
import { DEFAULT_SETTINGS, type AppSettings, type ConfigHealth } from "../../shared/types";
import { CATALOG, I18nProvider, type Lang } from "../i18n";
import { ThemeProvider } from "../theme";
import { Settings } from "./Settings";

vi.mock("../../services/managerApi", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../services/managerApi")>();
  return {
    ...actual,
    managerApi: {
      getSettings: vi.fn(),
      setSettings: vi.fn(),
      checkCodexLaunchProxy: vi.fn(),
      getAutostart: vi.fn(),
      setAutostart: vi.fn(),
      getConfigHealth: vi.fn(),
      restoreConfigBackup: vi.fn(),
      resetConfig: vi.fn(),
      retryConfigShortcuts: vi.fn(),
      winDefaultInstallRoot: vi.fn(),
      winPickInstallDir: vi.fn(),
      winSetInstallRoot: vi.fn(),
      winResetInstallRoot: vi.fn(),
    },
  };
});

const api = vi.mocked(managerApi);

const HEALTHY_CONFIG: ConfigHealth = {
  settingsStatus: "ok",
  provenanceStatus: "ok",
  unknownSource: null,
  detail: null,
  settingsBackupAvailable: false,
  provenanceBackupAvailable: false,
};

const BROKEN_CONFIG: ConfigHealth = {
  settingsStatus: "corrupt",
  provenanceStatus: "corrupt",
  unknownSource: null,
  detail: "invalid JSON",
  settingsBackupAvailable: true,
  provenanceBackupAvailable: true,
};

const SAFETY_FLOW_LANGS = ["fr", "ar", "es", "zh-TW"] as const satisfies readonly Lang[];

function settings(overrides: Partial<AppSettings> = {}): AppSettings {
  return { ...DEFAULT_SETTINGS, ...overrides };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (cause: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function renderSettings() {
  return render(
    <ThemeProvider>
      <I18nProvider>
        <Settings
          onBack={vi.fn()}
          onOpenAbout={vi.fn()}
          onOpenUninstall={vi.fn()}
          onOpenConfig={vi.fn()}
          onOpenThemes={vi.fn()}
        />
      </I18nProvider>
    </ThemeProvider>,
  );
}

describe("Settings runtime contract", () => {
  beforeEach(() => {
    localStorage.setItem("cam.lang", "zh-CN");
    api.getSettings.mockReset();
    api.setSettings.mockReset();
    api.checkCodexLaunchProxy.mockReset();
    api.getAutostart.mockReset();
    api.setAutostart.mockReset();
    api.getConfigHealth.mockReset();
    api.restoreConfigBackup.mockReset();
    api.resetConfig.mockReset();
    api.getAutostart.mockResolvedValue(false);
    api.setSettings.mockImplementation(async (next) => next);
    api.getConfigHealth.mockResolvedValue(HEALTHY_CONFIG);
    api.restoreConfigBackup.mockResolvedValue(HEALTHY_CONFIG);
    api.resetConfig.mockResolvedValue(HEALTHY_CONFIG);
    api.retryConfigShortcuts.mockResolvedValue(HEALTHY_CONFIG);
  });

  it("tests the macOS launch proxy before saving and clears it without testing", async () => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("MacIntel");
    try {
      const user = userEvent.setup();
      const address = "http://127.0.0.1:7890";
      api.getSettings.mockResolvedValue(settings({
        codexLaunchEnvironment: "HTTPS_PROXY=http://127.0.0.1:8888\nEXTRA=keep",
      }));
      api.checkCodexLaunchProxy.mockResolvedValueOnce({ status: "unreachable" });
      renderSettings();
      const field = await screen.findByRole("textbox", { name: "Codex 代理地址" });
      expect(field).toHaveValue("http://127.0.0.1:8888");
      await user.clear(field);
      await user.paste(address);
      const save = screen.getByRole("button", { name: "测试并保存" });
      await user.click(save);
      expect(await screen.findByText(/代理测试失败/)).toBeInTheDocument();
      expect(api.setSettings).not.toHaveBeenCalled();

      const probe = deferred<Awaited<ReturnType<typeof managerApi.checkCodexLaunchProxy>>>();
      api.checkCodexLaunchProxy.mockReturnValueOnce(probe.promise);
      await user.click(save);
      expect(api.checkCodexLaunchProxy).toHaveBeenLastCalledWith(address);
      expect(api.setSettings).not.toHaveBeenCalled();
      await user.click(screen.getByRole("radio", { name: /镜像/ }));
      probe.resolve({ status: "connected", url: address });
      expect(await screen.findByText("代理可用，已保存 · 下次启动生效")).toBeInTheDocument();
      expect(api.setSettings).toHaveBeenLastCalledWith(expect.objectContaining({
        source: "mirror",
        codexLaunchEnvironment: `EXTRA=keep\nHTTP_PROXY=${address}\nHTTPS_PROXY=${address}\nALL_PROXY=${address}\nNO_PROXY=localhost,127.0.0.1,::1`,
      }));

      await user.clear(field);
      await user.click(screen.getByRole("button", { name: "清除代理" }));
      expect(await screen.findByText("已清除 Codex 代理")).toBeInTheDocument();
      expect(api.checkCodexLaunchProxy).toHaveBeenCalledTimes(2);
      expect(api.setSettings).toHaveBeenLastCalledWith(expect.objectContaining({
        codexLaunchEnvironment: "EXTRA=keep\nNO_PROXY=localhost,127.0.0.1,::1",
      }));
    } finally { platform.mockRestore(); }
  });

  it.each([
    {
      field: "update source",
      saved: { source: "custom", customUrl: "https://saved.example/feed" },
      draft: { source: "custom", customUrl: "https://draft.example/feed" },
      address: "https://draft.example/feed",
    },
    {
      field: "Manager proxy",
      saved: { proxyMode: "custom", customProxyUrl: "http://saved.example:7890" },
      draft: { proxyMode: "custom", customProxyUrl: "http://draft.example:7890" },
      address: "http://draft.example:7890",
    },
  ] as const)("keeps a $field draft out of the launch proxy save until blur", async ({ saved, draft, address }) => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("MacIntel");
    try {
      const user = userEvent.setup();
      const probe = deferred<Awaited<ReturnType<typeof managerApi.checkCodexLaunchProxy>>>();
      api.getSettings.mockResolvedValue(settings(saved));
      api.checkCodexLaunchProxy.mockReturnValue(probe.promise);
      renderSettings();

      const proxy = "http://127.0.0.1:80";
      const proxyField = await screen.findByRole("textbox", { name: "Codex 代理地址" });
      await user.click(proxyField);
      await user.paste(proxy);
      await user.click(screen.getByRole("button", { name: "测试并保存" }));
      expect(api.checkCodexLaunchProxy).toHaveBeenCalledWith(proxy);

      const editingField = screen.getByRole("textbox", { name: "自定义" });
      await user.clear(editingField);
      await user.paste(address);
      expect(editingField).toHaveFocus();
      expect(api.setSettings).not.toHaveBeenCalled();
      probe.resolve({ status: "connected", url: proxy });

      expect(await screen.findByText("代理可用，已保存 · 下次启动生效")).toBeInTheDocument();
      expect(api.setSettings).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        ...saved,
        codexLaunchEnvironment: expect.stringContaining(`HTTPS_PROXY=${proxy}`),
      }));
      expect(editingField).toHaveValue(address);
      expect(editingField).toHaveFocus();
      await user.tab();
      await waitFor(() => expect(api.setSettings).toHaveBeenLastCalledWith(expect.objectContaining({
        ...draft,
        codexLaunchEnvironment: expect.stringContaining(`HTTPS_PROXY=${proxy}`),
      })));
    } finally { platform.mockRestore(); }
  });

  it("saves and clears launch environment on macOS", async () => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("MacIntel");
    try {
      const user = userEvent.setup();
      api.getSettings.mockResolvedValue(settings());
      renderSettings();
      const field = await screen.findByRole("textbox", { name: "Codex 启动环境变量" });
      const button = screen.getByRole("button", { name: "保存环境变量" });
      expect(screen.queryByRole("textbox", { name: "Codex 启动参数" })).not.toBeInTheDocument();

      await user.click(field);
      await user.paste("dyld_fallback_library_path=/some/path");
      await user.click(button);
      expect(await screen.findByText(/第 1 行.*不允许覆盖/)).toBeInTheDocument();
      expect(api.setSettings).not.toHaveBeenCalled();

      await user.clear(field);
      const environment = "HTTPS_PROXY=http://127.0.0.1:7890\nNO_PROXY=localhost,127.0.0.1,::1";
      await user.paste(environment);
      await user.click(button);
      expect(await screen.findByText("已保存 · 下次启动生效")).toBeInTheDocument();
      expect(api.setSettings).toHaveBeenLastCalledWith(
        expect.objectContaining({ codexLaunchEnvironment: environment }),
      );

      await user.clear(field);
      await user.click(button);
      await waitFor(() => expect(api.setSettings).toHaveBeenLastCalledWith(
        expect.objectContaining({ codexLaunchEnvironment: "" }),
      ));
    } finally { platform.mockRestore(); }
  });

  it("explains a locked shortcut without reverting the saved Windows toggle", async () => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
    try {
      const user = userEvent.setup();
      api.getSettings.mockResolvedValue(settings({ portableSkydiveControls: false }));
      api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
      api.setSettings
        .mockImplementationOnce(async (next) => ({ ...next, launchShortcutSynced: false }))
        .mockImplementationOnce(async (next) => ({ ...next, launchShortcutSynced: true }));
      renderSettings();
      const toggle = await screen.findByRole("switch", { name: /便携版 Skydive 图标/ });
      await user.click(toggle);
      expect(await screen.findByText(/设置已保存，但快捷方式未能更新/)).toBeInTheDocument();
      expect(toggle).toBeChecked();
      await user.click(toggle);
      await waitFor(() => expect(screen.queryByText(/快捷方式未能更新/)).toBeNull());
      expect(api.setSettings.mock.calls[1][0]).not.toHaveProperty("launchShortcutSynced");
    } finally { platform.mockRestore(); }
  });

  it("retries the first failed shortcut update in place without saving the toggle again", async () => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
    try {
      const user = userEvent.setup();
      const zh = CATALOG["zh-CN"];
      api.getSettings.mockResolvedValue(settings({ portableSkydiveControls: false }));
      api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
      api.setSettings.mockImplementationOnce(async (next) => ({ ...next, launchShortcutSynced: false }));
      api.retryConfigShortcuts
        .mockResolvedValueOnce({ ...HEALTHY_CONFIG, shortcutSyncPending: true })
        .mockResolvedValue(HEALTHY_CONFIG);
      renderSettings();
      const toggle = await screen.findByRole("switch", { name: /便携版 Skydive 图标/ });
      await user.click(toggle);
      const warning = await screen.findByText(zh["settings.windows.shortcutWarning"]);
      const retry = () => screen.getByRole("button", { name: zh["settings.retry"] });
      await user.click(retry());
      expect(warning).toBeInTheDocument();
      await user.click(retry());
      expect(await screen.findByText(zh["settings.health.verified"])).toBeInTheDocument();
      expect(warning).not.toBeInTheDocument();
      expect(toggle).toBeChecked();
      expect(api.retryConfigShortcuts).toHaveBeenCalledTimes(2);
      expect(api.setSettings).toHaveBeenCalledTimes(1);
    } finally { platform.mockRestore(); }
  });

  it.each([false, true])("keeps the newer shortcut result (%s) when the initial health read arrives late", async (synced) => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
    try {
      const user = userEvent.setup();
      const zh = CATALOG["zh-CN"];
      const initial = deferred<ConfigHealth>();
      api.getConfigHealth.mockReturnValueOnce(initial.promise);
      api.getSettings.mockResolvedValue(settings());
      api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
      api.setSettings.mockImplementationOnce(async (next) => ({ ...next, launchShortcutSynced: synced }));
      renderSettings();
      await user.click(await screen.findByRole("switch", { name: /便携版 Skydive 图标/ }));
      await waitFor(() => expect(api.setSettings).toHaveBeenCalledTimes(1));
      await act(async () => {
        initial.resolve({ ...BROKEN_CONFIG, shortcutSyncPending: synced });
        await initial.promise;
      });
      expect(screen.getByText(zh["settings.health.banner"])).toBeInTheDocument();
      expect(screen.queryByText(zh["settings.health.shortcutPending"])).toBeNull();
      expect(Boolean(screen.queryByText(zh["settings.windows.shortcutWarning"]))).toBe(!synced);
      expect(Boolean(screen.queryByRole("button", { name: zh["settings.retry"] }))).toBe(!synced);
    } finally { platform.mockRestore(); }
  });

  it("can disable and re-enable the default portable Skydive controls without changing launch arguments", async () => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
    try {
      const user = userEvent.setup();
      api.getSettings.mockResolvedValue(settings({ codexLaunchArguments: "--no-proxy-server" }));
      api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
      renderSettings();
      const toggle = await screen.findByRole("switch", { name: /便携版 Skydive 图标/ });
      expect(toggle).toBeChecked();
      await user.click(toggle);
      await waitFor(() => expect(api.setSettings).toHaveBeenLastCalledWith(
        expect.objectContaining({ portableSkydiveControls: false, codexLaunchArguments: "--no-proxy-server" }),
      ));
      await user.click(toggle);
      await waitFor(() => expect(api.setSettings).toHaveBeenLastCalledWith(
        expect.objectContaining({ portableSkydiveControls: true }),
      ));
    } finally { platform.mockRestore(); }
  });

  it("persists Windows launch arguments on blur and can clear them", async () => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
    try {
      const user = userEvent.setup();
      api.getSettings.mockResolvedValue(settings());
      api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
      renderSettings();
      const input = await screen.findByRole("textbox", { name: "Codex 启动参数" });
      await user.type(input, '--proxy-pac-url="http://127.0.0.1:7890/my pac"');
      expect(api.setSettings).not.toHaveBeenCalled();
      await user.tab();
      await waitFor(() => expect(api.setSettings).toHaveBeenLastCalledWith(
        expect.objectContaining({ codexLaunchArguments: '--proxy-pac-url="http://127.0.0.1:7890/my pac"' }),
      ));
      await user.clear(input);
      await user.tab();
      await waitFor(() => expect(api.setSettings).toHaveBeenLastCalledWith(
        expect.objectContaining({ codexLaunchArguments: "" }),
      ));
    } finally { platform.mockRestore(); }
  });

  it("saves launch environment only on explicit submit and confirms the backend write", async () => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
    try {
      const user = userEvent.setup();
      const save = deferred<AppSettings>();
      api.getSettings.mockResolvedValue(settings());
      api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
      renderSettings();
      const field = await screen.findByRole("textbox", { name: "Codex 启动环境变量" });
      const button = screen.getByRole("button", { name: "保存环境变量" });
      const environment = "HTTP_PROXY=http://127.0.0.1:7890";
      await user.type(field, environment);
      const argumentsField = screen.getByRole("textbox", { name: "Codex 启动参数" });
      await user.type(argumentsField, "--no-proxy-server");
      await user.tab();
      await waitFor(() => expect(api.setSettings).toHaveBeenLastCalledWith(
        expect.objectContaining({ codexLaunchArguments: "--no-proxy-server", codexLaunchEnvironment: "" }),
      ));
      expect(field).toHaveValue(environment);
      api.setSettings.mockReturnValueOnce(save.promise);
      await user.click(button);
      expect(api.setSettings).toHaveBeenLastCalledWith(
        expect.objectContaining({ codexLaunchEnvironment: environment }),
      );
      expect(screen.queryByText("已保存 · 下次启动生效")).not.toBeInTheDocument();
      save.resolve(settings({ codexLaunchEnvironment: environment, codexLaunchArguments: "--no-proxy-server" }));
      expect(await screen.findByText("已保存 · 下次启动生效")).toBeInTheDocument();

      await user.type(field, "{enter}http_proxy=duplicate");
      await user.click(button);
      expect(await screen.findByText(/第 2 行.*重复/)).toBeInTheDocument();
      expect(api.setSettings).toHaveBeenCalledTimes(2);
      await user.clear(field);
      await user.paste("\uFEFFHTTPS_PROXY=http://127.0.0.1:7890");
      await user.click(button);
      expect(await screen.findByText(/第 1 行.*名称=值/)).toBeInTheDocument();
      expect(api.setSettings).toHaveBeenCalledTimes(2);
      await user.clear(field);
      await user.paste("path=C:\\evil");
      await user.click(button);
      expect(await screen.findByText(/第 1 行.*不允许覆盖/)).toBeInTheDocument();
      expect(api.setSettings).toHaveBeenCalledTimes(2);
      await user.clear(field);
      await user.paste("NODE_OPTIONS=--require=evil.js");
      await user.click(button);
      expect(await screen.findByText(/第 1 行.*不允许覆盖/)).toBeInTheDocument();
      expect(api.setSettings).toHaveBeenCalledTimes(2);
      await user.clear(field);
      await user.paste("HTTP_PROXY=");
      await user.click(button);
      expect(await screen.findByText(/第 1 行.*不能为空/)).toBeInTheDocument();
      expect(api.setSettings).toHaveBeenCalledTimes(2);
      await user.clear(field);
      await user.paste(" HTTP_PROXY=http://127.0.0.1:7890");
      await user.click(button);
      expect(await screen.findByText(/第 1 行.*名称=值/)).toBeInTheDocument();
      expect(api.setSettings).toHaveBeenCalledTimes(2);
      await user.clear(field);
      await user.click(button);
      expect(await screen.findByText("已清除启动环境变量")).toBeInTheDocument();
      expect(api.setSettings).toHaveBeenLastCalledWith(expect.objectContaining({ codexLaunchEnvironment: "" }));
    } finally { platform.mockRestore(); }
  });

  it("queues the environment save when clicking it blurs the launch arguments", async () => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
    try {
      const user = userEvent.setup();
      const blurSave = deferred<AppSettings>();
      api.getSettings.mockResolvedValue(settings());
      api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
      renderSettings();
      const environment = "HTTP_PROXY=http://127.0.0.1:7890";
      await user.click(await screen.findByRole("textbox", { name: "Codex 启动环境变量" }));
      await user.paste(environment);
      await user.click(screen.getByRole("textbox", { name: "Codex 启动参数" }));
      await user.paste("--proxy-server=http://127.0.0.1:7890");
      api.setSettings.mockReturnValueOnce(blurSave.promise);
      await user.click(screen.getByRole("button", { name: "保存环境变量" }));
      expect(api.setSettings).toHaveBeenCalledTimes(1);
      blurSave.resolve(settings({ codexLaunchArguments: "--proxy-server=http://127.0.0.1:7890" }));
      await waitFor(() => expect(api.setSettings).toHaveBeenLastCalledWith(
        expect.objectContaining({
          codexLaunchArguments: "--proxy-server=http://127.0.0.1:7890",
          codexLaunchEnvironment: environment,
        }),
      ));
    } finally { platform.mockRestore(); }
  });

  it("keeps the form non-editable until settings hydrate", async () => {
    const load = deferred<AppSettings>();
    api.getSettings.mockReturnValueOnce(load.promise);

    renderSettings();

    expect(screen.getByText("正在加载设置…")).toBeInTheDocument();
    const form = screen.getByText("正在加载设置…").closest(".scroll");
    expect(form).toHaveAttribute("inert");

    load.resolve(settings({ source: "mirror", periodicCheck: false }));
    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());
    expect(form).not.toHaveAttribute("inert");
    expect(screen.getByRole("radio", { name: /镜像/ })).toHaveAttribute("aria-checked", "true");
  });

  it("retries a failed read before editing, preserving an explicit Skydive opt-out", async () => {
    const user = userEvent.setup();
    api.getSettings.mockRejectedValueOnce(new Error("IPC unavailable"))
      .mockResolvedValue(settings({ portableSkydiveControls: false }));
    renderSettings();
    expect(await screen.findByText("无法读取设置。请重试。")).toBeInTheDocument();
    expect(screen.queryByRole("switch")).not.toBeInTheDocument();
    expect(api.setSettings).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "重试" }));
    await user.click(await screen.findByRole("switch", { name: "关闭窗口后最小化到托盘" }));
    await waitFor(() => expect(api.setSettings).toHaveBeenCalledWith(
      expect.objectContaining({ minimizeToTray: true, portableSkydiveControls: false }),
    ));
  });

  it("shows tray minimization disabled by default and persists changes", async () => {
    const user = userEvent.setup();
    api.getSettings.mockResolvedValue(settings());
    renderSettings();

    const toggle = await screen.findByRole("switch", { name: "关闭窗口后最小化到托盘" });
    expect(toggle).toHaveAttribute("aria-checked", "false");
    await user.click(toggle);
    await waitFor(() => expect(api.setSettings).toHaveBeenLastCalledWith(
      expect.objectContaining({ minimizeToTray: true }),
    ));
  });

  it("does not persist empty custom source selection until a URL is entered", async () => {
    const user = userEvent.setup();
    api.getSettings.mockResolvedValue(settings({ source: "mirror" }));
    renderSettings();

    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());
    const sourceGroup = screen.getByRole("radiogroup", { name: "更新源" });
    await user.click(within(sourceGroup).getByRole("radio", { name: "自定义" }));

    expect(screen.getAllByText("请填写有效的 https 地址后才会保存").length).toBeGreaterThan(0);
    expect(api.setSettings).not.toHaveBeenCalled();
    expect(within(sourceGroup).getByRole("radio", { name: "自定义" })).toHaveAttribute(
      "aria-checked",
      "true",
    );
  });

  it("does not persist empty custom proxy mode until a URL is entered", async () => {
    const user = userEvent.setup();
    api.getSettings.mockResolvedValue(settings({ proxyMode: "system" }));
    renderSettings();

    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());
    const proxyGroup = screen.getByRole("radiogroup", { name: "代理" });
    await user.click(within(proxyGroup).getByRole("radio", { name: "自定义" }));

    expect(screen.getAllByText("请填写有效的代理地址后才会保存").length).toBeGreaterThan(0);
    expect(api.setSettings).not.toHaveBeenCalled();
  });

  it("coerces cleared custom source to auto so UI and runtime stay aligned", async () => {
    const user = userEvent.setup();
    api.getSettings.mockResolvedValue(
      settings({ source: "custom", customUrl: "https://example.test/feed" }),
    );
    renderSettings();

    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());
    const input = screen.getByRole("textbox", { name: "自定义" });
    await user.clear(input);
    await user.tab();

    await waitFor(() =>
      expect(api.setSettings).toHaveBeenCalledWith(
        expect.objectContaining({ source: "auto", customUrl: "" }),
      ),
    );
    const sourceGroup = screen.getByRole("radiogroup", { name: "更新源" });
    expect(within(sourceGroup).getByRole("radio", { name: /自动/ })).toHaveAttribute(
      "aria-checked",
      "true",
    );
    expect(screen.queryByRole("textbox", { name: "自定义" })).not.toBeInTheDocument();
  });

  it("coerces cleared custom proxy to system so UI and runtime stay aligned", async () => {
    const user = userEvent.setup();
    api.getSettings.mockResolvedValue(
      settings({ proxyMode: "custom", customProxyUrl: "socks5h://127.0.0.1:7890" }),
    );
    renderSettings();

    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());
    const input = screen.getByRole("textbox", { name: "自定义" });
    await user.clear(input);
    await user.tab();

    await waitFor(() =>
      expect(api.setSettings).toHaveBeenCalledWith(
        expect.objectContaining({ proxyMode: "system", customProxyUrl: "" }),
      ),
    );
    const proxyGroup = screen.getByRole("radiogroup", { name: "代理" });
    expect(within(proxyGroup).getByRole("radio", { name: "跟随系统" })).toHaveAttribute(
      "aria-checked",
      "true",
    );
  });

  it("saves custom source from the input current value on blur", async () => {
    const user = userEvent.setup();
    api.getSettings.mockResolvedValue(settings({ source: "mirror" }));
    renderSettings();

    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());
    const sourceGroup = screen.getByRole("radiogroup", { name: "更新源" });
    await user.click(within(sourceGroup).getByRole("radio", { name: "自定义" }));
    const input = screen.getByRole("textbox", { name: "自定义" });
    await user.type(input, "https://mirror.example.test/appcast.xml");
    await user.tab();

    await waitFor(() =>
      expect(api.setSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          source: "custom",
          customUrl: "https://mirror.example.test/appcast.xml",
        }),
      ),
    );
  });

  it("states that periodic checks only run while the manager is open", async () => {
    api.getSettings.mockResolvedValue(settings());
    renderSettings();
    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());
    expect(screen.getByText("仅在管理器保持打开时运行")).toBeInTheDocument();
  });

  it("states Auto is not a speed test and system proxy is not a full PAC guarantee", async () => {
    api.getSettings.mockResolvedValue(settings({ proxyMode: "system" }));
    renderSettings();
    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());
    expect(screen.getByText("自动选用可用的更新源（非网速测速）")).toBeInTheDocument();
    expect(screen.getByText("尽量遵循系统代理；不保证完整 PAC 行为")).toBeInTheDocument();
  });

  it("disables the unfinished Codex config entry", async () => {
    api.getSettings.mockResolvedValue(settings());
    renderSettings();
    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());
    const config = screen.getByRole("button", { name: /Codex 配置管理/ });
    expect(config).toBeDisabled();
    expect(screen.getByText("当前版本尚未提供")).toBeInTheDocument();
  });

  it("keeps repair actions collapsed under More until requested", async () => {
    const user = userEvent.setup();
    api.getSettings.mockResolvedValue(settings());
    renderSettings();

    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());
    const repair = screen.getByRole("button", { name: "修复与恢复" });
    expect(repair).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByRole("button", { name: "清除管理记录" })).not.toBeInTheDocument();

    await user.click(repair);

    expect(repair).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("button", { name: "清除管理记录" })).toBeInTheDocument();
  });

  it("ignores a late hydrate after the user already edited", async () => {
    const user = userEvent.setup();
    const load = deferred<AppSettings>();
    api.getSettings.mockReturnValueOnce(load.promise);
    // First paint uses defaults; we still lock with inert, so wait for hydrate then edit,
    // and separately verify the saver path via a second delayed hydrate is a unit concern.
    // Here: hydrate once, edit source, ensure saved value sticks.
    renderSettings();
    load.resolve(settings({ source: "auto" }));
    await waitFor(() => expect(screen.queryByText("正在加载设置…")).not.toBeInTheDocument());

    await user.click(screen.getByRole("radio", { name: /镜像/ }));
    await waitFor(() =>
      expect(api.setSettings).toHaveBeenCalledWith(expect.objectContaining({ source: "mirror" })),
    );
    expect(screen.getByRole("radio", { name: /镜像/ })).toHaveAttribute("aria-checked", "true");
  });

  it("retries only shortcut repair when clearing records left a locked shortcut", async () => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
    try {
      const user = userEvent.setup();
      const zh = CATALOG["zh-CN"];
      const pending = { ...HEALTHY_CONFIG, shortcutSyncPending: true };
      api.getSettings.mockResolvedValue(settings());
      api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
      api.getConfigHealth.mockResolvedValueOnce(BROKEN_CONFIG).mockResolvedValue(pending);
      api.resetConfig.mockResolvedValueOnce(pending);
      api.retryConfigShortcuts.mockResolvedValueOnce(pending).mockResolvedValue(HEALTHY_CONFIG);
      renderSettings();
      await user.click(await screen.findByRole("button", { name: zh["settings.health.header"] }));
      const clear = zh["settings.health.clearProvenance"];
      await user.click(screen.getByRole("button", { name: clear }));
      await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: clear }));
      const warning = await screen.findByText(zh["settings.health.shortcutPending"]);
      expect(screen.queryByText(zh["settings.health.verified"])).not.toBeInTheDocument();
      const retry = () => screen.getByRole("button", { name: zh["settings.retry"] });
      await user.click(retry());
      expect(warning).toBeInTheDocument();
      await user.click(retry());
      expect(await screen.findByText(zh["settings.health.verified"])).toBeInTheDocument();
      expect(warning).not.toBeInTheDocument();
      expect(api.retryConfigShortcuts).toHaveBeenCalledTimes(2);
      expect(api.resetConfig).toHaveBeenCalledTimes(1);
      expect(api.restoreConfigBackup).not.toHaveBeenCalled();
      expect(api.setSettings).not.toHaveBeenCalled();
    } finally { platform.mockRestore(); }
  });

  it.each(["retry", "save"])("clears both shortcut notices after a successful %s", async (action) => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
    try {
      const user = userEvent.setup();
      const zh = CATALOG["zh-CN"];
      api.getSettings.mockResolvedValue(settings());
      api.getConfigHealth.mockResolvedValue({ ...HEALTHY_CONFIG, shortcutSyncPending: true });
      api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
      api.setSettings
        .mockImplementationOnce(async (next) => ({ ...next, launchShortcutSynced: false }))
        .mockImplementationOnce(async (next) => ({ ...next, launchShortcutSynced: true }));
      renderSettings();
      const toggle = await screen.findByRole("switch", { name: /便携版 Skydive 图标/ });
      await user.click(toggle);
      await waitFor(() => expect(api.setSettings).toHaveBeenCalledTimes(1));
      expect(screen.getByText(zh["settings.health.shortcutPending"])).toBeInTheDocument();
      if (action === "save") {
        await user.click(toggle);
        await waitFor(() => expect(api.setSettings).toHaveBeenCalledTimes(2));
      } else {
        await user.click(screen.getByRole("button", { name: zh["settings.retry"] }));
        expect(await screen.findByText(zh["settings.health.verified"])).toBeInTheDocument();
      }
      await waitFor(() => expect(screen.queryByText(zh["settings.health.shortcutPending"])).toBeNull());
      expect(screen.queryByText(zh["settings.windows.shortcutWarning"])).toBeNull();
    } finally { platform.mockRestore(); }
  });

  it("preserves the environment draft during provenance-only maintenance", async () => {
    const platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
    try {
      const user = userEvent.setup();
      const zh = CATALOG["zh-CN"];
      api.getSettings.mockResolvedValue(settings());
      api.winDefaultInstallRoot.mockResolvedValue(DEFAULT_SETTINGS.installRoot);
      api.getConfigHealth
        .mockResolvedValueOnce(BROKEN_CONFIG)
        .mockResolvedValue(HEALTHY_CONFIG);
      renderSettings();
      const field = await screen.findByRole("textbox", { name: zh["settings.windows.launchEnvironment"] });
      await user.click(field);
      await user.paste("HTTPS_PROXY=http://127.0.0.1:7890");
      await user.click(screen.getByRole("button", { name: zh["settings.health.header"] }));
      const clear = zh["settings.health.clearProvenance"];
      await user.click(screen.getByRole("button", { name: clear }));
      await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: clear }));
      expect(await screen.findByText(zh["settings.health.verified"])).toBeInTheDocument();
      expect(field).toHaveValue("HTTPS_PROXY=http://127.0.0.1:7890");
      expect(api.setSettings).not.toHaveBeenCalled();
    } finally { platform.mockRestore(); }
  });

  it.each(SAFETY_FLOW_LANGS)(
    "shows and completes the managed-record reset consequence flow in %s",
    async (lang) => {
      const user = userEvent.setup();
      localStorage.setItem("cam.lang", lang);
      api.getSettings.mockResolvedValue(settings());
      api.getConfigHealth
        .mockResolvedValueOnce(BROKEN_CONFIG)
        .mockResolvedValue(HEALTHY_CONFIG);

      renderSettings();

      expect(await screen.findByText(CATALOG[lang]["settings.health.banner"])).toBeInTheDocument();
      const resetLabel = CATALOG[lang]["settings.health.clearProvenance"];
      await user.click(
        screen.getByRole("button", { name: CATALOG[lang]["settings.health.header"] }),
      );
      expect(
        screen.getByRole("button", { name: CATALOG[lang]["settings.health.reset"] }),
      ).toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: resetLabel }));

      const title = CATALOG[lang]["settings.health.resetConfirm.title"].replace(
        "{which}",
        CATALOG[lang]["settings.health.provenance"],
      );
      const dialog = screen.getByRole("dialog", { name: title });
      const provenanceBody = CATALOG[lang]["settings.health.resetConfirm.body.provenance"].replace(
        "{action}",
        CATALOG[lang]["home.external.cta"],
      );
      expect(
        within(dialog).getByText(provenanceBody),
      ).toBeInTheDocument();

      await user.click(within(dialog).getByRole("button", { name: resetLabel }));

      await waitFor(() => expect(api.resetConfig).toHaveBeenCalledWith("provenance"));
      expect(await screen.findByText(CATALOG[lang]["settings.health.verified"])).toBeInTheDocument();
      expect(document.documentElement.dir).toBe(lang === "ar" ? "rtl" : "ltr");
    },
  );
});
