import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { describe, expect, it } from "vitest";

import { NavBar, TopBar } from "./components";
import { useI18n, I18nProvider } from "./i18n";
import { acquireNavLock } from "./navLock";
import { Rail, type RailSection } from "./Rail";
import { ThemeProvider } from "./theme";
import { WindowModeProvider } from "./windowMode";

// The full chrome a mode switch touches: the TopBar (owns the expand control)
// plus the Rail (owns collapse + navigation). jsdom has no Tauri runtime, so
// switches exercise the browser-fallback path: CSS/dataset only, no native
// resize — exactly what the browser preview does.
function Harness() {
  const [section, setSection] = useState<RailSection>("home");
  return (
    <ThemeProvider>
      <I18nProvider>
        <WindowModeProvider>
          <Rail section={section} onNavigate={setSection} />
          <div data-view="home" style={{ display: section === "home" ? "contents" : "none" }}>
            <TopBar>
              <button data-page-focus onClick={() => setSection("settings")}>Home settings</button>
            </TopBar>
          </div>
          {section !== "home" ? (
            <div data-view={section}>
              <NavBar title={section} onBack={() => setSection("home")} />
            </div>
          ) : null}
          <ActiveSection section={section} />
        </WindowModeProvider>
      </I18nProvider>
    </ThemeProvider>
  );
}

function ActiveSection({ section }: { section: RailSection }) {
  return <output data-testid="active-section">{section}</output>;
}

// Chrome that reacts to the window mode must also survive *without* the
// provider (isolated component renders elsewhere in the suite).
function Bare() {
  return (
    <ThemeProvider>
      <I18nProvider>
        <TopBar />
        <Rail section="home" onNavigate={() => undefined} />
      </I18nProvider>
    </ThemeProvider>
  );
}

async function expand() {
  fireEvent.click(screen.getByTitle(/expand workspace/i));
  await waitFor(() =>
    expect(document.documentElement.dataset.windowMode).toBe("expanded"),
  );
}

async function collapse() {
  fireEvent.click(screen.getByRole("button", { name: /collapse workspace/i }));
  await waitFor(() =>
    expect(document.documentElement.dataset.windowMode).toBe("compact"),
  );
}

describe("window modes", () => {
  it("starts expanded: mode stamped on <html>, rail shown, collapse offered", () => {
    render(<Harness />);
    expect(document.documentElement.dataset.windowMode).toBe("expanded");
    expect(screen.getByRole("navigation")).toBeInTheDocument();
    expect(screen.queryByTitle(/expand workspace/i)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: /collapse workspace/i })).toBeInTheDocument();
  });

  it("collapse hides the rail and re-expansion restores it with size memory", async () => {
    render(<Harness />);
    await collapse();
    expect(screen.queryByRole("navigation")).not.toBeInTheDocument();
    await expand();
    expect(screen.getByRole("navigation")).toBeInTheDocument();
    // The echoed (browser-fallback default) size is persisted for next time.
    expect(JSON.parse(localStorage.getItem("cam.windowSize.expanded") ?? "null")).toEqual({
      width: 1440,
      height: 900,
    });
  });

  it("rail navigation reports sections and marks the active one", async () => {
    render(<Harness />);
    const settings = screen.getByRole("button", { name: /^settings$/i });
    fireEvent.click(settings);
    expect(screen.getByTestId("active-section")).toHaveTextContent("settings");
    expect(settings).toHaveAttribute("aria-current", "page");
  });

  it("rail collapse returns to compact and removes the rail", async () => {
    render(<Harness />);
    await collapse();
    expect(screen.queryByRole("navigation")).not.toBeInTheDocument();
  });

  it("renders no mode chrome without a provider", () => {
    render(<Bare />);
    expect(screen.queryByTitle(/expand workspace/i)).not.toBeInTheDocument();
    expect(screen.queryByRole("navigation")).not.toBeInTheDocument();
  });

  it("restores focus to the visible page when collapsing from settings", async () => {
    render(<Harness />);
    fireEvent.click(screen.getByRole("button", { name: /^settings$/i }));
    fireEvent.click(screen.getByRole("button", { name: /collapse workspace/i }));

    await waitFor(() => expect(screen.queryByRole("navigation")).not.toBeInTheDocument());
    await waitFor(() => expect(screen.getByRole("button", { name: /back/i })).toHaveFocus());
  });

  it("nav lock disables rail navigation but not collapse", async () => {
    render(<Harness />);
    // An in-flight operation (ProgressScreen) takes the lock — the rail's
    // exits must close so no concurrent operation can start, while collapsing
    // the window (shape only, view untouched) stays available.
    const release = acquireNavLock();
    try {
      await waitFor(() =>
        expect(screen.getByRole("button", { name: /^home$/i })).toBeDisabled(),
      );
      expect(screen.getByRole("button", { name: /^settings$/i })).toBeDisabled();
      expect(screen.getByRole("button", { name: /collapse workspace/i })).toBeEnabled();
    } finally {
      release();
    }
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /^home$/i })).toBeEnabled(),
    );
  });
});

// Guard the i18n contract: TopBar itself resolves the tooltip through t(), so
// a missing key would render the raw key string.
function Tooltip() {
  const { t } = useI18n();
  return <span>{t("nav.expand")}</span>;
}

describe("window mode copy", () => {
  it("resolves nav.expand", () => {
    render(
      <ThemeProvider>
        <I18nProvider>
          <Tooltip />
        </I18nProvider>
      </ThemeProvider>,
    );
    expect(screen.getByText(/expand workspace/i)).toBeInTheDocument();
  });
});
