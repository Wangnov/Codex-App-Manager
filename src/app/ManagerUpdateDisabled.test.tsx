import { act, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { managerApi } from "../services/managerApi";
import { DEFAULT_SETTINGS } from "../shared/types";
import { I18nProvider } from "./i18n";
import { ManagerUpdatePrompt, useManagerUpdatePrompt } from "./ManagerUpdatePrompt";

afterEach(() => { vi.restoreAllMocks(); vi.useRealTimers(); });

it("never checks or subscribes to self-updates on startup, refresh, or a timer", async () => {
  vi.useFakeTimers();
  vi.spyOn(managerApi, "getSettingsStrict").mockResolvedValue({ ...DEFAULT_SETTINGS, checkOnStartup: true, periodicCheck: true });
  const check = vi.spyOn(managerApi, "checkManagerUpdate").mockResolvedValue({ kind: "none" });
  const runtime = vi.spyOn(managerApi, "onManagerUpdateRuntime").mockResolvedValue(() => {});
  function Host() {
    const controller = useManagerUpdatePrompt();
    return <><button onClick={controller.refresh}>refresh</button><ManagerUpdatePrompt {...controller} /></>;
  }
  render(<I18nProvider><Host /></I18nProvider>);
  await act(async () => { screen.getByText("refresh").click(); await vi.advanceTimersByTimeAsync(3_600_000); });
  expect(check).not.toHaveBeenCalled();
  expect(runtime).not.toHaveBeenCalled();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});
