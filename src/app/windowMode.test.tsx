import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { NavBar, TopBar } from "./components";
import { I18nProvider } from "./i18n";
import { acquireNavLock } from "./navLock";
import { Rail, type RailSection } from "./Rail";
import { ThemeProvider } from "./theme";
import { WindowModeProvider } from "./windowMode";

const frame = vi.hoisted(() => ({
  toggleMaximize: vi.fn(),
  minimize: vi.fn(),
  close: vi.fn(),
  startDragging: vi.fn(),
}));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => frame }));

function Workspace() {
  const [section, setSection] = useState<RailSection>("home");
  return (
    <ThemeProvider>
      <I18nProvider>
        <WindowModeProvider>
          <Rail section={section} onNavigate={setSection} />
          {section === "home"
            ? <TopBar />
            : <NavBar title={section} onBack={() => setSection("home")} />}
        </WindowModeProvider>
      </I18nProvider>
    </ThemeProvider>
  );
}

describe("desktop workspace", () => {
  beforeEach(() => {
    localStorage.setItem("cam.lang", "en");
    vi.clearAllMocks();
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    localStorage.removeItem("cam.windowSize.expanded");
  });

  it("shows navigation immediately even with a legacy saved size", () => {
    localStorage.setItem("cam.windowSize.expanded", '{"width":1920,"height":1080}');
    document.documentElement.dataset.windowMode = "compact";
    const read = vi.spyOn(Storage.prototype, "getItem");
    try {
      render(<Workspace />);
      expect(read).not.toHaveBeenCalledWith("cam.windowSize.expanded");
      expect(document.documentElement.dataset.windowMode).toBe("expanded");
      expect(within(screen.getByRole("navigation")).getAllByRole("button")).toHaveLength(6);
      expect(screen.queryByRole("button", { name: /(?:expand|collapse) workspace/i })).toBeNull();
    } finally {
      read.mockRestore();
    }
  });

  it("keeps navigation visible across pages and marks the selected page", () => {
    render(<Workspace />);
    const settings = screen.getByRole("button", { name: "Settings" });
    fireEvent.click(settings);
    expect(settings).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("button", { name: /back/i })).toBeVisible();
    expect(screen.queryByRole("button", { name: /(?:expand|collapse) workspace/i })).toBeNull();
  });

  it("locks navigation during operations while leaving native window controls available", () => {
    render(<Workspace />);
    let release!: () => void;
    act(() => { release = acquireNavLock(); });
    const buttons = within(screen.getByRole("navigation")).getAllByRole("button");
    try {
      buttons.forEach((button) => expect(button).toBeDisabled());
      expect(screen.getByTitle("Maximize")).toBeEnabled();
    } finally {
      act(release);
    }
    buttons.forEach((button) => expect(button).toBeEnabled());
  });

  it("supports native window controls and title-bar double-click from either page", () => {
    render(<Workspace />);
    vi.stubGlobal("__TAURI_INTERNALS__", {});
    for (const section of ["Home", "Settings"]) {
      fireEvent.click(screen.getByRole("button", { name: section }));
      fireEvent.click(screen.getByTitle("Minimize"));
      fireEvent.click(screen.getByTitle("Maximize"));
      fireEvent.click(screen.getByTitle("Close"));
      const bar = screen.getByTitle("Maximize").closest("[data-app-drag]");
      expect(bar).toBeInstanceOf(HTMLElement);
      fireEvent.mouseDown(bar!, { detail: 2, button: 0 });
    }
    expect(frame.minimize).toHaveBeenCalledTimes(2);
    expect(frame.toggleMaximize).toHaveBeenCalledTimes(4);
    expect(frame.close).toHaveBeenCalledTimes(2);
  });
});
