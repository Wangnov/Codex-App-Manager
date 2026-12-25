// Runs in an isolated world of the desktop's top-level app page. No page
// global, chat text, input value, account data or general IPC is exposed.
(() => {
  if (window !== window.top || !/^app:\/\/-\/(?:index\.html)?$/.test(location.href.split(/[?#]/)[0])) return null;
  const params = new URL(location.href).searchParams;
  if ((params.has("window") && params.get("window") !== "main") ||
      /^\/(avatar-overlay|quick-chat|settings)/i.test(params.get("initialRoute") || "")) return null;
  const selector = "button[data-skydive-launcher]";
  const labels = [
    ["打开 Skydive", "隐藏 Skydive", "停止 Skydive", "正在打开 Skydive", "无法打开 Skydive，请重试", "返回 Skydive 草稿"],
    ["開啟 Skydive", "隱藏 Skydive", "停止 Skydive", "正在開啟 Skydive", "無法開啟 Skydive，請重試", "返回 Skydive 草稿"],
    ["Open Skydive", "Hide Skydive", "Stop Skydive"],
    ["Ouvrir Skydive", "Masquer Skydive", "Arrêter Skydive"],
    ["Skydive öffnen", "Skydive ausblenden", "Skydive stoppen"],
    ["Skydive 열기", "Skydive 숨기기", "Skydive 중지"],
    ["Skydive を開く", "Skydive を非表示", "Skydive を停止"],
    ["Открыть Skydive", "Скрыть Skydive", "Остановить Skydive"],
    ["فتح Skydive", "إخفاء Skydive", "إيقاف Skydive"],
    ["Abrir Skydive", "Ocultar Skydive", document.documentElement.lang.startsWith("pt") ? "Parar o Skydive" : "Detener Skydive"],
  ];
  const lease = 4500;
  let last = performance.now(), state = "closed", queued = "", pending = "", current, timer;
  const style = document.createElement("style");
  style.textContent = [
    selector + '[data-cam-sky="visible"] { background-color:color-mix(in srgb,currentColor 10%,transparent) !important }',
    selector + '[data-cam-sky="working"] { position:relative }',
    selector + '[data-cam-sky="working"] > span { visibility:hidden }',
    selector + '[data-cam-sky="working"]::after { content:"";position:absolute;inset:0;margin:auto;width:12px;height:12px;background:currentColor;border-radius:3px;pointer-events:none }',
    selector + '[data-cam-sky="pending"] { opacity:.6;cursor:progress }',
    selector + '[data-cam-sky="failed"] { outline:1px solid currentColor;outline-offset:-3px }',
  ].join("\n");
  function attr(button, name, value) {
    if (button.getAttribute(name) === value) return;
    if (value === null) button.removeAttribute(name);
    else button.setAttribute(name, value);
  }

  // Radix mirrors the label for accessibility. Limit any updates to the
  // button's own tooltip, keeping its existing shortcut and layout.
  function tooltip(button, oldLabel, label) {
    const id = button.getAttribute("aria-describedby");
    const tip = id && document.getElementById(id);
    if (!tip || tip.getAttribute("role") !== "tooltip") return;
    const container = tip.closest("[data-radix-popper-content-wrapper]") || tip;
    const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (node.data !== label && (node.data === oldLabel || node.data === current.words[0])) {
        node.data = label;
      }
    }
  }

  function paint() {
    if (!current) return;
    // The app can first render in English and hydrate the selected language
    // on the same button. Remember its new native label for both use and undo.
    const native = current.button.getAttribute("aria-label");
    if (native !== current.label) {
      const updated = labels.find(row => row[0] === native);
      if (updated) current.words = updated;
    }
    const { button, words } = current;
    const label = {
      closed: words[0], visible: words[1], working: words[2],
      pending: pending === "hide" ? words[1] : pending === "stop" ? words[2] : words[3] || "Opening Skydive…",
      failed: words[4] || "Could not open Skydive. Retry",
      draft: words[5] || "Return to Skydive draft",
    }[state];
    attr(button, "data-cam-sky", state);
    attr(button, "aria-expanded", state === "working" ? null : String(state === "visible"));
    attr(button, "aria-busy", state === "pending" ? "true" : null);
    attr(button, "aria-label", label);
    tooltip(button, current.label, label);
    current.label = label;
  }

  function release() {
    if (!current) return;
    const { button, words, label, expanded, busy, observer } = current;
    observer.disconnect();
    button.removeEventListener("click", click, true);
    if (button.hasAttribute("data-cam-sky")) {
      attr(button, "data-cam-sky", null);
      attr(button, "aria-label", words[0]);
      attr(button, "aria-expanded", expanded);
      attr(button, "aria-busy", busy);
      tooltip(button, label, words[0]);
    }
    current = null;
  }

  function click(event) {
    if (performance.now() - last > lease) return dispose();
    if (!event.isTrusted || event.button !== 0 || !document.hasFocus() ||
        !current || current.button !== event.currentTarget || !current.button.isConnected ||
        current.button.disabled || !current.button.matches(selector)) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (queued || state === "pending") return;
    queued = state === "working" ? "stop" : state === "visible" ? "hide" : "open";
    pending = queued;
    state = "pending";
    paint();
  }

  // A first render after sign-in can occur between two pipe heartbeats.
  // While the button is absent, watch only for mounting, never text, form
  // values or pointer events. Stop as soon as the launcher is present.
  const mounting = new MutationObserver(records => {
    if (performance.now() - last > lease) return dispose();
    for (const record of records) {
      for (const node of record.addedNodes) {
        if (node.nodeType !== Node.ELEMENT_NODE || !node.isConnected) continue;
        const button = node.matches(selector) ? node : node.querySelector(selector);
        if (button) return bind(button);
      }
    }
  });

  function bind(mounted) {
    if (current && current.button.isConnected && current.button.matches(selector)) return;
    release();
    const button = mounted || document.querySelector(selector);
    if (!button) {
      mounting.observe(document, { childList: true, subtree: true });
      return;
    }
    mounting.disconnect();
    if (button.hasAttribute("data-cam-sky")) return;
    const label = button.getAttribute("aria-label");
    const words = labels.find(row => row[0] === label);
    if (!words || button.getAttribute("aria-expanded") !== "false") return;
    // When Radix mounts the tooltip, paint its text before the browser's
    // next frame. Only the button's own attributes are observed here.
    const observer = new MutationObserver(paint);
    current = { button, words, label, expanded: "false", busy: button.getAttribute("aria-busy"), observer };
    observer.observe(button, { attributeFilter: ["aria-label", "aria-describedby"] });
    if (!style.isConnected) document.head.append(style);
    button.addEventListener("click", click, true);
    paint();
  }

  function dispose() {
    mounting.disconnect();
    clearInterval(timer);
    timer = null;
    queued = "";
    release();
    style.remove();
  }
  function renew() {
    last = performance.now();
    if (!timer) timer = setInterval(() => {
      if (performance.now() - last > lease) dispose();
    }, 1000);
  }
  renew();
  bind();
  return {
    tick(next, finalProbe) {
      renew();
      const action = queued;
      queued = "";
      if (!action) state = next;
      bind();
      paint();
      if (!current && !action && finalProbe) dispose();
      return action || (current ? "" : "unbound");
    },
  };
})()
