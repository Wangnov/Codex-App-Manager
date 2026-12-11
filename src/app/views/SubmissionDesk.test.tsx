import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { managerApi } from "../../services/managerApi";
import { BRAND } from "../brand";
import { I18nProvider } from "../i18n";
import { SubmissionDesk } from "./SubmissionDesk";

vi.mock("../../services/managerApi", () => ({
  managerApi: { openSubmissionDesk: vi.fn(), openUrl: vi.fn() },
}));

beforeEach(() => {
  vi.resetAllMocks();
  localStorage.setItem("cam.lang", "zh-CN");
});

it("opens the native submission desk and keeps the browser directed to the same workspace on failure", async () => {
  const user = userEvent.setup();
  vi.mocked(managerApi.openSubmissionDesk).mockRejectedValueOnce(new Error("offline"));
  vi.mocked(managerApi.openUrl).mockResolvedValue();
  render(<I18nProvider><SubmissionDesk /></I18nProvider>);

  await user.click(screen.getByRole("button", { name: "打开投稿工作台" }));
  expect(managerApi.openSubmissionDesk).toHaveBeenCalledOnce();
  expect(await screen.findByRole("alert")).toHaveTextContent("未能打开投稿窗口");
  await user.click(screen.getByRole("button", { name: "在浏览器中打开" }));
  expect(managerApi.openUrl).toHaveBeenCalledWith(new URL("/studio/submission", BRAND.sites.service).href);
  expect(screen.queryByRole("alert")).toBeNull();
});
