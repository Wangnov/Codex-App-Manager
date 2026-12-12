import { useCallback, useEffect, useRef, useState } from "react";

import {
  errorCode,
  managerApi,
  type CodexLocaleApplyResult,
} from "../../../services/managerApi";
import { Ring, Segmented, StatusBanner } from "../../components";
import { Icon } from "../../icons";
import { useI18n, type TFn, type TKey } from "../../i18n";
import { acquireNavLock } from "../../navLock";
import { Sheet } from "../../Sheet";

/** Segment key ↔ persisted `codexLocale`. `system` maps to `null` (follow the
 *  OS language); every other key drives both Chromium `--lang` and Codex's
 *  official `localeOverride`. Its `autonym` is the language's own name. Add
 *  entries here and to `CODEX_LOCALE_OPTIONS` in managerApi.ts together. */
const SEGMENTS = [
  { key: "system", locale: null, autonym: null },
  { key: "zh-CN", locale: "zh-CN", autonym: "简体中文" },
] as const;

type Segment = (typeof SEGMENTS)[number];

type LoadState =
  | { kind: "loading" }
  | { kind: "ready"; selection: Segment }
  | { kind: "error" };

type ApplyStatus =
  | { kind: "idle" }
  | { kind: "restarting" }
  | { kind: "restored" }
  | { kind: "done"; result: CodexLocaleApplyResult }
  | { kind: "error"; message: TKey; restoreMenu: boolean };

const errors = new Map<string, TKey>([
  ["alignment_busy", "toolbox.locale.busy"],
  ["codex_locale_zero_translated_ui", "toolbox.locale.zeroTranslated"],
  ["codex_locale_setting_verification_failed", "toolbox.locale.settingFailed"],
  ["codex_locale_cdp_unavailable", "toolbox.locale.cdpFailed"],
  ["codex_locale_runtime_install_failed", "toolbox.locale.runtimeFailed"],
]);

function resultMessage(t: TFn, result: CodexLocaleApplyResult): string {
  const counts = { count: result.translatedNodes, entries: result.catalogEntries };
  switch (result.mode) {
    case "official_catalog":
      return t("toolbox.locale.officialDone");
    case "official_supplemented":
      return t(counts.count > 0 ? "toolbox.locale.supplementDone" : "toolbox.locale.supplementReady", counts);
    case "compatibility_runtime":
      return t("toolbox.locale.compatibilityDone", counts);
    case "system_default":
      return t("toolbox.locale.systemDone");
  }
}

export function UiLanguage() {
  const { t } = useI18n();
  const [state, setState] = useState<LoadState>({ kind: "loading" });
  const [apply, setApply] = useState<ApplyStatus>({ kind: "idle" });
  const [checkLanguage, setCheckLanguage] = useState(false);
  const [pending, setPending] = useState<Segment | "restore" | null>(null);
  const applyInFlight = useRef(false);

  const load = useCallback(async () => {
    setState({ kind: "loading" });
    try {
      const { codexLocale } = await managerApi.getSettingsStrict();
      const selection = SEGMENTS.find((s) => s.locale === codexLocale) ?? SEGMENTS[0];
      setState({ kind: "ready", selection });
    } catch {
      setState({ kind: "error" });
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const selected = state.kind === "ready" ? state.selection : SEGMENTS[0];
  const applying = apply.kind === "restarting";
  const disabled = state.kind !== "ready" || applying;
  const restoreMenu = apply.kind === "error" && apply.restoreMenu;

  const applyCodexLocale = async () => {
    if (!pending || disabled || applyInFlight.current) return;
    applyInFlight.current = true;
    const release = acquireNavLock();
    setPending(null);
    setApply({ kind: "restarting" });
    try {
      if (pending === "restore") {
        // Restart with the saved Chromium language, without writing over a
        // language the user may since have chosen in Codex itself.
        await managerApi.toolboxForceRestartCodex(true);
        setApply({ kind: "restored" });
        return;
      }
      const result = await managerApi.toolboxApplyCodexLocale(true, pending.locale);
      if (result.locale !== pending.locale) {
        setApply({ kind: "error", message: "toolbox.locale.settingFailed", restoreMenu: pending !== selected });
        return;
      }
      setState({ kind: "ready", selection: pending });
      setCheckLanguage(false);
      setApply({ kind: "done", result });
    } catch (cause) {
      const code = errorCode(cause) ?? "";
      if (code === "codex_locale_rollback_failed") setCheckLanguage(true);
      setApply({
        kind: "error",
        message: errors.get(code) ?? "toolbox.locale.restartFailed",
        restoreMenu: restoreMenu || (pending !== selected && code.startsWith("codex_locale_")),
      });
    } finally {
      release();
      applyInFlight.current = false;
    }
  };

  return (
    <>
      <section
        className="alignment-tool"
        aria-labelledby="codex-locale-title"
        inert={pending ? true : undefined}
      >
        <header className="alignment-heading">
          <span className="alignment-mark" aria-hidden="true">
            <Icon name="globe" />
          </span>
          <div>
            <h1 id="codex-locale-title" data-page-focus tabIndex={-1}>{t("toolbox.locale.title")}</h1>
            <p>{t("toolbox.locale.intro")}</p>
          </div>
        </header>

        <div className="alignment-privacy">
          <Icon name="info" />
          <span>{t("toolbox.locale.note")}</span>
        </div>

        {state.kind === "error" ? (
          <StatusBanner
            tone="err"
            action={
              <button type="button" className="linkbtn" onClick={() => void load()}>
                {t("toolbox.locale.retry")}
              </button>
            }
          >
            {t("toolbox.locale.loadFailed")}
          </StatusBanner>
        ) : null}

        <fieldset className="toolbox-language-options" aria-label={t("toolbox.locale.title")} disabled={disabled}>
          <Segmented
            ariaLabel={t("toolbox.locale.title")}
            value={selected.key}
            items={SEGMENTS.map((s) => ({
              key: s.key,
              label: s.autonym ?? t("toolbox.locale.system"),
            }))}
            onChange={(key) => {
              if (!disabled && selected.key !== key) {
                setPending(SEGMENTS.find((s) => s.key === key) ?? null);
              }
            }}
          />
        </fieldset>

        <div className="alignment-force-restart">
          <button
            type="button"
            className="btn primary"
            disabled={disabled}
            onClick={() => setPending(selected)}
          >
            <Icon name={applying ? "loader" : "refresh"} />
            {t(applying ? "toolbox.locale.restarting" : selected.locale ? "toolbox.locale.reapply" : "toolbox.locale.restart")}
          </button>

          {apply.kind === "done" ? (
            <StatusBanner tone="ok">{resultMessage(t, apply.result)}</StatusBanner>
          ) : null}
          {apply.kind === "restored" ? (
            <StatusBanner tone="ok">{t("toolbox.locale.menuRestarted")}</StatusBanner>
          ) : null}
          {apply.kind === "error" ? (
            <StatusBanner
              tone="err"
              action={restoreMenu ? (
                <button type="button" className="linkbtn" onClick={() => setPending("restore")}>
                  {t("toolbox.locale.restoreMenu")}
                </button>
              ) : null}
            >
              {t(apply.message)}{restoreMenu && !checkLanguage ? ` ${t("toolbox.locale.menuPending")}` : null}
            </StatusBanner>
          ) : null}
          {checkLanguage ? (
            <StatusBanner tone="warn">{t("toolbox.locale.rollbackFailed")}</StatusBanner>
          ) : null}
        </div>
      </section>

      <Sheet
        open={pending !== null}
        onDismiss={() => setPending(null)}
        labelledBy="codex-locale-confirm-title"
        describedBy="codex-locale-confirm-body"
        initialFocus="dismiss"
        centeredInExpanded
      >
        <Ring icon="refresh" variant="accent" />
        <h3 id="codex-locale-confirm-title">{t("toolbox.locale.confirm.title")}</h3>
        <p id="codex-locale-confirm-body">{t(pending === "restore" ? "toolbox.locale.confirm.restore" : "toolbox.locale.confirm.body")}</p>
        {pending !== "restore" ? (
          <p>{t("toolbox.locale.title")} · <strong>{(pending ?? selected).autonym ?? t("toolbox.locale.system")}</strong></p>
        ) : null}
        <div className="row2 sheet-actions">
          <button type="button" className="btn ghost" onClick={() => setPending(null)}>
            {t("config.confirm.cancel")}
          </button>
          <button type="button" className="btn primary" onClick={() => void applyCodexLocale()}>
            {t("toolbox.locale.confirm.action")}
          </button>
        </div>
      </Sheet>
    </>
  );
}
