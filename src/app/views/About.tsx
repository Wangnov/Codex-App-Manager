import { useCallback, useState } from "react";

import { managerApi } from "../../services/managerApi";
import { userErrorMessage } from "../errorCopy";
import { Icon, CodexMark } from "../icons";
import { useI18n } from "../i18n";
import { BRAND, siteHost } from "../brand";
import { NavBar } from "../components";
import { formatDiagnostics } from "../diagnostics";
import "./systemPages.css";

const APP_VERSION = import.meta.env.VITE_APP_VERSION ?? "0.0.0";

export function About({ onBack }: { onBack: () => void }) {
  const { t, lang } = useI18n();
  const [manualCopy, setManualCopy] = useState("");
  const [copying, setCopying] = useState(false);
  const selectFallback = useCallback((field: HTMLTextAreaElement | null) => {
    if (field) { field.focus(); field.select(); }
  }, []);
  const [mgrMsg, setMgrMsg] = useState<string | null>(null);
  const openSupport = async () => {
    setMgrMsg(null);
    try {
      await managerApi.openUrl(BRAND.sites.support);
    } catch (cause) {
      setMgrMsg(userErrorMessage(cause, t));
    }
  };

  const openLogsDir = useCallback(async () => {
    setMgrMsg(null);
    try {
      await managerApi.openLogsDir();
    } catch (cause) {
      setMgrMsg(userErrorMessage(cause, t));
    }
  }, [t]);

  const copyDiagnostics = useCallback(async () => {
    setCopying(true);
    setManualCopy("");
    setMgrMsg(null);
    try {
      const diagnostics = await managerApi.getDiagnostics();
      const text = formatDiagnostics(diagnostics);
      try { await navigator.clipboard.writeText(text); }
      catch {
        setManualCopy(text);
        setMgrMsg(lang.startsWith("zh") ? "剪贴板不可用，请手动复制诊断信息。" : "Clipboard unavailable. Copy the diagnostic text manually.");
        return;
      }
      setManualCopy("");
      setMgrMsg(t("about.diagnosticsCopied"));
    } catch {
      setMgrMsg(t("about.diagnosticsFailed"));
    } finally { setCopying(false); }
  }, [t, lang]);

  return (
    <div className="pop">
      <NavBar title={t("settings.more.about")} onBack={onBack} />
      <div className="scroll view">
        <header className="about-brand">
          <div className="mark mark-lg"><CodexMark /></div>
          <div>
            <h1>{t("app.name")}</h1>
            <p>{t("about.tagline")}</p>
            <span className="about-version">{t("about.version", { v: APP_VERSION })}</span>
          </div>
        </header>

        <div className="list">
          <button className="row" onClick={openSupport}>
            <Icon name="message" className="ricon" />
            <span className="rtext">
              <span className="rtitle">{t("about.feedback")}</span>
              <span className="rsub">{siteHost(BRAND.sites.support)}</span>
            </span>
            <Icon name="external" className="chev" />
          </button>
        </div>
        <section className="about-diagnostics" aria-labelledby="about-diagnostics-title">
          <h2 className="group-h" id="about-diagnostics-title">{t("about.diagnosticsGroup")}</h2>
          <div className="list">
            <button className="row" onClick={openLogsDir}>
              <Icon name="folder" className="ricon" />
              <span className="rtext">
                <span className="rtitle">{t("about.openLogsDir")}</span>
              </span>
              <Icon name="chevron" className="chev" />
            </button>
            <button className="row" onClick={copyDiagnostics} disabled={copying} aria-busy={copying}>
              <Icon name="copy" className="ricon" />
              <span className="rtext">
                <span className="rtitle">{t("about.copyDiagnostics")}</span>
              </span>
              <Icon name="chevron" className="chev" />
            </button>
          </div>
        </section>
        {mgrMsg ? <p role="status">{mgrMsg}</p> : null}
        {manualCopy && <textarea ref={selectFallback} className="input" readOnly rows={6} value={manualCopy} aria-label={t("about.copyDiagnostics")} />}
      </div>
    </div>
  );
}
