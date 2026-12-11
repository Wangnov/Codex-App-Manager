import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { App } from "./App";

vi.mock("./windowMode", () => ({
  WindowModeProvider: ({ children }: { children: ReactNode }) => children,
  useWindowModeOptional: () => ({
    mode: "expanded",
    switching: false,
    setMode: vi.fn(),
  }),
}));

vi.mock("./components", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./components")>();
  return { ...actual, QuitConfirm: () => null };
});

vi.mock("./views/Home", () => ({ Home: ({ onOpenTraeConfig }: { onOpenTraeConfig: () => void }) =>
  <main>Home view<button onClick={onOpenTraeConfig}>Configure TRAE</button></main> }));
vi.mock("./views/Settings", () => ({ Settings: () => <main>Settings view</main> }));
vi.mock("./views/About", () => ({ About: () => null }));
vi.mock("./views/Uninstall", () => ({ Uninstall: () => null }));
vi.mock("./views/CodexConfig", () => ({ CodexConfig: ({ initialDestination }: { initialDestination?: string }) =>
  <main data-initial-destination={initialDestination}>Config view</main> }));
vi.mock("./views/Toolbox", () => ({ Toolbox: ({ openTool }: { openTool?: string }) => <main data-tool={openTool}>Toolbox view</main> }));

describe("App API configuration route", () => {
  beforeEach(() => {
    localStorage.setItem("cam.lang", "en");
  });

  it("keeps the config rail item active while the config view is open", async () => {
    const user = userEvent.setup();
    render(<App />);

    const config = screen.getByRole("button", { name: "API configuration" });
    await user.click(config);

    expect(config).toHaveAttribute("aria-current", "page");
    expect(screen.getByText("Config view")).toBeInTheDocument();
  });

  it("opens the TRAE configuration destination from its installation page", async () => {
    render(<App />);
    await userEvent.setup().click(screen.getByRole("button", { name: "Configure TRAE" }));
    expect(screen.getByText("Config view")).toHaveAttribute("data-initial-destination", "traecode");
    expect(screen.getByRole("button", { name: "API configuration" })).toHaveAttribute("aria-current", "page");
  });

  it("keeps the Toolbox rail item active while the Toolbox view is open", async () => {
    const user = userEvent.setup();
    render(<App />);

    const toolbox = screen.getByRole("button", { name: "Toolbox" });
    await user.click(toolbox);

    expect(toolbox).toHaveAttribute("aria-current", "page");
    expect(screen.getByText("Toolbox view")).toBeInTheDocument();
  });

  it("opens the submission desk directly from the navigation rail", async () => {
    render(<App />);
    const entry = screen.getByRole("button", { name: "Submission desk" });
    await userEvent.setup().click(entry);
    expect(entry).toHaveAttribute("aria-current", "page");
    expect(screen.getByText("Toolbox view")).toHaveAttribute("data-tool", "submission");
  });
});
