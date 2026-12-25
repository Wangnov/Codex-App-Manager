import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";

import {
  errorCode,
  isDownloadCancelled,
  managerApi,
  SETTINGS_CHANGED_EVENT,
} from "../../services/managerApi";
import type {
  AppSettings,
  HistoricalInstallSelection,
  HistoricalResumeExpectation,
  OperationCompletion,
  OperationResumeContext,
  WinInstallStatus,
  WinPerformReport,
  WinUpdateReport,
} from "../../shared/types";
import { DEFAULT_SETTINGS, outcomeIsPartial } from "../../shared/types";
import {
  contextualFailure,
  resolveFailure,
  userErrorMessage,
  type FailureSurface,
} from "../errorCopy";
import { Icon, CodexGlyph } from "../icons";
import { useI18n, dirOf, type TKey } from "../i18n";
import {
  Ring,
  TopBar,
  ResultBanner,
  ErrorHero,
  FailureBanner,
  StatusBanner,
} from "../components";
import { mib, fmtDateTime } from "../format";
import { samePath, normalizePath } from "../paths";
import { useHomeMotion } from "../motion";
import {
  ManagerUpdatePrompt,
  type ManagerUpdatePromptController,
} from "../ManagerUpdatePrompt";
import { Sheet } from "../Sheet";
import {
  skippedUpdateMatches,
  winSkippedUpdateCandidate,
} from "../skippedUpdate";
import {
  ManualExistingInstallSheet,
  type ManualExistingCandidate,
} from "./ManualExistingInstall";
import { ProgressScreen, SnapshotError, type PausedDownload } from "./ProgressScreen";
import { useDownloadProgress } from "./useDownloadProgress";
import { useFocusRecheck, installIdentity } from "./useFocusRecheck";
import {
  forgetSkydiveRequest, readSnapshot, rememberSkydiveRequest, useOperationReattach,
} from "./useOperationReattach";
import {
  InstallOtherVersionEntry,
  InstallOtherVersionSheet,
} from "./InstallOtherVersion";

type Kind =
  "loading" | "error" | "none" | "idle" | "update" | "external" | "uptodate";
type Busy = "plan" | "perform" | "adopt" | "install" | "launch" | "skydive" | null;
type ProvenanceRecoveryState = "present" | "unknown";
interface ProvenanceRecovery {
  state: ProvenanceRecoveryState;
  token: string | null;
  portable?: { path: string; version: string };
}
interface PendingHistoricalInstall {
  selection: HistoricalInstallSelection;
  blockUpdates: boolean;
  expectation: WinHistoricalExpectation;
}
type WinHistoricalExpectation = Extract<
  HistoricalResumeExpectation,
  { platform: "windows" }
>;
type WinOrdinaryExpectation = Extract<
  OperationResumeContext["expectation"],
  { platform: "windows" }
>;

const WIN_PROVENANCE_RECOVERY_KEY = "cam.win.provenance-recovery";
// win_status may run two 45 s PowerShell probes (detection and recovery).
// Allow for process startup and cleanup before treating its IPC reply as lost.
const WIN_STATUS_TIMEOUT_MS = 120_000;
const readInventory = (token?: string) =>
  readSnapshot(() => managerApi.winStatus(token ?? readStoredProvenanceRecovery()?.token ?? undefined), WIN_STATUS_TIMEOUT_MS);
// The read-only plan also fetches release metadata and probes capabilities.
const readPlan = () => readSnapshot(() => managerApi.winPlanUpdate(), 6 * 60_000);

function readStoredProvenanceRecovery(): ProvenanceRecovery | null {
  try {
    const value = window.sessionStorage.getItem(WIN_PROVENANCE_RECOVERY_KEY);
    if (value === "present" || value === "unknown") {
      return { state: value, token: null };
    }
    const parsed = value
      ? (JSON.parse(value) as Partial<ProvenanceRecovery>)
      : null;
    return parsed &&
      (parsed.state === "present" || parsed.state === "unknown") &&
      (typeof parsed.token === "string" || parsed.token === null)
      ? {
          state: parsed.state,
          token: parsed.token,
          portable: typeof parsed.portable?.path === "string" && typeof parsed.portable.version === "string"
            ? parsed.portable : undefined,
        }
      : null;
  } catch {
    return null;
  }
}

// Adoption can clear the install result before it repairs the optional button.
function buttonRepairFor(result: WinPerformReport) {
  if (!result.skydiveRepair || !result.action.startsWith("portable-")) return null;
  const path = result.installed?.path ?? result.outcome.path;
  if (!path) return null;
  return {
    path,
    version: result.installed?.version ?? result.stage.latestVersion,
    reason: result.skydiveRepair,
    expected: result.skydiveExpectedReceiptId,
  };
}

function recoveryForInstall(result: WinPerformReport, token: string): ProvenanceRecovery {
  // If the previous MSIX is still registered, its managed status must not
  // clear recovery for the new portable installation.
  const portablePath = result.action.startsWith("portable-") && result.outcome.cleanup.state === "failed"
    ? result.installed?.path ?? result.outcome.path : null;
  return {
    state: result.outcome.appState === "present" || result.installed ? "present" : "unknown",
    token,
    portable: portablePath
      ? { path: portablePath, version: result.installed?.version ?? result.stage.latestVersion }
      : undefined,
  };
}

function storeProvenanceRecovery(value: ProvenanceRecovery | null) {
  try {
    if (value)
      window.sessionStorage.setItem(
        WIN_PROVENANCE_RECOVERY_KEY,
        JSON.stringify(value),
      );
    else window.sessionStorage.removeItem(WIN_PROVENANCE_RECOVERY_KEY);
  } catch {
    // The in-memory guard still protects this renderer when storage is unavailable.
  }
}

// Windows counterpart of MacHome — same design system + state machine, driven by
// the win_* backend (codex-win-engine): MSIX sideload or portable fallback.
export function WinHome({
  onOpenSettings,
  hostArchitecture,
  managerUpdatePrompt,
}: {
  onOpenSettings: () => void;
  hostArchitecture?: string | null;
  managerUpdatePrompt?: ManagerUpdatePromptController;
}) {
  const { t, lang } = useI18n();
  const [report, setReport] = useState<WinUpdateReport | null>(null);
  const [status, setStatus] = useState<WinInstallStatus | null>(null);
  const [perform, setPerform] = useState<WinPerformReport | null>(null);
  const [buttonRepair, setButtonRepair] = useState<ReturnType<typeof buttonRepairFor>>(null);
  // Version pair captured at update time (fresh installs have no "from"), so the
  // outcome strip can read "X → Y" like the mac side.
  const [updatedVer, setUpdatedVer] = useState<{
    from: string;
    to: string;
  } | null>(null);
  const [settings, setSettings] = useState<AppSettings>(DEFAULT_SETTINGS);
  const [settingsState, setSettingsState] = useState<"pending" | "ready" | "failed">("pending");
  const [defaultInstallRoot, setDefaultInstallRoot] = useState(
    DEFAULT_SETTINGS.installRoot,
  );
  const [busy, setBusy] = useState<Busy>(null);
  const [checkError, setCheckError] = useState<FailureSurface | null>(null);
  const [actionError, setActionError] = useState<FailureSurface | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  // A successful install whose managed record could not be written stays in a
  // guarded recovery mode until adoption succeeds. Persist the marker for the
  // lifetime of this app window so a renderer reload cannot expose reinstall.
  const [provenanceRecovery, setProvenanceRecovery] =
    useState<ProvenanceRecovery | null>(readStoredProvenanceRecovery);
  const provenanceRecoveryPending = provenanceRecovery !== null;
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [otherVersionOpen, setOtherVersionOpen] = useState(false);
  const [installDirOpen, setInstallDirOpen] = useState(false);
  const [installDirBusy, setInstallDirBusy] = useState(false);
  const [pendingHistoricalInstall, setPendingHistoricalInstall] =
    useState<PendingHistoricalInstall | null>(null);
  const [manualExistingOpen, setManualExistingOpen] = useState(false);
  const [manualExistingCandidate, setManualExistingCandidate] =
    useState<ManualExistingCandidate | null>(null);
  const [manualExistingBusy, setManualExistingBusy] = useState<
    "pick" | "adopt" | null
  >(null);
  const [manualExistingError, setManualExistingError] = useState<string | null>(
    null,
  );
  const [hasStatus, setStatusLoaded] = useState(false);
  const statusRequest = useRef(0);
  const [leaseChecked, setLeaseChecked] = useState(false);
  const [settingsAttempt, setSettingsAttempt] = useState(0);
  // The inventory can resolve before the operation snapshot. Do not flash
  // enabled launch/install actions while a previous owner is still running.
  const statusLoaded = hasStatus && leaseChecked && settingsState === "ready";
  const [statusFailed, setStatusFailed] = useState(false);
  // A paused download: the progress screen stays up (not routed home) offering
  // 〔继续〕/〔取消〕. `installRoot` is preserved so a paused fresh install
  // resumes into the same chosen location.
  const [paused, setPaused] = useState<
    (PausedDownload & { installRoot?: string }) | null
  >(null);
  const [pausedDiscardBusy, setPausedDiscardBusy] = useState(false);
  const pausedDiscardBusyRef = useRef(false);
  // Same-tick guard between 〔继续〕 and the paused screen's stale 〔取消〕
  // handler; state removal alone does not close that pre-render race.
  const pausedResumeStartingRef = useRef(false);
  const scopeRef = useRef<HTMLDivElement>(null);
  // Synchronous guard for launch double-clicks (state alone can miss a second
  // click before setBusy("launch") re-renders).
  const launchInFlightRef = useRef(false);
  const [resumeLaunchId, setResumeLaunchId] = useState<string>();
  // A recovery token created by this renderer is reconciled by runPerform
  // itself. Only a replacement renderer should run the mount-time recovery
  // probe; otherwise setting the marker would immediately duplicate the
  // command's own final status/plan probes.
  const locallyStartedOperationRef = useRef<string | null>(null);
  const autoRecoveryRef = useRef<string | null>(null);
  // Every async owner of the main action/progress surface gets a monotonically
  // increasing generation. A late completion may update neither busy nor
  // transfer state after a newer operation has taken ownership.
  const operationGenerationRef = useRef(0);
  const mountedRef = useRef(false);
  const busyRef = useRef<Busy>(null);
  const reattachGenerationRef = useRef<number | null>(null);
  const reattachEndedAsOwnerRef = useRef(false);
  const beginOperation = useCallback((next: Exclude<Busy, null>) => {
    const generation = operationGenerationRef.current + 1;
    operationGenerationRef.current = generation;
    busyRef.current = next;
    setBusy(next);
    return generation;
  }, []);
  const ownsOperation = useCallback(
    (generation: number) => operationGenerationRef.current === generation,
    [],
  );
  const setOwnedBusy = useCallback((generation: number, next: Busy) => {
    if (operationGenerationRef.current !== generation) return false;
    busyRef.current = next;
    setBusy(next);
    return true;
  }, []);
  const finishOperation = useCallback(
    (generation: number) => setOwnedBusy(generation, null),
    [setOwnedBusy],
  );
  const confirmTitleId = useId();
  const confirmBodyId = useId();
  const installDirTitleId = useId();
  const installDirBodyId = useId();
  const manualExistingTitleId = useId();
  const manualExistingBodyId = useId();

  // Live download state machine, shared with the mac home; only the channel +
  // stop commands differ.
  const {
    dl,
    dlRef,
    dlPct,
    dlBytes,
    dlSpeed,
    downloadStop,
    downloadStopBusy,
    downloadStopRef,
    startDlListen,
    applySnapshotProgress,
    requestDownloadStop,
    resetStop,
  } = useDownloadProgress({
    eventName: "win://download-progress",
    pauseDownload: (operationId) => managerApi.winPauseDownload(operationId),
    cancelDownload: (operationId) => managerApi.winCancelDownload(operationId),
    getOperationSnapshot: () => managerApi.getOperationSnapshot(),
    onError: setActionError,
  });

  const runCheck = useCallback(
    async (generation: number, keepFeedback = false) => {
      if (!ownsOperation(generation) || settingsState !== "ready") return false;
      setCheckError(null);
      if (!keepFeedback) {
        setActionError(null);
        setNotice(null);
      }
      try {
        const next = await readPlan();
        if (!ownsOperation(generation)) return false;
        setReport(next);
        return true;
      } catch (cause) {
        if (!ownsOperation(generation)) return false;
        setReport(null);
        setCheckError(resolveFailure(cause, t));
        return false;
      }
    },
    [ownsOperation, settingsState, t],
  );

  // Failed probes must not dismiss a successful install's repair notice.
  // Only a fresh inventory can confirm the receipt or a different install.
  const applyInventory = useCallback((next: WinInstallStatus) => {
    setStatus(next);
    setStatusFailed(false);
    if (next.status === "external") setOtherVersionOpen(false);
    setButtonRepair((previous) => {
      const current = next.installed;
      if (!previous || !current) return previous;
      // A failed record write can leave the previous MSIX visible until
      // the user adopts the new portable path. Its receipt is unrelated.
      if (current.source !== "portable" || !samePath(current.path, previous.path)) return previous;
      if (next.skydiveReceiptId && (!previous.expected || next.skydiveReceiptId === previous.expected)) {
        return null;
      }
      const fallback = (version: string) => /^\d+\.\d+\.\d+\.\d+$/.test(version);
      return current.version === previous.version || fallback(current.version) || fallback(previous.version)
        ? previous : null;
    });
  }, []);

  const refreshStatus = useCallback(
    async (generation?: number, recoveryToken?: string) => {
      const request = ++statusRequest.current;
      const canApply = () =>
        request === statusRequest.current &&
        (generation === undefined || ownsOperation(generation));
      try {
        const next = await readInventory(recoveryToken);
        if (canApply()) applyInventory(next);
        return next;
      } catch {
        if (canApply()) setStatusFailed(true);
        return null;
      } finally {
        if (canApply()) setStatusLoaded(true);
      }
    },
    [applyInventory, ownsOperation],
  );

  const check = useCallback(async (detect = false, keepFeedback = false) => {
    if (busyRef.current !== null) return false;
    const generation = beginOperation("plan");
    try {
      // A manual recheck must also refresh the bundled helper inventory.
      const [ok] = await Promise.all([
        runCheck(generation, keepFeedback),
        detect && refreshStatus(generation),
      ]);
      return ok;
    } finally {
      finishOperation(generation);
    }
  }, [beginOperation, finishOperation, refreshStatus, runCheck]);

  const checkAllUpdates = () =>
    Promise.all([check(true), managerUpdatePrompt?.check()]);

  const clearProvenanceRecovery = useCallback(
    (expectedToken: string | null) => {
      // Storage is the cross-renderer authority. Re-read it at clear time so an
      // old reconciliation can never remove a marker written by a newer run.
      const stored = readStoredProvenanceRecovery();
      const storedMatches = stored?.token === expectedToken;
      if (storedMatches) storeProvenanceRecovery(null);
      if (locallyStartedOperationRef.current === expectedToken) {
        locallyStartedOperationRef.current = null;
      }
      setProvenanceRecovery((current) => {
        if (current?.token !== expectedToken) return current;
        // If another renderer/run replaced storage while this probe was pending,
        // adopt that newer marker into memory instead of clearing the guard.
        return stored && !storedMatches ? stored : null;
      });
    },
    [],
  );

  const refreshOperationSettings = useCallback(async (generation: number) => {
    const refreshed = await readSnapshot(() => managerApi.getSettingsStrict()).catch(() => null);
    if (refreshed && ownsOperation(generation)) setSettings(refreshed);
  }, [ownsOperation]);

  const reconcileProvenanceRecovery = useCallback(
    async (token: string, ownerGeneration?: number, dismissMissing = false) => {
      const managesBusy = ownerGeneration === undefined;
      const generation = ownerGeneration ?? beginOperation("plan");
      if (ownsOperation(generation)) {
        setActionError(null);
        setNotice(null);
      }
      try {
        const returnedCompletion = await readSnapshot(() => managerApi.getOperationCompletion(token))
          .catch(() => null);
        const completion =
          returnedCompletion?.id === token ? returnedCompletion : null;
        if (!ownsOperation(generation)) return completion;
        if (
          completion?.state === "failed-before-commit" ||
          completion?.state === "rolled-back"
        ) {
          clearProvenanceRecovery(token);
        }
        // A succeeded or mutation-ambiguous rejected command still needs disk truth:
        // managed clears the guard, external offers adoption, and unknown/none
        // stays guarded. Only a specific admin denial with an authoritative
        // empty registration probe permits retry after another empty status.
        // Neither probe owns busy independently: reconciliation keeps the same
        // generation until BOTH have settled.
        const [nextStatus] = await Promise.all([
          refreshStatus(generation, token),
          // Preserve any launch result reported while we awaited completion.
          runCheck(generation, true),
          refreshOperationSettings(generation),
        ]);
        if (!ownsOperation(generation)) return completion;
        const stored = readStoredProvenanceRecovery();
        const target = completion?.portableRecovery ?? stored?.portable;
        if (nextStatus?.installed && nextStatus.status === "managed" &&
          (!target || (nextStatus.installed.source === "portable" &&
            nextStatus.installed.version === target.version &&
            samePath(nextStatus.installed.path, target.path)))) {
          clearProvenanceRecovery(token);
        } else if (dismissMissing && target && nextStatus?.status === "none" &&
          !nextStatus.installed && nextStatus.missingRecoveryPath === target.path) {
          clearProvenanceRecovery(token);
          setPerform(null);
          setButtonRepair(null);
        } else if (target && stored?.token === token) {
          const recovery: ProvenanceRecovery = { state: "present", token, portable: target };
          storeProvenanceRecovery(recovery);
          setProvenanceRecovery(recovery);
        } else if (completion?.state === "msix-admin-denied" &&
          nextStatus?.status === "none" && !nextStatus.installed) {
          clearProvenanceRecovery(token);
          setActionError(resolveFailure({ code: "msix_admin_required", message: "" }, t));
        }
        return completion;
      } finally {
        if (managesBusy) finishOperation(generation);
      }
    },
    [
      t,
      beginOperation,
      clearProvenanceRecovery,
      finishOperation,
      ownsOperation,
      refreshOperationSettings,
      refreshStatus,
      runCheck,
    ],
  );

  const refreshStatusAndPlan = useCallback(async () => {
    const generation = beginOperation("plan");
    try {
      return await Promise.all([
        refreshStatus(generation),
        runCheck(generation),
        refreshOperationSettings(generation),
      ]);
    } finally {
      finishOperation(generation);
    }
  }, [beginOperation, finishOperation, refreshOperationSettings, refreshStatus, runCheck]);

  useEffect(() => {
    mountedRef.current = true;
    return () => { mountedRef.current = false; };
  }, []);

  useEffect(() => {
    let cancelled = false;
    const apply = (next: AppSettings) => {
      setSettings(next);
      if (settingsState === "ready") return;
      setSettingsState("ready");
      void managerApi
        .winDefaultInstallRoot()
        .then(setDefaultInstallRoot)
        .catch(() => undefined);
      void refreshStatus();
    };
    const onSettingsChanged = (event: Event) => {
      // Home stays mounted underneath Settings. A completed save takes
      // precedence over both a stale startup reply and its timeout.
      cancelled = true;
      const next = (event as CustomEvent<AppSettings>).detail;
      if (next.windowsInstallMode !== settings.windowsInstallMode) {
        setReport((current) => current?.installed ? current : null);
      }
      apply(next);
      // The native shortcut sync may have repaired the receipt while
      // Settings was covering Home. Re-read disk truth after the save.
      if (settingsState === "ready" && buttonRepair && next.portableSkydiveControls && !busyRef.current) {
        void refreshStatus();
      }
    };
    window.addEventListener(SETTINGS_CHANGED_EVENT, onSettingsChanged);
    if (settingsState === "pending") void (async () => {
      const s = await readSnapshot(() => managerApi.getSettingsStrict()).catch(() => null);
      if (cancelled) return;
      if (!s) {
        // Reattach active transfers, but don't offer a new installation
        // using an unconfirmed install method or update policy.
        setSettings({ ...DEFAULT_SETTINGS, checkOnStartup: false, periodicCheck: false });
        setSettingsState("failed");
        return;
      }
      apply(s);
    })();
    return () => {
      cancelled = true;
      window.removeEventListener(SETTINGS_CHANGED_EVENT, onSettingsChanged);
    };
  }, [buttonRepair, refreshStatus, settingsState, settings.windowsInstallMode, settingsAttempt]);

  // The snapshot/busy values the focus listener (a long-lived subscription)
  // reads — refs so the subscription doesn't tear down on every state change.
  const reportRef = useRef<WinUpdateReport | null>(null);
  useEffect(() => {
    reportRef.current = report;
  }, [report]);
  const checkRef = useRef(check);
  useEffect(() => {
    checkRef.current = check;
  }, [check]);

  const recoverOnce = useCallback((token: string) => {
    if (autoRecoveryRef.current === token) return;
    autoRecoveryRef.current = token;
    void reconcileProvenanceRecovery(token);
  }, [reconcileProvenanceRecovery]);

  const invalidateInstallation = () => {
    // The mount probe may still refer to a now-removed installation.
    statusRequest.current++;
    setReport(null);
    setStatus(null);
    setStatusLoaded(false);
  };

  const reloadAfterInstallChange = () => {
    // A settings writer can share the install-root lease. Read its final
    // preferences before deciding whether a startup network check is allowed.
    invalidateInstallation();
    setLeaseChecked(false);
    setResumeLaunchId(undefined);
    setSettingsState("pending");
    setSettingsAttempt((attempt) => attempt + 1);
  };

  // After renderer reload: query OperationSnapshot, rebuild progress listeners
  // by operation id, and poll until the backend lease ends.
  const retryAttach = useOperationReattach({
    readyForIdle: settingsState !== "pending",
    retryKey: settingsAttempt,
    resumeLaunchId,
    onIdle: (installMayHaveChanged) => {
      if (installMayHaveChanged) return reloadAfterInstallChange();
      if (settingsState !== "ready") {
        setLeaseChecked(true);
        return;
      }
      const token = readStoredProvenanceRecovery()?.token;
      if (token) recoverOnce(token);
      else if (settings.checkOnStartup && !paused) void check(false, true);
      setLeaseChecked(true);
    },
    startDlListen,
    applySnapshotProgress: (progress) => {
      const generation = reattachGenerationRef.current;
      if (generation !== null && ownsOperation(generation)) {
        applySnapshotProgress(progress);
      }
    },
    resetStop: () => {
      const generation = reattachGenerationRef.current;
      if (generation !== null && ownsOperation(generation)) resetStop();
    },
    setBusy: (next) => {
      setLeaseChecked(true);
      const generation = reattachGenerationRef.current;
      if (next === null) {
        reattachEndedAsOwnerRef.current =
          generation !== null && finishOperation(generation);
        reattachGenerationRef.current = null;
        return;
      }
      if (generation === null) {
        reattachGenerationRef.current = beginOperation(next);
      } else {
        setOwnedBusy(generation, next);
      }
    },
    setPaused: (next) => {
      const generation = reattachGenerationRef.current;
      if (
        (generation !== null && ownsOperation(generation)) ||
        (generation === null && reattachEndedAsOwnerRef.current)
      ) {
        setPaused(next);
      }
    },
    onOperationEnded: (kind, result, hasPause) => {
      if (!reattachEndedAsOwnerRef.current) return;
      reattachEndedAsOwnerRef.current = false;
      const token = readStoredProvenanceRecovery()?.token;
      const stale = result !== "unavailable" && result?.kind === "launch-skydive" &&
        result.errorCode === "stale_expectation";
      if (stale && kind !== "install-changed") {
        invalidateInstallation();
        setStatusFailed(true);
      }
      if (kind === "install-changed") reloadAfterInstallChange();
      else if (settingsState !== "ready") void refreshStatus();
      else if (token && !hasPause) recoverOnce(token);
      else if (stale && (!settings.checkOnStartup || hasPause || resumeLaunchId)) {
        void refreshStatus();
      } else if (!hasPause && (kind !== "launch" || (!resumeLaunchId && settings.checkOnStartup))) {
        void refreshStatusAndPlan();
      }
      if (result === "unavailable") {
        setNotice(t("win.skydiveResultUnavailable"));
      } else if (result?.kind === "launch-skydive") {
        if (result.state === "succeeded" && !result.errorCode) {
          setNotice(t("win.skydiveStarted"));
        } else {
          const code = result.errorCode ?? "skydive_launch";
          setActionError(resolveFailure({ code, message: "" }, t));
        }
      }
    },
    isLocallyBusy: () => {
      const b = busyRef.current;
      return b === "perform" || b === "install" || b === "launch" || b === "skydive";
    },
  });

  useEffect(() => {
    const token = provenanceRecovery?.token;
    if (settingsState !== "ready" || !leaseChecked || paused || !token || locallyStartedOperationRef.current === token) return;
    // A newly discovered recovery token must supersede an older check, but
    // a reattached operation is responsible for its own terminal snapshot.
    if (reattachGenerationRef.current !== null || pausedResumeStartingRef.current) return;
    recoverOnce(token);
  }, [settingsState, leaseChecked, paused, provenanceRecovery?.token, recoverOnce]);

  // Window focus → silently re-detect the local install and re-check if the
  // install identity (version OR path) drifted out-of-band. Parity with the mac
  // home, which has had this since the atomic-snapshot rework; without it the
  // Windows card can show a stale version / "managed" badge after Codex is
  // updated or removed externally, until the next periodic check.
  useFocusRecheck<WinInstallStatus>({
    statusRequest,
    fetchStatus: () => readInventory(),
    onStatus: (st) => {
      applyInventory(st);
      setStatusLoaded(true);
    },
    hasChecked: () => reportRef.current != null,
    checkedIdentity: () =>
      installIdentity(reportRef.current?.installed ?? null, normalizePath),
    identityOf: (st) => installIdentity(st.installed ?? null, normalizePath),
    isBusy: () => !statusLoaded || busyRef.current != null || paused !== null || !leaseChecked || settingsState !== "ready",
    onIdentityChanged: () => {
      // Drop EVERY sheet built for the OLD target before re-checking: the
      // confirm sheet, version picker, fresh-install location sheet, and manual
      // existing-install picker. Any of them could otherwise let a click run
      // install/perform against a snapshot the user never saw — bypassing the
      // freshly-refreshed external→adopt boundary. The user re-confirms against
      // the re-checked card.
      setConfirmOpen(false);
      setInstallDirOpen(false);
      setPendingHistoricalInstall(null);
      setManualExistingOpen(false);
      setOtherVersionOpen(false);
      setManualExistingCandidate(null);
      void check();
    },
  });

  useEffect(() => {
    if (!settings.periodicCheck || paused || !leaseChecked) return;
    const intervalMs = Math.max(
      60_000,
      settings.periodicCheckIntervalSeconds * 1000,
    );
    const id = window.setInterval(() => {
      if (busyRef.current) return;
      void checkRef.current();
    }, intervalMs);
    return () => window.clearInterval(id);
  }, [settings.periodicCheck, settings.periodicCheckIntervalSeconds, paused, leaseChecked]);

  const adopt = useCallback(async () => {
    const generation = beginOperation("adopt");
    const recoveryToken =
      readStoredProvenanceRecovery()?.token ??
      provenanceRecovery?.token ??
      null;
    setCheckError(null);
    setActionError(null);
    setNotice(null);
    try {
      const next = await managerApi.winAdopt();
      if (ownsOperation(generation)) {
        applyInventory(next);
        clearProvenanceRecovery(recoveryToken);
      }
    } catch (cause) {
      if (ownsOperation(generation)) setActionError(resolveFailure(cause, t));
    } finally {
      finishOperation(generation);
    }
  }, [
    applyInventory,
    beginOperation,
    clearProvenanceRecovery,
    finishOperation,
    ownsOperation,
    provenanceRecovery?.token,
    t,
  ]);

  const plan = report?.plan ?? null;
  const installed = report ? report.installed : (status?.installed ?? null);
  const statusMatchesInstalled = Boolean(
    installed &&
    status?.installed &&
    samePath(installed.path, status.installed.path) &&
    installed.version === status.installed.version &&
    installed.source === status.installed.source,
  );
  const isManaged = statusMatchesInstalled && status?.status === "managed";
  const switchTo = isManaged && installed?.source !== settings.windowsInstallMode
    ? settings.windowsInstallMode : undefined;
  const freshAdminDenial = actionError?.code === "msix_admin_required" &&
    !provenanceRecoveryPending && !statusFailed && status?.status === "none" &&
    !status.installed && !installed;

  // An existing MSIX needs a separate migration confirmation in the picker.
  const switchToPortable = useCallback(async () => {
    setActionError(null);
    try {
      // The first settings read may have timed out. Never persist display defaults.
      const current = await readSnapshot(() => managerApi.getSettingsStrict());
      const next: AppSettings = { ...current, windowsInstallMode: "portable" };
      setSettings(await managerApi.setSettings(next));
    } catch (cause) {
      setActionError(resolveFailure(cause, t));
      return;
    }
    if (freshAdminDenial) {
      // Invalidate the MSIX plan even if the picker is dismissed. Do not
      // require a successful online check to select a local package.
      setReport(null);
      setOtherVersionOpen(true);
    } else if (await check() && isManaged && installed?.source === "msix") {
      setOtherVersionOpen(true);
    }
  }, [check, t, isManaged, installed?.source, freshAdminDenial]);

  // Windows install + update both go through win_perform_update (the route —
  // MSIX sideload or portable fallback — is decided by the backend plan).
  const runPerform = useCallback(
    async (
      mode: "perform" | "install",
      installRoot?: string,
      expectationOverride?: WinOrdinaryExpectation,
      resumeSnapshot?: PausedDownload,
    ) => {
      // React state may not have committed between two discrete clicks yet;
      // the synchronous ref closes that double-start window.
      if (busyRef.current !== null) return;
      const generation = beginOperation(mode);
      // The new owner starts from a clean transfer state. Any older finally is
      // generation-guarded and therefore cannot erase progress emitted after
      // this point.
      resetStop();
      setActionError(null);
      setNotice(null);
      if (!resumeSnapshot) setPaused(null);
      let expectation: WinOrdinaryExpectation | null =
        expectationOverride ?? null;
      if (!expectation) {
        try {
          const next = report ?? (await readPlan());
          if (!ownsOperation(generation)) return;
          if (!report) setReport(next);
          expectation = {
            platform: "windows",
            currentPath: next.installed?.path ?? null,
            currentSource: next.installed?.source ?? null,
            currentVersion: next.plan.currentVersion,
            targetVersion: next.plan.latestVersion,
            packageMoniker: next.plan.packageMoniker,
            route: next.plan.route,
          };
        } catch (cause) {
          if (ownsOperation(generation)) {
            setActionError(resolveFailure(cause, t));
          }
          if (finishOperation(generation)) resetStop();
          return;
        }
      }
      // For an in-place update (not a fresh install) capture the human-facing
      // versions before the swap, so the outcome strip can show "X → Y".
      // Prefer the report (one atomic snapshot of installed + plan) so the
      // strip can't pair a stale installed version with a fresh plan.
      const fromVersion =
        mode === "perform" ? (expectation.currentVersion ?? "") : "";
      const toVersion = expectation.targetVersion;
      let unlisten = () => {};
      let operationToken: string | null = null;
      try {
        const attachedUnlisten = await startDlListen();
        if (!ownsOperation(generation)) {
          attachedUnlisten();
          return;
        }
        unlisten = attachedUnlisten;
        const expected = {
          currentPath: expectation.currentPath,
          currentSource: expectation.currentSource,
          currentVersion: expectation.currentVersion,
          latestVersion: expectation.targetVersion,
          packageMoniker: expectation.packageMoniker,
          route: expectation.route,
        };
        operationToken = await managerApi.armDestructive("update");
        if (resumeSnapshot) setPaused(null);
        locallyStartedOperationRef.current = operationToken;
        const armedRecovery: ProvenanceRecovery = {
          state: "unknown",
          token: operationToken,
        };
        storeProvenanceRecovery(armedRecovery);
        setProvenanceRecovery(armedRecovery);
        const result = await managerApi.winPerformUpdate(
          true,
          expected,
          installRoot,
          operationToken,
          mode,
        );
        // Partial success (app installed, provenance failed): keep success path
        // and surface a recovery notice — never treat as hard failure.
        const needsProvenanceRecovery =
          result.success &&
          result.outcome?.recoveryActions?.includes("record_provenance");
        if (ownsOperation(generation)) {
          setPerform(result);
          if (result.success && result.action !== "none") setButtonRepair(buttonRepairFor(result));
          setUpdatedVer(
            mode === "perform" && fromVersion && toVersion
              ? { from: fromVersion, to: toVersion }
              : null,
          );
          setConfirmOpen(false);
          setInstallDirOpen(false);
        }
        if (needsProvenanceRecovery && ownsOperation(generation)) {
          // Guard the action area before either probe can settle; there must be
          // no render where a completed-but-unrecorded install offers reinstall.
          const recovery = recoveryForInstall(result, operationToken);
          storeProvenanceRecovery(recovery);
          setProvenanceRecovery(recovery);
        } else if (!needsProvenanceRecovery) {
          clearProvenanceRecovery(operationToken);
        }
        await refreshStatus(generation);
        await runCheck(generation);
      } catch (cause) {
        const code = errorCode(cause);
        const explicitlyPreMutation =
          code === "stale_expectation" || isDownloadCancelled(cause);
        let completion: OperationCompletion | null = null;
        if (operationToken && explicitlyPreMutation)
          clearProvenanceRecovery(operationToken);
        else if (operationToken)
          completion = await reconcileProvenanceRecovery(operationToken, generation);
        if (!ownsOperation(generation)) return;
        setConfirmOpen(false);
        setInstallDirOpen(false);
        const stop = downloadStopRef.current;
        if (stop === "pause" && isDownloadCancelled(cause)) {
          // Stay on the progress screen as paused; the cached `.part` lets
          // 〔继续〕 resume from here (with the same install location).
          setPaused({
            kind: mode,
            dl: dlRef.current,
            installRoot,
            resume: { kind: mode, installRoot, expectation },
          });
        } else if (stop && isDownloadCancelled(cause)) {
          setNotice(t("progress.cancelled"));
        } else if (code === "stale_expectation") {
          await refreshStatus(generation);
          if (await runCheck(generation)) {
            setNotice(t("home.stale.rechecked"));
          }
        } else {
          if (
            resumeSnapshot &&
            (!operationToken ||
              completion?.state === "failed-before-commit" ||
              completion?.state === "rolled-back")
          ) {
            setPaused(resumeSnapshot);
          }
          setActionError(resolveFailure(cause, t));
        }
      } finally {
        unlisten();
        if (finishOperation(generation)) resetStop();
      }
    },
    [
      report,
      refreshStatus,
      runCheck,
      startDlListen,
      resetStop,
      dlRef,
      downloadStopRef,
      clearProvenanceRecovery,
      reconcileProvenanceRecovery,
      beginOperation,
      finishOperation,
      ownsOperation,
      t,
    ],
  );

  const freshInstallNeedsLocation = useCallback(async () => {
    if (
      settings.windowsInstallMode === "portable" ||
      report?.plan?.route === "portable-fallback"
    ) {
      return true;
    }
    if (report?.plan?.route === "msix-sideload") {
      return false;
    }
    const generation = beginOperation("plan");
    setCheckError(null);
    setActionError(null);
    try {
      const next = await readPlan();
      if (!ownsOperation(generation)) return null;
      setReport(next);
      return next.plan?.route === "portable-fallback";
    } catch (cause) {
      if (ownsOperation(generation)) setCheckError(resolveFailure(cause, t));
      return null;
    } finally {
      finishOperation(generation);
    }
  }, [
    beginOperation,
    finishOperation,
    ownsOperation,
    report?.plan?.route,
    settings.windowsInstallMode,
    t,
  ]);

  const runHistoricalInstall = useCallback(
    async (
      selection: HistoricalInstallSelection,
      blockUpdates: boolean,
      installRoot?: string,
      locationConfirmed = false,
      expectationOverride?: WinHistoricalExpectation,
      resumeSnapshot?: PausedDownload,
    ) => {
      if (busyRef.current !== null) {
        throw new Error(t("error.busy"));
      }
      const current = status?.status === "managed" ? status.installed : null;
      const expectation: WinHistoricalExpectation = expectationOverride ?? {
        platform: "windows",
        currentPath: current?.path ?? null,
        currentVersion: current?.version ?? null,
        currentSource: current?.source ?? null,
        targetMode: switchTo ?? (current?.source === "portable" || current?.source === "msix"
          ? current.source : settings.windowsInstallMode),
        keepInstaller: selection.keepInstaller,
      };
      const fresh = expectation.currentPath === null;
      const toPortable = expectation.currentSource === "msix" && expectation.targetMode === "portable";
      if ((fresh || toPortable) && !locationConfirmed) {
        // An MSIX-to-portable switch needs its own confirmed destination too.
        // Both pause paths retain the one-shot root even if settings change.
        // Historical/offline first installs must not depend on the latest-channel
        // manifest just to decide whether an MSIX may need its portable fallback.
        // Always collect the fallback destination up front. A successful MSIX
        // sideload simply ignores it; an offline or dynamically-rerouted portable
        // install already has the user's explicit destination.
        setOtherVersionOpen(false);
        setPendingHistoricalInstall({ selection, blockUpdates, expectation });
        setInstallDirOpen(true);
        return;
      }
      const mode = fresh ? "install" : "perform";
      const generation = beginOperation(mode);
      const fromVersion = expectation.currentVersion ?? "";
      resetStop();
      setOtherVersionOpen(false);
      setInstallDirOpen(false);
      setPendingHistoricalInstall(null);
      setActionError(null);
      setNotice(null);
      if (!resumeSnapshot) setPaused(null);
      let unlisten = () => {};
      let operationToken: string | null = null;
      try {
        const attachedUnlisten = await startDlListen();
        if (!ownsOperation(generation)) {
          attachedUnlisten();
          return;
        }
        unlisten = attachedUnlisten;
        operationToken = fresh
          ? await managerApi.beginTrackedOperation("install")
          : await managerApi.armDestructive("update");
        if (resumeSnapshot) setPaused(null);
        locallyStartedOperationRef.current = operationToken;
        const armedRecovery: ProvenanceRecovery = {
          state: "unknown",
          token: operationToken,
        };
        storeProvenanceRecovery(armedRecovery);
        setProvenanceRecovery(armedRecovery);
        const result = await managerApi.winInstallHistoricalRelease(
          selection,
          blockUpdates,
          {
            currentPath: expectation.currentPath,
            currentVersion: expectation.currentVersion,
            currentSource: expectation.currentSource,
            targetMode: expectation.targetMode,
            keepInstaller: expectation.keepInstaller,
          },
          operationToken,
          installRoot,
        );
        const needsProvenanceRecovery =
          result.success &&
          result.outcome?.recoveryActions?.includes("record_provenance");
        if (ownsOperation(generation)) {
          setPerform(result);
          if (result.success && result.action !== "none") setButtonRepair(buttonRepairFor(result));
          setUpdatedVer(
            !fresh && fromVersion && fromVersion !== selection.version
              ? { from: fromVersion, to: selection.version }
              : null,
          );
        }
        if (needsProvenanceRecovery && ownsOperation(generation)) {
          const recovery = recoveryForInstall(result, operationToken);
          storeProvenanceRecovery(recovery);
          setProvenanceRecovery(recovery);
        } else if (!needsProvenanceRecovery) {
          clearProvenanceRecovery(operationToken);
        }
        await refreshStatus(generation);
        await runCheck(generation);
      } catch (cause) {
        const code = errorCode(cause);
        const explicitlyPreMutation =
          code === "stale_expectation" || isDownloadCancelled(cause);
        let completion: OperationCompletion | null = null;
        if (operationToken && explicitlyPreMutation) {
          clearProvenanceRecovery(operationToken);
        } else if (operationToken) {
          // Reconciliation returns the backend's terminal mutation evidence;
          // only a pre-commit failure or confirmed rollback is safe to resume.
          completion = await reconcileProvenanceRecovery(operationToken, generation);
        }
        if (!ownsOperation(generation)) return;
        const stop = downloadStopRef.current;
        if (stop === "pause" && isDownloadCancelled(cause)) {
          setPaused({
            kind: mode,
            dl: dlRef.current,
            historical: { selection, blockUpdates, expectation, installRoot },
          });
        } else if (isDownloadCancelled(cause)) {
          // Closing the native save-folder picker did not discard a retained
          // download. Only an explicit download stop consumes its pause.
          if (!stop && resumeSnapshot) setPaused(resumeSnapshot);
          else setNotice(t("progress.cancelled"));
        } else if (code === "stale_expectation") {
          setPaused(null);
          await refreshStatus(generation);
          if (await runCheck(generation)) setNotice(t("home.stale.rechecked"));
        } else {
          if (
            resumeSnapshot &&
            (!operationToken ||
              completion?.state === "failed-before-commit" ||
              completion?.state === "rolled-back")
          ) {
            setPaused(resumeSnapshot);
          }
          setActionError(resolveFailure(cause, t));
        }
      } finally {
        unlisten();
        // A registered package can commit the chosen self-update policy
        // even if the following launch probe has not finished successfully.
        if (operationToken && ownsOperation(generation)) {
          await refreshOperationSettings(generation);
        }
        if (finishOperation(generation)) resetStop();
      }
    },
    [
      status,
      switchTo,
      settings.windowsInstallMode,
      refreshOperationSettings,
      beginOperation,
      clearProvenanceRecovery,
      dlRef,
      downloadStopRef,
      finishOperation,
      ownsOperation,
      reconcileProvenanceRecovery,
      refreshStatus,
      resetStop,
      runCheck,
      startDlListen,
      t,
    ],
  );

  // 〔继续〕from the paused state — re-run the same operation (same install
  // location). The backend finds the cached `.part` and resumes via `curl -C -`,
  // so the bar picks up where it stopped instead of at 0.
  const resumeDownload = useCallback(() => {
    const snapshot = paused;
    setActionError(null);
    if (!snapshot || pausedResumeStartingRef.current || busyRef.current !== null) return;
    if (snapshot.historical) {
      const expectation = snapshot.historical.expectation;
      if (expectation.platform !== "windows") {
        setActionError(
          resolveFailure(new Error("invalid Windows resume context"), t),
        );
        return;
      }
      pausedResumeStartingRef.current = true;
      setPaused(null);
      void runHistoricalInstall(
        snapshot.historical.selection,
        snapshot.historical.blockUpdates,
        snapshot.historical.installRoot ?? undefined,
        true,
        expectation,
        snapshot,
      )
        .catch((cause) => {
          setPaused(snapshot);
          setActionError(resolveFailure(cause, t));
        })
        .finally(() => {
          pausedResumeStartingRef.current = false;
        });
      return;
    }
    const expectation = snapshot.resume?.expectation;
    if (!expectation || expectation.platform !== "windows") {
      setActionError(
        resolveFailure(new Error("missing exact Windows resume target"), t),
      );
      return;
    }
    pausedResumeStartingRef.current = true;
    setPaused(null);
    void runPerform(
      snapshot.kind,
      snapshot.resume?.installRoot ?? snapshot.installRoot,
      expectation,
      snapshot,
    )
      .catch((cause) => {
        setPaused(snapshot);
        setActionError(resolveFailure(cause, t));
      })
      .finally(() => {
        pausedResumeStartingRef.current = false;
      });
  }, [paused, runHistoricalInstall, runPerform, t]);

  // 〔取消〕from the paused state — the download already stopped, so drop the
  // cached partial and route home.
  const cancelPausedDownload = useCallback(async () => {
    if (pausedDiscardBusyRef.current || pausedResumeStartingRef.current) return;
    pausedDiscardBusyRef.current = true;
    setActionError(null);
    setPausedDiscardBusy(true);
    try {
      // Only claim "已取消" once the cached partial is actually gone — otherwise
      // a failed discard would leave a `.part` that the next update silently
      // resumes, contradicting the cancel.
      await managerApi.winDiscardDownload();
      const current = await refreshStatus();
      const prior = reportRef.current;
      const changed = prior && current &&
        installIdentity(prior.installed, normalizePath) !== installIdentity(current.installed, normalizePath);
      if (changed || (!prior && settings.checkOnStartup && !readStoredProvenanceRecovery())) {
        void check();
      }
      setPaused(null);
      setNotice(t("progress.cancelled"));
    } catch (cause) {
      setActionError(
        contextualFailure(
          cause,
          t,
          t("progress.discardFailed"),
          "paused_discard_failed",
        ),
      );
    } finally {
      pausedDiscardBusyRef.current = false;
      setPausedDiscardBusy(false);
    }
  }, [check, refreshStatus, settings.checkOnStartup, t]);

  const requestInstall = useCallback(async () => {
    const needsLocation = await freshInstallNeedsLocation();
    if (needsLocation === null) {
      return;
    }
    if (needsLocation) {
      setPendingHistoricalInstall(null);
      setInstallDirOpen(true);
      return;
    }
    await runPerform("install");
  }, [freshInstallNeedsLocation, runPerform]);

  const recheckProvenanceRecovery = useCallback(async (dismissMissing: boolean) => {
    const token = provenanceRecovery?.token;
    if (token) await reconcileProvenanceRecovery(token, undefined, dismissMissing);
    else await refreshStatusAndPlan();
  }, [
    provenanceRecovery?.token,
    reconcileProvenanceRecovery,
    refreshStatusAndPlan,
  ]);

  const installToCurrentRoot = useCallback(async () => {
    if (pendingHistoricalInstall) {
      const pending = pendingHistoricalInstall;
      setPendingHistoricalInstall(null);
      setInstallDirOpen(false);
      await runHistoricalInstall(
        pending.selection,
        pending.blockUpdates,
        settings.installRoot,
        true,
        pending.expectation,
      );
      return;
    }
    await runPerform("install", settings.installRoot);
  }, [
    pendingHistoricalInstall,
    runHistoricalInstall,
    runPerform,
    settings.installRoot,
  ]);

  const browseInstallRoot = useCallback(async () => {
    setInstallDirBusy(true);
    setActionError(null);
    try {
      const path = await managerApi.winPickInstallDir();
      if (!path) return;
      // One-shot: hand the chosen location straight to the install. The backend
      // only persists it as the new default after the install succeeds, so a
      // cancelled or failed attempt leaves the saved location untouched. Refresh
      // settings afterwards to reflect whatever was (or wasn't) persisted.
      if (pendingHistoricalInstall) {
        const pending = pendingHistoricalInstall;
        setPendingHistoricalInstall(null);
        setInstallDirOpen(false);
        await runHistoricalInstall(
          pending.selection,
          pending.blockUpdates,
          path,
          true,
          pending.expectation,
        );
      } else {
        await runPerform("install", path);
      }
      const refreshed = await readSnapshot(() => managerApi.getSettingsStrict()).catch(() => null);
      if (refreshed) setSettings(refreshed);
    } catch (cause) {
      setActionError(resolveFailure(cause, t));
      setInstallDirOpen(false);
    } finally {
      setInstallDirBusy(false);
    }
  }, [pendingHistoricalInstall, runHistoricalInstall, runPerform, t]);

  useEffect(() => {
    // Token-bearing guards are released only by reconcile's fresh backend
    // status. The currently rendered managed snapshot may predate an in-flight
    // update and is not authoritative for that token. This effect exists only
    // for legacy token-less markers written by older renderers.
    if (!provenanceRecovery || provenanceRecovery.token !== null || !isManaged)
      return;
    clearProvenanceRecovery(null);
  }, [clearProvenanceRecovery, isManaged, provenanceRecovery]);
  const skippedCandidate = useMemo(
    () => winSkippedUpdateCandidate(plan),
    [plan],
  );
  const updateSuppressed = skippedUpdateMatches(
    settings.skippedCodexUpdate,
    skippedCandidate,
  );
  const updateAvailable = Boolean(plan) && !plan?.upToDate && !updateSuppressed;
  const routeNote =
    plan?.route === "portable-fallback"
      ? t("win.route.portable")
      : t("win.route.msix");
  // MSIX is the planned route, yet the Desktop App Installer wasn't detected —
  // a stripped Windows where the package may install but not launch. The probe
  // only ever reports appInstaller as "available" or "unknown" (never
  // "unavailable"), so "unknown" is the not-detected signal we gate on.
  const msixRisky =
    plan?.route === "msix-sideload" &&
    report?.capabilities?.appInstaller?.state === "unknown";

  const kind: Kind = useMemo(() => {
    if (!installed) {
      if (busy === "plan" || !statusLoaded) return "loading";
      if (statusFailed || checkError) return "error";
      return "none";
    }
    if (!statusLoaded) return "loading";
    if (statusFailed) return "error";
    if (statusMatchesInstalled && status?.status === "external")
      return "external";
    if (busy === "plan" && !report) return "loading";
    if (checkError && !report) return "error";
    if (!report) return "idle";
    if (updateSuppressed) return "idle";
    if (updateAvailable) return "update";
    return "uptodate";
  }, [
    busy,
    report,
    checkError,
    installed,
    updateSuppressed,
    updateAvailable,
    status,
    statusMatchesInstalled,
    statusLoaded,
    statusFailed,
  ]);

  const version = installed?.version || plan?.latestVersion || "";
  const sourceLabel = t(`source.${settings.source}` as TKey);
  const installRootIsDefault = samePath(
    settings.installRoot,
    defaultInstallRoot,
  );
  const portableRecovery = provenanceRecovery?.portable;
  const showRecoveryActions = statusLoaded && busy !== "plan" && provenanceRecoveryPending;
  const canEndRecovery = Boolean(portableRecovery && !installed && !statusFailed &&
    status?.status === "none" && status.missingRecoveryPath === portableRecovery.path);
  const canKeepMsix = statusMatchesInstalled && installed?.source === "msix";
  const provenanceRecoveryAction = t(
    portableRecovery || kind === "external" ? "home.external.cta" : "home.recheck",
  );

  // A re-check (or the first auto-check) while an app is already known: the hero
  // morphs to the checking state so the status visibly reacts, then settles back.
  const rechecking = busy === "plan" && Boolean(installed);
  // Windows release time is shown only when it describes the installed/current
  // version. If the manifest omits it, skip the date row rather than showing an
  // install timestamp.
  const packageReleaseDate = fmtDateTime(
    report?.release.releasedAt ?? null,
    lang,
  );
  const latestReleaseDate = updateAvailable ? packageReleaseDate : null;
  const releaseDate = plan?.upToDate ? packageReleaseDate : null;
  const updateSize =
    updateAvailable && plan?.downloadSize != null
      ? t("home.update.size", { size: mib(plan.downloadSize) })
      : null;

  const openManualExisting = useCallback(() => {
    setManualExistingError(null);
    setManualExistingOpen(true);
  }, []);

  const closeManualExisting = useCallback(() => {
    if (manualExistingBusy) return;
    setManualExistingOpen(false);
    setManualExistingError(null);
  }, [manualExistingBusy]);

  const pickManualExisting = useCallback(async () => {
    setManualExistingBusy("pick");
    setManualExistingError(null);
    try {
      const selected = await managerApi.winPickExistingInstall();
      if (selected) {
        setManualExistingCandidate({
          path: selected.path,
          version: selected.version,
          releaseDate: releaseDate ?? null,
        });
      }
    } catch (cause) {
      setManualExistingError(userErrorMessage(cause, t));
    } finally {
      setManualExistingBusy(null);
    }
  }, [releaseDate, t]);

  const adoptManualExisting = useCallback(async () => {
    if (!manualExistingCandidate) return;
    const recoveryToken =
      readStoredProvenanceRecovery()?.token ??
      provenanceRecovery?.token ??
      null;
    setManualExistingBusy("adopt");
    setManualExistingError(null);
    try {
      const next = await managerApi.winAdoptPath(
        manualExistingCandidate.path,
        manualExistingCandidate.version,
      );
      applyInventory(next);
      setStatusLoaded(true);
      clearProvenanceRecovery(recoveryToken);
      setPerform(null);
      setManualExistingOpen(false);
      setManualExistingCandidate(null);
      await check();
      if (portableRecovery && next.msixRegistered !== false) {
        setNotice(t("install.fallback.cleanup"));
      }
    } catch (cause) {
      if (errorCode(cause) === "stale_expectation") {
        setManualExistingCandidate(null);
        setManualExistingError(t("home.manualExisting.pick"));
      } else {
        setManualExistingError(userErrorMessage(cause, t));
      }
    } finally {
      setManualExistingBusy(null);
    }
  }, [
    applyInventory,
    check,
    clearProvenanceRecovery,
    manualExistingCandidate,
    portableRecovery,
    provenanceRecovery?.token,
    t,
  ]);

  const skipCurrentUpdate = useCallback(async () => {
    if (!skippedCandidate) return;
    setActionError(null);
    try {
      const current = await readSnapshot(() => managerApi.getSettingsStrict());
      const saved = await managerApi.setSettings({
        ...current,
        skippedCodexUpdate: { ...skippedCandidate, skippedAt: Date.now() },
      });
      setSettings(saved);
      setNotice(t("home.skip.toast", { version: skippedCandidate.version }));
    } catch (cause) {
      setActionError(resolveFailure(cause, t));
    }
  }, [skippedCandidate, t]);
  const canLaunchSkydive = installed?.source === "portable" && isManaged &&
    status?.portableSkydive === true && !statusFailed && !provenanceRecoveryPending;
  // A successful empty inventory must not offer to launch a missing app.
  // Keep the pending record for a transient detection gap or later adoption.
  const skydiveRepair = settings.portableSkydiveControls && !provenanceRecoveryPending &&
    buttonRepair && (statusFailed || (status?.installed?.source === "portable" &&
      samePath(status.installed.path, buttonRepair.path))) ? buttonRepair.reason : null;
  const onLaunch = async (target: "launch" | "skydive") => {
    if (busyRef.current !== null || launchInFlightRef.current) return;
    if (target === "skydive" && !canLaunchSkydive) return;
    launchInFlightRef.current = true;
    setActionError(null);
    setNotice(null);
    const generation = beginOperation(target);
    let requestId: string | undefined;
    let handoffTimer: ReturnType<typeof setTimeout> | undefined;
    let handedOff = false;
    try {
      if (target === "skydive" && installed) {
        requestId = crypto.randomUUID();
        rememberSkydiveRequest(requestId);
        // A slow launch and a missing invoke reply are indistinguishable.
        // Keep the same busy owner and follow its lease without launching again.
        const settled = await Promise.race([
          managerApi.winLaunchSkydive(installed.path, installed.version, requestId).then(() => true),
          new Promise<false>((resolve) => {
            handoffTimer = setTimeout(() => resolve(false), 30_000);
          }),
        ]);
        if (!settled) {
          if (mountedRef.current && ownsOperation(generation)) {
            handedOff = true;
            reattachGenerationRef.current = generation;
            setResumeLaunchId("skydive:" + requestId);
          }
          return;
        }
        if (ownsOperation(generation)) setNotice(t("win.skydiveStarted"));
      } else {
        await managerApi.winLaunch();
        // A normal launch can succeed even when the button is unavailable.
        if (skydiveRepair && ownsOperation(generation)) await refreshStatus(generation);
      }
    } catch (cause) {
      if (!ownsOperation(generation)) return;
      if (target === "skydive" && errorCode(cause) === "stale_expectation") {
        invalidateInstallation();
        setStatusFailed(true);
        // A periodic plan can take the next lease without refreshing status.
        // Only a newer status request should supersede this probe.
        void refreshStatus();
      }
      if (ownsOperation(generation)) setActionError(resolveFailure(cause, t));
    } finally {
      clearTimeout(handoffTimer);
      if (!handedOff && requestId && mountedRef.current && ownsOperation(generation)) {
        forgetSkydiveRequest("skydive:" + requestId);
      }
      launchInFlightRef.current = false;
      if (!handedOff) finishOperation(generation);
    }
  };
  const launching = busy === "launch";
  const launchButton = (variant: "primary" | "ghost") => (
    <button
      className={variant === "primary" ? "btn primary big" : "btn ghost"}
      onClick={() => void onLaunch("launch")}
      disabled={busy !== null}
      aria-busy={launching}
    >
      {launching ? <Icon name="loader" className="spinicon" /> : <CodexGlyph />}
      {launching ? t("home.launching") : t("home.launch")}
    </button>
  );

  // Scene id; on change the hero remounts and GSAP replays the entrance. `lang`
  // is part of the key so a language switch re-splits the headline (otherwise
  // SplitText's aria-label keeps the old language's text for screen readers).
  const progressing = busy === "perform" || busy === "install";
  // Download completion precedes signature verification. Only the owner
  // of a live, cancellable lease may offer Cancel during that interval.
  const downloadedId = progressing && !paused && dl && dl.total > 0 && dl.downloaded >= dl.total
    ? dl.operationId : undefined;
  const [verifyingId, setVerifyingId] = useState<string>();
  useEffect(() => {
    if (!downloadedId) return;
    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      const snapshot = await readSnapshot(() => managerApi.getOperationSnapshot()).catch(() => undefined);
      if (disposed) return;
      const canCancel = snapshot?.id === downloadedId && snapshot.cancellable;
      setVerifyingId(canCancel ? downloadedId : undefined);
      if (canCancel || snapshot === undefined) timer = setTimeout(poll, 1000);
    };
    void poll();
    return () => {
      disposed = true;
      clearTimeout(timer);
    };
  }, [downloadedId]);
  // The paused screen is calm (no shimmer): a settled "已暂停", not in-flight.
  const isShimmer = progressing || rechecking || kind === "loading";
  const scene = `${lang}/${
    paused
      ? `paused-${paused.kind}`
      : progressing
        ? `progress-${busy}`
        : `${kind}${rechecking ? "-checking" : ""}`
  }`;
  const success = !rechecking && kind === "uptodate";
  // A Windows install/update is "clean" only when it actually changed something
  // without a detour — not a stale-plan no-op (stage.upToDate) and not an
  // MSIX→portable fallback. Non-clean successes stay pinned; only clean ones
  // self-dismiss. A partial outcome's backend prose is diagnostic evidence, not
  // localized safety guidance, so it lives behind the disclosure below.
  const winPartial = Boolean(perform && outcomeIsPartial(perform.outcome));
  const winFallback = Boolean(perform?.success && perform.fallbackAttempted);
  const winClean =
    Boolean(perform?.success) &&
    !perform?.stage?.upToDate &&
    !perform?.fallbackAttempted &&
    !winPartial;
  const winResultDetail =
    perform?.outcome.provenance.state === "failed" ? undefined
      : perform?.action === "msix-sideload" && perform.outcome.cleanup.state === "failed"
      ? t("win.cleanupPortable")
      : perform?.action === "portable-fallback" && perform.outcome.cleanup.state === "failed"
      ? t("install.fallback.cleanup")
      : winFallback
      ? t(perform?.outcome.cleanup.state === "failed"
          ? "install.fallback.cleanup"
          : "install.fallback.note")
      : perform && !winClean && !winPartial
        ? perform.notes.filter(Boolean).join(" · ") || undefined
        : undefined;
  const winResultDiagnostics =
    perform && (winPartial || winFallback)
      ? [perform.message, ...perform.notes].filter(Boolean).join("\n") ||
        undefined
      : undefined;
  // Char-split only LTR scripts — splitting cursive RTL (Arabic) breaks joining.
  const splitHeadline = !isShimmer && dirOf(lang) === "ltr";
  useHomeMotion(scopeRef, scene, { splitHeadline, success });

  const snapshotError = retryAttach ? <SnapshotError retry={retryAttach} /> : null;

  if (progressing || paused) {
    return (
      <ProgressScreen
        scene={scene}
        scopeRef={scopeRef}
        paused={paused}
        dl={dl}
        dlPct={dlPct}
        dlBytes={dlBytes}
        dlSpeed={dlSpeed}
        verifying={Boolean(downloadedId && verifyingId === downloadedId)}
        installing={paused ? paused.kind === "install" : busy === "install"}
        downloadStop={downloadStop}
        downloadStopBusy={downloadStopBusy || pausedDiscardBusy || (paused !== null && busy !== null)}
        statusBanner={paused && notice ? (
          <>
            {snapshotError}
            <StatusBanner tone="info">{notice}</StatusBanner>
          </>
        ) : snapshotError}
        failure={actionError}
        onResume={resumeDownload}
        onPause={() => void requestDownloadStop("pause")}
        onCancel={() => {
          if (paused) void cancelPausedDownload();
          else void requestDownloadStop("cancel");
        }}
      />
    );
  }

  if (settingsState === "failed" && leaseChecked && !busy) {
    return (
      <div className="pop">
        <TopBar>
          <button className="iconbtn" title={t("nav.settings")} onClick={onOpenSettings}>
            <Icon name="gear" />
          </button>
        </TopBar>
        <StatusBanner tone="err" action={
          <button className="linkbtn" onClick={() => {
            setLeaseChecked(false);
            setResumeLaunchId(undefined);
            setSettingsAttempt((attempt) => attempt + 1);
            setSettingsState("pending");
          }}>{t("settings.retry")}</button>
        }>{t("settings.loadError")}</StatusBanner>
        {notice ? <StatusBanner tone="info">{notice}</StatusBanner> : null}
        {actionError ? <FailureBanner failure={actionError} /> : null}
      </div>
    );
  }

  return (
    <div className="pop">
      <TopBar>
        <button
          className="iconbtn"
          data-page-focus
          title={t("nav.settings")}
          onClick={onOpenSettings}
        >
          <Icon name="gear" />
        </button>
      </TopBar>
      {managerUpdatePrompt ? (
        <ManagerUpdatePrompt {...managerUpdatePrompt} />
      ) : null}

      <div
        className="scroll"
        ref={scopeRef}
        inert={
          confirmOpen ||
          installDirOpen ||
          manualExistingOpen ||
          otherVersionOpen
            ? true
            : undefined
        }
      >
        {perform ? (
          <>
            <ResultBanner
              tone={perform.success ? "ok" : "err"}
              // Partial outcomes and portable recovery use localized copy;
              // intermediate MSIX failures stay in the collapsed diagnostics.
              title={
                winFallback
                  ? t("install.fallback.title")
                  : winPartial
                  ? t("install.done.title")
                  : winClean
                    ? updatedVer
                      ? t("success.flow", {
                          from: updatedVer.from,
                          to: updatedVer.to,
                        })
                      : t("install.done.title")
                    : perform.message
              }
              detail={winResultDetail}
              autoDismissMs={winClean && !perform.relaunchFailed &&
                !(settings.portableSkydiveControls && buttonRepair) ? 6000 : undefined}
              onClose={() => {
                setPerform(null);
                setUpdatedVer(null);
              }}
            />
            {perform.relaunchFailed ? (
              <div className="banner info" role="status">
                <Icon name="alert" />
                <span>{t("install.launchEnvironmentReopenFailed")}</span>
              </div>
            ) : null}
            {winResultDiagnostics ? (
              <details className="manual-existing-meta">
                <summary>{t("home.error.details")}</summary>
                <pre className="errdetails">{winResultDiagnostics}</pre>
              </details>
            ) : null}
          </>
        ) : null}
        {skydiveRepair ? (
          <StatusBanner tone="info" onClose={() => setButtonRepair(null)}>
            {t(skydiveRepair === "move-install" ? "install.skydiveMoveInstall"
              : skydiveRepair === "copy-local" ? "install.skydiveCopyLocal"
              : skydiveRepair === "reselect" ? "install.skydiveLocalRepair"
              : "install.skydiveRepairPending")}
          </StatusBanner>
        ) : null}
        {canEndRecovery ? (
          <StatusBanner tone="info">{t("win.recoveryMissing")}</StatusBanner>
        ) : provenanceRecoveryPending ? (
          <StatusBanner tone="warn">
            {t(
              provenanceRecovery?.state === "unknown" && kind !== "external"
                ? "install.partial.pending"
                : "install.partial.note",
              { action: provenanceRecoveryAction },
            )}
          </StatusBanner>
        ) : null}
        {snapshotError}
        {notice ? <StatusBanner tone="info">{notice}</StatusBanner> : null}
        {actionError ? <FailureBanner failure={actionError} /> : null}

        <section className="hero" key={scene}>
          {rechecking ? (
            // Mirror the settled hero's line count (ring + headline + status
            // line) so nothing below shifts while the check runs.
            <>
              <Ring icon="loader" spin className="glow" />
              <div className="headline shimmer">{t("home.checking")}</div>
              <div
                className="microcue"
                style={{ visibility: "hidden" }}
                aria-hidden="true"
              >
                <Icon name="shield" />
                {t("home.official")}
              </div>
            </>
          ) : kind === "loading" && retryAttach ? null : kind === "loading" ? (
            <>
              <Ring icon="loader" spin className="glow" />
              <div className="headline shimmer">{t("home.checking")}</div>
            </>
          ) : kind === "error" ? (
            <ErrorHero failure={checkError} />
          ) : kind === "none" ? (
            <>
              <Ring icon="download" variant="muted" />
              <div className="headline">{t("home.none.title")}</div>
              <div className="desc">{t("home.none.sub")}</div>
            </>
          ) : kind === "idle" ? (
            <>
              <Ring icon="shield" variant="muted" />
              <div className="headline">{t("home.idle.title")}</div>
              <div className="prov">
                <span className={`dot ${isManaged ? "managed" : "external"}`} />
                {isManaged ? t("prov.managed") : t("prov.external")}
              </div>
            </>
          ) : kind === "update" ? (
            <>
              <Ring icon="arrowUp" className="glow" />
              <div className="headline">{t("home.update.title")}</div>
            </>
          ) : kind === "external" ? (
            <>
              <Ring icon="shield" variant="amber" />
              <div className="headline">{t("home.external.title")}</div>
              <div className="prov">
                <span className="dot external" />
                {t("prov.external")}
              </div>
              <div className="desc">{t("home.external.desc")}</div>
            </>
          ) : (
            <>
              <Ring icon="check" variant="success" />
              <div className="headline">{t("home.uptodate.title")}</div>
              <div className="microcue">
                <Icon name="shield" />
                {t("home.official")} · {t("home.checkedJustNow")}
              </div>
            </>
          )}
        </section>

        {/* Installed-version details — the version/date/path share one hierarchy. */}
        {installed && (rechecking || kind !== "loading") ? (
          <div className="list meta">
            {updateAvailable && plan?.latestVersion ? (
              <div className="row update-meta">
                <span className="rtext">
                  <span className="rtitle">{t("home.update.title")}</span>
                </span>
                <span className="rval version latest">
                  {plan.latestVersion}
                </span>
              </div>
            ) : null}
            {updateAvailable && latestReleaseDate ? (
              <div className="row update-meta">
                <span className="rtext">
                  <span className="rtitle">{t("home.releaseDate")}</span>
                </span>
                <span className="rval latest">{latestReleaseDate}</span>
              </div>
            ) : null}
            {updateAvailable && updateSize ? (
              <div className="row update-meta">
                <span className="rtext">
                  <span className="rtitle">{t("home.updateSize")}</span>
                </span>
                <span className="rval latest">{updateSize}</span>
              </div>
            ) : null}
            {version ? (
              <div className="row">
                <span className="rtext">
                  <span className="rtitle">{t("home.currentVersion")}</span>
                </span>
                <span className="rval version">{version}</span>
              </div>
            ) : null}
            {releaseDate ? (
              <div className="row">
                <span className="rtext">
                  <span className="rtitle">{t("home.releaseDate")}</span>
                </span>
                <span className="rval">{releaseDate}</span>
              </div>
            ) : null}
            <div className="row">
              <span className="rtext">
                <span className="rtitle">{t("settings.windows.header")}</span>
              </span>
              <span className="rval">{t(installed.source === "portable" ? "win.route.portable" : "win.route.msix")}</span>
            </div>
            <div className="row">
              <span className="rtext">
                <span className="rtitle">{t("home.installLocation")}</span>
              </span>
              <span className="rval path" title={installed.path}>
                {installed.path}
              </span>
            </div>
            {canLaunchSkydive ? (
              <button
                className="row"
                type="button"
                onClick={() => void onLaunch("skydive")}
                disabled={!statusLoaded || busy !== null}
                aria-busy={busy === "skydive"}
                aria-label={t("win.skydive")}
                aria-describedby={settings.codexLaunchEnvironment.trim() ? "skydive-network" : undefined}
              >
                <span className="rtext">
                  <span className="rtitle">{t("win.skydive")}</span>
                  {settings.codexLaunchEnvironment.trim() ? (
                    <span id="skydive-network" className="rsub">{t("win.skydiveNetwork")}</span>
                  ) : null}
                </span>
                {busy === "skydive"
                  ? <Icon name="loader" className="chev spinicon" />
                  : <Icon name="external" className="chev" />}
              </button>
            ) : null}
          </div>
        ) : null}

        {statusLoaded && !rechecking && switchTo === "msix" && !provenanceRecoveryPending && !statusFailed ? (
          <StatusBanner
            tone="info"
            action={
              <button className="linkbtn" disabled={busy !== null} onClick={() => setOtherVersionOpen(true)}>
                {t("win.switchMsix")}
              </button>
            }
          >
            {t("win.switchMsixHint")}
          </StatusBanner>
        ) : null}

        {!rechecking && freshAdminDenial ? (
          <button className="linkbtn" onClick={switchToPortable} disabled={busy !== null}>
            {t("win.msixRisk.switch")}
          </button>
        ) : null}

        {!rechecking && !provenanceRecoveryPending && msixRisky && actionError?.code !== "msix_admin_required" &&
          (kind === "none" || kind === "update") ? (
          <div className="banner warn">
            <Icon name="alert" />
            <span>{t("win.msixRisk.body")}</span>
            <button
              className="linkbtn"
              onClick={switchToPortable}
              disabled={busy !== null}
            >
              {t("win.msixRisk.switch")}
            </button>
          </div>
        ) : null}

        <div
          className={`actions${
            !rechecking && !provenanceRecoveryPending && kind === "update"
              ? " update-actions"
              : ""
          }`}
        >
          {/* While a check runs we keep a STABLE pair of buttons so nothing
              reflows under the hero. */}
          {rechecking ? (
            <>
              {launchButton("primary")}
              <button className="btn ghost" disabled>
                <Icon name="loader" className="spinicon" />
                {t("home.checking")}
              </button>
            </>
          ) : null}
          {showRecoveryActions && portableRecovery && !canEndRecovery ? (
            <button
              className="btn primary big"
              onClick={() => {
                setManualExistingCandidate({ ...portableRecovery, releaseDate: null });
                openManualExisting();
              }}
              disabled={busy !== null}
            >
              <Icon name="shield" />
              {t("home.external.cta")}
            </button>
          ) : null}
          {showRecoveryActions && portableRecovery && canKeepMsix ? (
            <button
              className="btn ghost"
              disabled={busy !== null}
              onClick={async () => {
                // Release only the portable handoff. A self-updated MSIX
                // still requires the normal, separate adoption confirmation.
                const [current] = await refreshStatusAndPlan();
                if (current?.installed?.source === "msix") {
                  clearProvenanceRecovery(provenanceRecovery?.token ?? null);
                  setPerform(null);
                  setButtonRepair(null);
                  setNotice(t("win.portableRemains", { path: portableRecovery.path }));
                }
              }}
            >
              {t("win.keepMsix")}
            </button>
          ) : null}
          {provenanceRecoveryPending && !rechecking &&
            (portableRecovery ? showRecoveryActions && !canKeepMsix : kind !== "external") ? (
            <button
              className="btn primary big"
              onClick={() =>
                void Promise.all([
                  recheckProvenanceRecovery(canEndRecovery),
                  managerUpdatePrompt?.check(),
                ])
              }
              disabled={!statusLoaded || busy !== null}
            >
              <Icon name="refresh" />
              {t(canEndRecovery ? "win.endRecovery" : "home.recheck")}
            </button>
          ) : null}
          {!rechecking && !provenanceRecoveryPending && kind === "update" ? (
            <>
              <button
                className="btn ghost big"
                onClick={checkAllUpdates}
                disabled={busy !== null}
              >
                <Icon name="refresh" />
                {t("home.recheck")}
              </button>
              <button
                className="btn primary big"
                onClick={() =>
                  settings.askBefore
                    ? setConfirmOpen(true)
                    : void runPerform("perform")
                }
                disabled={busy !== null}
              >
                <Icon name="download" />
                {t("home.update.cta")}
              </button>
            </>
          ) : null}
          {!rechecking && !provenanceRecoveryPending && kind === "idle" ? (
            <>
              {launchButton("primary")}
              <button
                className="btn ghost"
                onClick={checkAllUpdates}
                disabled={busy !== null}
              >
                <Icon name="refresh" />
                {t("home.recheck")}
              </button>
            </>
          ) : null}
          {!rechecking && !portableRecovery && kind === "external" ? (
            <>
              <button
                className="btn primary big"
                onClick={adopt}
                disabled={busy !== null}
              >
                <Icon name="shield" />
                {t("home.external.cta")}
              </button>
              {launchButton("ghost")}
            </>
          ) : null}
          {!rechecking && !provenanceRecoveryPending && kind === "none" ? (
            <button
              className="btn primary big"
              onClick={requestInstall}
              disabled={busy !== null}
            >
              <Icon name="download" />
              {t("home.none.cta")}
            </button>
          ) : null}
          {!rechecking && !provenanceRecoveryPending && kind === "uptodate" ? (
            <>
              {launchButton("primary")}
              <button
                className="btn ghost"
                onClick={checkAllUpdates}
                disabled={busy !== null}
              >
                <Icon name="refresh" />
                {t("home.recheck")}
              </button>
            </>
          ) : null}
          {/* "请稍后重试" must come with a way to retry. When Codex is installed
              the user can still launch it despite the failed check. */}
          {!rechecking && !provenanceRecoveryPending && kind === "error" ? (
            installed ? (
              <>
                {launchButton("primary")}
                <button
                  className="btn ghost"
                  onClick={checkAllUpdates}
                  disabled={busy !== null}
                >
                  <Icon name="refresh" />
                  {t("home.recheck")}
                </button>
              </>
            ) : (
              <button
                className="btn primary big"
                onClick={checkAllUpdates}
                disabled={busy !== null}
              >
                <Icon name="refresh" />
                {t("home.recheck")}
              </button>
            )
          ) : null}
        </div>

        {statusLoaded && !rechecking &&
        !provenanceRecoveryPending &&
        !statusFailed &&
        (kind === "none" ||
          kind === "error" ||
          (installed && kind !== "external")) ? (
          <InstallOtherVersionEntry
            disabled={busy !== null}
            onOpen={() => setOtherVersionOpen(true)}
          />
        ) : null}

        {!rechecking && kind === "none" ? (
          <div className="manual-existing-entry">
            <button
              className="linkbtn subtle"
              onClick={openManualExisting}
              disabled={busy !== null || manualExistingBusy !== null}
            >
              <Icon name="folder" />
              {t("home.manualExisting")}
            </button>
          </div>
        ) : null}

        {!rechecking && kind === "update" && skippedCandidate ? (
          <div className="update-skip">
            <button
              className="linkbtn subtle"
              onClick={skipCurrentUpdate}
              disabled={busy !== null}
            >
              {t("home.skipCurrent")}
            </button>
            <span>
              {t("home.skipCurrent.detail", {
                version: skippedCandidate.version,
              })}
            </span>
          </div>
        ) : null}

        {installed ? (
          <div className="foot">
            {t("home.source", { source: sourceLabel })}
            <span>·</span>
            <button className="gobtn" onClick={onOpenSettings}>
              {t("nav.settings")}
            </button>
          </div>
        ) : null}
      </div>

      <Sheet
        open={confirmOpen && Boolean(plan)}
        onDismiss={() => setConfirmOpen(false)}
        labelledBy={confirmTitleId}
        describedBy={confirmBodyId}
        initialFocus="primary"
      >
        <Ring icon="arrowUp" />
        <h3 id={confirmTitleId}>
          {plan ? t("confirm.title", { version: plan.latestVersion }) : ""}
        </h3>
        <p id={confirmBodyId}>
          {t("win.confirm.body")}
          <br />
          {routeNote}
        </p>
        <div className="row2 sheet-actions">
          <button className="btn ghost" onClick={() => setConfirmOpen(false)}>
            {t("confirm.cancel")}
          </button>
          <button className="btn primary" onClick={() => runPerform("perform")}>
            {t("confirm.ok")}
          </button>
        </div>
      </Sheet>

      <InstallOtherVersionSheet
        open={otherVersionOpen}
        platform="windows"
        currentVersion={installed?.version ?? null}
        allowCurrentVersionInstall={isManaged}
        switchTo={switchTo}
        currentBlockUpdates={settings.disableCodexSelfUpdates}
        architecture={
          hostArchitecture ??
          installed?.arch ??
          report?.release.architecture ??
          null
        }
        onDismiss={() => setOtherVersionOpen(false)}
        onInstall={runHistoricalInstall}
      />

      <Sheet
        open={installDirOpen}
        onDismiss={() => {
          setInstallDirOpen(false);
          setPendingHistoricalInstall(null);
        }}
        dismissable={!installDirBusy}
        labelledBy={installDirTitleId}
        describedBy={installDirBodyId}
        initialFocus="primary"
      >
        <Ring icon="download" />
        <h3 id={installDirTitleId}>{t("win.installDir.title")}</h3>
        <p id={installDirBodyId}>{t("win.installDir.body")}</p>
        <div className="sheet-path">{settings.installRoot}</div>
        <div className="row2 sheet-actions">
          <button
            className="btn ghost"
            onClick={installToCurrentRoot}
            disabled={installDirBusy}
          >
            {t(
              installRootIsDefault
                ? "win.installDir.useDefault"
                : "win.installDir.useCurrent",
            )}
          </button>
          <button
            className="btn primary"
            onClick={browseInstallRoot}
            disabled={installDirBusy}
          >
            {t("win.installDir.browse")}
          </button>
        </div>
      </Sheet>

      <ManualExistingInstallSheet
        open={manualExistingOpen}
        candidate={manualExistingCandidate}
        error={manualExistingError}
        busy={manualExistingBusy !== null}
        labelledBy={manualExistingTitleId}
        describedBy={manualExistingBodyId}
        onDismiss={closeManualExisting}
        onPick={pickManualExisting}
        onAdopt={adoptManualExisting}
      />
    </div>
  );
}
