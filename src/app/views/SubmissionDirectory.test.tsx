import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { I18nProvider } from "../i18n";
import { submissionApi, type SubmissionEditor } from "../../services/submission";
import { SubmissionDirectory } from "./SubmissionDirectory";

vi.mock("../../services/submission", async (original) => {
  const service = await original<typeof import("../../services/submission")>();
  return { ...service, submissionApi: { ...service.submissionApi, directoryPreview: vi.fn(),
    directoryApply: vi.fn(), saveEditor: vi.fn() } };
});
const editor: SubmissionEditor = { id: 1, sourceId: 18, name: "编辑甲", email: "old@example.test",
  platform: "平台一", section: "", note: "私人记录", intakeMethod: "direct", platformNote: "公开资料" };
const open = (refresh = vi.fn(async () => {})) => render(<I18nProvider><SubmissionDirectory editors={[editor]} onRefresh={refresh} /></I18nProvider>);
beforeEach(() => {
  localStorage.setItem("cam.lang", "zh-CN");
  vi.resetAllMocks();
  vi.mocked(submissionApi.directoryPreview).mockResolvedValue({ token: "revision", checkedAt: 1780000000, unchanged: 12, changes: [
    { sourceId: 18, kind: "updated", before: editor, after: { ...editor, email: "new@example.test", intakeMethod: "contact_first" } },
    { sourceId: 25, kind: "conflict", before: null, after: { ...editor, name: "冲突编辑" } },
  ] });
});
it("requires explicit review of address and intake changes and blocks conflicts", async () => {
  const user = userEvent.setup();
  vi.mocked(submissionApi.directoryApply).mockResolvedValue({ applied: 1 });
  open();
  await user.click(screen.getByRole("button", { name: "核对平台名录" }));
  const preview = within(await screen.findByRole("region", { name: "平台变更预览" }));
  expect(preview.getByText(/old@example.test → new@example.test/)).toBeVisible();
  expect(preview.getByText(/可直接投稿 → 需先联系/)).toBeVisible();
  const changed = preview.getByRole("checkbox", { name: /编辑甲/ });
  expect(changed).not.toBeChecked();
  expect(preview.getByRole("checkbox", { name: /冲突编辑/ })).toBeDisabled();
  expect(submissionApi.directoryApply).not.toHaveBeenCalled();
  await user.click(changed);
  await user.click(preview.getByRole("button", { name: "确认变更 (1)" }));
  expect(submissionApi.directoryApply).toHaveBeenCalledWith("revision", [18]);
});
it("requires a fresh preview after a stale comparison", async () => {
  const user = userEvent.setup();
  vi.mocked(submissionApi.directoryApply).mockRejectedValue("名录已变动");
  open();
  await user.click(screen.getByRole("button", { name: "核对平台名录" }));
  await user.click(await screen.findByRole("checkbox", { name: /编辑甲/ }));
  await user.click(screen.getByRole("button", { name: "确认变更 (1)" }));
  expect(await screen.findByText(/请重新核对后选择/)).toBeVisible();
  await user.click(screen.getByRole("button", { name: "核对平台名录" }));
  expect(await screen.findByRole("checkbox", { name: /编辑甲/ })).not.toBeChecked();
});
it("preserves platform metadata when the user edits their own note", async () => {
  const user = userEvent.setup();
  open();
  await user.click(screen.getByRole("button", { name: "编辑备注" }));
  expect(screen.getByLabelText("邮箱")).toBeDisabled();
  expect(screen.getByLabelText("收稿状态")).toBeDisabled();
  const note = screen.getByLabelText("私人备注");
  await user.clear(note);
  await user.type(note, "下月联系");
  await user.click(screen.getByRole("button", { name: "保存编辑" }));
  expect(submissionApi.saveEditor).toHaveBeenCalledWith({ ...editor, note: "下月联系" });
});
