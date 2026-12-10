import { useEffect, useId, useState } from "react";

import { errorCode, managerApi } from "../../../services/managerApi";
import type { ApiConfigDestination, ApiConfigKey, CheckState, InspectionReport } from "../../../shared/types";
import { Sheet } from "../../Sheet";
import { useI18n, type TKey } from "../../i18n";
import { Icon } from "../../icons";
import { apiConfigErrorText } from "./errors";

const STATE_LABELS = {
  match: "config.inspectMatch",
  mismatch: "config.inspectMismatch",
  missing: "config.inspectMissing",
  invalid: "config.inspectInvalid",
  unreadable: "config.inspectUnreadable",
  unverified: "config.inspectUnverified",
  present: "config.inspectPresent",
  locked: "config.inspectLocked",
} as const satisfies Record<CheckState, TKey>;

function Status({ state }: { state: CheckState }) {
  const { t } = useI18n();
  return <span className="inspection-state" data-state={state}>{t(STATE_LABELS[state])}</span>;
}

export function ConfigInspectionSheet({ apiKey, destination, availableModels, onClose, onConfigure }: {
  apiKey: ApiConfigKey;
  destination: ApiConfigDestination;
  availableModels?: string[];
  onClose: () => void;
  onConfigure: () => void;
}) {
  const { t, lang } = useI18n();
  const title = useId();
  const [attempt, setAttempt] = useState(0);
  const [report, setReport] = useState<InspectionReport | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const codex = destination === "codex";

  useEffect(() => {
    let active = true;
    void managerApi.apiConfigInspectLocal(apiKey.id, destination).then(
      (next) => { if (active) setReport(next); },
      (error) => { if (active) setFailure(errorCode(error) ?? "unknown"); },
    );
    return () => { active = false; };
  }, [apiKey.id, destination, attempt]);

  const retry = () => {
    setReport(null);
    setFailure(null);
    setAttempt((n) => n + 1);
  };
  let modelState = report?.modelState ?? "unverified";
  if (codex && modelState === "present" && availableModels && report?.models.length) {
    modelState = report.models.every((model) => availableModels.includes(model)) ? "match" : "mismatch";
  }
  const states = report ? [...report.files.map((file) => file.state), modelState, report.serviceState, report.keyState] : [];
  const needsConfiguration = states.some((s) => s === "missing" || s === "mismatch" || s === "invalid");
  const locked = states.includes("locked");
  const checkPath = states.some((s) => s === "invalid" || s === "unreadable");
  const history = report?.source === "lastImport";
  const recorded = history && report.recordedAtUnix != null ? new Date(report.recordedAtUnix * 1000) : null;
  const sourceLabel = codex ? "config.inspectCodexSource" : history ? "config.inspectLastImport" : "config.inspectTraeProcess";
  const reading = !report && !failure;

  return (
    <Sheet open onDismiss={onClose} labelledBy={title} initialFocus="container" centeredInExpanded>
      <header className="api-model-sheet-heading">
        <h3 id={title}>{t("config.inspectionTitle", { app: codex ? "Codex" : "TraeCode" })}</h3>
        <p>{apiKey.name} · <bdi>{apiKey.maskedKey}</bdi></p>
      </header>
      {reading && <div className="api-model-state" role="status"><Icon name="loader" />{t("config.inspectionLoading")}</div>}
      {failure && <div className="banner err" role="alert"><Icon name="alert" />{apiConfigErrorText(failure, t)}</div>}
      {report && (
        <div className="config-inspection">
          <p className="inspection-source">
            {t(sourceLabel)}
            {recorded && Number.isFinite(recorded.getTime()) && <>
              {" · "}<time dateTime={recorded.toISOString()}>{new Intl.DateTimeFormat(lang, { dateStyle: "medium", timeStyle: "short" }).format(recorded)}</time>
            </>}
          </p>
          {history && <p className="inspection-note">{t("config.inspectHistoryHint")}</p>}
          <dl className="inspection-fields">
            <div>
              <dt>{t(codex ? "config.inspectDefault" : "config.inspectModels")}</dt>
              <dd>
                <Status state={modelState} />
                {report.models.map((model) => <code dir="auto" key={model}>{model}</code>)}
              </dd>
            </div>
            <div>
              <dt>{t("config.inspectService")}</dt>
              <dd><Status state={report.serviceState} />{report.serviceUrl && <code dir="ltr">{report.serviceUrl}</code>}</dd>
            </div>
            <div>
              <dt>{t("config.inspectKey")}</dt>
              <dd><Status state={report.keyState} />{report.keySuffix && <code dir="ltr">••••{report.keySuffix}</code>}</dd>
            </div>
          </dl>
          {report.files.length > 0 && <section>
            <h4>{t("config.inspectPaths")}</h4>
            <ul>{report.files.map((file, index) => <li key={index}>
              <code dir="auto">{file.path}</code><Status state={file.state} />
            </li>)}</ul>
          </section>}
          {(!codex || report.processes.length > 0) && <section>
            <h4>{t(codex ? "config.inspectCodexProcesses" : "config.inspectTraeProcesses")}</h4>
            {report.processes.length === 0 ? <p>{t("config.inspectNoProcesses")}</p> :
              <ul>{report.processes.map((p) => <li key={p.pid}><code dir="auto">{p.name}</code><bdi>PID {p.pid}</bdi></li>)}</ul>}
          </section>}
          {locked ? <p className="inspection-note">{t("config.inspectLockedHint")}</p> :
            checkPath ? <p className="inspection-note">{t("config.inspectPathHint")}</p> :
            codex && needsConfiguration && <p className="inspection-note">{t("config.inspectCodexWriteHint")}</p>}
        </div>
      )}
      <div className="sheet-actions inspection-actions">
        <button type="button" className="btn ghost" data-sheet-dismiss onClick={onClose}>{t("config.inspectClose")}</button>
        <button type="button" className="btn" disabled={reading} onClick={retry}>{t("config.inspectAgain")}</button>
        {report && !locked && (!codex || needsConfiguration) && (
          <button className="btn" type="button" onClick={onConfigure}>
            {t(codex ? "config.writeLocal" : "config.chooseTraeCodeModels")}
          </button>
        )}
      </div>
    </Sheet>
  );
}
