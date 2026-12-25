import { useCallback, useRef, useState } from "react";

import { errorMessage, managerApi } from "../../services/managerApi";
import type { AppSettings } from "../../shared/types";

export type SaveStatus = "idle" | "saving" | "error";

/** Incomplete custom modes stay as UI drafts until a value is present. */
export function settingsPayloadForSave(
  next: AppSettings,
  lastSaved: AppSettings,
): AppSettings {
  const payload = { ...next };
  if (payload.source === "custom" && !payload.customUrl.trim()) {
    payload.source = lastSaved.source;
    payload.customUrl = lastSaved.customUrl;
  }
  if (payload.proxyMode === "custom" && !payload.customProxyUrl.trim()) {
    payload.proxyMode = lastSaved.proxyMode;
    payload.customProxyUrl = lastSaved.customProxyUrl;
  }
  return payload;
}

/** Keep incomplete custom drafts visible after a successful save of other fields. */
export function mergeSavedKeepingCustomDraft(
  draft: AppSettings,
  saved: AppSettings,
): AppSettings {
  const keepSource = draft.source === "custom" && !draft.customUrl.trim();
  const keepProxy = draft.proxyMode === "custom" && !draft.customProxyUrl.trim();
  return {
    ...saved,
    source: keepSource ? draft.source : saved.source,
    customUrl: keepSource ? draft.customUrl : saved.customUrl,
    proxyMode: keepProxy ? draft.proxyMode : saved.proxyMode,
    customProxyUrl: keepProxy ? draft.customProxyUrl : saved.customProxyUrl,
  };
}

/** Keep unblurred or rejected custom text inputs visible while resetting non-text fields to saved. */
function keepCustomTextEdits(draft: AppSettings, saved: AppSettings): AppSettings {
  const keepSource = draft.source === "custom" && draft.customUrl !== saved.customUrl;
  const keepProxy = draft.proxyMode === "custom" && draft.customProxyUrl !== saved.customProxyUrl;
  return {
    ...saved,
    source: keepSource ? draft.source : saved.source,
    customUrl: keepSource ? draft.customUrl : saved.customUrl,
    proxyMode: keepProxy ? draft.proxyMode : saved.proxyMode,
    customProxyUrl: keepProxy ? draft.customProxyUrl : saved.customProxyUrl,
    codexLaunchArguments: draft.codexLaunchArguments,
  };
}

export function useSettingsSaver(initial: AppSettings) {
  const [value, setValue] = useState<AppSettings>(initial);
  const [savedSettings, setSavedSettings] = useState<AppSettings>(initial);
  const [status, setStatus] = useState<SaveStatus>("idle");
  const [error, setError] = useState<string | null>(null);
  const [hydrated, setHydrated] = useState(false);
  const [shortcutWarning, setShortcutWarning] = useState(false);

  const inFlightRef = useRef(false);
  const pendingRef = useRef<AppSettings | null>(null);
  const lastValueRef = useRef(initial);
  const submittedRef = useRef(initial);
  const failedRef = useRef<AppSettings | null>(null);
  const draftRef = useRef(initial);
  /** True once the user has drafted or committed a change this session. */
  const dirtyRef = useRef(false);

  const replaceDraft = useCallback((next: AppSettings) => {
    draftRef.current = next;
    setValue(next);
  }, []);

  const flush = useCallback(async () => {
    if (inFlightRef.current) {
      return;
    }
    const next = pendingRef.current;
    if (next == null) {
      return;
    }

    pendingRef.current = null;
    inFlightRef.current = true;
    setStatus("saving");
    setError(null);

    try {
      const { launchShortcutSynced, ...saved } = await managerApi.setSettings(
        settingsPayloadForSave(next, lastValueRef.current),
      );
      if (launchShortcutSynced !== undefined) setShortcutWarning(!launchShortcutSynced);
      lastValueRef.current = saved;
      failedRef.current = null;
      setSavedSettings(saved);
      if (pendingRef.current == null) {
        submittedRef.current = saved;
        // A response only owns the draft it submitted. Typing into a custom
        // field does not enqueue a write until blur, but still supersedes it.
        if (draftRef.current === next) {
          replaceDraft(mergeSavedKeepingCustomDraft(next, saved));
        }
        setStatus("idle");
      }
    } catch (cause) {
      if (pendingRef.current == null) {
        failedRef.current = next;
        submittedRef.current = lastValueRef.current;
        setStatus("error");
        setError(errorMessage(cause));
      }
    } finally {
      inFlightRef.current = false;
      if (pendingRef.current != null) {
        void flush();
      }
    }
  }, [replaceDraft]);

  const update = useCallback(
    (change: AppSettings | ((settings: AppSettings) => AppSettings)) => {
      const submitted = submittedRef.current;
      const next = typeof change === "function" ? change(submitted) : change;
      // A field update can finish while the user is typing in another field.
      // Apply it to the submitted settings and the visible draft separately,
      // dropping stale non-text toggle state from a superseded failed write.
      const baseDraft = failedRef.current && draftRef.current === failedRef.current
        ? keepCustomTextEdits(draftRef.current, submitted)
        : draftRef.current;
      const draft = typeof change === "function" && baseDraft !== submitted
        ? change(baseDraft)
        : next;
      dirtyRef.current = true;
      failedRef.current = null;
      submittedRef.current = next;
      replaceDraft(draft);
      pendingRef.current = next;
      void flush();
    },
    [flush, replaceDraft],
  );

  const setDraft = useCallback((next: AppSettings) => {
    dirtyRef.current = true;
    replaceDraft(next);
  }, [replaceDraft]);

  const retry = useCallback(() => {
    dirtyRef.current = true;
    const target = pendingRef.current ?? failedRef.current ?? submittedRef.current;
    submittedRef.current = target;
    pendingRef.current = target;
    void flush();
  }, [flush]);

  /**
   * Apply server/local settings from the initial load. Never overwrites user
   * edits or in-flight writes (slow IPC race with early interaction).
   */
  const hydrate = useCallback((settings: AppSettings) => {
    if (dirtyRef.current || pendingRef.current != null || inFlightRef.current) {
      setHydrated(true);
      return;
    }
    lastValueRef.current = settings;
    submittedRef.current = settings;
    failedRef.current = null;
    setSavedSettings(settings);
    replaceDraft(settings);
    setStatus("idle");
    setError(null);
    setHydrated(true);
  }, [replaceDraft]);

  /** Force-replace local state (install-root commands, etc.) after a known write. */
  const reset = useCallback((settings: AppSettings) => {
    dirtyRef.current = false;
    lastValueRef.current = settings;
    submittedRef.current = settings;
    failedRef.current = null;
    setSavedSettings(settings);
    pendingRef.current = null;
    replaceDraft(settings);
    setStatus("idle");
    setError(null);
    setHydrated(true);
  }, [replaceDraft]);

  return {
    settings: value,
    savedSettings,
    status,
    error,
    shortcutWarning,
    hydrated,
    update,
    retry,
    hydrate,
    reset,
    setDraft,
  };
}
