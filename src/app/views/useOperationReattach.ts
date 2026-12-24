import { useEffect, useRef, useState } from "react";

import { errorCode, managerApi } from "../../services/managerApi";
import type {
  DownloadProgress,
  OperationCompletion,
  OperationKind,
  OperationSnapshot,
} from "../../shared/types";
import type { PausedDownload } from "./ProgressScreen";
import type { StartDlListenOptions } from "./useDownloadProgress";

export type ReattachBusy = "perform" | "install" | "launch" | "skydive";

const SKYDIVE_REQUEST = "cam.win.skydive-request";
const SKYDIVE_ID = /^skydive:[a-f0-9-]{36}$/;

// A crashed renderer or a lost IPC reply may leave a promise pending.
// Only bound read-only queries: a timeout must never retry a mutation.
export async function readSnapshot<T>(read: () => Promise<T>, timeoutMs = 15_000): Promise<T> {
  let deadline: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      read(),
      new Promise<never>((_, reject) => {
        deadline = setTimeout(() => reject(new Error("Snapshot timed out")), timeoutMs);
      }),
    ]);
  } finally {
    clearTimeout(deadline);
  }
}

export function rememberSkydiveRequest(requestId: string) {
  try {
    window.sessionStorage.setItem(SKYDIVE_REQUEST, "skydive:" + requestId);
  } catch { /* An active backend lease still supports reattachment. */ }
}

export function pendingSkydiveRequest(): string | null {
  try {
    const id = window.sessionStorage.getItem(SKYDIVE_REQUEST);
    return id && SKYDIVE_ID.test(id) ? id : null;
  } catch { return null; }
}

export function forgetSkydiveRequest(id: string) {
  try {
    if (pendingSkydiveRequest() === id) window.sessionStorage.removeItem(SKYDIVE_REQUEST);
  } catch { /* Optional renderer recovery. */ }
}

function busyFromKind(kind: OperationKind): ReattachBusy | null {
  if (kind === "launch-skydive") return "skydive";
  if (kind === "launch-codex") return "launch";
  if (kind === "install") return "install";
  if (kind === "update") return "perform";
  return null;
}

function pausedKind(kind: OperationKind): PausedDownload["kind"] | null {
  if (kind === "install") return "install";
  if (kind === "update") return "perform";
  return null;
}

/**
 * On mount: query the backend operation snapshot, restore progress/busy UI,
 * re-subscribe to the download event channel filtered by operation id, and
 * poll until the lease ends (the original invoke promise is gone after reload).
 */
export function useOperationReattach(opts: {
  /** Active transfer controls must not wait for settings. Only defer idle work. */
  readyForIdle?: boolean;
  retryKey?: number;
  /** A pending local launch can lose its invoke reply without a reload. */
  resumeLaunchId?: string;
  /** Runs only when the first snapshot has no work for this view to resume. */
  onIdle?: (installMayHaveChanged: boolean) => void;
  startDlListen: (options?: StartDlListenOptions) => Promise<() => void>;
  applySnapshotProgress: (
    progress: DownloadProgress | null | undefined,
  ) => void;
  resetStop: () => void;
  setBusy: (busy: ReattachBusy | "plan" | null) => void;
  setPaused: (paused: PausedDownload | null) => void;
  /** Called once when the backend releases the last tracked lease. */
  onOperationEnded: (kind: "launch" | "transfer" | "install-changed", result: OperationCompletion | "unavailable" | undefined, hasPause: boolean) => void;
  /** True while a local perform/install is already driving the UI. */
  isLocallyBusy: () => boolean;
}) {
  const {
    readyForIdle = true,
    retryKey = 0,
    resumeLaunchId,
    onIdle,
    startDlListen,
    applySnapshotProgress,
    resetStop,
    setBusy,
    setPaused,
    onOperationEnded,
    isLocallyBusy,
  } = opts;

  const [retryAttach, setRetryAttach] = useState<(() => void) | null>(null);
  // Stable refs so the one-shot mount effect does not re-run when callbacks change.
  const startDlListenRef = useRef(startDlListen);
  const applySnapshotProgressRef = useRef(applySnapshotProgress);
  const resetStopRef = useRef(resetStop);
  const setBusyRef = useRef(setBusy);
  const setPausedRef = useRef(setPaused);
  const onOperationEndedRef = useRef(onOperationEnded);
  const onIdleRef = useRef(onIdle);
  const isLocallyBusyRef = useRef(isLocallyBusy);
  const readyRef = useRef(readyForIdle);
  const resumeIdleCheck = useRef<(() => void) | null>(null);
  useEffect(() => {
    startDlListenRef.current = startDlListen;
    applySnapshotProgressRef.current = applySnapshotProgress;
    resetStopRef.current = resetStop;
    setBusyRef.current = setBusy;
    setPausedRef.current = setPaused;
    onOperationEndedRef.current = onOperationEnded;
    onIdleRef.current = onIdle;
    isLocallyBusyRef.current = isLocallyBusy;
    readyRef.current = readyForIdle;
    if (readyForIdle && resumeIdleCheck.current) {
      const resume = resumeIdleCheck.current;
      resumeIdleCheck.current = null;
      resume();
    }
  });

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;
    let pollTimer: ReturnType<typeof setTimeout> | null = null;
    let attachedId: string | null = resumeLaunchId ?? null;
    let previousOwnerId: string | null = null;
    let isLaunch = !!resumeLaunchId;
    let launchId = resumeLaunchId ?? pendingSkydiveRequest();
    let completion: Promise<OperationCompletion | null | undefined> | undefined;
    let sawTransfer = false;
    let installMayHaveChanged = false;
    let failedReads = 0;
    let failedResults = 0;

    const clearPoll = () => {
      if (pollTimer != null) {
        clearTimeout(pollTimer);
        pollTimer = null;
      }
    };

    const detach = () => {
      unlisten?.();
      unlisten = null;
      if (attachedId && !isLaunch) resetStopRef.current();
      attachedId = null;
    };

    // A previous standalone launch can complete while Home is unmounted or a
    // new transfer is starting. Fetch its exact result independently, without
    // delaying the current owner's progress or controls.
    const readLaunchResult = () => {
      const id = launchId;
      if (!id) return null;
      if (completion) return completion;
      const pending = readSnapshot(() => managerApi.getOperationCompletion(id))
        .then((result) => result?.id === id && result.kind === "launch-skydive" ? result : null)
        .catch(() => undefined);
      completion = pending;
      void pending.then((result) => {
        // A fast launch can finish between two idle snapshots. Cache only
        // a definite receipt, never a miss before the request took its lease.
        if (!result && completion === pending) completion = undefined;
      });
      return pending;
    };

    const applySnap = (snap: OperationSnapshot) => {
      const busy = snap.resume?.kind ?? busyFromKind(snap.kind);
      if (!busy) return false;
      setBusyRef.current(busy);
      if (busy === "launch" || busy === "skydive") return true;
      // Native snapshots carry the owner separately from the byte counts.
      applySnapshotProgressRef.current(snap.progress ? { ...snap.progress, operationId: snap.id } : null);
      if (snap.paused) {
        const kind = snap.resume?.kind ?? pausedKind(snap.kind);
        if (kind) {
          const paused: PausedDownload = { kind, dl: snap.progress ?? null };
          if (snap.historical) paused.historical = snap.historical;
          if (snap.resume) paused.resume = snap.resume;
          if (snap.resume?.installRoot) {
            paused.installRoot = snap.resume.installRoot;
          }
          setPausedRef.current(paused);
        }
      } else {
        setPausedRef.current(null);
      }
      return true;
    };

    const terminalPause = async (expectedId?: string) => {
      const snap = await readSnapshot(() => managerApi.getPausedOperationSnapshot());
      if (!snap?.paused) return null;
      if (!expectedId || snap.id === expectedId) return snap;

      // A resumed historical download gets a fresh operation id while the
      // backend deliberately retains the original pause id until a terminal
      // outcome is known. Only reconnect that older target when the fresh
      // attempt is proven safe to retry.
      const outcome = await readSnapshot(() => managerApi.getOperationCompletion(expectedId));
      if (outcome?.id !== expectedId) return null;
      return outcome.state === "failed-before-commit" ||
        outcome.state === "rolled-back"
        ? snap
        : null;
    };

    const schedule = (failed = false) => {
      clearPoll();
      failedReads = failed ? failedReads + 1 : 0;
      const retry = () => {
        if (cancelled) return;
        clearPoll();
        if (failedReads >= 3) setRetryAttach(null);
        void read();
      };
      if (failedReads >= 3) setRetryAttach(() => retry);
      pollTimer = setTimeout(retry, failedReads >= 3 ? 5000 : 800);
    };

    const follow = (snap: OperationSnapshot, busy: ReattachBusy) => {
      if (attachedId === snap.id) {
        applySnap(snap);
        return;
      }
      detach();
      previousOwnerId = null;
      attachedId = snap.id;
      isLaunch = busy === "launch" || busy === "skydive";
      // Automatic environment recovery holds the same lease but has no
      // public launch request and will never produce a launch result.
      if (busy === "skydive" && SKYDIVE_ID.test(snap.id)) launchId ??= snap.id;
      applySnap(snap);
      if (isLaunch) return;
      sawTransfer = true;
      // Snapshot polling must continue even if WebView loses the event
      // registration reply. Release a late subscription with its own owner.
      void startDlListenRef.current({
        operationId: snap.id,
        preserveProgress: snap.progress != null,
      }).then((stop) => {
        if (cancelled || attachedId !== snap.id) stop();
        else unlisten = stop;
      }).catch(() => { /* Snapshot polling still supplies progress. */ });
    };

    const trackOwner = (snap: OperationSnapshot | undefined) => {
      if (snap === undefined) return schedule(true);
      const busy = busyFromKind(snap.kind);
      if (busy) {
        // A reload can query the receipt before the queued request acquires
        // its native lease. Seeing it running invalidates that early miss.
        if (launchId === snap.id) completion = undefined;
        else if (launchId) void readLaunchResult();
        follow(snap, busy);
        if (!cancelled) schedule();
        return;
      }
      // Other owners (e.g. Manager self-update) hide the retained pause too.
      // Wait for the lock to become idle without claiming their progress.
      if (snap.kind !== "manager-update") installMayHaveChanged = true;
      if (attachedId) {
        // Keep the old id only for validating a retained pause. Detaching
        // also invalidates a subscription that hasn't finished registering.
        previousOwnerId = attachedId;
        detach();
        setBusyRef.current("plan");
        setPausedRef.current(null);
        applySnapshotProgressRef.current(null);
      }
      schedule();
    };

    const superseded = () => cancelled || (!attachedId && isLocallyBusyRef.current());
    const snapshot = () => readSnapshot(() => managerApi.getOperationSnapshot()).catch(() => undefined);
    const read = async () => {
      if (superseded()) return;
      const snap = await snapshot();
      if (superseded()) return;
      if (snap !== null) return trackOwner(snap);
      if (!readyRef.current) {
        // Re-read the lease when settings settle. An operation may have
        // started while the settings reply was in flight.
        resumeIdleCheck.current = () => void read();
        return;
      }

      const result = await readLaunchResult();
      if (superseded()) return;
      if (launchId) {
        // A slow launch receipt can outlast the idle gap before another
        // owner takes the lease. Keep its controls and listener attached.
        const current = await snapshot();
        if (superseded()) return;
        if (current !== null) return trackOwner(current);
      }
      // Read the retained pause last. A complete pause or cancel can fit
      // inside the wait for a launch receipt, leaving both lease reads idle.
      // A failed IPC read is not evidence that no download was paused.
      const ownerId = attachedId ?? previousOwnerId;
      const paused = await terminalPause(isLaunch ? undefined : ownerId ?? undefined)
        .catch((cause) => {
          // A short-lived writer can acquire and release the lease entirely
          // between the idle snapshot above and the next poll.
          if (errorCode(cause) === "operation_busy") installMayHaveChanged = true;
          return undefined;
        });
      if (superseded()) return;
      if (paused === undefined) return schedule(true);
      // Once the lease has ended its status message is advisory. Retry short
      // outages, but never lock an idle Home or a retained pause indefinitely.
      if (launchId && !result && (!paused || result === null) && ++failedResults < 3) return schedule(true);
      if (!ownerId && !paused && !launchId) {
        onIdleRef.current?.(installMayHaveChanged);
        return;
      }

      if (!ownerId && launchId) {
        isLaunch = true;
        setBusyRef.current("skydive");
      }
      // A live pause is only a request. The backend retains a terminal pause
      // only after the downloader actually acknowledges cancellation.
      if (paused) applySnap(paused);
      else if (sawTransfer) setPausedRef.current(null);
      if (launchId && result !== undefined) forgetSkydiveRequest(launchId);
      detach();
      setBusyRef.current(null);
      onOperationEndedRef.current(
        installMayHaveChanged ? "install-changed" : sawTransfer || !isLaunch ? "transfer" : "launch",
        launchId && !result ? "unavailable" : result ?? undefined,
        paused !== null,
      );
    };
    void read();

    return () => {
      cancelled = true;
      resumeIdleCheck.current = null;
      clearPoll();
      if (unlisten) unlisten();
    };
  }, [retryKey, resumeLaunchId]);
  return retryAttach;
}
