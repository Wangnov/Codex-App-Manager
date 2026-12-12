import { readFile } from "node:fs/promises";
import { join } from "node:path";

import { JSDOM } from "jsdom";
import { describe, expect, it } from "vitest";

const repoRoot = join(import.meta.dirname, "..");
const runtimePath = join(
  repoRoot,
  "crates",
  "codex-theme-engine",
  "src",
  "runtime",
  "locale-runtime.js",
);

async function payloadFor(stamp = "test-stamp") {
  const template = await readFile(runtimePath, "utf8");
  return template
    .replace("__CAM_LOCALE_CATALOG__", JSON.stringify({
      ui: { Settings: "设置", "Open settings": "打开设置", Confirm: "确认", Search: "搜索" },
      plugins: { Spreadsheets: "电子表格", Plan: "计划" },
    }))
    .replace("__CAM_LOCALE_STAMP__", JSON.stringify(stamp));
}

async function installRuntime(body) {
  const dom = new JSDOM(body, {
    runScripts: "outside-only",
    url: "https://codex.local/",
  });
  dom.window.eval(await payloadFor());
  await new Promise((resolve) => dom.window.setTimeout(resolve, 0));
  return dom;
}

describe("Codex renderer locale runtime", () => {
  it("translates exact UI text and accessible attributes", async () => {
    const dom = await installRuntime(`
      <main>
        <button title="Open settings" aria-label="Open settings">Settings</button>
        <div role="dialog"><span>Confirm</span></div>
      </main>
    `);

    const button = dom.window.document.querySelector("button");
    expect(button.textContent).toBe("设置");
    expect(button.title).toBe("打开设置");
    expect(button.getAttribute("aria-label")).toBe("打开设置");
    expect(dom.window.document.querySelector('[role="dialog"] span').textContent).toBe("确认");

    const report = dom.window.__camLocaleRuntimeV1.report();
    expect(report).toMatchObject({
      stamp: "test-stamp",
      observerActive: true,
      catalogEntries: 6,
      translatedNodes: 2,
    });
    expect(dom.window.document.documentElement.dataset.camLocale).toBe("test-stamp");
  });

  it("never translates conversation, code, terminal, editor, or editable content", async () => {
    const dom = await installRuntime(`
      <section data-message-author-role="user">Settings</section>
      <section data-message-author-role="assistant"><span>Confirm</span></section>
      <pre>Settings</pre><code>Confirm</code>
      <div class="diff">Settings</div><div class="terminal">Confirm</div>
      <div class="monaco-editor">Settings</div>
      <div role="search">
        <input aria-label="Search" placeholder="Search" value="Settings">
        <textarea aria-label="Search" placeholder="Search">Confirm</textarea>
      </div>
      <div contenteditable="true">Settings</div>
    `);

    expect(dom.window.document.body.textContent).toContain("Settings");
    expect(dom.window.document.body.textContent).toContain("Confirm");
    const input = dom.window.document.querySelector("input");
    const textarea = dom.window.document.querySelector("textarea");
    expect(input.value).toBe("Settings");
    expect(textarea.value).toBe("Confirm");
    expect(input.placeholder).toBe("搜索");
    expect(input.getAttribute("aria-label")).toBe("搜索");
    expect(textarea.placeholder).toBe("搜索");
    expect(textarea.getAttribute("aria-label")).toBe("搜索");
    expect(dom.window.__camLocaleRuntimeV1.report().translatedNodes).toBe(0);
  });

  it("counts a translated placeholder only while the control displays it", async () => {
    const dom = await installRuntime(`
      <button title="Search" aria-label="Open settings"></button>
      <input value="abc" placeholder="Search">
      <textarea placeholder="Search" hidden></textarea>
    `);
    const { document, __camLocaleRuntimeV1: runtime } = dom.window;
    const button = document.querySelector("button");
    const input = document.querySelector("input");
    const textarea = document.querySelector("textarea");
    expect(button.title).toBe("搜索");
    expect(button.getAttribute("aria-label")).toBe("打开设置");
    expect(input.placeholder).toBe("搜索");
    expect(runtime.report().translatedNodes).toBe(0);

    input.value = "";
    expect(runtime.report().translatedNodes).toBe(1);
    textarea.hidden = false;
    expect(runtime.report().translatedNodes).toBe(2);
    input.value = "abc";
    textarea.value = "xyz";
    expect(runtime.report().translatedNodes).toBe(0);

    runtime.remove();
    expect([input.placeholder, textarea.placeholder, button.title]).toEqual(["Search", "Search", "Search"]);
    expect(button.getAttribute("aria-label")).toBe("Open settings");
    expect([input.value, textarea.value]).toEqual(["abc", "xyz"]);
  });

  it("excludes placeholders without visible glyphs or room to render", async () => {
    const dom = await installRuntime('<input placeholder="Search">');
    const { document, __camLocaleRuntimeV1: runtime, getComputedStyle } = dom.window;
    const input = document.querySelector("input");
    const count = () => runtime.report().translatedNodes;
    // jsdom has no layout or pseudo-element style engine.
    let placeholder = {};
    input.checkVisibility = () => true;
    dom.window.getComputedStyle = (element, pseudo) =>
      pseudo === "::placeholder" ? placeholder : getComputedStyle(element);
    Object.defineProperties(input, {
      clientWidth: { configurable: true, value: 160 },
      clientHeight: { configurable: true, value: 24 },
    });
    input.getBoundingClientRect = () => new dom.window.DOMRect(0, 0, input.clientWidth, input.clientHeight);
    for (const style of [
      { opacity: "0" }, { visibility: "hidden" }, { display: "none" }, { fontSize: "0px" },
      { color: "rgba(255, 255, 255, 0)", webkitTextFillColor: "rgb(0, 0, 0)" },
      { webkitTextFillColor: "transparent" }, { color: "color(srgb 0 0 0 / 0)" },
    ]) {
      placeholder = style;
      expect(count(), JSON.stringify(style)).toBe(0);
    }
    placeholder = { opacity: "0.6", color: "rgba(30, 40, 50, 0.5)", webkitTextFillColor: "rgb(0, 0, 0)" };
    expect(count()).toBe(1);
    Object.defineProperty(input, "clientHeight", { value: 0 });
    expect(count()).toBe(0);
    Object.defineProperty(input, "clientHeight", { value: 24 });
    input.style.padding = "0 80px";
    expect(count()).toBe(0);
  });

  it("does not count transparent or zero-size button text", async () => {
    const dom = await installRuntime('<button style="color:transparent">Settings</button>');
    const { document, __camLocaleRuntimeV1: runtime } = dom.window;
    const button = document.querySelector("button");
    expect(runtime.report().translatedNodes).toBe(0);
    button.style.cssText = "font-size:0";
    expect(runtime.report().translatedNodes).toBe(0);
    button.style.cssText = "";
    expect(runtime.report().translatedNodes).toBe(1);
  });

  it("preserves native form values that are derived from text content", async () => {
    const dom = await installRuntime(`
      <form role="dialog">
        <select name="mode" role="combobox"><option>Settings</option></select>
        <datalist><option>Search</option></datalist>
        <output>Confirm</output>
        <div role="option">Search</div>
      </form>
    `);
    const { document, FormData } = dom.window;
    const form = document.querySelector("form");
    expect(new FormData(form).get("mode")).toBe("Settings");
    expect(form.querySelector("datalist option").value).toBe("Search");
    expect(form.querySelector("output").value).toBe("Confirm");
    expect(form.querySelector("[role=option]").textContent).toBe("搜索");
    expect(dom.window.__camLocaleRuntimeV1.report().translatedNodes).toBe(1);
  });

  it("observes new UI and reinjects without creating another observer", async () => {
    const dom = await installRuntime("<main><span>Settings</span></main>");
    const first = dom.window.__camLocaleRuntimeV1;
    const dialog = dom.window.document.createElement("div");
    dialog.setAttribute("role", "dialog");
    dialog.textContent = "Confirm";
    dom.window.document.body.append(dialog);
    await new Promise((resolve) => dom.window.setTimeout(resolve, 0));

    expect(dialog.textContent).toBe("确认");
    dom.window.eval(await payloadFor());
    expect(dom.window.__camLocaleRuntimeV1).toBe(first);
    dom.window.eval((await payloadFor("second-stamp")).replace("确认", "确定"));
    expect(first.report().observerActive).toBe(false);
    expect(dialog.textContent).toBe("确定");
    expect(dom.window.__camLocaleRuntimeV1.report().stamp).toBe("second-stamp");
    dom.window.__camLocaleRuntimeV1.remove();
    expect(dialog.textContent).toBe("Confirm");
  });

  it("supplements mixed-language menus and scopes plugin descriptions to plugin cards", async () => {
    const dom = await installRuntime(`
      <button>设置</button><button>Spreadsheets</button>
      <div data-plugin-impression-id="spreadsheets"><span> Spreadsheets </span></div>
      <div role="tooltip">  Open settings </div>
      <div role="menuitemcheckbox">Search other files</div>
    `);
    const { document } = dom.window;
    expect(document.querySelector("button").textContent).toBe("设置");
    expect(document.querySelector("button + button").textContent).toBe("Spreadsheets");
    expect(document.querySelector("span").textContent).toBe(" 电子表格 ");
    expect(document.querySelector('[role="tooltip"]').textContent).toBe("  打开设置 ");
    expect(dom.window.__camLocaleRuntimeV1.report().translatedNodes).toBe(2);
    dom.window.__camLocaleRuntimeV1.remove();
    expect(document.querySelector("button").textContent).toBe("设置");
    expect(document.querySelector("span").textContent).toBe(" Spreadsheets ");
  });

  it("reconciles a reused plugin button when moved between cards, messages and ordinary UI", async () => {
    const dom = await installRuntime(`
      <div data-plugin-id="plan"><button title="Plan" aria-label="Search">Plan</button></div>
      <div data-message-id="1"></div><div role="toolbar"></div>
    `);
    const { document, __camLocaleRuntimeV1: runtime } = dom.window;
    const button = document.querySelector("button");
    const moveTo = async (selector) => {
      document.querySelector(selector).append(button);
      await new Promise((resolve) => dom.window.setTimeout(resolve, 0));
      return [button.textContent, button.title, button.getAttribute("aria-label"), runtime.report().translatedNodes];
    };
    expect(button.textContent).toBe("计划");
    expect(await moveTo("[data-message-id]")).toEqual(["Plan", "Plan", "Search", 0]);
    expect(await moveTo("[data-plugin-id]")).toEqual(["计划", "计划", "搜索", 1]);
    expect(await moveTo("[role=toolbar]")).toEqual(["Plan", "Plan", "搜索", 0]);
    expect(await moveTo("[data-plugin-id]")).toEqual(["计划", "计划", "搜索", 1]);
    button.remove();
    expect(runtime.report().translatedNodes).toBe(0);
    expect(await moveTo("[data-message-id]")).toEqual(["Plan", "Plan", "Search", 0]);
  });

  it.each(["shadow", "document"])("releases connected controls moved into a different %s root", async (kind) => {
    const dom = await installRuntime(`
      <div data-message-id="1"></div>
      <section><button title="Search">Settings</button><input placeholder="Search"></section>
    `);
    const { document, __camLocaleRuntimeV1: runtime } = dom.window;
    const destination = kind === "shadow"
      ? document.querySelector("div").attachShadow({ mode: "open" })
      : document.implementation.createHTMLDocument().body;
    const controls = document.querySelector("section");
    const [button, input] = controls.children;
    const labels = () => [button.textContent, button.title, input.placeholder];
    expect(labels()).toEqual(["设置", "搜索", "搜索"]);
    destination.append(controls);
    expect(button.isConnected).toBe(true);
    expect(runtime.report().translatedNodes).toBe(0);
    expect(labels()).toEqual(["Settings", "Search", "Search"]);
    document.body.append(controls);
    expect(runtime.report().translatedNodes).toBe(2);
    button.firstChild.nodeValue = "设置";
    button.title = "搜索";
    destination.append(controls);
    await new Promise(resolve => dom.window.setTimeout(resolve, 0));
    expect(labels()).toEqual(["设置", "搜索", "Search"]);
    runtime.remove();
    expect(labels()).toEqual(["设置", "搜索", "Search"]);
  });

  it("notices scope attributes changing around existing labels without overwriting later edits", async () => {
    const dom = await installRuntime('<section><span title="Search">Plan</span></section>');
    const { document, __camLocaleRuntimeV1: runtime } = dom.window;
    const section = document.querySelector("section");
    const span = section.firstChild;
    const check = async (text, title) => {
      await new Promise((resolve) => dom.window.setTimeout(resolve, 0));
      expect([span.textContent, span.title]).toEqual([text, title]);
    };
    section.dataset.pluginId = "plan";
    await check("计划", "搜索");
    section.dataset.messageId = "1";
    await check("Plan", "Search");
    delete section.dataset.messageId;
    await check("计划", "搜索");
    section.className = "markdown";
    await check("Plan", "Search");
    section.className = "active";
    await check("计划", "搜索");
    delete section.dataset.pluginId;
    section.setAttribute("role", "dialog");
    await check("Plan", "搜索");
    section.dataset.testid = "plugin-card";
    await check("计划", "搜索");
    span.firstChild.nodeValue = "New name";
    span.title = "New title";
    section.setAttribute("contenteditable", "true");
    await check("New name", "New title");
    expect(runtime.report().translatedNodes).toBe(0);
    runtime.remove();
    expect([span.textContent, span.title]).toEqual(["New name", "New title"]);
  });

  it.each(["report", "remove", "observer"])("preserves same-value app edits on %s", async (action) => {
    const dom = await installRuntime('<button title="Search" aria-label="Confirm">Settings</button>');
    const { document, __camLocaleRuntimeV1: runtime } = dom.window;
    const button = document.querySelector("button");
    const labels = () => [button.textContent, button.title, button.getAttribute("aria-label")];
    expect(labels()).toEqual(["设置", "搜索", "确认"]);
    button.dataset.messageId = "1";
    button.title = "搜索";
    button.firstChild.nodeValue = "设置";
    if (action === "observer") await new Promise(resolve => dom.window.setTimeout(resolve, 0));
    if (action !== "remove") {
      expect(runtime.report().translatedNodes).toBe(0);
      expect(labels()).toEqual(["设置", "搜索", "Confirm"]);
    }
    runtime.remove();
    expect(labels()).toEqual(["设置", "搜索", "Confirm"]);
  });

  it("does not claim app-provided Chinese after a dynamic translation", async () => {
    const dom = await installRuntime("<main></main>");
    const { document, __camLocaleRuntimeV1: runtime } = dom.window;
    document.querySelector("main").innerHTML = '<button title="Search">Settings</button><button>Confirm</button>';
    const [first, second] = document.querySelectorAll("button");
    expect(runtime.report().translatedNodes).toBe(2);
    first.firstChild.nodeValue = "设置";
    first.title = "搜索";
    expect(runtime.report().translatedNodes).toBe(1);
    runtime.remove();
    expect([first.textContent, first.title, second.textContent]).toEqual(["设置", "搜索", "Confirm"]);
  });

  it("leaves protected text and accessible attributes untouched even inside a menu", async () => {
    const dom = await installRuntime(`
      <div role="dialog">
        <div data-message-id="1"><button title="Search">Settings</button></div>
        <pre><button title="Search">Settings</button></pre>
        <div class="terminal"><button title="Search">Settings</button></div>
        <div contenteditable="plaintext-only"><button title="Search">Settings</button></div>
        <div data-file-path="Settings"><button title="Search">Settings</button></div>
        <div data-testid="project-name"><button title="Search">Settings</button></div>
      </div>
    `);
    for (const button of dom.window.document.querySelectorAll("button")) {
      expect(button.title).toBe("Search");
      expect(button.textContent).toBe("Settings");
    }
    expect(dom.window.__camLocaleRuntimeV1.report().translatedNodes).toBe(0);
  });

  it("translates cataloged in-place text node updates", async () => {
    const dom = await installRuntime('<main><div role="status"><span>Waiting</span></div></main>');
    const text = dom.window.document.querySelector("span").firstChild;

    text.nodeValue = "Confirm";
    await new Promise((resolve) => dom.window.setTimeout(resolve, 0));

    expect(text.nodeValue).toBe("确认");
  });

  it("preserves user-owned labels outside messages", async () => {
    const dom = await installRuntime(`
      <button data-testid="task-title">Settings</button>
      <div class="workspace-name">Confirm</div>
      <span data-testid="file-label">Settings</span>
      <span class="attachment-name">Confirm</span>
      <section data-testid="tool-output">Settings</section>
    `);

    expect(dom.window.document.body.textContent).toContain("Settings");
    expect(dom.window.document.body.textContent).toContain("Confirm");
    expect(dom.window.__camLocaleRuntimeV1.report().translatedNodes).toBe(0);
  });

  it("counts rendered text inside display:contents but not hidden or empty ranges", async () => {
    const dom = await installRuntime('<button><span style="display:contents">Settings</span></button>');
    const { document, Range, __camLocaleRuntimeV1: runtime } = dom.window;
    const span = document.querySelector("span");
    span.checkVisibility = () => false; // Chromium checks the wrapper's own box.
    let width = 32;
    Range.prototype.getClientRects = function () {
      expect(this.toString()).toBe("设置");
      return [new dom.window.DOMRect(4, 4, width, 14)];
    };
    const count = () => runtime.report().translatedNodes;
    expect(count()).toBe(1);
    span.parentElement.style.opacity = "0";
    expect(count()).toBe(0);
    span.parentElement.style.opacity = "1";
    expect(count()).toBe(1);
    width = 0;
    expect(count()).toBe(0);
    width = 32;
    span.style.display = "none";
    expect(count()).toBe(0);
  });

  it("counts only option text intersecting the list's scrollable area", async () => {
    const dom = await installRuntime('<section style="overflow:hidden"><div role="option">Settings</div></section>');
    const { document, Range, DOMRect, __camLocaleRuntimeV1: runtime } = dom.window;
    const list = document.querySelector("section");
    const count = () => runtime.report().translatedNodes;
    let height = 0;
    let top = 26;
    list.firstChild.checkVisibility = () => true;
    Object.defineProperties(list, { clientWidth: { value: 60 }, clientHeight: { get: () => height } });
    list.getBoundingClientRect = () => new DOMRect(10, 20, 60, height);
    Range.prototype.getClientRects = () => [new DOMRect(12, top, 32, 14)];
    expect(count()).toBe(0);
    height = 20;
    expect(count()).toBe(1);
    list.style.overflow = "auto";
    top = 40;
    expect(count()).toBe(0);
    top = 39;
    expect(count()).toBe(1);
    top = 6;
    expect(count()).toBe(0);
    list.style.overflow = "visible";
    expect(count()).toBe(1);
  });

  it("checks each text fragment against the viewport", async () => {
    const dom = await installRuntime('<button>Settings</button>');
    const { Range, DOMRect, innerWidth, innerHeight, __camLocaleRuntimeV1: runtime } = dom.window;
    const rects = [new DOMRect(innerWidth, 4, 24, 14), new DOMRect(4, innerHeight, 20, 14)];
    Range.prototype.getClientRects = () => rects;
    expect(runtime.report().translatedNodes).toBe(0);
    rects.push(new DOMRect(4, 4, 0, 14));
    expect(runtime.report().translatedNodes).toBe(0);
    rects.push(new DOMRect(-6, 4, 20, 14));
    expect(runtime.report().translatedNodes).toBe(1);
  });

  it("counts only the summary until a details panel is expanded", async () => {
    const dom = await installRuntime(`
      <details><summary><button>Settings</button></summary><div role="option">Confirm</div></details>
    `);
    const panel = dom.window.document.querySelector("details");
    const count = () => dom.window.__camLocaleRuntimeV1.report().translatedNodes;
    expect(count()).toBe(1);
    panel.open = true;
    expect(count()).toBe(2);
    panel.open = false;
    expect(count()).toBe(1);
    panel.querySelector("button").hidden = true;
    expect(count()).toBe(0);
  });

  it("counts only currently translated visible UI", async () => {
    const dom = await installRuntime(`
      <style>.hidden-by-class { display: none; }</style>
      <div role="dialog" class="hidden-by-class"><span>Confirm</span></div>
      <button aria-label="Open settings">Settings</button>
    `);
    const button = dom.window.document.querySelector("button");

    expect(dom.window.__camLocaleRuntimeV1.report().translatedNodes).toBe(1);

    button.firstChild.nodeValue = "Unrelated task name";
    button.setAttribute("aria-label", "Unrelated task name");
    await new Promise((resolve) => dom.window.setTimeout(resolve, 0));
    expect(dom.window.__camLocaleRuntimeV1.report().translatedNodes).toBe(0);

    button.setAttribute("aria-label", "Open settings");
    await new Promise((resolve) => dom.window.setTimeout(resolve, 0));
    button.setAttribute("aria-label", "Open settings");
    await new Promise((resolve) => dom.window.setTimeout(resolve, 0));
    expect(button.getAttribute("aria-label")).toBe("打开设置");
    expect(dom.window.__camLocaleRuntimeV1.report().translatedNodes).toBe(0);
  });

  it("restores runtime-owned text and attributes when removed", async () => {
    const dom = await installRuntime(`
      <main>
        <button title="Open settings" aria-label="Open settings">Settings</button>
        <div role="dialog"><span>Confirm</span></div>
      </main>
    `);
    const button = dom.window.document.querySelector("button");
    const dialogText = dom.window.document.querySelector('[role="dialog"] span');

    button.setAttribute("title", "Changed by Codex");
    dom.window.__camLocaleRuntimeV1.remove();

    expect(button.textContent).toBe("Settings");
    expect(button.getAttribute("aria-label")).toBe("Open settings");
    expect(button.getAttribute("title")).toBe("Changed by Codex");
    expect(dialogText.textContent).toBe("Confirm");
    expect(dom.window.document.documentElement.dataset.camLocale).toBeUndefined();
    expect(dom.window.__camLocaleRuntimeV1).toBeUndefined();
  });
});
