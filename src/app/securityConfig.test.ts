import { describe, expect, it } from "vitest";

import indexHtml from "../../index.html?raw";
import capabilityJson from "../../src-tauri/capabilities/default.json";
import tauriConfigJson from "../../src-tauri/tauri.conf.json";

interface TauriWindowConfig {
  label: string;
  create?: boolean;
  width?: number;
  height?: number;
  minWidth?: number;
  minHeight?: number;
  resizable?: boolean;
  shadow?: boolean;
}

interface TauriConfig {
  app: {
    windows: TauriWindowConfig[];
    security: { csp: string; devCsp: string };
  };
}

interface Capability {
  permissions: string[];
}

describe("desktop trust-boundary config", () => {
  it("stamps expanded mode before the renderer's first paint", () => {
    expect(indexHtml).toContain('<html lang="zh-CN" data-window-mode="expanded">');
  });

  it("keeps the main webview under the native navigation builder", () => {
    const config = tauriConfigJson as TauriConfig;
    expect(config.app.windows.find((window) => window.label === "main")?.create).toBe(false);
  });

  it("declares the main window as an expanded workbench", () => {
    const config = tauriConfigJson as TauriConfig;
    expect(config.app.windows.find((window) => window.label === "main")).toMatchObject({
      width: 1440,
      height: 900,
      minWidth: 960,
      minHeight: 640,
      resizable: true,
      shadow: true,
    });
  });

  it("uses a local-only production CSP and a loopback-only HMR policy", () => {
    const { app } = tauriConfigJson as TauriConfig;
    const production = app.security.csp;
    expect(production).toContain("script-src 'self'");
    expect(production).toContain("connect-src 'self' ipc: http://ipc.localhost");
    expect(production).toContain("base-uri 'none'");
    expect(production).toContain("object-src 'none'");
    expect(production).toContain("form-action 'none'");
    expect(production).toContain("frame-ancestors 'none'");
    expect(production).not.toContain("github.com");
    expect(production).not.toContain("agentsmirror.com");
    expect(production).not.toContain("oaistatic.com");

    expect(app.security.devCsp).toContain("ws://127.0.0.1:1420");
    expect(app.security.devCsp).not.toContain("ws://0.0.0.0");
  });

  it("grants only the renderer APIs the app calls", () => {
    const capability = capabilityJson as Capability;
    expect(capability.permissions).toEqual([
      "core:event:allow-listen",
      "core:event:allow-unlisten",
      "core:webview:allow-internal-toggle-devtools",
      // Dragging + zooming are driven by our own drag-region handler
      // (windowDrag.ts) — the built-in internal-toggle-maximize is unused.
      "core:window:allow-start-dragging",
      "core:window:allow-close",
      "core:window:allow-minimize",
      // The expanded workbench offers a native maximize toggle (button and
      // drag-region double-click alike).
      "core:window:allow-toggle-maximize",
      // Window-mode switching stores the expanded size in logical px; the
      // renderer reads the monitor scale to convert onResized's physical px.
      "core:window:allow-scale-factor",
      "dialog:allow-open",
    ]);
    expect(capability.permissions).not.toContain("core:default");
    expect(capability.permissions).not.toContain("updater:default");
    expect(capability.permissions).not.toContain("process:default");
    // Relaunching the Manager after a self-update runs entirely on the Rust
    // side now (`manager_relaunch` -> `AppHandle::request_restart`), so the
    // webview no longer needs the process plugin's restart permission at all.
    expect(capability.permissions).not.toContain("process:allow-restart");
  });
});
