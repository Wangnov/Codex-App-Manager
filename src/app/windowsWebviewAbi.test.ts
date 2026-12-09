import { describe, expect, it } from "vitest";

import lockfile from "../../Cargo.lock?raw";

const packages = lockfile.replaceAll("\r\n", "\n").split("[[package]]").slice(1);

function dependenciesOf(name: string) {
  const entry = packages.find((block) => block.startsWith(`\nname = "${name}"\n`));
  expect(entry, `locked package ${name}`).toBeDefined();
  return entry?.match(/dependencies = \[([\s\S]*?)\]/)?.[1] ?? "";
}

describe("Windows WebView2 ABI dependencies", () => {
  it("resolves the app and Wry to the same WebView2 COM and Windows Core bindings", () => {
    const webviewBindings = packages.filter((entry) => entry.startsWith('\nname = "webview2-com"\n'));
    expect(webviewBindings).toHaveLength(1);
    for (const name of ["codex-app-manager", "wry", "tauri-runtime-wry"]) {
      expect(dependenciesOf(name)).toContain('"webview2-com"');
    }

    const coreBinding = dependenciesOf("webview2-com").match(/"windows-core [^"]+"/)?.[0];
    expect(coreBinding).toBeDefined();
    for (const name of ["codex-app-manager", "wry"]) {
      expect(dependenciesOf(name)).toContain(coreBinding);
    }
  });
});
