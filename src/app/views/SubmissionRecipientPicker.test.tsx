import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { I18nProvider } from "../i18n";
import type { SubmissionDelivery, SubmissionEditor } from "../../services/submission";
import { SubmissionRecipientPicker } from "./SubmissionRecipientPicker";

const makeEditor = (id: number, fields: Partial<SubmissionEditor> = {}): SubmissionEditor => ({
  id, name: "编辑" + id, email: "editor" + id + "@example.test", platform: "星河", section: "短篇", note: "", ...fields,
});
const editors = [
  makeEditor(1, { audience: "female", category: "奇幻、悬疑", platformNote: "至少三章", note: "周一答复" }),
  makeEditor(2, { intakeMethod: "contact_first", audience: "both", category: "奇幻" }),
  makeEditor(3, { intakeMethod: "paused", platform: "晨光" }),
  makeEditor(4),
];

function open(props: Partial<React.ComponentProps<typeof SubmissionRecipientPicker>> = {}) {
  localStorage.setItem("cam.lang", "zh-CN");
  const fx = { onConfirm: vi.fn(), onCancel: vi.fn(), onManage: vi.fn() };
  render(<I18nProvider><SubmissionRecipientPicker editors={editors} deliveries={[]} title="海岸" selectedIds={[]} {...fx} {...props} /></I18nProvider>);
  return fx;
}

it("searches section, guidelines and private notes, and preserves selection across intersecting filters", async () => {
  const user = userEvent.setup();
  const fx = open();
  const search = screen.getByRole("searchbox");
  expect(search).toHaveFocus();
  await user.selectOptions(screen.getByLabelText("频道"), "female");
  await user.selectOptions(screen.getByRole("combobox", {name: /题材/}), "奇幻");
  await user.selectOptions(screen.getByLabelText("平台"), "星河");
  await user.type(search, "短篇 三章 周一");
  expect(screen.getByText("匹配编辑 · 1")).toBeVisible();
  await user.click(screen.getByRole("checkbox", {name:/编辑1 ·/}));
  await user.clear(search);
  await user.selectOptions(screen.getByLabelText("平台"), "晨光");
  expect(screen.getByText("没有匹配的编辑。")).toBeVisible();
  await user.click(screen.getByRole("button", {name: "清除筛选"}));
  expect(screen.getByText("匹配编辑 · 4")).toBeVisible();
  expect(within(screen.getByLabelText("已选名单")).getByText("编辑1")).toBeVisible();
  await user.click(screen.getByRole("button", {name:"确认收件人 (1)"}));
  expect(fx.onConfirm).toHaveBeenCalledWith([1], []);
});

it("selects matching direct recipients across all pages while requiring individual permission for contact-first editors", async () => {
  const user = userEvent.setup();
  const fx = open({ editors: [...editors, ...Array.from({length: 81}, (_,i) => makeEditor(i+5))] });
  expect(screen.getAllByRole("checkbox", {name:/editor\d+@/})).toHaveLength(40);
  expect(screen.getByRole("checkbox", { name:/编辑3 ·/ })).toBeDisabled();
  await user.click(screen.getByRole("button", {name:"选中全部匹配的可直投编辑 (83)"}));
  expect(screen.getByText(/跳过 2 位/)).toBeVisible();
  await user.click(screen.getByRole("checkbox", {name:/编辑2 ·/}));
  expect(screen.getByRole("checkbox", {name:/编辑2 ·/})).not.toBeChecked();
  await user.click(screen.getByRole("button", {name:"已联系并获得同意"}));
  await user.click(screen.getByRole("button", {name:"确认收件人 (84)"}));
  const [ids, confirmed] = fx.onConfirm.mock.calls[0];
  expect(ids).toHaveLength(84);
  expect(ids).toContain(85);
  expect(ids).not.toContain(3);
  expect(confirmed).toEqual([2]);
});

it("filters by accepted date for the same title and keeps removals local until confirmed", async () => {
  const now = Math.floor(Date.now()/1000);
  const delivery: SubmissionDelivery = { id: 1, batchId:"123", draftId:1, recipientName:"编辑1", recipientEmail:"EDITOR1@example.test",
    title:" 海岸 ", subject:"投稿", status:"sent", detail:"", createdAt:now-92*86400, acceptedAt:now-86400, nextDate:"", note:"" };
  const user = userEvent.setup();
  const fx = open({ selectedIds:[1,4], deliveries:[delivery, {...delivery,id:2,title:"别的作品",recipientEmail:"editor4@example.test"}] });
  await user.click(screen.getByLabelText("只看已选"));
  await user.click(screen.getByLabelText("本稿近 30 天未投"));
  expect(screen.getByText("匹配编辑 · 1")).toBeVisible();
  expect(screen.getByRole("checkbox",{name:/编辑4 ·/})).toBeChecked();
  await user.click(screen.getByRole("button",{name:"移除 editor1@example.test"}));
  await user.keyboard("{Escape}");
  expect(fx.onCancel).toHaveBeenCalledOnce();
  expect(fx.onConfirm).not.toHaveBeenCalled();
});

it("lets the author fix previous selections that now have intake restrictions", async () => {
  const user = userEvent.setup();
  const fx = open({selectedIds:[2,3]});
  expect(screen.getByRole("button",{name:"确认收件人 (2)"})).toBeDisabled();
  await user.click(screen.getByRole("button",{name:"移除 editor3@example.test"}));
  await user.click(screen.getByRole("button",{name:"已联系并获得同意"}));
  await user.click(screen.getByRole("button",{name:"确认收件人 (1)"}));
  expect(fx.onConfirm).toHaveBeenCalledWith([2], [2]);
});

it("opens the directory when there are no local editors", async () => {
  const fx = open({editors:[]});
  await userEvent.click(screen.getByRole("button",{name:"打开编辑名录"}));
  expect(fx.onManage).toHaveBeenCalledOnce();
});

it("isolates restricted editors outside the current filters and restores those filters after review", async () => {
  const user = userEvent.setup();
  const fx = open({ selectedIds: [2, 3], genre: "悬疑、青春" });
  await user.click(screen.getByRole("button", { name: "本稿题材 · 悬疑" }));
  expect(screen.getByText("匹配编辑 · 1")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "待核实 (2)" }));
  await user.click(screen.getByRole("button", { name: "已联系并获得同意" }));
  expect(screen.getByRole("button", { name: "确认收件人 (2)" })).toBeDisabled();
  await user.click(screen.getByRole("checkbox", { name: /编辑3 ·/ }));
  expect(screen.getByRole("button", { name: "本稿题材 · 悬疑" })).toHaveAttribute("aria-pressed", "true");
  await user.click(screen.getByRole("button", { name: "确认收件人 (1)" }));
  expect(fx.onConfirm).toHaveBeenCalledWith([2], [2]);
});

it("selects just the current page of direct editors and searches the chosen list independently", async () => {
  const user = userEvent.setup();
  const fx = open({ editors: [...editors, ...Array.from({length: 40}, (_,i) => makeEditor(i+5))] });
  await user.click(screen.getByRole("button", { name: "选本页可直投 (38)" }));
  await user.type(screen.getByRole("searchbox", { name: "搜索已选名单" }), "editor17@");
  const list = within(screen.getByLabelText("已选名单"));
  expect(list.getByText("编辑17")).toBeVisible();
  expect(list.queryByText("编辑1")).toBeNull();
  expect(screen.getByText("匹配编辑 · 44")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "确认收件人 (38)" }));
  expect(fx.onConfirm).toHaveBeenCalledWith([1, ...Array.from({length: 37}, (_, i) => i + 4)], []);
});

it("removes only matching selected recipients across all pages and restores the original order and contact permissions on undo", async () => {
  const user = userEvent.setup();
  const directory = Array.from({ length: 363 }, (_, index) => makeEditor(index + 1, {
    platform: index < 100 ? "平台甲" : "平台乙",
    intakeMethod: index === 20 ? "contact_first" : "direct",
  }));
  const selected = directory.map((_, index) => 363 - index);
  const fx = open({ editors: directory, selectedIds: selected, confirmedContactIds: [21] });
  await user.selectOptions(screen.getByLabelText("平台"), "平台甲");
  await user.click(screen.getByRole("button", { name: "移除匹配的已选编辑 (100)" }));
  expect(screen.getByRole("button", { name: "确认收件人 (263)" })).toBeEnabled();
  expect(screen.getByText("已移除 100 位编辑。")).toBeVisible();
  expect(fx.onConfirm).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "清除筛选" }));
  await user.click(screen.getByRole("button", { name: "撤销移除" }));
  await user.click(screen.getByRole("button", { name: "确认收件人 (363)" }));
  expect(fx.onConfirm).toHaveBeenCalledWith(selected, [21]);
});

it("clears the entire selection while filtered and requires fresh permission when a removed contact is reselected", async () => {
  const user = userEvent.setup();
  const fx = open({ selectedIds: [1, 2, 4], confirmedContactIds: [2] });
  await user.selectOptions(screen.getByLabelText("收稿方式"), "contact_first");
  await user.click(screen.getByRole("button", { name: "清空名单" }));
  expect(screen.getByText("已移除 3 位编辑。")).toBeVisible();
  expect(screen.getByRole("button", { name: "确认收件人 (0)" })).toBeEnabled();
  await user.click(screen.getByRole("checkbox", { name: /编辑2 ·/ }));
  expect(screen.getByRole("checkbox", { name: /编辑2 ·/ })).not.toBeChecked();
  await user.click(screen.getByRole("button", { name: "已联系并获得同意" }));
  expect(screen.queryByRole("button", { name: "撤销移除" })).toBeNull();
  await user.click(screen.getByRole("button", { name: "取消" }));
  expect(fx.onCancel).toHaveBeenCalledOnce();
  expect(fx.onConfirm).not.toHaveBeenCalled();
});
