import { errorCode, errorMessage } from "../services/managerApi";
import type { TFn, TKey } from "./i18n";

/**
 * Stable, localized failure surface for every user-visible error path.
 * Raw engine/OS detail is never the primary copy — it lives in `detail`
 * for a "Show details" disclosure only.
 */
export interface FailureSurface {
  /** Stable machine code from the backend, or "unknown". */
  code: string;
  /** Localized short message for banners / hero body. */
  message: string;
  /** Raw diagnostic for disclosure only; null when nothing useful remains. */
  detail: string | null;
  /** Whether the user can reasonably retry or change a setting to recover. */
  recoverable: boolean;
}

const CODE_COPY: Record<string, TKey> = {
  network: "error.network",
  rate_limit: "error.rate_limit",
  timeout: "error.timeout",
  disk_space: "error.disk_space",
  disk_write: "error.disk_write",
  permission: "error.permission",
  msix_admin_required: "error.msixAdmin",
  skydive_elevated: "error.skydiveElevated",
  skydive_running: "error.skydiveRunning",
  skydive_cleanup: "error.skydiveCleanup",
  skydive_environment: "error.skydiveEnvironment",
  skydive_session: "error.skydiveSession",
  skydive_environment_access: "error.skydiveEnvironmentAccess",
  skydive_signature: "error.skydiveSignature",
  skydive_launch: "error.skydiveLaunch",
  msix_switch_failed: "error.msixSwitch",
  msix_update_failed: "error.msixUpdate",
  msix_save_failed: "error.msixSave",
  install_directory_unavailable: "error.install_directory_unavailable",
  signature: "error.signature",
  artifact: "error.artifact",
  incompatible: "error.incompatible",
  install: "error.install",
  cancelled: "progress.cancelled",
  operation_busy: "error.busy",
  stale_expectation: "home.stale.rechecked",
  unsupported_platform: "error.unsupported",
  internal_error: "error.generic",
  engine_error: "error.generic",
  contract_mismatch: "error.generic",
};

/** Codes where a retry / settings change / closing Codex is a reasonable next step. */
const RECOVERABLE = new Set([
  "network",
  "rate_limit",
  "timeout",
  "disk_space",
  "disk_write",
  "permission",
  "msix_admin_required",
  "skydive_elevated",
  "skydive_running",
  "skydive_environment",
  "skydive_session",
  "skydive_environment_access",
  "skydive_launch",
  "msix_switch_failed",
  "msix_update_failed",
  "msix_save_failed",
  "install_directory_unavailable",
  "artifact",
  "install",
  "cancelled",
  "operation_busy",
  "stale_expectation",
  "engine_error",
  "internal_error",
  "contract_mismatch",
  "unknown",
]);

export function resolveFailure(cause: unknown, t: TFn): FailureSurface {
  const code = errorCode(cause) ?? "unknown";
  const raw = errorMessage(cause).trim();
  const key = CODE_COPY[code] ?? "error.generic";
  let message = t(key);
  if (code === "rate_limit" && typeof cause === "object" && cause !== null && "retryAfterUnix" in cause) {
    const timestamp = cause.retryAfterUnix;
    if (typeof timestamp === "number") {
      const retryAt = new Date(timestamp * 1000);
      if (Number.isFinite(retryAt.getTime())) {
        message = t("error.rate_limit_reset", { time: retryAt.toLocaleString(document.documentElement.lang || undefined) });
      }
    }
  }
  // Never surface raw engine / PowerShell / OS text as primary copy. Keep it
  // only when it actually adds diagnostic value beyond the localized line.
  const detail = raw && raw !== message && raw !== code ? raw : null;
  return {
    code,
    message,
    detail,
    recoverable: RECOVERABLE.has(code),
  };
}

/** Localized primary message only — safe for banners and toasts. */
export function userErrorMessage(cause: unknown, t: TFn): string {
  return resolveFailure(cause, t).message;
}

/**
 * Localized message for a bare stable failure code, as carried by a backend
 * snapshot (e.g. the Manager self-update runtime) rather than a rejected
 * invoke. A missing code falls back to the generic copy.
 */
export function codeErrorMessage(code: string | null, t: TFn): string {
  return userErrorMessage({ code: code ?? "unknown" }, t);
}

/** Build a FailureSurface from already-localized copy (no raw detail). */
export function messageFailure(
  message: string,
  code = "unknown",
  recoverable = true,
): FailureSurface {
  return { code, message, detail: null, recoverable };
}

/**
 * Add action-specific recovery copy without throwing away the backend / bridge
 * diagnostic. The contextual code is intentionally stable so callers can
 * alter controls for a known state without parsing localized prose.
 */
export function contextualFailure(
  cause: unknown,
  t: TFn,
  message: string,
  code: string,
  recoverable = true,
): FailureSurface {
  const failure = resolveFailure(cause, t);
  return { ...failure, code, message, recoverable };
}

/** True when the failure is a connectivity class (DNS / TLS / timeout). */
export function isConnectivityFailure(cause: unknown): boolean {
  const code = errorCode(cause);
  return code === "network" || code === "timeout";
}
