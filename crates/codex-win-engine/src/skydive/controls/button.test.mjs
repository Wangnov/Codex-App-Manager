import { afterEach, beforeEach, expect, it, vi } from "vitest";
import source from "./button.js?raw";

function launcher(label = "Open Skydive", parent = document.body) {
  const node = document.createElement("button");
  node.setAttribute("data-skydive-launcher", "true");
  node.setAttribute("aria-label", label);
  node.setAttribute("aria-expanded", "false");
  parent.append(node);
  return node;
}

const install = (href = "app://-/index.html", frame = window) =>
  new Function("window", "location", "return (" + source + "\n)")(frame, { href });

beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
});
afterEach(() => {
  vi.advanceTimersByTime(6000);
  vi.restoreAllMocks();
  vi.useRealTimers();
  document.body.replaceChildren();
});

it("does not attach to nested frames, other URLs, or unrelated controls", () => {
  const decoy = launcher();
  decoy.removeAttribute("data-skydive-launcher");
  expect(install("https://example.org/")).toBeNull();
  expect(install("app://-/index.html?initialRoute=%2Favatar-overlay")).toBeNull();
  expect(install("app://-/index.html?window=mini")).toBeNull();
  expect(install("app://-/index.html", { top: window })).toBeNull();
  const controller = install();
  expect(controller.tick("working")).toBe("unbound");
  expect(decoy).toHaveAccessibleName("Open Skydive");
  const other = launcher("Unrelated");
  controller.tick("visible");
  expect(other).not.toHaveAttribute("data-cam-sky");
});

it("binds a late launcher before the next heartbeat and retires abandoned probes", async () => {
  const abandoned = install();
  expect(abandoned.tick("closed", true)).toBe("unbound");
  const late = launcher();
  await Promise.resolve();
  expect(late).not.toHaveAttribute("data-cam-sky");
  late.remove();
  const live = install();
  expect(live.tick("closed")).toBe("unbound");
  const button = launcher();
  await Promise.resolve();
  expect(button).toHaveAttribute("data-cam-sky", "closed");
  expect(live.tick("visible")).toBe("");
  expect(button).toHaveAccessibleName("Hide Skydive");
});

it("does not rescan the document on unrelated chat mutations while unbound", async () => {
  const controller = install();
  const search = vi.spyOn(document, "querySelector");
  for (let i = 0; i < 5; i++) {
    document.body.append("a", document.createElement("span"));
    await Promise.resolve();
  }
  const wrapper = document.createElement("section");
  const button = launcher("Open Skydive", wrapper);
  document.body.append(wrapper);
  await Promise.resolve();
  expect(search).not.toHaveBeenCalled();
  expect(button).toHaveAttribute("data-cam-sky", "closed");
  expect(controller.tick("closed")).toBe("");
});

it("follows locale hydration, replacement and heartbeat expiry without touching other tooltips", () => {
  const first = launcher();
  const controller = install("app://-/index.html?window=main");
  first.setAttribute("aria-label", "打开 Skydive");
  first.setAttribute("aria-describedby", "mine");
  first.insertAdjacentHTML("afterend", '<span id="mine" role="tooltip">打开 Skydive</span><span role="tooltip">打开 Skydive</span>');
  controller.tick("visible");
  expect(first).toHaveAccessibleName("隐藏 Skydive");
  expect(first).toHaveAttribute("aria-expanded", "true");
  expect(document.querySelector("#mine").textContent).toBe("隐藏 Skydive");
  expect(document.querySelector("span:last-child").textContent).toBe("打开 Skydive");
  controller.tick("working");
  expect(first).toHaveAccessibleName("停止 Skydive");
  expect(first).not.toHaveAttribute("aria-expanded");
  first.remove();
  const next = launcher("打开 Skydive");
  controller.tick("visible");
  expect(next).toHaveAccessibleName("隐藏 Skydive");
  expect(first).toHaveAccessibleName("打开 Skydive");
  vi.advanceTimersByTime(5500);
  expect(next).toHaveAccessibleName("打开 Skydive");
  expect(next).not.toHaveAttribute("data-cam-sky");
  controller.tick("working");
  vi.advanceTimersByTime(5500);
  expect(next).toHaveAccessibleName("打开 Skydive");
});

it("updates a newly mounted tooltip between heartbeats and releases it on expiry", async () => {
  const button = launcher();
  const controller = install();
  controller.tick("working");
  button.setAttribute("aria-label", "打开 Skydive");
  const tooltip = document.createElement("div");
  tooltip.id = "control-tip";
  tooltip.setAttribute("role", "tooltip");
  tooltip.innerHTML = "打开 Skydive<kbd>Ctrl+Shift+Space</kbd>";
  document.body.append(tooltip);
  button.setAttribute("aria-describedby", tooltip.id);
  await Promise.resolve();
  expect(button).toHaveAccessibleName("停止 Skydive");
  expect(tooltip.firstChild.data).toBe("停止 Skydive");
  expect(tooltip.lastChild.textContent).toBe("Ctrl+Shift+Space");
  vi.advanceTimersByTime(5500);
  expect(tooltip.firstChild.data).toBe("打开 Skydive");
  button.setAttribute("aria-label", "Open Skydive");
  await Promise.resolve();
  expect(button).toHaveAccessibleName("Open Skydive");
});

it("accepts one foreground primary activation per transition and ignores scripted clicks", () => {
  const node = launcher();
  const listen = vi.spyOn(node, "addEventListener");
  const controller = install();
  const click = listen.mock.calls.find(([event]) => event === "click")[1];
  const event = { isTrusted: true, button: 0, currentTarget: node, preventDefault: vi.fn(), stopImmediatePropagation: vi.fn() };
  node.click();
  click({ ...event, button: 2 });
  document.hasFocus.mockReturnValueOnce(false);
  click(event);
  expect(controller.tick("closed")).toBe("");
  for (const [state, action] of [["closed", "open"], ["visible", "hide"], ["working", "stop"], ["draft", "open"]]) {
    controller.tick(state);
    click(event);
    click(event);
    expect(controller.tick(state)).toBe(action);
    expect(node).toHaveAttribute("aria-busy", "true");
    click(event);
    expect(controller.tick("pending")).toBe("");
  }
  expect(event.stopImmediatePropagation).toHaveBeenCalled();
});
