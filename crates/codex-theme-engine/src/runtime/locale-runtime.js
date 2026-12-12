(() => {
  "use strict";

  const { ui, plugins } = __CAM_LOCALE_CATALOG__;
  const stamp = __CAM_LOCALE_STAMP__;
  const existing = window.__camLocaleRuntimeV1;
  // A different stamp may mean new selector logic, not just different words.
  if (existing?.version === 1) {
    const current = existing.report?.();
    if (current?.stamp === stamp && current.observerActive) return current;
    existing.remove?.();
  }

  const USER_CONTENT_SELECTOR = [
    "[data-message-author-role]",
    "[data-message-id]",
    "[data-turn]",
    "[data-thread-id]",
    "[data-testid*='project-name']",
    "[data-testid*='branch-name']",
    "[data-testid*='thread-row']",
    "[data-testid*='file-name']",
    "[data-testid*='conversation']",
    "[data-testid*='message']",
    "[data-testid*='task-title']",
    "[data-testid*='thread-title']",
    "[data-testid*='workspace']",
    "[data-testid*='file-label']",
    "[data-testid*='attachment']",
    "[data-testid*='tool-output']",
  ].join(",");
  const PROTECTED_CLASS_SELECTOR = [
    ".task-title",
    ".thread-title",
    ".workspace-name",
    ".file-label",
    ".attachment-name",
    ".tool-output",
    ".diff",
    "[class*='diff-']",
    ".terminal",
    "[class*='terminal']",
    ".monaco-editor",
    "[class*='editor']",
    ".markdown",
    ".ProseMirror",
  ].join(",");
  const CONTENT_PROTECTED_SELECTOR = [
    USER_CONTENT_SELECTOR,
    PROTECTED_CLASS_SELECTOR,
    "pre",
    "code",
    // Native options and outputs can derive their form value from the label.
    "option",
    "output",
    "[contenteditable]:not([contenteditable='false'])",
    "[translate='no']",
    "[data-file-path]",
    "[data-path]",
  ].join(",");
  const PLUGIN_SURFACE_SELECTOR = [
    "[data-plugin-impression-id]",
    "[data-plugin-id]",
    "[data-testid*='plugin-card']",
    "[data-testid*='plugin-detail']",
    "[data-testid*='plugin-marketplace']",
  ].join(",");
  const UI_SURFACE_SELECTOR = [
    PLUGIN_SURFACE_SELECTOR,
    "button",
    "[role='button']",
    "[role='dialog']",
    "[role='alertdialog']",
    "[role='menu']",
    "[role='menuitem']",
    "[role='menuitemcheckbox']",
    "[role='menuitemradio']",
    "[role='tooltip']",
    "[role='switch']",
    "[role='checkbox']",
    "[role='combobox']",
    "[role='listbox']",
    "[role='option']",
    "[role='menubar']",
    "[role='tab']",
    "[role='tablist']",
    "[role='toolbar']",
    "[role='search']",
    "[role='status']",
    "[role='alert']",
    "label",
    "input[placeholder]",
    "textarea[placeholder]",
    "[data-testid*='settings']",
    "[data-testid*='preferences']",
    "[data-testid*='command-menu']",
  ].join(",");
  const TRANSLATABLE_ATTRIBUTES = ["aria-label", "title", "placeholder"];
  const SCOPE_ATTRIBUTES = [
    "class", "role", "translate", "contenteditable", "data-testid",
    "data-plugin-impression-id", "data-plugin-id", "data-message-author-role",
    "data-message-id", "data-turn", "data-thread-id", "data-file-path", "data-path",
  ];

  const catalogEntries = Object.keys(ui).length + Object.keys(plugins).length;
  let observerActive = true;
  const translatedText = new Map();
  const translatedAttributes = new Map();

  function lookup(element, original) {
    if (!original) return;
    const key = original.trim();
    const generic = ui[key];
    const plugin = plugins[key];
    if (typeof generic !== "string" && typeof plugin !== "string") return;
    if (element.closest(CONTENT_PROTECTED_SELECTOR)) return;
    const replacement = typeof plugin === "string" && element.closest(PLUGIN_SURFACE_SELECTOR)
      ? plugin : generic;
    if (typeof replacement !== "string" || replacement === key || !element.closest(UI_SURFACE_SELECTOR)) return;
    return original.replace(key, () => replacement);
  }

  function transparent(color) {
    // Computed colors use either legacy rgba() or a slash before the alpha.
    return color === "transparent" || /(?:^rgba\([^)]*,|\/)\s*0(?:\.0+)?%?\s*\)$/.test(color);
  }

  function visibleGlyphs(style) {
    return style.display !== "none" && style.visibility !== "hidden" &&
      style.visibility !== "collapse" && style.opacity !== "0" && style.fontSize !== "0px" &&
      !transparent(style.color) && !transparent(style.webkitTextFillColor);
  }

  function visiblePlaceholder(element, style) {
    // Hosts without layout cannot resolve pseudo-element styles or box sizes.
    if (!element.checkVisibility) return visibleGlyphs(style);
    const box = element.getBoundingClientRect();
    const px = value => Number.parseFloat(value) || 0;
    return box.width > 0 && box.height > 0 &&
      element.clientWidth > px(style.paddingLeft) + px(style.paddingRight) &&
      element.clientHeight > px(style.paddingTop) + px(style.paddingBottom) &&
      visibleGlyphs(window.getComputedStyle(element, "::placeholder"));
  }

  // A control moved into a shadow tree or another document is still connected,
  // but this observer can no longer see its scope or changes to its content.
  const inDocument = node => node?.getRootNode() === document;
  const clipsOverflow = /^(hidden|clip|scroll|auto|overlay)$/;
  function visibleElement(element, textNode) {
    if (!inDocument(element)) return false;
    if (element.checkVisibility?.({ checkOpacity: true, checkVisibilityCSS: true }) === false) {
      // display:contents has no box of its own, but its text can still render.
      if (!textNode || window.getComputedStyle(element).display !== "contents") return false;
    }
    const layout = typeof window.Range?.prototype.getClientRects === "function";
    let left = 0, top = 0, right = window.innerWidth, bottom = window.innerHeight;
    for (let current = element; current; current = current.parentElement) {
      if (current.hidden || current.getAttribute("aria-hidden") === "true") return false;
      if (current.localName === "details" && !current.open &&
          !current.querySelector(":scope > summary")?.contains(element)) return false;
      const style = current.getAttribute("style") || "";
      if (/display\s*:\s*none|visibility\s*:\s*hidden/i.test(style)) return false;
      const computed = window.getComputedStyle?.(current);
      if (current === element && computed &&
          !(textNode ? visibleGlyphs(computed) : visiblePlaceholder(element, computed))) return false;
      if (
        computed &&
        (computed.display === "none" ||
          computed.visibility === "hidden" ||
          computed.visibility === "collapse" ||
          computed.opacity === "0" ||
          computed.contentVisibility === "hidden")
      ) {
        return false;
      }
      // checkVisibility() allows boxes entirely clipped by a collapsed panel
      // or scrolled out of view. Intersect each clipping axis independently.
      if (!layout || !computed || current === document.documentElement ||
          computed.display === "contents" || computed.display === "inline") continue;
      const clipX = clipsOverflow.test(computed.overflowX || computed.overflow);
      const clipY = clipsOverflow.test(computed.overflowY || computed.overflow);
      if (!clipX && !clipY) continue;
      const box = current.getBoundingClientRect();
      if (clipX) {
        const x = box.left + current.clientLeft;
        left = Math.max(left, x);
        right = Math.min(right, x + current.clientWidth);
      }
      if (clipY) {
        const y = box.top + current.clientTop;
        top = Math.max(top, y);
        bottom = Math.min(bottom, y + current.clientHeight);
      }
      if (right <= left || bottom <= top) return false;
    }
    if (!layout) return true;
    const intersects = rect => Math.min(rect.right, right) > Math.max(rect.left, left) &&
      Math.min(rect.bottom, bottom) > Math.max(rect.top, top);
    if (!textNode) return intersects(element.getBoundingClientRect());
    const range = document.createRange();
    range.selectNodeContents(textNode);
    return Array.from(range.getClientRects()).some(intersects);
  }

  function translateText(node) {
    const parent = node.parentElement;
    const previous = translatedText.get(node);
    const value = node.nodeValue;
    // Reuse our source only while Codex hasn't written a new value.
    const original = previous?.replacement === value ? previous.original : value;
    const replacement = inDocument(parent) && !parent.matches("textarea, input, script, style")
      ? lookup(parent, original) : undefined;
    const next = replacement ?? original;
    if (next !== value) node.nodeValue = next;
    if (replacement) translatedText.set(node, { original, replacement });
    else translatedText.delete(node);
  }

  function translateAttributes(element) {
    let attributes = translatedAttributes.get(element);
    const observed = inDocument(element);
    for (const name of TRANSLATABLE_ATTRIBUTES) {
      const value = element.getAttribute(name);
      const previous = attributes?.get(name);
      const original = previous?.replacement === value ? previous.original : value;
      const replacement = observed ? lookup(element, original) : undefined;
      const next = replacement ?? original;
      if (next !== value) element.setAttribute(name, next);
      if (!replacement) {
        attributes?.delete(name);
        continue;
      }
      if (!attributes) {
        attributes = new Map();
        translatedAttributes.set(element, attributes);
      }
      attributes.set(name, { original, replacement });
    }
    if (attributes?.size === 0) translatedAttributes.delete(element);
  }

  function restoreTranslations() {
    for (const [node, translation] of translatedText) {
      if (node.nodeValue === translation.replacement) node.nodeValue = translation.original;
    }
    translatedText.clear();
    for (const [element, attributes] of translatedAttributes) {
      for (const [name, translation] of attributes) {
        if (element.getAttribute(name) === translation.replacement) {
          element.setAttribute(name, translation.original);
        }
      }
    }
    translatedAttributes.clear();
  }

  function scan(root) {
    if (!root) return;
    if (root.nodeType === Node.TEXT_NODE) {
      translateText(root);
      return;
    }
    if (root.nodeType !== Node.ELEMENT_NODE && root.nodeType !== Node.DOCUMENT_NODE) return;
    if (root.nodeType === Node.ELEMENT_NODE) translateAttributes(root);

    const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
    let node = walker.nextNode();
    while (node) {
      if (node.nodeType === Node.TEXT_NODE) translateText(node);
      else translateAttributes(node);
      node = walker.nextNode();
    }
  }

  function translatedNodeCount() {
    const visible = new Set();
    for (const [node, translation] of translatedText) {
      const element = node.parentElement;
      if (!inDocument(element)) {
        translateText(node);
      } else if (node.nodeValue !== translation.replacement) {
        translatedText.delete(node);
      } else if (visibleElement(element, node)) {
        visible.add(element);
      }
    }
    for (const [element, attributes] of translatedAttributes) {
      if (!inDocument(element)) {
        translateAttributes(element);
        continue;
      }
      for (const [name, translation] of attributes) {
        if (element.getAttribute(name) !== translation.replacement) attributes.delete(name);
      }
      if (attributes.size === 0) {
        translatedAttributes.delete(element);
      } else if (
        // Titles and accessibility labels are not displayed text. A control's
        // value can change without a mutation, so check its live state here.
        attributes.has("placeholder") &&
        element.matches(":placeholder-shown") &&
        visibleElement(element)
      ) {
        visible.add(element);
      }
    }
    return visible.size;
  }

  // A renderer write takes ownership even if it repeats our exact Chinese
  // value. Release the whole batch before a scope change can rescan it.
  function releaseAppWrites(records) {
    for (const { type, target, attributeName } of records) {
      if (type === "characterData") translatedText.delete(target);
      if (type === "attributes" && TRANSLATABLE_ATTRIBUTES.includes(attributeName)) {
        const attributes = translatedAttributes.get(target);
        attributes?.delete(attributeName);
        if (attributes?.size === 0) translatedAttributes.delete(target);
      }
    }
  }

  const classProbe = document.createElement("span");
  function flush(records) {
    if (!observerActive || !records.length) return;
    releaseAppWrites(records);
    const roots = new Set();
    for (const record of records) {
      const { target, attributeName } = record;
      if (record.type === "attributes") {
        if (TRANSLATABLE_ATTRIBUTES.includes(attributeName)) {
          translateAttributes(target);
          continue;
        }
        // A hover or animation class must not trigger a whole subtree scan.
        if (attributeName === "class") {
          classProbe.className = record.oldValue || "";
          if (classProbe.matches(PROTECTED_CLASS_SELECTOR) === target.matches(PROTECTED_CLASS_SELECTOR)) continue;
        }
        roots.add(target);
      } else if (record.type === "characterData") {
        translateText(target);
      } else {
        for (const node of record.addedNodes) roots.add(node);
        // Restore detached controls before dropping ownership.
        for (const node of record.removedNodes) if (!inDocument(node)) roots.add(node);
      }
    }
    for (const root of roots) scan(root);
    // The callback (or report) drained the external queue before this
    // synchronous pass. Do not mistake its own translations for app edits.
    observer.takeRecords();
  }

  const observer = new MutationObserver(flush);

  const api = {
    version: 1,
    remove() {
      releaseAppWrites(observer.takeRecords());
      observer.disconnect();
      observerActive = false;
      restoreTranslations();
      document.documentElement.removeAttribute("data-cam-locale");
      delete window.__camLocaleRuntimeV1;
    },
    report() {
      flush(observer.takeRecords());
      return {
        version: 1,
        stamp,
        observerActive,
        catalogEntries,
        translatedNodes: translatedNodeCount(),
      };
    },
  };

  window.__camLocaleRuntimeV1 = api;
  document.documentElement.dataset.camLocale = stamp;
  scan(document.documentElement);
  observer.observe(document.documentElement, {
    subtree: true,
    childList: true,
    characterData: true,
    attributes: true,
    attributeFilter: [...TRANSLATABLE_ATTRIBUTES, ...SCOPE_ATTRIBUTES],
    attributeOldValue: true,
  });
  return api.report();
})();
