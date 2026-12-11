import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { LegacyAppearanceRecovery } from "./LegacyAppearanceRecovery";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: vi.fn() }));
vi.mock("../i18n", () => ({ useI18n: () => ({ lang: "zh" }) }));

it("distinguishes a read failure from a missing backup and copies only the chosen field", async () => {
  const api = vi.mocked(invoke);
  api.mockRejectedValueOnce(new Error("unreadable")).mockResolvedValueOnce({
    configPath: "E:/test/config.toml",
    fields: [
      { key: "appearanceTheme", current: "appearanceTheme = \"dark\"", original: "appearanceTheme = \"light\"" },
      { key: "appearanceDarkCodeThemeId", current: null, original: "appearanceDarkCodeThemeId = \"night\"" },
    ],
  });
  const user = userEvent.setup();
  const { unmount } = render(<LegacyAppearanceRecovery />);
  await user.click(await screen.findByRole("button", { name: "重新读取" }));
  await user.click(await screen.findByText("查看旧版外观备份"));
  const field = screen.getByText("appearanceDarkCodeThemeId");
  await user.click(field);
  await user.click(within(field.closest("details")!).getByRole("button", { name: "复制备份值" }));
  expect(await navigator.clipboard.readText()).toBe("appearanceDarkCodeThemeId = \"night\"");
  expect(api.mock.calls.map(([command]) => command)).toEqual(["legacy_appearance_preview", "legacy_appearance_preview"]);
  unmount();
  let finish!: (result: null) => void;
  api.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  const empty = render(<LegacyAppearanceRecovery />);
  await act(async () => { finish(null); });
  expect(empty.container).toBeEmptyDOMElement();
});
