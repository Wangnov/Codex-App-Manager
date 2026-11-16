import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { managerApi } from "../../services/managerApi";
import { CATALOG, I18nProvider } from "../i18n";
import { ThemeProvider } from "../theme";
import { About } from "./About";

vi.mock("../../services/managerApi", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../services/managerApi")>();
  return {
    ...actual,
    managerApi: {
      checkManagerUpdate: vi.fn(),
      openUrl: vi.fn(),
      openLogsDir: vi.fn(),
      getDiagnostics: vi.fn(),
    },
  };
});

const api = vi.mocked(managerApi);

function renderAbout() {
  return render(
    <ThemeProvider>
      <I18nProvider>
        <About onBack={vi.fn()} />
      </I18nProvider>
    </ThemeProvider>,
  );
}

describe("About without manager self-update", () => {
  beforeEach(() => {
    localStorage.setItem("cam.lang", "zh-CN");
    api.checkManagerUpdate.mockReset();
  });

  it("hides the self-update entry and preserves log access", async () => {
    renderAbout();
    expect(screen.queryByRole("button", { name: CATALOG["zh-CN"]["about.checkManager"] })).not.toBeInTheDocument();
    expect(api.checkManagerUpdate).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: CATALOG["zh-CN"]["about.openLogsDir"] }));
    expect(api.openLogsDir).toHaveBeenCalledOnce();
  });
});
