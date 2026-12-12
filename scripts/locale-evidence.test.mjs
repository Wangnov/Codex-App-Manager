import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { runInNewContext } from "node:vm";

import { render } from "@testing-library/react";
import { createElement } from "react";
import { describe, expect, it } from "vitest";

const source = await readFile(
  join(import.meta.dirname, "../crates/codex-theme-engine/src/native_hot.rs"),
  "utf8",
);
const expression = source.match(/const LOADED_CATALOG_RESOURCES_JS: &str = r#"([\s\S]*?)"#;/)[1];
const active = source.match(/const ACTIVE_CATALOG_JS: &str = r#"([\s\S]*?)"#;/)[1];
const snapshot = source.match(/const LOCALE_SNAPSHOT_JS: &str = r#"([\s\S]*?)"#;/)[1];
const catalog = "app://-/assets/locales/zh-CN.keys.b37e71ccc17e4b44.8e7a5dbe763daefe.json.codex-gzip";
const legacy = "app://-/webview/assets/zh-CN-ClxN0P7N.js";

function loaded(...entries) {
  return runInNewContext(expression, {
    performance: { getEntriesByType: (type) => type === "resource" ? entries : [] },
  });
}

describe("Codex language recovery", () => {
  function settings(initial, writable = true) {
    let value = initial;
    const writes = [];
    const api = {
      read: async ({ key, default: fallback }) => key === "localeOverride" ? value ?? fallback : undefined,
      write: async ({ key }, next) => {
        writes.push([key, next]);
        if (writable) value = next;
      },
    };
    return { run: runInNewContext(snapshot, { window: { __camThemeSettingsV1: api } }), api, writes };
  }

  it.each([[null, "zh-CN"], ["en-US", "zh-CN"], ["zh-CN", null]])(
    "restores the native override %s after a failed switch to %s",
    async (previous, applied) => {
      const { run, api, writes } = settings(previous);
      const saved = await run();
      expect(saved.values.localeOverride).toBe(previous);
      expect(writes).toEqual([]);
      await api.write({ key: "localeOverride" }, applied);
      expect(await run({ previous: saved.values.localeOverride, applied })).toEqual(saved);
      expect(writes).toEqual([["localeOverride", applied], ["localeOverride", previous]]);
    },
  );

  it("leaves a newer manual choice intact", async () => {
    const { run, writes } = settings("fr-FR");
    const result = await run({ previous: null, applied: "zh-CN" });
    expect(result.values.localeOverride).toBe("fr-FR");
    expect(writes).toEqual([]);
  });

  it("fails closed on invalid snapshots and unsuccessful restoration", async () => {
    expect((await settings({}).run()).ok).toBe(false);
    const result = await settings("zh-CN", false).run({ previous: null, applied: "zh-CN" });
    expect(result.ok).toBe(false);
    expect(result.error).toContain("setting-verification-failed");
  });
});

describe("renderer catalog resource timing", () => {
  it("ignores preload links and settings discovery fetches of legacy chunks", () => {
    const response = { responseStatus: 200, encodedBodySize: 250 };
    expect(loaded(
      { ...response, name: legacy, initiatorType: "fetch" },
      { ...response, name: legacy, initiatorType: "link" },
      { ...response, name: catalog, initiatorType: "link" },
    )).toEqual([]);
  });

  it("accepts nonempty cached or custom-protocol responses, including legacy chunks", () => {
    expect(loaded(
      { name: catalog, initiatorType: "fetch", responseStatus: 200, transferSize: 0, decodedBodySize: 1536 },
      { name: legacy, initiatorType: "script", responseStatus: 0, encodedBodySize: 320 },
      { name: catalog, initiatorType: "fetch", decodedBodySize: 1536 },
    )).toEqual([catalog, legacy, catalog]);
  });

  it("rejects empty or aborted requests, even with a matching URL or transferred headers", () => {
    expect(loaded(
      { name: catalog, initiatorType: "fetch", responseStatus: 0, encodedBodySize: 0, decodedBodySize: 0 },
      { name: legacy, initiatorType: "script", responseStatus: 200, transferSize: 300, encodedBodySize: 0 },
      { name: catalog, initiatorType: "fetch", transferSize: 300 },
      { name: catalog.replace("app:", "https:"), initiatorType: "fetch", responseStatus: 0, decodedBodySize: 32 },
    )).toEqual([]);
  });

  it("rejects errors, redirects and incomplete responses even if they carry a body", () => {
    const failures = [204, 205, 206, 302, 404, 500].map((responseStatus) => ({
      name: catalog, initiatorType: "fetch", responseStatus, decodedBodySize: 123,
    }));
    expect(loaded(...failures)).toEqual([]);
    expect(loaded(...failures, { name: legacy, initiatorType: "script", responseStatus: 200, encodedBodySize: 256 })).toEqual([legacy]);
  });
});

describe("mounted renderer catalog", () => {
  it("follows the committed language across successive React renders", () => {
    function Provider({ messages }) {
      return createElement("span", null, messages.title);
    }
    Provider.displayName = "IntlProvider";
    const container = document.body.appendChild(document.createElement("div"));
    container.id = "root";
    const page = (locale, title) => createElement(Provider, { locale, messages: { title } });
    const { rerender } = render(page("en-US", "Settings"), { container });
    const inspect = () => runInNewContext(active, { document });
    expect(inspect()).toBeNull();

    // React alternates between two trees. A stale root can still contain Chinese after switching back.
    const chinese = { locale: "zh-CN", translated: true };
    rerender(page("zh-CN", "设置"));
    expect(inspect()).toEqual(chinese);
    rerender(page("en-US", "Settings"));
    expect(inspect()).toBeNull();
    rerender(page("zh-CN", "设置"));
    expect(inspect()).toEqual(chinese);
  });

  function mounted(messages, locale = "zh-CN") {
    const current = { child: {
      type: { displayName: "IntlProvider" },
      memoizedProps: { locale, messages },
      pendingProps: { locale: "zh-CN", messages: { title: "未提交的中文" } },
    } };
    const root = { __reactContainer$test: { stateNode: { current } } };
    return runInNewContext(active, {
      document: { documentElement: { lang: "zh-CN" }, getElementById: id => id === "root" ? root : null },
    });
  }

  it("does not accept an HTML language, empty catalog or pending render", () => {
    expect(mounted(undefined)).toBeNull();
    expect(mounted({})).toBeNull();
    expect(mounted({ title: "Settings" })).toBeNull();
  });

  it("identifies an active dictionary when there are no resource timings or supplemental translations", () => {
    expect(mounted({ title: "设置" })).toEqual({ locale: "zh-CN", translated: true });
    expect(mounted({ title: "設定" }, "zh-TW").locale).toBe("zh-TW");
  });

  it("recognizes mounted ICU literals when the only request was a preload", () => {
    expect(loaded({ name: legacy, initiatorType: "link", responseStatus: 200, decodedBodySize: 256 })).toEqual([]);
    const title = [{ type: 0, value: "设置" }];
    expect(mounted({ title })).toEqual({ locale: "zh-CN", translated: true });
    const nested = [{ type: 8, value: "strong", children: title }];
    for (const type of [5, 6]) {
      const message = [{ type, value: "count", options: { other: { value: nested } } }];
      expect(mounted({ message })).toEqual({ locale: "zh-CN", translated: true });
    }
  });

  it("does not confuse ICU identifiers with translated text", () => {
    const title = [
      { type: 1, value: "用户名" },
      { type: 8, value: "强调", children: [{ type: 0, value: "Settings" }] },
      { type: 5, value: "kind", options: { 中文: { value: [{ type: 0, value: "Chinese" }] } } },
    ];
    expect(mounted({ title })).toEqual({ locale: "zh-CN", translated: false });
  });
});
