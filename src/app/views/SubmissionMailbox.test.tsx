import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { I18nProvider } from "../i18n";
import { SubmissionMailbox } from "./SubmissionMailbox";

vi.mock("@tauri-apps/api/core", async (actual) => ({ ...await actual<typeof import("@tauri-apps/api/core")>(), invoke: vi.fn() }));

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(invoke).mockResolvedValue(null);
  localStorage.setItem("cam.lang", "zh-CN");
});

it("fills provider settings by address and preserves a manually entered host", async () => {
  const user = userEvent.setup();
  render(<I18nProvider><SubmissionMailbox /></I18nProvider>);
  const email = await screen.findByLabelText("邮箱地址");
  await user.type(email, "writer@163.com");
  const host = screen.getByLabelText("SMTP 主机");
  expect(host).toHaveValue("smtp.163.com");
  expect(screen.getByLabelText("SMTP 登录名")).toHaveValue("writer@163.com");
  await user.clear(email);
  await user.type(email, "writer@company.test");
  expect(host).toHaveValue("");
  await user.type(host, "relay.company.test");
  await user.clear(email);
  await user.type(email, "writer@qq.com");
  expect(host).toHaveValue("relay.company.test");
});

it("sends a test only after confirmation and binds it to the saved mailbox", async () => {
  vi.mocked(invoke).mockImplementation(async (cmd) => cmd === "submission_mailbox_get" ? {
    email: "author@example.test", fromName: "Writer", host: "smtp.example.test", port: 465,
    username: "author@example.test", security: "tls", intervalSeconds: 3,
  } : null);
  const user = userEvent.setup();
  render(<I18nProvider><SubmissionMailbox /></I18nProvider>);
  await user.click(await screen.findByRole("button", { name: "给自己发测试邮件" }));
  expect(screen.getByText(/将发送一封测试邮件到 author@example.test/)).toBeVisible();
  expect(invoke).not.toHaveBeenCalledWith("submission_mailbox_send_self_test", expect.anything());
  await user.click(screen.getByRole("button", { name: "确认试发" }));
  expect(invoke).toHaveBeenCalledWith("submission_mailbox_send_self_test", { expectedSender: "author@example.test" });
});
