import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { managerApi } from "../../services/managerApi";
import type { OperationSnapshot } from "../../shared/types";
import { useOperationReattach } from "./useOperationReattach";

vi.mock("../../services/managerApi", () => ({
  errorCode: (error: { code?: string } | null) => error?.code ?? null,
  managerApi: {
    getOperationSnapshot: vi.fn(),
    getPausedOperationSnapshot: vi.fn(),
    getOperationCompletion: vi.fn(),
  },
}));

const getSnapshot = vi.mocked(managerApi.getOperationSnapshot);
const getPausedSnapshot = vi.mocked(managerApi.getPausedOperationSnapshot);
const getCompletion = vi.mocked(managerApi.getOperationCompletion);

const ACTIVE: OperationSnapshot = {
  id: "op-42",
  kind: "update",
  phase: "downloading",
  progress: {
    downloaded: 512,
    total: 2048,
    source: "cdn.test",
    operationId: "op-42",
  },
  paused: false,
  cancellable: true,
  interruptible: true,
};

describe("useOperationReattach", () => {
  beforeEach(() => {
    getSnapshot.mockReset();
    getPausedSnapshot.mockReset();
    getCompletion.mockReset();
    getPausedSnapshot.mockResolvedValue(null);
    getCompletion.mockResolvedValue(null);
  });

  it("restores busy/progress and rebuilds the listener from a backend snapshot", async () => {
    getSnapshot.mockResolvedValue(ACTIVE);
    const startDlListen = vi.fn(async () => () => {});
    const applySnapshotProgress = vi.fn();
    const resetStop = vi.fn();
    const setBusy = vi.fn();
    const setPaused = vi.fn();
    const onOperationEnded = vi.fn();

    renderHook(() =>
      useOperationReattach({
        startDlListen,
        applySnapshotProgress,
        resetStop,
        setBusy,
        setPaused,
        onOperationEnded,
        isLocallyBusy: () => false,
      }),
    );

    await waitFor(() => {
      expect(setBusy).toHaveBeenCalledWith("perform");
    });
    expect(applySnapshotProgress).toHaveBeenCalledWith(ACTIVE.progress);
    expect(setPaused).toHaveBeenCalledWith(null);
    expect(startDlListen).toHaveBeenCalledWith({
      operationId: "op-42",
      preserveProgress: true,
    });
  });

  it("restores a paused download screen from snapshot", async () => {
    getSnapshot.mockResolvedValue({
      ...ACTIVE,
      kind: "install",
      paused: true,
      progress: { downloaded: 10, total: 100, source: "x" },
    });
    const setBusy = vi.fn();
    const setPaused = vi.fn();

    renderHook(() =>
      useOperationReattach({
        startDlListen: vi.fn(async () => () => {}),
        applySnapshotProgress: vi.fn(),
        resetStop: vi.fn(),
        setBusy,
        setPaused,
        onOperationEnded: vi.fn(),
        isLocallyBusy: () => false,
      }),
    );

    await waitFor(() => {
      expect(setBusy).toHaveBeenCalledWith("install");
    });
    expect(setPaused).toHaveBeenCalledWith({
      kind: "install",
      dl: { downloaded: 10, total: 100, source: "x" },
    });
  });

  it("unlocks a retained pause even if the launch result never arrives", async () => {
    vi.useFakeTimers();
    try {
      const id = "skydive:" + crypto.randomUUID();
      sessionStorage.setItem("cam.win.skydive-request", id);
      getSnapshot.mockResolvedValue(null);
      getPausedSnapshot.mockResolvedValue({ ...ACTIVE, paused: true });
      getCompletion.mockReturnValueOnce(new Promise(() => {}));
      const onOperationEnded = vi.fn();
      const setPaused = vi.fn();
      const view = renderHook(() => useOperationReattach({
        startDlListen: vi.fn(async () => () => {}), setPaused, onOperationEnded,
        applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy: vi.fn(),
        isLocallyBusy: () => false,
      }));
      await act(async () => { await vi.advanceTimersByTimeAsync(16_000); });
      expect(onOperationEnded).toHaveBeenCalledWith("launch", "unavailable", true);
      expect(setPaused).toHaveBeenCalledWith({ kind: "perform", dl: ACTIVE.progress });
      expect(sessionStorage.getItem("cam.win.skydive-request")).toBe(id);
      view.unmount();
    } finally {
      vi.useRealTimers();
      sessionStorage.removeItem("cam.win.skydive-request");
    }
  });

  it("keeps polling when the listener is late and releases it after completion", async () => {
    let register!: (stop: () => void) => void;
    const delayed = new Promise<() => void>((resolve) => { register = resolve; });
    const stop = vi.fn();
    getSnapshot.mockResolvedValueOnce(ACTIVE).mockResolvedValue(null);
    const onOperationEnded = vi.fn();
    renderHook(() => useOperationReattach({
      startDlListen: () => delayed, onOperationEnded, setPaused: vi.fn(),
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy: vi.fn(),
      isLocallyBusy: () => false,
    }));
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalledOnce(), { timeout: 3000 });
    await act(async () => { register(stop); await delayed; });
    expect(stop).toHaveBeenCalledOnce();
  });

  it("invalidates the initial install status after an untracked uninstall", async () => {
    getSnapshot.mockResolvedValueOnce({ ...ACTIVE, kind: "uninstall", progress: null })
      .mockResolvedValue(null);
    const onIdle = vi.fn();
    const startDlListen = vi.fn(async () => () => {});
    renderHook(() => useOperationReattach({
      onIdle, startDlListen, setPaused: vi.fn(), onOperationEnded: vi.fn(),
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy: vi.fn(),
      isLocallyBusy: () => false,
    }));
    await waitFor(() => expect(onIdle).toHaveBeenCalledWith(true), { timeout: 3000 });
    expect(startDlListen).not.toHaveBeenCalled();
  });

  it("remembers a writer seen only while reading the retained pause", async () => {
    getSnapshot.mockResolvedValue(null);
    getPausedSnapshot.mockRejectedValueOnce({ code: "operation_busy" });
    const onIdle = vi.fn();
    renderHook(() => useOperationReattach({
      onIdle, startDlListen: vi.fn(), setPaused: vi.fn(), onOperationEnded: vi.fn(),
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy: vi.fn(),
      isLocallyBusy: () => false,
    }));
    await waitFor(() => expect(onIdle).toHaveBeenCalledWith(true), { timeout: 3000 });
    expect(getPausedSnapshot).toHaveBeenCalledTimes(2);
  });

  it.each(["launch-codex", "launch-skydive"] as const)(
    "recovers an earlier paused transfer after %s releases the lease",
    async (kind) => {
      getSnapshot.mockResolvedValueOnce({
        ...ACTIVE, kind, id: "different-launch-id", phase: "preparing", progress: null,
      }).mockResolvedValue(null);
      getPausedSnapshot.mockResolvedValue({ ...ACTIVE, paused: true });
      const setPaused = vi.fn();
      const startDlListen = vi.fn(async () => () => {});
      const onOperationEnded = vi.fn();
      renderHook(() => useOperationReattach({
        startDlListen, setPaused, onOperationEnded,
        applySnapshotProgress: vi.fn(),
        resetStop: vi.fn(),
        setBusy: vi.fn(),
        isLocallyBusy: () => false,
      }));
      await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("launch", undefined, true), { timeout: 3000 });
      expect(setPaused).toHaveBeenLastCalledWith({ kind: "perform", dl: ACTIVE.progress });
      expect(getCompletion).not.toHaveBeenCalled();
      expect(startDlListen).not.toHaveBeenCalled();
    },
  );

  it("recovers a finished launch when a transfer was already active at remount", async () => {
    const id = "skydive:" + crypto.randomUUID();
    const result = { id, kind: "launch-skydive", phase: "finishing", state: "succeeded" } as const;
    sessionStorage.setItem("cam.win.skydive-request", id);
    getSnapshot.mockResolvedValue(ACTIVE);
    getCompletion.mockResolvedValue(result);
    const onOperationEnded = vi.fn();
    const setBusy = vi.fn();
    const mount = () => renderHook(() => useOperationReattach({
      startDlListen: vi.fn(async () => () => {}), setPaused: vi.fn(), onOperationEnded,
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy, isLocallyBusy: () => false,
    }));
    const view = mount();
    await waitFor(() => expect(setBusy).toHaveBeenCalledWith("perform"));
    expect(getCompletion).toHaveBeenCalledWith(id);
    expect(onOperationEnded).not.toHaveBeenCalled();
    view.unmount();
    expect(sessionStorage.getItem("cam.win.skydive-request")).toBe(id);
    mount();
    await waitFor(() => expect(setBusy).toHaveBeenCalledTimes(2));
    getSnapshot.mockResolvedValue(null);
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("transfer", result, false), { timeout: 3000 });
    expect(sessionStorage.getItem("cam.win.skydive-request")).toBeNull();
  });

  it("finds a launch that completes entirely between idle snapshots", async () => {
    const id = "skydive:" + crypto.randomUUID();
    const result = {
      id, kind: "launch-skydive", phase: "finishing", state: "failed-before-commit",
      errorCode: "stale_expectation",
    } as const;
    getSnapshot.mockResolvedValue(null);
    getCompletion.mockResolvedValueOnce(null).mockResolvedValue(result);
    const onOperationEnded = vi.fn();
    renderHook(() => useOperationReattach({
      resumeLaunchId: id, startDlListen: vi.fn(), setPaused: vi.fn(), onOperationEnded,
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy: vi.fn(), isLocallyBusy: () => false,
    }));
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("launch", result, false), { timeout: 3000 });
    expect(getCompletion).toHaveBeenCalledTimes(2);
  });

  it("re-reads an early missing receipt after observing the corresponding launch", async () => {
    const id = "skydive:" + crypto.randomUUID();
    sessionStorage.setItem("cam.win.skydive-request", id);
    const result = { id, kind: "launch-skydive", phase: "finishing", state: "succeeded" } as const;
    getSnapshot.mockResolvedValueOnce(null)
      .mockResolvedValueOnce({ ...ACTIVE, id, kind: "launch-skydive" })
      .mockResolvedValue(null);
    getCompletion.mockResolvedValueOnce(null).mockResolvedValue(result);
    const onOperationEnded = vi.fn();
    const hook = renderHook(() => useOperationReattach({
      startDlListen: vi.fn(), setPaused: vi.fn(), onOperationEnded,
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy: vi.fn(), isLocallyBusy: () => false,
    }));
    try {
      await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("launch", result, false), { timeout: 3000 });
      expect(getCompletion).toHaveBeenCalledTimes(2);
    } finally {
      hook.unmount();
      sessionStorage.removeItem("cam.win.skydive-request");
    }
  });

  it("drops download controls while waiting for a subsequent uninstall", async () => {
    getSnapshot.mockResolvedValueOnce(ACTIVE)
      .mockResolvedValueOnce({ ...ACTIVE, id: "next", kind: "uninstall", progress: null })
      .mockResolvedValue(null);
    const onOperationEnded = vi.fn();
    const stop = vi.fn();
    const setBusy = vi.fn();
    const resetStop = vi.fn();
    const applySnapshotProgress = vi.fn();
    renderHook(() => useOperationReattach({
      startDlListen: vi.fn(async () => stop), setPaused: vi.fn(), onOperationEnded,
      applySnapshotProgress, resetStop, setBusy, isLocallyBusy: () => false,
    }));
    await waitFor(() => expect(setBusy).toHaveBeenLastCalledWith("plan"), { timeout: 3000 });
    expect(stop).toHaveBeenCalledOnce();
    expect(resetStop).toHaveBeenCalledOnce();
    expect(applySnapshotProgress).toHaveBeenLastCalledWith(null);
    expect(onOperationEnded).not.toHaveBeenCalled();
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("install-changed", undefined, false),
      { timeout: 3500 });
    expect(setBusy).toHaveBeenLastCalledWith(null);
  });

  it.each([true, false])("uses the pause state after a slow launch receipt (paused=%s)", async (paused) => {
    const id = "skydive:" + crypto.randomUUID();
    const result = { id, kind: "launch-skydive", phase: "finishing", state: "succeeded" } as const;
    const transfer = { ...ACTIVE, paused: true };
    getSnapshot.mockResolvedValue(null);
    getPausedSnapshot.mockResolvedValue(paused ? null : transfer);
    getCompletion.mockImplementationOnce(async () => {
      getPausedSnapshot.mockResolvedValue(paused ? transfer : null);
      return result;
    });
    const onOperationEnded = vi.fn();
    const setPaused = vi.fn();
    renderHook(() => useOperationReattach({
      resumeLaunchId: id, startDlListen: vi.fn(), setPaused, onOperationEnded,
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy: vi.fn(), isLocallyBusy: () => false,
    }));
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("launch", result, paused));
    expect(setPaused).toHaveBeenCalledTimes(paused ? 1 : 0);
  });

  it("keeps the new transfer when the lease changes during a launch result read", async () => {
    const id = "skydive:" + crypto.randomUUID();
    sessionStorage.setItem("cam.win.skydive-request", id);
    const result = { id, kind: "launch-skydive", phase: "finishing", state: "succeeded" } as const;
    getSnapshot.mockResolvedValue(null);
    getCompletion.mockImplementationOnce(async () => {
      getSnapshot.mockResolvedValue(ACTIVE);
      return result;
    });
    const startDlListen = vi.fn(async () => vi.fn());
    const setBusy = vi.fn();
    const onOperationEnded = vi.fn();
    const hook = renderHook(() => useOperationReattach({
      startDlListen, setPaused: vi.fn(), onOperationEnded,
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy, isLocallyBusy: () => false,
    }));
    try {
      await waitFor(() => expect(startDlListen).toHaveBeenCalledOnce());
      expect(setBusy).toHaveBeenLastCalledWith("perform");
      expect(onOperationEnded).not.toHaveBeenCalled();
      getSnapshot.mockResolvedValue(null);
      await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("transfer", result, false), { timeout: 3000 });
    } finally {
      hook.unmount();
      sessionStorage.removeItem("cam.win.skydive-request");
    }
  });

  it("tracks the next transfer before releasing the UI and preserves the previous launch result", async () => {
    const id = "skydive:" + crypto.randomUUID();
    const result = { id, kind: "launch-skydive", phase: "finishing", state: "succeeded" } as const;
    getSnapshot.mockResolvedValueOnce({ ...ACTIVE, id, kind: "launch-skydive" }).mockResolvedValue(ACTIVE);
    getCompletion.mockRejectedValueOnce(new Error("result unavailable")).mockResolvedValue(result);
    const unlisten = vi.fn();
    const startDlListen = vi.fn(async () => unlisten);
    const onOperationEnded = vi.fn();
    const setBusy = vi.fn();
    renderHook(() => useOperationReattach({
      startDlListen, setPaused: vi.fn(), onOperationEnded,
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy, isLocallyBusy: () => false,
    }));
    await waitFor(() => expect(startDlListen).toHaveBeenCalledWith({
      operationId: ACTIVE.id, preserveProgress: true,
    }), { timeout: 3000 });
    expect(onOperationEnded).not.toHaveBeenCalled();
    expect(setBusy).toHaveBeenLastCalledWith("perform");
    expect(setBusy).not.toHaveBeenCalledWith(null);
    getSnapshot.mockResolvedValue(null);
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("transfer", result, false), { timeout: 3000 });
    expect(unlisten).toHaveBeenCalledOnce();
    expect(setBusy).toHaveBeenLastCalledWith(null);
  });

  it("retries a failed terminal pause read before declaring a launch finished", async () => {
    getSnapshot.mockResolvedValueOnce({ ...ACTIVE, kind: "launch-codex" }).mockResolvedValue(null);
    getPausedSnapshot.mockRejectedValueOnce(new Error("IPC")).mockResolvedValue({ ...ACTIVE, paused: true });
    const onOperationEnded = vi.fn();
    const setPaused = vi.fn();
    renderHook(() => useOperationReattach({
      startDlListen: vi.fn(async () => () => {}), setPaused, onOperationEnded,
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy: vi.fn(), isLocallyBusy: () => false,
    }));
    await waitFor(() => expect(getPausedSnapshot).toHaveBeenCalledTimes(1), { timeout: 3000 });
    expect(onOperationEnded).not.toHaveBeenCalled();
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("launch", undefined, true), { timeout: 3000 });
    expect(setPaused).toHaveBeenLastCalledWith({ kind: "perform", dl: ACTIVE.progress });
  });

  it("retains the launch ID through a temporary snapshot or result read failure", async () => {
    const id = "skydive:" + crypto.randomUUID();
    const result = { id, kind: "launch-skydive", phase: "finishing", state: "succeeded" } as const;
    sessionStorage.setItem("cam.win.skydive-request", id);
    getSnapshot.mockResolvedValueOnce({ ...ACTIVE, id, kind: "launch-skydive" })
      .mockRejectedValueOnce(new Error("temporary")).mockResolvedValue(null);
    getCompletion.mockRejectedValueOnce(new Error("temporary")).mockResolvedValue(result);
    const onOperationEnded = vi.fn();
    renderHook(() => useOperationReattach({
      startDlListen: vi.fn(async () => () => {}), setPaused: vi.fn(), onOperationEnded,
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy: vi.fn(), isLocallyBusy: () => false,
    }));
    await waitFor(() => expect(getCompletion).toHaveBeenCalledTimes(1), { timeout: 3000 });
    expect(sessionStorage.getItem("cam.win.skydive-request")).toBe(id);
    expect(onOperationEnded).not.toHaveBeenCalled();
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("launch", result, false), { timeout: 3000 });
    expect(sessionStorage.getItem("cam.win.skydive-request")).toBeNull();
  });

  it("keeps the exact historical target when a reattached pause ends its lease", async () => {
    const historical = {
      selection: {
        releaseTag: "codex-app-26.623.101652",
        version: "26.623.101652",
        assetName: "Codex-mac-arm64.dmg",
        architecture: "arm64" as const,
        format: "dmg" as const,
        packageVersion: null,
        localPath: null,
        localFileName: null,
      },
      blockUpdates: true,
      expectation: {
        platform: "macos" as const,
        currentPath: "/Applications/Codex.app",
        currentBuild: 5813,
      },
    };
    const paused = {
      ...ACTIVE,
      paused: true,
      historical,
    };
    getSnapshot.mockResolvedValueOnce(paused).mockResolvedValueOnce(null);
    getPausedSnapshot.mockResolvedValue(paused);
    const setPaused = vi.fn();
    const onOperationEnded = vi.fn();

    renderHook(() =>
      useOperationReattach({
        startDlListen: vi.fn(async () => () => {}),
        applySnapshotProgress: vi.fn(),
        resetStop: vi.fn(),
        setBusy: vi.fn(),
        setPaused,
        onOperationEnded,
        isLocallyBusy: () => false,
      }),
    );

    await waitFor(() => {
      expect(setPaused).toHaveBeenCalledWith({
        kind: "perform",
        dl: ACTIVE.progress,
        historical,
      });
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 850));
    });
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalled());
    expect(setPaused).not.toHaveBeenCalledWith(null);
  });

  it("drops an unconfirmed pause when the transfer finishes before cancellation", async () => {
    getSnapshot.mockResolvedValueOnce({ ...ACTIVE, paused: true }).mockResolvedValue(null);
    const setPaused = vi.fn();
    const onOperationEnded = vi.fn();
    renderHook(() => useOperationReattach({
      startDlListen: vi.fn(async () => () => {}), setPaused, onOperationEnded,
      applySnapshotProgress: vi.fn(), resetStop: vi.fn(), setBusy: vi.fn(), isLocallyBusy: () => false,
    }));
    await waitFor(() => expect(setPaused).toHaveBeenCalledWith({ kind: "perform", dl: ACTIVE.progress }));
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalledWith("transfer", undefined, false), { timeout: 3000 });
    expect(setPaused).toHaveBeenLastCalledWith(null);
  });

  it("recovers a historical pause even if a Manager update takes the lock between polls", async () => {
    const terminal = {
      ...ACTIVE,
      paused: true,
      historical: {
        selection: {
          releaseTag: "codex-app-0.9.0",
          version: "0.9.0",
          assetName: "OpenAI.Codex_0.9.0.0_x64.msix",
          architecture: "x64" as const,
          format: "msix" as const,
          packageVersion: "0.9.0.0",
          localPath: null,
          localFileName: null,
        },
        blockUpdates: true,
        expectation: {
          platform: "windows" as const,
          currentPath: null,
          currentVersion: null,
          currentSource: null,
          targetMode: "portable" as const,
        },
        installRoot: "C:\\Codex",
      },
    };
    getSnapshot.mockResolvedValueOnce(ACTIVE).mockResolvedValueOnce({
      ...ACTIVE, id: "manager", kind: "manager-update", progress: null,
    }).mockResolvedValueOnce(null);
    getPausedSnapshot.mockResolvedValue(terminal);
    const setPaused = vi.fn();

    renderHook(() =>
      useOperationReattach({
        startDlListen: vi.fn(async () => () => {}),
        applySnapshotProgress: vi.fn(),
        resetStop: vi.fn(),
        setBusy: vi.fn(),
        setPaused,
        onOperationEnded: vi.fn(),
        isLocallyBusy: () => false,
      }),
    );

    await waitFor(() => expect(getSnapshot).toHaveBeenCalledTimes(2), { timeout: 3000 });
    expect(getPausedSnapshot).not.toHaveBeenCalled();
    await waitFor(() => expect(setPaused).toHaveBeenCalledWith({
      kind: "perform",
      dl: ACTIVE.progress,
      historical: terminal.historical,
    }), { timeout: 3000 });
    expect(setPaused).not.toHaveBeenLastCalledWith(null);
  });

  it.each(["failed-before-commit", "rolled-back"] as const)(
    "reconnects an older historical pause after a safe %s resume outcome",
    async (state) => {
      const historical = {
        selection: {
          releaseTag: "codex-app-0.9.0",
          version: "0.9.0",
          assetName: "OpenAI.Codex_0.9.0.0_x64.msix",
          architecture: "x64" as const,
          format: "msix" as const,
          packageVersion: "0.9.0.0",
          localPath: null,
          localFileName: null,
        },
        blockUpdates: true,
        expectation: {
          platform: "windows" as const,
          currentPath: null,
          currentVersion: "1.0.0.0",
          currentSource: "msix" as const,
          targetMode: "msix" as const,
        },
        installRoot: "C:\\Codex",
      };
      const resumed = {
        ...ACTIVE,
        id: "resume-op",
        progress: { ...ACTIVE.progress!, operationId: "resume-op" },
      };
      const retained = {
        ...ACTIVE,
        id: "old-pause",
        paused: true,
        historical,
      };
      getSnapshot.mockResolvedValueOnce(resumed).mockResolvedValueOnce(null);
      getPausedSnapshot.mockResolvedValue(retained);
      getCompletion.mockResolvedValue({
        id: resumed.id,
        kind: resumed.kind,
        phase: "verifying",
        state,
      });
      const setPaused = vi.fn();
      const onOperationEnded = vi.fn();

      renderHook(() =>
        useOperationReattach({
          startDlListen: vi.fn(async () => () => {}),
          applySnapshotProgress: vi.fn(),
          resetStop: vi.fn(),
          setBusy: vi.fn(),
          setPaused,
          onOperationEnded,
          isLocallyBusy: () => false,
        }),
      );

      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 850));
      });
      await waitFor(() => expect(onOperationEnded).toHaveBeenCalled());
      expect(getCompletion).toHaveBeenCalledWith("resume-op");
      expect(setPaused).toHaveBeenLastCalledWith({
        kind: "perform",
        dl: retained.progress,
        historical,
      });
    },
  );

  it("rejects an older historical pause after an outcome-unknown resume", async () => {
    const historical = {
      selection: {
        releaseTag: "codex-app-0.9.0",
        version: "0.9.0",
        assetName: "OpenAI.Codex_0.9.0.0_x64.msix",
        architecture: "x64" as const,
        format: "msix" as const,
        packageVersion: "0.9.0.0",
        localPath: null,
        localFileName: null,
      },
      blockUpdates: true,
      expectation: {
        platform: "windows" as const,
        currentPath: null,
        currentVersion: "1.0.0.0",
        currentSource: "msix" as const,
        targetMode: "msix" as const,
      },
      installRoot: "C:\\Codex",
    };
    const resumed = { ...ACTIVE, id: "resume-op" };
    getSnapshot.mockResolvedValueOnce(resumed).mockResolvedValueOnce(null);
    getPausedSnapshot.mockResolvedValue({
      ...ACTIVE,
      id: "old-pause",
      paused: true,
      historical,
    });
    getCompletion.mockResolvedValue({
      id: resumed.id,
      kind: resumed.kind,
      phase: "committing",
      state: "outcome-unknown",
    });
    const setPaused = vi.fn();
    const onOperationEnded = vi.fn();

    renderHook(() =>
      useOperationReattach({
        startDlListen: vi.fn(async () => () => {}),
        applySnapshotProgress: vi.fn(),
        resetStop: vi.fn(),
        setBusy: vi.fn(),
        setPaused,
        onOperationEnded,
        isLocallyBusy: () => false,
      }),
    );

    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 850));
    });
    await waitFor(() => expect(onOperationEnded).toHaveBeenCalled());
    expect(getCompletion).toHaveBeenCalledWith("resume-op");
    expect(setPaused).not.toHaveBeenCalledWith(
      expect.objectContaining({ historical }),
    );
    expect(setPaused).toHaveBeenLastCalledWith(null);
  });

  it("restores a terminal pause when the active lease already ended before mount", async () => {
    const terminal: OperationSnapshot = {
      ...ACTIVE,
      kind: "install",
      paused: true,
    };
    getSnapshot.mockResolvedValue(null);
    getPausedSnapshot.mockResolvedValue(terminal);
    const setBusy = vi.fn();
    const setPaused = vi.fn();

    renderHook(() =>
      useOperationReattach({
        startDlListen: vi.fn(async () => () => {}),
        applySnapshotProgress: vi.fn(),
        resetStop: vi.fn(),
        setBusy,
        setPaused,
        onOperationEnded: vi.fn(),
        isLocallyBusy: () => false,
      }),
    );

    await waitFor(() =>
      expect(setPaused).toHaveBeenCalledWith({
        kind: "install",
        dl: ACTIVE.progress,
      }),
    );
    expect(setBusy).toHaveBeenCalledWith("install");
    expect(setBusy).toHaveBeenLastCalledWith(null);
  });

  it("restores the ordinary install mode and one-shot root from backend resume context", async () => {
    const terminal: OperationSnapshot = {
      ...ACTIVE,
      kind: "update",
      paused: true,
      resume: {
        kind: "install",
        installRoot: "D:\\Selected\\Codex",
        expectation: {
          platform: "windows",
          currentPath: null,
          currentSource: null,
          currentVersion: null,
          targetVersion: "2.0.0",
          packageMoniker: "Codex_2.0.0_x64",
          route: "msix-sideload",
        },
      },
    };
    getSnapshot.mockResolvedValue(null);
    getPausedSnapshot.mockResolvedValue(terminal);
    const setBusy = vi.fn();
    const setPaused = vi.fn();

    renderHook(() =>
      useOperationReattach({
        startDlListen: vi.fn(async () => () => {}),
        applySnapshotProgress: vi.fn(),
        resetStop: vi.fn(),
        setBusy,
        setPaused,
        onOperationEnded: vi.fn(),
        isLocallyBusy: () => false,
      }),
    );

    await waitFor(() =>
      expect(setPaused).toHaveBeenCalledWith({
        kind: "install",
        dl: ACTIVE.progress,
        installRoot: "D:\\Selected\\Codex",
        resume: terminal.resume,
      }),
    );
    expect(setBusy).toHaveBeenCalledWith("install");
  });

  it("polls until the lease ends then clears UI and notifies", async () => {
    getSnapshot
      .mockResolvedValueOnce(ACTIVE) // mount query
      .mockResolvedValueOnce(ACTIVE) // first poll still busy
      .mockResolvedValueOnce(null); // second poll: finished

    const resetStop = vi.fn();
    const setBusy = vi.fn();
    const setPaused = vi.fn();
    const onOperationEnded = vi.fn();

    renderHook(() =>
      useOperationReattach({
        startDlListen: vi.fn(async () => () => {}),
        applySnapshotProgress: vi.fn(),
        resetStop,
        setBusy,
        setPaused,
        onOperationEnded,
        isLocallyBusy: () => false,
      }),
    );

    await waitFor(() => expect(setBusy).toHaveBeenCalledWith("perform"));

    // First poll tick (800ms).
    await act(async () => {
      await new Promise((r) => setTimeout(r, 850));
    });
    // Second poll tick ends the op.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 850));
    });

    await waitFor(() => {
      expect(onOperationEnded).toHaveBeenCalled();
    });
    expect(resetStop).toHaveBeenCalled();
    expect(setBusy).toHaveBeenCalledWith(null);
    expect(setPaused).toHaveBeenCalledWith(null);
  });

  it("does not attach when a local perform/install already owns the UI", async () => {
    getSnapshot.mockResolvedValue(ACTIVE);
    const startDlListen = vi.fn(async () => () => {});
    const setBusy = vi.fn();

    renderHook(() =>
      useOperationReattach({
        startDlListen,
        applySnapshotProgress: vi.fn(),
        resetStop: vi.fn(),
        setBusy,
        setPaused: vi.fn(),
        onOperationEnded: vi.fn(),
        isLocallyBusy: () => true,
      }),
    );

    // Give the async mount path a chance to run.
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(startDlListen).not.toHaveBeenCalled();
    expect(setBusy).not.toHaveBeenCalled();
  });
});
