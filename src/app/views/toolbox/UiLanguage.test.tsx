import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { managerApi } from "../../../services/managerApi";
import { DEFAULT_SETTINGS } from "../../../shared/types";
import { I18nProvider } from "../../i18n";
import { navLocked } from "../../navLock";
import { UiLanguage } from "./UiLanguage";

function renderLanguage() {
  return render(
    <I18nProvider>
      <UiLanguage />
    </I18nProvider>,
  );
}

describe("Codex UI language", () => {
  beforeEach(() => {
    localStorage.setItem("cam.lang", "en");
    vi.restoreAllMocks();
    vi.spyOn(managerApi, "getSettingsStrict").mockResolvedValue({ ...DEFAULT_SETTINGS });
    vi.spyOn(managerApi, "setSettings").mockImplementation(async (settings) => settings);
    vi.spyOn(managerApi, "toolboxApplyCodexLocale").mockResolvedValue({
      mode: "official_catalog",
      locale: "zh-CN",
      translatedNodes: 0,
      catalogEntries: 0,
    });
  });

  it("cancels a pending language change without saving or restarting", async () => {
    const user = userEvent.setup();
    renderLanguage();

    await user.click(await screen.findByRole("radio", { name: "简体中文" }));
    await user.click(await screen.findByRole("button", { name: "Cancel" }));

    expect(screen.getByRole("radio", { name: "Follow system" })).toBeChecked();
    expect(managerApi.setSettings).not.toHaveBeenCalled();
    expect(managerApi.toolboxApplyCodexLocale).not.toHaveBeenCalled();
  });

  it("reapplies Chinese without rewriting settings and reports a ready but unused supplement", async () => {
    const user = userEvent.setup();
    localStorage.setItem("cam.lang", "zh-CN");
    vi.mocked(managerApi.getSettingsStrict).mockResolvedValue({ ...DEFAULT_SETTINGS, codexLocale: "zh-CN" });
    vi.mocked(managerApi.toolboxApplyCodexLocale).mockResolvedValue({
      mode: "official_supplemented", locale: "zh-CN", translatedNodes: 0, catalogEntries: 301,
    });
    renderLanguage();

    await user.click(await screen.findByRole("button", { name: "重启 Codex 并重新应用汉化" }));
    await user.click(await screen.findByRole("button", { name: "立即重启" }));

    expect(managerApi.toolboxApplyCodexLocale).toHaveBeenCalledWith(true, "zh-CN");
    expect(managerApi.setSettings).not.toHaveBeenCalled();
    expect(await screen.findByText(/官方简体中文已加载，补译词库已就绪（301 条）/)).toBeInTheDocument();
    expect(screen.queryByText(/已补译/)).not.toBeInTheDocument();
  });

  it("keeps the current language until verification, then reports actual matches", async () => {
    const user = userEvent.setup();
    let verify!: () => void;
    const verified = new Promise<void>((resolve) => { verify = resolve; });
    vi.mocked(managerApi.toolboxApplyCodexLocale).mockImplementationOnce(async () => {
      await verified;
      return {
        mode: "official_supplemented", locale: "zh-CN", translatedNodes: 7, catalogEntries: 301,
      };
    });
    renderLanguage();

    await user.click(await screen.findByRole("radio", { name: "简体中文" }));
    expect(managerApi.setSettings).not.toHaveBeenCalled();
    await user.click(await screen.findByRole("button", { name: "Restart now" }));
    expect(managerApi.getSettingsStrict).toHaveBeenCalledTimes(1);
    expect(managerApi.setSettings).not.toHaveBeenCalled();
    expect(managerApi.toolboxApplyCodexLocale).toHaveBeenCalledWith(true, "zh-CN");
    expect(screen.getByRole("radio", { name: "Follow system" })).toBeChecked();
    expect(screen.getByRole("radio", { name: "简体中文" })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Applying and verifying/ })).toBeDisabled();
    expect(navLocked()).toBe(true);

    verify();
    expect(await screen.findByText(/Additional items translated in this view: 7. Dictionary entries: 301/)).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: "简体中文" })).toBeChecked();
    expect(navLocked()).toBe(false);
  });

  it("allows retrying a failed load, then keeps the previous preference when applying fails", async () => {
    const user = userEvent.setup();
    vi.mocked(managerApi.getSettingsStrict).mockRejectedValueOnce(new Error("read failed"));
    vi.mocked(managerApi.toolboxApplyCodexLocale).mockRejectedValueOnce(new Error("apply failed"));
    renderLanguage();

    await user.click(await screen.findByRole("button", { name: "Try again" }));
    await user.click(screen.getByRole("radio", { name: "简体中文" }));
    await user.click(await screen.findByRole("button", { name: "Restart now" }));

    expect(await screen.findByText(/Codex UI language could not be applied or verified/)).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: "Follow system" })).toBeChecked();
    expect(screen.getByRole("radio", { name: "简体中文" })).toBeEnabled();
    expect(managerApi.setSettings).not.toHaveBeenCalled();
    expect(navLocked()).toBe(false);
  });

  it("applies Simplified Chinese through the verified locale command", async () => {
    const user = userEvent.setup();
    renderLanguage();

    await user.click(await screen.findByRole("radio", { name: "简体中文" }));
    await user.click(await screen.findByRole("button", { name: "Restart now" }));

    expect(managerApi.toolboxApplyCodexLocale).toHaveBeenCalledWith(true, "zh-CN");
    expect(
      await screen.findByText("Codex is using its official Simplified Chinese catalog."),
    ).toBeInTheDocument();
  });

  it("reports the verified compatibility runtime and translated node count", async () => {
    const user = userEvent.setup();
    vi.mocked(managerApi.toolboxApplyCodexLocale).mockResolvedValue({
      mode: "compatibility_runtime",
      locale: "zh-CN",
      translatedNodes: 12,
      catalogEntries: 130,
    });
    renderLanguage();

    await user.click(await screen.findByRole("radio", { name: "简体中文" }));
    await user.click(await screen.findByRole("button", { name: "Restart now" }));

    expect(
      await screen.findByText(
        "Compatibility mode. Items translated in this view: 12. Dictionary entries: 130.",
      ),
    ).toBeInTheDocument();
  });

  it("does not report success when renderer verification fails", async () => {
    const user = userEvent.setup();
    vi.mocked(managerApi.toolboxApplyCodexLocale).mockRejectedValue({
      code: "codex_locale_zero_translated_ui",
    });
    renderLanguage();

    await user.click(await screen.findByRole("radio", { name: "简体中文" }));
    await user.click(await screen.findByRole("button", { name: "Restart now" }));

    expect(
      await screen.findByText(/did not translate any visible Codex UI/),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("Codex is using its official Simplified Chinese catalog."),
    ).not.toBeInTheDocument();
  });

  it.each([null, "zh-CN"] as const)("offers a confirmed menu-only restart after switching from %s fails", async (codexLocale) => {
    const user = userEvent.setup();
    vi.mocked(managerApi.getSettingsStrict).mockResolvedValue({ ...DEFAULT_SETTINGS, codexLocale });
    vi.mocked(managerApi.toolboxApplyCodexLocale).mockRejectedValueOnce({ code: "codex_locale_apply_failed" });
    const restart = vi.spyOn(managerApi, "toolboxForceRestartCodex").mockResolvedValue(undefined);
    renderLanguage();

    await user.click(await screen.findByRole("radio", { name: codexLocale ? "Follow system" : "简体中文" }));
    await user.click(await screen.findByRole("button", { name: "Restart now" }));
    const restore = await screen.findByRole("button", { name: "Restore menu language" });
    await user.click(restore);
    await user.click(await screen.findByRole("button", { name: "Cancel" }));
    expect(restart).not.toHaveBeenCalled();
    await user.click(restore);
    await user.click(await screen.findByRole("button", { name: "Restart now" }));
    expect(await screen.findByText(/restarted with the saved menu language/)).toBeInTheDocument();
    expect(restart).toHaveBeenCalledExactlyOnceWith(true);
    expect(managerApi.toolboxApplyCodexLocale).toHaveBeenCalledTimes(1);
    expect(managerApi.setSettings).not.toHaveBeenCalled();
    expect(screen.getByRole("radio", { name: codexLocale ? "简体中文" : "Follow system" })).toBeChecked();
  });

  it("keeps the interface language warning after menu recovery until a verified apply", async () => {
    const user = userEvent.setup();
    localStorage.setItem("cam.lang", "zh-CN");
    vi.mocked(managerApi.toolboxApplyCodexLocale).mockRejectedValueOnce({ code: "codex_locale_rollback_failed" });
    vi.spyOn(managerApi, "toolboxForceRestartCodex").mockResolvedValue(undefined);
    renderLanguage();

    await user.click(await screen.findByRole("radio", { name: "简体中文" }));
    await user.click(await screen.findByRole("button", { name: "立即重启" }));
    const reminder = /未能恢复原来的 Codex 界面语言.*设置 → 常规 → 语言/;
    expect(await screen.findByText(reminder)).toBeInTheDocument();
    expect(screen.queryByText(/重启后可恢复/)).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "恢复菜单语言" }));
    await user.click(await screen.findByRole("button", { name: "立即重启" }));
    expect(await screen.findByText(/已按保存的菜单语言重启/)).toBeInTheDocument();
    expect(screen.getByText(reminder)).toBeInTheDocument();

    await user.click(screen.getByRole("radio", { name: "简体中文" }));
    await user.click(await screen.findByRole("button", { name: "立即重启" }));
    expect(await screen.findByText(/正在使用官方简体中文语言包/)).toBeInTheDocument();
    expect(screen.queryByText(reminder)).not.toBeInTheDocument();
  });

  it("does not offer menu recovery when another operation blocked the restart", async () => {
    const user = userEvent.setup();
    vi.mocked(managerApi.toolboxApplyCodexLocale).mockRejectedValueOnce({ code: "alignment_busy" });
    renderLanguage();
    await user.click(await screen.findByRole("radio", { name: "简体中文" }));
    await user.click(await screen.findByRole("button", { name: "Restart now" }));
    expect(await screen.findByText(/Another protected Codex operation/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Restore menu language" })).not.toBeInTheDocument();
  });

  it("keeps Chinese selected if the result does not match the confirmed request", async () => {
    const user = userEvent.setup();
    vi.mocked(managerApi.getSettingsStrict).mockResolvedValue({ ...DEFAULT_SETTINGS, codexLocale: "zh-CN" });
    renderLanguage();

    await user.click(await screen.findByRole("radio", { name: "Follow system" }));
    await user.click(await screen.findByRole("button", { name: "Restart now" }));

    expect(await screen.findByText(/did not preserve the requested language setting/)).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: "简体中文" })).toBeChecked();
    expect(managerApi.setSettings).not.toHaveBeenCalled();
    expect(navLocked()).toBe(false);
  });

  it("applies the system default through the same verified command", async () => {
    const user = userEvent.setup();
    vi.mocked(managerApi.toolboxApplyCodexLocale).mockResolvedValue({
      mode: "system_default",
      locale: null,
      translatedNodes: 0,
      catalogEntries: 0,
    });
    vi.mocked(managerApi.getSettingsStrict).mockResolvedValue({
      ...DEFAULT_SETTINGS,
      codexLocale: "zh-CN",
    });
    renderLanguage();

    await user.click(await screen.findByRole("radio", { name: "Follow system" }));
    expect(managerApi.setSettings).not.toHaveBeenCalled();
    await user.click(await screen.findByRole("button", { name: "Restart now" }));

    expect(managerApi.setSettings).not.toHaveBeenCalled();
    expect(managerApi.toolboxApplyCodexLocale).toHaveBeenCalledWith(true, null);
    expect(await screen.findByText("Codex is following the system language.")).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: "Follow system" })).toBeChecked();
  });
});
