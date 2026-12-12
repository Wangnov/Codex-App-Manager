import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";

import { errorCode, managerApi } from "../../../services/managerApi";
import type {
  ApiConfigKey,
  ApiConfigKeyList as ApiConfigKeyListModel,
  ApiConfigDestination,
  ApiConfigSession,
  ApiConfigWriteReport,
} from "../../../shared/types";
import { Icon } from "../../icons";
import { useI18n, type TKey } from "../../i18n";
import { Sheet } from "../../Sheet";
import { apiConfigErrorText, apiConfigWarningText } from "./errors";
import { ModelImportSheet } from "./ModelImportSheet";
import { ConfigInspectionSheet } from "./ConfigInspectionSheet";

const PAGE_SIZE = 20;
const NO_MODELS: Record<number, string[]> = {};

interface CodexDiscovery {
  source: ApiConfigKey[];
  models: Record<number, string[]>;
  loading: boolean;
  error: string | null;
}

const STATUS_KEYS = {
  active: "config.status.active",
  inactive: "config.status.inactive",
  quota_exhausted: "config.status.quotaExhausted",
  expired: "config.status.expired",
} as const satisfies Record<ApiConfigKey["status"], TKey>;

function statusKey(status: ApiConfigKey["status"]): TKey {
  return STATUS_KEYS[status];
}

function formatExpiry(expiresAt: string | null, lang: string, noExpiry: string): string {
  if (!expiresAt) return noExpiry;
  const date = new Date(expiresAt);
  if (!Number.isFinite(date.getTime())) return expiresAt;
  return new Intl.DateTimeFormat(lang, { dateStyle: "medium" }).format(date);
}

export function ApiKeyList({
  initialDestination = "codex",
  session,
  keys,
  initialErrorCode,
  onKeysChange,
  onSessionChange,
  onLogout,
}: {
  session: ApiConfigSession;
  initialDestination?: ApiConfigDestination;
  keys: ApiConfigKeyListModel;
  initialErrorCode: string | null;
  onKeysChange: (keys: ApiConfigKeyListModel) => void;
  onSessionChange: (session: ApiConfigSession) => void;
  onLogout: (session: ApiConfigSession) => void;
}) {
  const { t, lang } = useI18n();
  const zh = lang.startsWith("zh");
  const [destination, setDestination] = useState<ApiConfigDestination>(initialDestination);
  const [page, setPage] = useState(1);
  const [keySearch, setKeySearch] = useState("");
  const [group, setGroup] = useState("");
  const [status, setStatus] = useState("");
  const searchInput = useRef<HTMLInputElement>(null);
  const keysPanel = useRef<HTMLDivElement>(null);
  const filters = useRef<HTMLDivElement>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [importingId, setImportingId] = useState<number | null>(null);
  const [writingId, setWritingId] = useState<number | null>(null);
  const [confirmKey, setConfirmKey] = useState<ApiConfigKey | null>(null);
  const [loggingOut, setLoggingOut] = useState(false);
  const [restarting, setRestarting] = useState(false);
  const [restartFailed, setRestartFailed] = useState(false);
  const [actionError, setActionError] = useState<string | null>(initialErrorCode);
  const [ccsNotice, setCcsNotice] = useState<number | null>(null);
  const [writeReport, setWriteReport] = useState<ApiConfigWriteReport | null>(null);
  const [modelImportKey, setModelImportKey] = useState<ApiConfigKey | null>(null);
  const [inspectionKey, setInspectionKey] = useState<ApiConfigKey | null>(null);
  const [codexDiscovery, setCodexDiscovery] = useState<CodexDiscovery | null>(null);
  const discoveryInFlight = useRef<Promise<void> | null>(null);
  const destinationId = useId();
  const confirmTitleId = useId();
  const confirmBodyId = useId();

  useEffect(() => {
    setActionError(initialErrorCode);
  }, [initialErrorCode]);

  // Never show an unverified key, including while a refreshed list is loading.
  const discovery = codexDiscovery?.source === keys.items ? codexDiscovery : null;
  const codexModels = discovery?.models ?? NO_MODELS;
  const codexLoading = destination === "codex" && !keys.stale
    && keys.items.some((key) => key.actionable) && (discovery == null || discovery.loading);
  const destinationKeys = useMemo(
    () => destination === "codex"
      ? keys.items.filter((key) => (codexModels[key.id]?.length ?? 0) > 0)
      : keys.items,
    [destination, keys.items, codexModels],
  );
  const query = keySearch.trim().toLowerCase();
  const groups = [...new Set(destinationKeys.map(key => key.groupName).filter(Boolean))];
  const statuses = [...new Set(destinationKeys.map(key => key.status))];
  const filteredKeys = useMemo(() => destinationKeys.filter(key => {
    if ((group && key.groupName !== group) || (status && key.status !== status)) return false;
    if (!query || [key.name, key.groupName, key.maskedKey].some(value => value.toLowerCase().includes(query))) return true;
    return destination === "codex" && codexModels[key.id]?.some(model => model.toLowerCase().includes(query));
  }), [destinationKeys, group, status, query, destination, codexModels]);
  const available = filteredKeys.filter(key => key.actionable && !keys.stale).length;
  const pageCount = Math.max(1, Math.ceil(filteredKeys.length / PAGE_SIZE));
  useEffect(() => {
    setPage((current) => Math.min(current, pageCount));
  }, [pageCount]);

  const visibleKeys = useMemo(
    () => filteredKeys.slice((page - 1) * PAGE_SIZE, page * PAGE_SIZE),
    [filteredKeys, page],
  );

  useLayoutEffect(() => {
    const panel = keysPanel.current;
    const bar = filters.current;
    const scroll = panel?.closest<HTMLElement>(".api-config-scroll");
    if (!panel || !scroll || !bar) return;
    // Keep the filters in view even when tall notices precede the list.
    const margin = parseFloat(getComputedStyle(bar).marginTop) || 0;
    const offset = panel.getBoundingClientRect().top + margin - bar.getBoundingClientRect().top;
    if (offset < 0) scroll.scrollTop += offset;
  }, [destination, group, status, keySearch, page]);

  const revealAction = (target: HTMLElement) => {
    if (!target.matches("button:focus-visible")) return;
    const bar = filters.current;
    const scroll = keysPanel.current?.closest<HTMLElement>(".api-config-scroll");
    if (!bar || !scroll || bar.contains(target)) return;
    // The sticky controls can wrap. Reveal the key name along with its focused action.
    const top = bar.getBoundingClientRect().bottom + 4;
    const row = target.closest(".api-key-row") ?? target;
    const offset = row.getBoundingClientRect().top - top;
    if (offset < 0) scroll.scrollTop += offset;
  };

  const changePage = (next: number) => {
    keysPanel.current?.focus({ preventScroll: true });
    setPage(next);
  };

  useEffect(() => {
    let cancelled = false;
    if (destination !== "codex" || keys.stale) return;
    setCodexDiscovery({source: keys.items, models: {}, loading: true, error: null});
    void (async () => {
      // The backend serializes session operations. Keep only one discovery in
      // flight so queued foreground actions can run between keys.
      for (const key of keys.items) {
        if (cancelled) return;
        if (!key.actionable) continue;
        // Effect cleanup cannot cancel an IPC request already sent to Rust.
        // New scans wait for it instead of queuing more session operations.
        while (discoveryInFlight.current) {
          await discoveryInFlight.current;
          if (cancelled) return;
        }
        const request = Promise.resolve().then(() => managerApi.apiConfigModels(key.id));
        const settled = request.then(() => undefined, () => undefined);
        discoveryInFlight.current = settled;
        try {
          const models = await request;
          if (!cancelled) {
            setCodexDiscovery((current) => current && ({
              ...current,
              models: {
                ...current.models,
                [key.id]: models.filter((model) => model.trim().toLowerCase().startsWith("gpt-")),
              },
            }));
          }
        } catch (cause) {
          // An unknown capability must not enable a local write. Refresh retries discovery.
          if (!cancelled) setCodexDiscovery((current) => current && ({
            ...current, error: errorCode(cause) ?? "unknown",
          }));
        } finally {
          if (discoveryInFlight.current === settled) discoveryInFlight.current = null;
        }
      }
      if (!cancelled) setCodexDiscovery((current) => current && ({...current, loading: false}));
    })();
    return () => { cancelled = true; };
  }, [destination, keys.stale, keys.items]);

  const clearFilters = () => {
    setKeySearch("");
    setGroup("");
    setStatus("");
    setPage(1);
  };

  const chooseDestination = (next: ApiConfigDestination) => {
    if (next === destination) return;
    setInspectionKey(null);
    setDestination(next);
    clearFilters();
  };

  const refresh = async () => {
    if (refreshing) return;
    setRefreshing(true);
    setActionError(null);
    try {
      onKeysChange(await managerApi.apiConfigKeys());
      const current = await managerApi.apiConfigSession().catch(() => null);
      if (current) onSessionChange(current);
    } catch (cause) {
      const code = errorCode(cause) ?? "unknown";
      if (code === "orange_signed_out") {
        const signedOut = await managerApi.apiConfigSession().catch(() => ({
          ...session,
          authenticated: false,
          remembered: false,
          connection: "signed_out" as const,
          warning: code,
        }));
        onLogout({ ...signedOut, warning: signedOut.warning ?? code });
      } else {
        setActionError(code);
      }
    } finally {
      setRefreshing(false);
    }
  };

  const importCcs = async (keyId: number) => {
    if (keys.stale || importingId != null) return;
    setImportingId(keyId);
    setActionError(null);
    setCcsNotice(null);
    try {
      await managerApi.apiConfigImportCcs(keyId);
      setCcsNotice(keyId);
    } catch (cause) {
      setActionError(errorCode(cause) ?? "unknown");
    } finally {
      setImportingId(null);
    }
  };

  const writeLocal = async (key: ApiConfigKey) => {
    if (keys.stale || writingId != null || !codexModels[key.id]?.length) return;
    setConfirmKey(null);
    setWritingId(key.id);
    setActionError(null);
    setWriteReport(null);
    setRestartFailed(false);
    try {
      const report = await managerApi.apiConfigWriteLocal(key.id);
      setWriteReport(report);
      if (report.outcome === "committed") {
        onKeysChange({
          ...keys,
          items: keys.items.map((item) => ({ ...item, enabled: item.id === key.id })),
        });
        try {
          onKeysChange(await managerApi.apiConfigKeys());
        } catch {
          // Keep the verified local projection and success report visible.
        }
      }
    } catch (cause) {
      setActionError(errorCode(cause) ?? "unknown");
    } finally {
      setWritingId(null);
    }
  };

  const restart = async () => {
    if (restarting) return;
    setRestarting(true);
    setRestartFailed(false);
    try {
      await managerApi.apiConfigRestartCodex();
    } catch {
      setRestartFailed(true);
    } finally {
      setRestarting(false);
    }
  };

  const logout = async () => {
    if (loggingOut) return;
    setLoggingOut(true);
    setActionError(null);
    try {
      onLogout(await managerApi.apiConfigLogout());
    } catch (cause) {
      setActionError(errorCode(cause) ?? "unknown");
    } finally {
      setLoggingOut(false);
    }
  };

  const errorText = apiConfigErrorText(
    actionError ?? (destination === "codex" ? discovery?.error ?? null : null), t,
  );
  const persistentWarning = [
    "orange_credential_store",
    "orange_refresh_unavailable",
    "orange_persistence",
  ].includes(session.warning ?? "")
    ? apiConfigWarningText(session.warning, t)
    : null;
  const interrupted = keys.stale || session.connection === "interrupted";
  const reportMessage =
    writeReport?.outcome === "committed"
      ? t("config.writeSuccess")
      : writeReport?.outcome === "restored"
        ? t("config.writeRestored")
        : writeReport?.outcome === "recovery_required"
          ? t("config.recoveryRequired")
          : writeReport
            ? apiConfigErrorText(writeReport.errorCode, t)
            : null;
  const reportRole = writeReport?.outcome === "committed" ? "status" : "alert";
  const canRestart = writeReport != null && (
    writeReport.outcome === "committed" ||
    (writeReport.codexWasRunning && (
      writeReport.outcome === "failed_before_mutation" ||
      (writeReport.outcome === "restored" && writeReport.rollbackVerified)
    ))
  );

  return (
    <section className="api-config-connected">
      <header className="api-config-connection">
        <div className="api-config-connection-copy">
          <span className={`api-config-connection-state${interrupted ? " interrupted" : ""}`}>
            <span className={`dot${interrupted ? "" : " live"}`} aria-hidden="true" />
            {t(interrupted ? "config.interrupted" : "config.connected")}
          </span>
          <strong title={session.email ?? undefined}>{session.email}</strong>
          <span>{t("config.service")}</span>
        </div>
        <button
          className="btn api-config-refresh"
          type="button"
          aria-label={t("config.refresh")}
          title={t("config.refresh")}
          onClick={() => void refresh()}
          disabled={refreshing}
        >
          <Icon name={refreshing ? "loader" : "refresh"} />
          <span>{t("config.refresh")}</span>
        </button>
        <button className="btn ghost api-config-logout" type="button" onClick={() => void logout()} disabled={loggingOut}
          aria-label={t("config.logout")} title={t("config.logout")}>
          <Icon name={loggingOut ? "loader" : "logOut"} />
          <span>{t("config.logout")}</span>
        </button>
      </header>
      <div className="api-config-tabs" role="tablist" aria-label={t("config.destination")}>
        {(["codex", "traecode"] as const).map((value) => (
          <button
            key={value}
            type="button"
            role="tab"
            id={`${destinationId}-${value}`}
            aria-controls={`${destinationId}-keys`}
            disabled={writingId !== null}
            aria-selected={destination === value}
            tabIndex={destination === value ? 0 : -1}
            onClick={() => chooseDestination(value)}
            onKeyDown={(event) => {
              let next: ApiConfigDestination;
              switch (event.key) {
                case "Home": next = "codex"; break;
                case "End": next = "traecode"; break;
                case "ArrowRight":
                case "ArrowLeft": next = value === "codex" ? "traecode" : "codex"; break;
                default: return;
              }
              event.preventDefault();
              chooseDestination(next);
              document.getElementById(`${destinationId}-${next}`)?.focus();
            }}
          >
            {value === "codex" ? t("config.destinationCodex") : t("config.destinationTraeCode")}
          </button>
        ))}
      </div>

      {errorText ? (
        <div className="banner err" role="alert">
          <Icon name="alert" />
          <span>{errorText}</span>
        </div>
      ) : null}
      {persistentWarning ? (
        <div className="banner warn" role="status">
          <Icon name="alert" />
          <span>{persistentWarning}</span>
        </div>
      ) : null}
      {keys.stale ? (
        <div className="banner warn" role="status">
          <Icon name="alert" />
          <span>{t("config.stale")}</span>
        </div>
      ) : null}
      {destination === "codex" && ccsNotice != null ? (
        <div className="banner ok" role="status">
          <Icon name="link" />
          <span>{t("config.ccsSent")}</span>
        </div>
      ) : null}
      {writeReport && reportMessage && (destination === "codex" || writeReport.outcome === "recovery_required") ? (
        <div className={`api-config-write-report ${writeReport.outcome}`} role={reportRole}>
          <div className={`banner ${writeReport.outcome === "committed" ? "ok" : "err"}`}>
            <Icon name={writeReport.outcome === "committed" ? "check" : "alert"} />
            <span>{reportMessage}</span>
          </div>
          {writeReport.backupDir ? (
            <div className="api-config-backup">
              <span>{t("config.backupPath")}</span>
              <code>{writeReport.backupDir}</code>
            </div>
          ) : null}
          {canRestart ? (
            <button className="btn primary api-config-restart" type="button" onClick={() => void restart()} disabled={restarting}>
              <Icon name={restarting ? "loader" : "play"} />
              {t(restarting ? "config.restarting" : "config.restart")}
            </button>
          ) : null}
          {restartFailed ? (
            <div className="banner err" role="alert">
              <Icon name="alert" />
              <span>{t("config.restartFailed")}</span>
            </div>
          ) : null}
        </div>
      ) : null}

      <div className="api-config-keys-panel" id={`${destinationId}-keys`} role="tabpanel" aria-labelledby={`${destinationId}-${destination}`}
        ref={keysPanel} tabIndex={-1} onFocus={(event) => revealAction(event.target)}>
        {destinationKeys.length > 0 && (
          <div className="config-key-filter" ref={filters}>
            <div className="api-config-input config-key-search">
              <Icon name="search" />
              <input
                ref={searchInput}
                type="search"
                className="input"
                aria-label={zh ? "搜索密钥或分组" : "Search keys or groups"}
                placeholder={destination === "codex"
                  ? (zh ? "名称、分组、密钥尾号或 GPT 模型" : "Name, group, key suffix or GPT model")
                  : (zh ? "名称、分组或密钥尾号" : "Name, group or key suffix")}
                value={keySearch}
                onChange={(e) => { setKeySearch(e.target.value); setPage(1); }}
              />
              {keySearch && (
                <button type="button" className="iconbtn" aria-label={zh ? "清除搜索" : "Clear search"}
                  title={zh ? "清除搜索" : "Clear search"}
                  onClick={() => { setKeySearch(""); setPage(1); searchInput.current?.focus(); }}>
                  <Icon name="close" />
                </button>
              )}
            </div>
            {(groups.length > 1 || group) && (
              <select className="input" aria-label={zh ? "密钥分组" : "Key group"} value={group}
                onChange={e => { setGroup(e.target.value); setPage(1); }}>
                <option value="">{zh ? "全部分组" : "All groups"}</option>
                {group && !groups.includes(group) && <option>{group}</option>}
                {groups.map(name => <option key={name}>{name}</option>)}
              </select>
            )}
            {(statuses.length > 1 || status) && (
              <select className="input" aria-label={zh ? "密钥状态" : "Key status"} value={status}
                onChange={e => { setStatus(e.target.value); setPage(1); }}>
                <option value="">{zh ? "全部状态" : "All statuses"}</option>
                {(Object.keys(STATUS_KEYS) as ApiConfigKey["status"][]).map(value => (
                  <option key={value} value={value}>{t(statusKey(value))}</option>
                ))}
              </select>
            )}
            {(group || status) && (
              <button type="button" className="linkbtn" onClick={clearFilters}>
                {zh ? "重置筛选" : "Reset filters"}
              </button>
            )}
            <div className="api-key-totals" aria-live="polite">
              <span>{zh ? `${filteredKeys.length} 把密钥` : `${filteredKeys.length} keys`}</span>
              {available !== filteredKeys.length && <span>{zh ? `${available} 把可用` : `${available} available`}</span>}
            </div>
          </div>
        )}
        {codexLoading ? (
          <div className="api-model-state" role="status">
            <Icon name="loader" />
            <span>{t("config.modelsLoading")}</span>
          </div>
        ) : null}
        {filteredKeys.length === 0 && !codexLoading ? (
          <div className="api-config-empty">
            <Icon name="key" />
            <span>{(query || group || status) && destinationKeys.length ? (zh ? "没有匹配的密钥" : "No matching keys") :
              t(destination === "codex" && keys.items.length > 0 ? "config.codexKeysEmpty" : "config.empty")}</span>
          </div>
        ) : (
          <div className="api-key-table">
          <div className="api-key-columns" aria-hidden="true">
            <span>{zh ? "密钥 / 分组" : "Key / group"}</span>
            <span>{zh ? "状态" : "Status"}</span>
            <span>{t("config.quota")}</span>
            <span>{t("config.expiry")}</span>
            <span>{zh ? "操作" : "Actions"}</span>
          </div>
          <ul className="api-key-list">
            {visibleKeys.map((key) => {
              const importing = importingId === key.id;
              const writing = writingId === key.id;
              const expiry = formatExpiry(key.expiresAt, lang, t("config.noExpiry"));
              const quota = key.quota <= 0
                ? t("config.unlimited")
                : t("config.quotaValue", { used: key.quotaUsed, quota: key.quota });
              return (
                <li className="api-key-row" data-testid={`api-key-${key.id}`} key={key.id}>
                  <div className="api-key-heading">
                    <div>
                      <strong title={key.name}>{key.name}</strong>
                      {key.groupName && <span title={key.groupName}>{key.groupName}</span>}
                      <code className="api-key-masked" dir="ltr">{key.maskedKey}</code>
                    </div>
                  </div>
                  <div className="api-key-tags">
                    {key.enabled ? <span className="tag enabled">{t("config.enabled")}</span> : null}
                    <span className={`tag api-key-status ${key.status}`}>{t(statusKey(key.status))}</span>
                  </div>
                  <dl className="api-key-meta">
                    <div><dt>{t("config.quota")}</dt><dd>{quota}</dd></div>
                    <div><dt>{t("config.expiry")}</dt><dd>{expiry}</dd></div>
                  </dl>
                  <div className="api-key-actions">
                    {key.actionable && (
                      <button
                        className="btn ghost"
                        type="button"
                        disabled={keys.stale || writingId != null}
                        onClick={() => setInspectionKey(key)}
                      >
                        <Icon name="scan" />
                        {t("config.inspect")}
                      </button>
                    )}
                    {destination === "codex" ? (
                      <button
                        className="btn ghost"
                        type="button"
                        disabled={keys.stale || !key.actionable || importingId != null}
                        onClick={() => void importCcs(key.id)}
                      >
                        <Icon name={importing ? "loader" : "link"} />
                        {t(importing ? "config.importingCcs" : "config.importCcs")}
                      </button>
                    ) : null}
                    <button
                      className={destination === "codex" ? "btn" : "btn api-key-main"}
                      type="button"
                      disabled={keys.stale || !key.actionable || modelImportKey != null || writingId != null}
                      onClick={() => setModelImportKey(key)}
                    >
                      <Icon name="download" />
                      {t(destination === "codex" ? "config.chooseCodexModels" : "config.chooseTraeCodeModels")}
                    </button>
                    {destination === "codex" && codexModels[key.id]?.length !== 0 ? (
                      <button
                        className="btn api-key-main"
                        type="button"
                        disabled={keys.stale || !key.actionable || writingId != null || !codexModels[key.id]?.length}
                        onClick={() => setConfirmKey(key)}
                      >
                        <Icon name={writing ? "loader" : "wrench"} />
                        {t(writing ? "config.writingLocal" : "config.writeLocal")}
                      </button>
                    ) : null}
                  </div>
                </li>
              );
            })}
          </ul>
          </div>
        )}

        {pageCount > 1 ? (
          <nav className="api-config-pagination" aria-label={t("config.page", { current: page, total: pageCount })}>
            <button className="btn ghost" type="button" onClick={() => changePage(page - 1)} disabled={page === 1}>
              {t("config.previous")}
            </button>
            <span>{t("config.page", { current: page, total: pageCount })}</span>
            <button className="btn ghost" type="button" onClick={() => changePage(page + 1)} disabled={page === pageCount}>
              {t("config.next")}
            </button>
          </nav>
        ) : null}
      </div>

      {inspectionKey && !keys.stale && visibleKeys.includes(inspectionKey) && (
        <ConfigInspectionSheet
          apiKey={inspectionKey}
          destination={destination}
          availableModels={codexModels[inspectionKey.id]}
          onClose={() => setInspectionKey(null)}
          onConfigure={() => {
            setInspectionKey(null);
            if (destination === "codex") setConfirmKey(inspectionKey);
            else setModelImportKey(inspectionKey);
          }}
        />
      )}

      <Sheet
        open={confirmKey != null}
        onDismiss={() => setConfirmKey(null)}
        labelledBy={confirmTitleId}
        describedBy={confirmBodyId}
        initialFocus="dismiss"
        centeredInExpanded
      >
        <h3 id={confirmTitleId}>{t("config.confirm.title")}</h3>
        <div id={confirmBodyId}>
          <p>{t("config.confirm.body")}</p>
          <p>{t("config.confirm.closeWarning")}</p>
        </div>
        <div className="row2 sheet-actions">
          <button className="btn ghost" type="button" data-sheet-dismiss onClick={() => setConfirmKey(null)}>
            {t("config.confirm.cancel")}
          </button>
          <button
            className="btn primary"
            type="button"
            data-sheet-primary
            disabled={keys.stale}
            onClick={() => confirmKey && void writeLocal(confirmKey)}
          >
            {t("config.confirm.action")}
          </button>
        </div>
      </Sheet>

      {modelImportKey ? (
        <ModelImportSheet
          destination={destination}
          apiKey={modelImportKey}
          onClose={() => setModelImportKey(null)}
          onCodexReport={(keyId, report) => {
            setWriteReport(report);
            setModelImportKey(null);
            if (report.outcome === "committed") {
              onKeysChange({
                ...keys,
                items: keys.items.map((item) => ({
                  ...item,
                  enabled: item.id === keyId,
                })),
              });
              void managerApi.apiConfigKeys().then(onKeysChange).catch(() => {
                // Keep the verified local projection and success report visible.
              });
            }
          }}
        />
      ) : null}
    </section>
  );
}
