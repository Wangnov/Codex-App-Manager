import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { I18nProvider } from "../i18n";
import { navLocked } from "../navLock";
import { submissionApi, type SubmissionDraft, type SubmissionEditor } from "../../services/submission";
import { SubmissionDesk } from "./SubmissionDesk";
import { emptySubmissionDraft } from "./useSubmissionDraft";

vi.mock("@tauri-apps/api/core", async (actual) => ({ ...await actual<typeof import("@tauri-apps/api/core")>(), invoke: vi.fn() }));
vi.mock("../../services/submission", async (actual) => {
  const api = await actual<typeof import("../../services/submission")>();
  return { ...api, submissionApi: { ...api.submissionApi, workspace: vi.fn(), saveDraft: vi.fn() } };
});
const editors: SubmissionEditor[] = [{ id: 7, name: "林编辑", email: "editor@example.test", note: "", platform: "测试", section: "" }];
const record = { id: 13, batchId: "older", draftId: 3, title: "旧稿", subject: "投稿", recipientName: "林编辑",
  recipientEmail: "editor@example.test", status: "failed", detail: "", createdAt: 1750000000, note: "", nextDate: "" };
let drafts: SubmissionDraft[];

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(invoke).mockResolvedValue(null);
  drafts = [];
  localStorage.setItem("cam.lang", "zh-CN");
  vi.mocked(submissionApi.workspace).mockImplementation(async () => ({ drafts: [...drafts], editors, deliveries: [] }));
  vi.mocked(submissionApi.saveDraft).mockImplementation(async (draft, files) => {
    const saved = { ...draft, id: draft.id ?? 1, revision: draft.revision + 1, updatedAt: 1750000000,
      attachments: [...draft.attachments, ...files.map((f, i) => ({ id: i + 1, name: f.name, mime: f.mime, size: 4 }))] };
    drafts = [saved, ...drafts.filter((d) => d.id !== saved.id)];
    return saved;
  });
});
function open() { return render(<I18nProvider><SubmissionDesk /></I18nProvider>); }

it("finds a draft by pen name, restores the automatic subject and clears the filter for a new message", async () => {
  const user = userEvent.setup();
  drafts = [
    { ...emptySubmissionDraft(), id: 4, revision: 1, title: "来信", penName: "秋山" },
    { ...emptySubmissionDraft(), id: 5, revision: 1, title: "海岛", penName: "海风", subject: "手填主题" },
  ];
  open();
  const search = await screen.findByRole("searchbox", { name: "搜索本地草稿" });
  await user.type(search, "海风");
  expect(screen.queryByRole("button", { name: /来信/ })).toBeNull();
  expect(screen.queryByRole("button", { name: "删除草稿" })).toBeNull();
  await user.click(screen.getByRole("button", { name: /海岛/ }));
  await user.click(await screen.findByRole("button", { name: "删除草稿" }));
  expect(screen.getByRole("group", { name: "确认删除草稿" })).toHaveTextContent("海岛");
  await user.click(screen.getByRole("button", { name: "取消" }));
  await user.click(await screen.findByRole("button", { name: "恢复自动主题" }));
  expect(screen.getByLabelText("邮件主题")).toHaveAttribute("placeholder", "投稿《海岛》 · 海风");
  await user.click(screen.getByRole("button", { name: "新建邮件" }));
  expect(search).toHaveValue("");
  expect(screen.getByRole("button", { name: /来信/ })).toBeVisible();
});

it("can exclude a recent submission and test the saved manuscript without sending to an editor", async () => {
  drafts = [{ ...emptySubmissionDraft(), id: 8, revision: 1, title: "旧稿", subject: "我的投稿", body: "样章", recipientIds: [7] }];
  vi.mocked(submissionApi.workspace).mockImplementation(async () => ({
    drafts, editors, deliveries: [{ ...record, status: "sent", acceptedAt: Math.floor(Date.now() / 1000) - 86400 }],
  }));
  vi.mocked(invoke).mockImplementation(async (cmd) => cmd === "submission_mailbox_get" ? { email: "author@example.test" } : null);
  const user = userEvent.setup();
  open();
  await user.click(await screen.findByRole("button", { name: "预览投递" }));
  expect(await screen.findByRole("heading", { name: "投递前请核对" })).toBeVisible();
  expect(screen.queryByRole("button", { name: "新建邮件" })).toBeNull();
  await user.click(screen.getByRole("button", { name: "试发给自己" }));
  expect(screen.getByRole("button", { name: "确认发送 (1)" })).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "取消" }));
  expect(screen.getByRole("button", { name: "确认发送 (1)" })).toBeEnabled();
  await user.click(screen.getByRole("button", { name: "移出此次投稿" }));
  expect(await screen.findByRole("button", { name: "确认发送 (0)" })).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "试发给自己" }));
  expect(invoke).not.toHaveBeenCalledWith("submission_mailbox_send_self_test", expect.anything());
  await user.click(screen.getByRole("button", { name: "确认试发" }));
  expect(await screen.findByText("发件服务器已接受试发邮件，请查看自己的收件箱。")).toBeVisible();
  expect(invoke).toHaveBeenCalledWith("submission_mailbox_send_self_test", {
    expectedSender: "author@example.test", draftId: 8, revision: drafts[0].revision,
  });
  expect(drafts[0].recipientIds).toEqual([]);
  expect(vi.mocked(invoke).mock.calls.some(([cmd]) => cmd === "submission_send")).toBe(false);
});

it("stores manuscript edits and picked attachment bytes locally and reopens the saved draft", async () => {
  const view = open();
  const user = userEvent.setup();
  await user.type(await screen.findByRole("textbox", { name: "作品名" }), "海边来信");
  await user.upload(screen.getByLabelText("添加附件"), new File(["test"], "稿件.txt", { type: "text/plain" }));
  await screen.findByText("稿件.txt");
  expect(submissionApi.saveDraft).toHaveBeenCalledWith(expect.objectContaining({ title: "海边来信" }),
    [{ name: "稿件.txt", mime: "text/plain", base64: "dGVzdA==" }]);
  await user.type(screen.getByRole("textbox", { name: "邮件正文" }), "请查收稿件。");
  await screen.findByText("已保存到本机");
  view.unmount();
  open();
  expect(await screen.findByRole("textbox", { name: "邮件正文" })).toHaveValue("请查收稿件。");
  expect(screen.getByText("稿件.txt")).toBeVisible();
  expect(vi.mocked(invoke).mock.calls.every(([cmd]) => cmd === "submission_active_batch")).toBe(true);
});

it("requires a preview and explicit confirmation and reuses the same request after a transport error", async () => {
  drafts = [{ ...emptySubmissionDraft(), id: 12, revision: 2, title: "小说", subject: "投稿", body: "编辑您好", recipientIds: [7] }];
  let sends = 0;
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === "submission_mailbox_get") return { email: "author@example.test" };
    if (cmd === "submission_send" && ++sends === 1) throw new Error("连接中断");
    return undefined;
  });
  const user = userEvent.setup();
  open();
  await user.click(await screen.findByRole("button", { name: "预览投递" }));
  expect(await screen.findByRole("heading", { name: "投递前预览" })).toBeVisible();
  expect(screen.getByText("编辑您好")).toBeVisible();
  expect(sends).toBe(0);
  await user.click(screen.getByRole("button", { name: "确认发送 (1)" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("连接中断");
  await user.click(screen.getByRole("button", { name: "确认发送 (1)" }));
  await waitFor(() => expect(sends).toBe(2));
  const calls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "submission_send");
  expect(calls[0][1]).toEqual(expect.objectContaining({ draftId: 12, revision: 2, expectedSender: "author@example.test",
    expectedRecipients: [[7, "editor@example.test"]], batchId: expect.any(String) }));
  expect(calls[0][1]).toEqual(calls[1][1]);
});

it("keeps newer edits while an earlier autosave completes", async () => {
  let finish!: (draft: SubmissionDraft) => void;
  vi.mocked(submissionApi.saveDraft).mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
  const user = userEvent.setup();
  open();
  const title = await screen.findByRole("textbox", { name: "作品名" });
  await user.type(title, "初稿");
  await waitFor(() => expect(submissionApi.saveDraft).toHaveBeenCalledOnce());
  await user.type(title, "续");
  const first = vi.mocked(submissionApi.saveDraft).mock.calls[0][0];
  await act(async () => finish({ ...first, id: 4, revision: 1 }));
  await waitFor(() => expect(submissionApi.saveDraft).toHaveBeenLastCalledWith(
    expect.objectContaining({ id: 4, revision: 1, title: "初稿续" }), []));
  expect(title).toHaveValue("初稿续");
});

it("keeps navigation open and can stop a batch after reopening the desk", async () => {
  drafts = [{ ...emptySubmissionDraft(), id: 3, revision: 1, title: "故事", subject: "新作", body: "请查收", recipientIds: [7] }];
  let complete!: () => void;
  let owner: string | null = null;
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === "submission_active_batch") return owner;
    if (cmd === "submission_mailbox_get") return { email: "author@example.test" };
    if (cmd === "submission_batch_progress") return [{ id: 10, recipientEmail: "editor@example.test", status: "sending" }];
    if (cmd === "submission_send") return new Promise<void>((resolve) => { complete = resolve; });
    return undefined;
  });
  const user = userEvent.setup();
  const view = open();
  await user.click(await screen.findByRole("button", { name: "预览投递" }));
  await user.click(await screen.findByRole("button", { name: "确认发送 (1)" }));
  expect(await screen.findByRole("button", { name: "停止剩余投递" })).toBeDisabled();
  const args = vi.mocked(invoke).mock.calls.find(([cmd]) => cmd === "submission_send")![1] as {batchId:string};
  owner = args.batchId;
  expect(navLocked()).toBe(false);
  await user.click(screen.getByRole("button", { name: "编辑名录" }));
  view.unmount();
  open();
  const stop = await screen.findByRole("button", { name: "停止剩余投递" });
  await waitFor(() => expect(stop).toBeEnabled());
  await user.click(stop);
  expect(invoke).toHaveBeenCalledWith("submission_batch_cancel", { batchId: args.batchId });
  await act(async () => complete());
  await user.click(await screen.findByRole("button", { name: "投递记录" }));
  expect(await screen.findByRole("searchbox", { name: "搜索投递记录" })).toBeVisible();
});

it("preserves failed edits and keeps navigation locked until the writer confirms discard", async () => {
  vi.mocked(submissionApi.saveDraft).mockRejectedValue(new Error("磁盘已满"));
  const user = userEvent.setup();
  open();
  const field = await screen.findByRole("textbox", { name: "作品名" });
  await user.type(field, "待保存的稿件");
  expect(await screen.findByRole("alert")).toHaveTextContent("磁盘已满");
  expect(navLocked()).toBe(true);
  await user.click(screen.getByRole("button", { name: "放弃未保存的修改" }));
  expect(field).toHaveValue("待保存的稿件");
  expect(navLocked()).toBe(true);
  await user.click(screen.getByRole("button", { name: "确认放弃修改" }));
  expect(field).toHaveValue("");
  expect(navLocked()).toBe(false);
});

it("retries a failed attachment write with the original bytes on a clean draft", async () => {
  drafts = [{ ...emptySubmissionDraft(), id: 1, revision: 4, title: "手稿" }];
  vi.mocked(submissionApi.saveDraft).mockRejectedValueOnce(new Error("附件写入失败"));
  const user = userEvent.setup();
  open();
  const picker = await screen.findByLabelText("添加附件");
  await user.upload(picker, new File(["test"], "稿件.txt", { type: "text/plain" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("附件写入失败");
  expect(navLocked()).toBe(true);
  expect(picker).toBeDisabled();
  await user.click(screen.getByRole("button", { name: "重试保存" }));
  expect(await screen.findByText("稿件.txt")).toBeVisible();
  expect(submissionApi.saveDraft).toHaveBeenCalledTimes(2);
  const attempts = vi.mocked(submissionApi.saveDraft).mock.calls;
  expect(attempts[1]).toEqual(attempts[0]);
  expect(attempts[1][1][0].base64).toBe("dGVzdA==");
  expect(navLocked()).toBe(false);
});

it("shows a background submission failure when the desk is reopened", async () => {
  drafts = [{ ...emptySubmissionDraft(), id: 1, revision: 1, title: "故事", subject: "新作", body: "请查收", recipientIds: [7] }];
  let fail!: (cause: Error) => void;
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === "submission_mailbox_get") return { email: "author@example.test" };
    if (cmd === "submission_send") return new Promise<void>((_, reject) => { fail = reject; });
    return null;
  });
  const user = userEvent.setup();
  const view = open();
  await user.click(await screen.findByRole("button", { name: "预览投递" }));
  await user.click(await screen.findByRole("button", { name: "确认发送 (1)" }));
  view.unmount();
  await act(async () => fail(new Error("发件配置已失效")));
  open();
  expect(await screen.findByRole("alert")).toHaveTextContent("发件配置已失效");
  await user.click(screen.getByRole("button", { name: "关闭提示" }));
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});

it("recovers only an owned native batch and releases it when the worker exits", async () => {
  let owner: string | null = "live-batch";
  vi.mocked(submissionApi.workspace).mockImplementation(async () => ({ drafts, editors, deliveries: [{ ...record, status: "queued" }] }));
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === "submission_active_batch") return owner;
    if (cmd === "submission_batch_progress") return [];
    return undefined;
  });
  const view = open();
  const stop = await screen.findByRole("button", { name: "停止剩余投递" });
  await waitFor(() => expect(stop).toBeEnabled());
  expect(invoke).toHaveBeenCalledWith("submission_batch_progress", { batchId: owner });
  owner = null;
  await waitFor(() => expect(stop).not.toBeInTheDocument(), { timeout: 2500 });
  view.unmount();
  open();
  await screen.findByRole("textbox", { name: "作品名" });
  expect(screen.queryByRole("button", { name: "停止剩余投递" })).not.toBeInTheDocument();
});

it("locks navigation until the retry draft and its attachments are ready", async () => {
  vi.mocked(submissionApi.workspace).mockImplementation(async () => ({ drafts, editors, deliveries: [record] }));
  let ready!: (draft: SubmissionDraft) => void;
  vi.mocked(invoke).mockImplementation(async (cmd) => cmd === "submission_retry_draft" ?
    new Promise<SubmissionDraft>((resolve) => { ready = resolve; }) : null);
  const user = userEvent.setup();
  open();
  await screen.findByRole("textbox", { name: "作品名" });
  await user.click(screen.getByRole("button", { name: "投递记录" }));
  await user.click(await screen.findByRole("button", { name: "为此收件人创建重投稿" }));
  expect(navLocked()).toBe(true);
  expect(screen.getByRole("button", { name: "写稿" })).toBeDisabled();
  await act(async () => ready({ ...emptySubmissionDraft(), id: 10, revision: 1, title: "重投手稿" }));
  expect(await screen.findByRole("textbox", { name: "作品名" })).toHaveValue("重投手稿");
  expect(navLocked()).toBe(false);
});

it("removes a rejected upload separately and saves the text and other file", async () => {
  const user = userEvent.setup();
  open();
  vi.mocked(submissionApi.saveDraft).mockRejectedValueOnce(new Error("附件名无效"));
  await user.type(await screen.findByRole("textbox", { name: "邮件正文" }), "保留这段文字");
  await user.upload(screen.getByLabelText("添加附件"), [
    new File(["bad"], "bad.txt", { type: "text/plain" }), new File(["test"], "good.txt", { type: "text/plain" }),
  ]);
  await user.click(await screen.findByRole("button", { name: "移除待保存附件 bad.txt" }));
  await screen.findByText("已保存到本机");
  expect(drafts[0].body).toBe("保留这段文字");
  expect(drafts[0].attachments.map((file) => file.name)).toEqual(["good.txt"]);
  expect(navLocked()).toBe(false);
});

it("keeps Stop available while the native worker owns a batch with unreadable progress rows", async () => {
  let owner: string | null = "live";
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === "submission_active_batch") return owner;
    if (cmd === "submission_batch_progress") throw new Error("记录读取失败");
    if (cmd === "submission_batch_cancel") owner = null;
    return undefined;
  });
  const user = userEvent.setup();
  open();
  await screen.findByText("暂时无法读取进度，正在重试。");
  const stop = screen.getByRole("button", { name: "停止剩余投递" });
  expect(stop).toBeEnabled();
  await user.click(stop);
  expect(invoke).toHaveBeenCalledWith("submission_batch_cancel", { batchId: "live" });
  await waitFor(() => expect(stop).not.toBeInTheDocument(), { timeout: 3000 });
});

it("allows editing when native recovery fails and requires a successful recheck before sending", async () => {
  drafts = [{ ...emptySubmissionDraft(), id: 1, revision: 1, title: "旧稿", subject: "投稿", body: "正文", recipientIds: [7] }];
  let readable = false;
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === "submission_active_batch" && !readable) throw new Error("状态修复失败");
    if (cmd === "submission_mailbox_get") return { email: "author@example.test" };
    return null;
  });
  const user = userEvent.setup();
  open();
  const title = await screen.findByRole("textbox", { name: "作品名" });
  expect(title).toHaveValue("旧稿");
  await user.type(title, "续");
  await user.click(screen.getByRole("button", { name: "预览投递" }));
  const send = await screen.findByRole("button", { name: "确认发送 (1)" });
  expect(drafts[0].title).toBe("旧稿续");
  expect(send).toBeDisabled();
  readable = true;
  await user.click(screen.getByRole("button", { name: "重新检查投递状态" }));
  await waitFor(() => expect(send).toBeEnabled());
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "submission_active_batch")).toHaveLength(2);
});

it("shows repaired delivery states immediately after retrying recovery from history", async () => {
  let fixed = false;
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === "submission_active_batch" && !fixed) throw new Error("修复失败");
    return null;
  });
  vi.mocked(submissionApi.workspace).mockImplementation(async () => ({
    drafts, editors, deliveries: [{ ...record, status: fixed ? "failed" : "queued" }],
  }));
  const user = userEvent.setup();
  open();
  await screen.findByRole("textbox", { name: "作品名" });
  await user.click(screen.getByRole("button", { name: "投递记录" }));
  expect(screen.queryByRole("button", { name: "为此收件人创建重投稿" })).toBeNull();
  fixed = true;
  await user.click(screen.getByRole("button", { name: "重新检查投递状态" }));
  expect(await screen.findByRole("button", { name: "为此收件人创建重投稿" })).toBeEnabled();
});

it("saves the current manuscript before starting a new email and focuses its title", async () => {
  const user = userEvent.setup();
  open();
  const title = await screen.findByRole("textbox", { name: "作品名" });
  await user.type(title, "保留的稿件");
  await user.type(screen.getByRole("textbox", { name: "邮件正文" }), "上一份草稿正文");
  await user.click(screen.getByRole("button", { name: "新建邮件" }));
  await waitFor(() => expect(title).toHaveFocus());
  expect(title).toHaveValue("");
  expect(screen.getByRole("textbox", { name: "邮件正文" })).toHaveValue("");
  expect(drafts).toHaveLength(1);
  expect(drafts[0]).toMatchObject({ title: "保留的稿件", body: "上一份草稿正文" });
  await user.click(screen.getByRole("button", { name: /保留的稿件/ }));
  expect(title).toHaveValue("保留的稿件");
});

it("retains the active manuscript if saving for a new email fails", async () => {
  const user = userEvent.setup();
  open();
  const title = await screen.findByRole("textbox", { name: "作品名" });
  vi.mocked(submissionApi.saveDraft).mockRejectedValue(new Error("无法写入草稿"));
  await user.type(title, "留在这里");
  await user.click(screen.getByRole("button", { name: "新建邮件" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("无法写入草稿");
  expect(title).toHaveValue("留在这里");
});

it("keeps New email out of the editor picker and the other workflow pages", async () => {
  const user = userEvent.setup();
  open();
  await user.click(await screen.findByRole("button", { name: "选择编辑" }));
  await waitFor(() => expect(screen.queryByRole("button", { name: "新建邮件" })).toBeNull());
  for (const page of ["编辑名录", "投递记录", "发件邮箱"]) {
    await user.click(screen.getByRole("button", { name: page }));
    expect(screen.queryByRole("button", { name: "新建邮件" })).toBeNull();
  }
  await user.click(screen.getByRole("button", { name: "写稿" }));
  expect(await screen.findByRole("button", { name: "新建邮件" })).toBeEnabled();
});

it("cannot apply the previous manuscript's AI suggestion after opening a different draft", async () => {
  drafts = [{ ...emptySubmissionDraft(),id:3,title:"第一份",body:"第一份原文" },
    { ...emptySubmissionDraft(),id:5,title:"第二份",body:"第二份原文" }];
  vi.mocked(invoke).mockImplementation(async cmd => {
    if (cmd === "submission_ai_route") return { serviceOrigin:"https://token.cylonai.cn", keyId:2, groupName:"GPT", models:["gpt-5.2"], groups:[] };
    if (cmd === "submission_ai_generate") return {text:"第一份候选",checklist:[],nextSteps:[]};
    return null;
  });
  const user = userEvent.setup();
  open();
  await user.click(await screen.findByRole("button", {name:"AI 写作助手"}));
  await user.click(await screen.findByRole("button", {name:"运行 AI"}));
  expect(await screen.findByText("第一份候选")).toBeVisible();
  await user.click(screen.getByRole("button", {name:"关闭助手"}));
  await user.click(screen.getByRole("button", {name:/第二份/}));
  expect(screen.getByRole("textbox", {name:"邮件正文"})).toHaveValue("第二份原文");
  await user.click(screen.getByRole("button", {name:"AI 写作助手"}));
  await screen.findByRole("button", {name:"运行 AI"});
  expect(screen.queryByText("第一份候选")).toBeNull();
  expect(screen.queryByRole("button",{name:"采用为邮件正文"})).toBeNull();
  expect(submissionApi.saveDraft).not.toHaveBeenCalled();
});

it("explains a missing GPT platform group and never offers to create a platform group", async () => {
  vi.mocked(invoke).mockImplementation(async cmd => cmd === "submission_ai_route"
    ? { keyId:null, groupName:"", models:[], groups:[] }
    : null);
  const user = userEvent.setup();
  open();
  await user.click(await screen.findByRole("button", {name:"AI 写作助手"}));
  expect(await screen.findByText("账号无可用 GPT 分组，请联系平台开通。")).toBeVisible();
  expect(screen.queryByRole("button", {name:"创建 gpt 密钥"})).toBeNull();
  expect(vi.mocked(invoke).mock.calls.filter(([cmd])=>cmd.startsWith("submission_ai_")))
    .toEqual([["submission_ai_route",{createKey:false,groupId:null}]]);
});

it("identifies the configured service and preserves a paid review when platform archiving fails", async () => {
  drafts = [{...emptySubmissionDraft(), id:1, title:"离线示例", body:"原稿"}];
  vi.mocked(invoke).mockImplementation(async cmd => {
    if (cmd === "submission_ai_route") return { serviceOrigin:"https://token.cylonai.cn", keyId:2, groupName:"GPT", models:["gpt-5.2"], groups:[] };
    if (cmd === "submission_ai_generate") return { archiveFailed:true,text:"检查摘要",checklist:["核对作者"],nextSteps:["补充简介"] };
    return null;
  });
  const user = userEvent.setup();
  open();
  await user.click(await screen.findByRole("button", {name:"AI 写作助手"}));
  expect(await screen.findByText("https://token.cylonai.cn")).toBeVisible();
  await user.selectOptions(screen.getByLabelText("写作任务"),"check");
  await user.click(screen.getByRole("button",{name:"运行 AI"}));
  expect(await screen.findByRole("alert")).toHaveTextContent("平台创作记录保存失败");
  await user.click(screen.getByRole("button",{name:"复制结果"}));
  const text = "检查摘要\n\n核对事项\n核对作者\n\n后续建议\n补充简介";
  const manual = screen.queryByRole("textbox",{name:"请手动复制以下结果"});
  if (manual) expect(manual).toHaveValue(text);
  else expect(await navigator.clipboard.readText()).toBe(text);
  expect(submissionApi.saveDraft).not.toHaveBeenCalled();
});

it.each([
  ["orange_signed_out", /sign in under api configuration/i],
  ["submission_ai_create_denied", /declined key creation/i],
  ["orange_payment_required", /balance or key allowance/i],
  ["orange_timeout", /check your platform usage and writing history/i],
])("translates the assistant command error %s in English", async (code, message) => {
  localStorage.setItem("cam.lang","en");
  vi.mocked(invoke).mockImplementation(async cmd => {
    if (cmd === "submission_ai_route") throw {code, message:"测试错误"};
    return null;
  });
  const user = userEvent.setup();
  open();
  await user.click(await screen.findByRole("button",{name:"AI writing assistant"}));
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
});
