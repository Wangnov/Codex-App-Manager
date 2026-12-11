import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { I18nProvider } from "../i18n";
import { submissionBatches } from "../../services/submissionBatches";
import type { SubmissionDelivery } from "../../services/submission";
import { SubmissionHistory } from "./SubmissionHistory";

const original = { id: 13, batchId: "job", draftId: 3, title: "暮色", subject: "请审阅", recipientName: "编辑",
  recipientEmail: "one@example.test", status: "failed", detail: "连接失败", createdAt: 1710000000, note: "",
  nextDate: "", sender: "writer@example.test", acceptedAt: null, errorKind: "", hasSnapshot: true };
function open(rows: SubmissionDelivery[], canResume = true) {
  localStorage.setItem("cam.lang", "zh-CN");
  const actions = { onRefresh: vi.fn().mockResolvedValue(undefined), onRetryDraft: vi.fn(), onRetryBatch: vi.fn(),
    onResumeBatch: vi.fn(), activeBatchId: null, canResume };
  render(<I18nProvider><SubmissionHistory deliveries={rows} {...actions} /></I18nProvider>);
  return actions;
}
afterEach(() => vi.restoreAllMocks());

it("groups recipients, opens the frozen original, and can only retry a confirmed failure", async () => {
  const user = userEvent.setup();
  vi.spyOn(submissionBatches, "snapshot").mockResolvedValue({ batchId: "job", title: "暮色", sender: original.sender,
    subject: "原始邮件", body: "存档正文", attachments: [{ name: "章节.txt", id: 12, mime: "text/plain", size: 14 }] });
  const actions = open([original, { ...original, id: 22, status: "uncertain", recipientEmail: "two@example.test" }]);
  expect(screen.getAllByRole("heading", { name: "暮色" })).toHaveLength(1);
  await user.click(screen.getByRole("button", { name: "查看投递原文和附件" }));
  expect(await screen.findByText("存档正文")).toBeVisible();
  expect(screen.getByText(/章节.txt/)).toBeVisible();
  await user.click(screen.getByRole("button", { name: "查看收件人 (2)" }));
  expect(screen.queryByRole("checkbox", { name: /two@example/ })).toBeNull();
  await user.click(screen.getByRole("checkbox", { name: "全选当前失败收件人" }));
  await user.click(screen.getByRole("button", { name: "创建重投稿 (1)" }));
  expect(actions.onRetryBatch).toHaveBeenCalledWith("job", [13]);
});

it("shows due and overdue records by the local calendar date", async () => {
  const user = userEvent.setup();
  const today = new Date();
  const date = [today.getFullYear(), String(today.getMonth() + 1).padStart(2, "0"), String(today.getDate()).padStart(2, "0")].join("-");
  open([{ ...original, nextDate: date }, { ...original, id: 22, batchId: "old", nextDate: "2000-01-01", title: "昨天的稿" }]);
  await user.selectOptions(screen.getByLabelText("跟进日期"), "overdue");
  expect(screen.queryByRole("heading", { name: "暮色" })).toBeNull();
  expect(screen.getByRole("heading", { name: "昨天的稿" })).toBeVisible();
  await user.selectOptions(screen.getByLabelText("跟进日期"), "today");
  expect(screen.getByRole("heading", { name: "暮色" })).toBeVisible();
  expect(screen.queryByRole("heading", { name: "昨天的稿" })).toBeNull();
});

it("shows a persisted pause after reopening and allows explicit cancellation", async () => {
  const user = userEvent.setup();
  const cancel = vi.spyOn(submissionBatches, "cancel").mockResolvedValue();
  const actions = open([{ ...original, status: "paused", detail: "程序退出，等待恢复" }]);
  expect(screen.getByText("程序退出，等待恢复")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "继续剩余投递 (1)" }));
  expect(actions.onResumeBatch).toHaveBeenCalledWith("job");
  await user.click(screen.getByRole("button", { name: "取消剩余投递" }));
  expect(cancel).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "确认取消剩余邮件" }));
  expect(cancel).toHaveBeenCalledWith("job");
  expect(actions.onRefresh).toHaveBeenCalledOnce();
});

it("keeps resume disabled until batch ownership has been verified", async () => {
  const actions = open([{ ...original, status: "paused" }], false);
  const resume = screen.getByRole("button", { name: "继续剩余投递 (1)" });
  expect(resume).toBeDisabled();
  await userEvent.click(resume);
  expect(actions.onResumeBatch).not.toHaveBeenCalled();
});
