import { Monitor } from "lucide-react";
import { useId } from "react";

import { Icon } from "../icons";
import codexIcon from "../assets/products/codex.png";
import { useI18n } from "../i18n";
import "./homeDesktop.css";

export function HomeProductTitle() {
  return (
    <h1 className="home-product-title">
      <img className="install-product-icon" data-product="codex" src={codexIcon} alt="" />
      OpenAI Codex
    </h1>
  );
}

export function HomeTasks({
  onOpenConfig, onOpenStudio, onOpenSubmission,
}: {
  onOpenConfig: () => void;
  onOpenStudio: () => void;
  onOpenSubmission: () => void;
}) {
  const { t, lang } = useI18n();
  return (
    <div className="home-tasks">
      <button className="home-task" onClick={onOpenConfig} title={t("home.tasks.configDetail")}>
        <Icon name="key" />
        <strong>{t("home.tasks.config")}</strong>
        <Icon name="chevron" />
      </button>
      <button className="home-task" onClick={onOpenStudio} title={t("toolbox.images.intro")}>
        <Icon name="image" />
        <strong>{t("home.tasks.image")}</strong>
        <Icon name="chevron" />
      </button>
      <button className="home-task" onClick={onOpenSubmission} title={t("submission.intro")}>
        <Icon name="send" />
        <strong>{lang.startsWith("zh") ? "写邮件投稿" : t("submission.title")}</strong>
        <Icon name="chevron" />
      </button>
    </div>
  );
}

interface HomeInstallationDetailsProps {
  platform: "Windows" | "macOS";
  architecture?: string | null;
  source: string;
  installedPath?: string | null;
  showInstalled: boolean;
  version?: string | null;
  latestVersion?: string | null;
  releaseDate?: string | null;
  latestReleaseDate?: string | null;
  updateSize?: string | null;
  onOpenSettings: () => void;
  settingsDisabled?: boolean;
}

export function HomeInstallationDetails({
  platform, architecture, source, installedPath, showInstalled, version,
  latestVersion, releaseDate, latestReleaseDate, updateSize, onOpenSettings, settingsDisabled,
}: HomeInstallationDetailsProps) {
  const { t, lang } = useI18n();
  const titleId = useId();
  const rows = [
    { label: t("home.update.title"), value: latestVersion, format: "version latest" },
    { label: t("home.releaseDate"), value: latestReleaseDate, format: "latest" },
    { label: t("home.updateSize"), value: updateSize, format: "latest" },
    { label: t("home.currentVersion"), value: version, format: "version" },
    { label: t("home.releaseDate"), value: releaseDate, format: "" },
    { label: t("home.installLocation"), value: installedPath, format: "path" },
  ];

  return (
    <section className="home-details" aria-labelledby={titleId}>
      <header className="home-device">
        <h2 id={titleId}>{lang.startsWith("zh") ? "应用管理" : "Applications"}</h2>
        <Monitor size={19} aria-hidden="true" />
        <span>{platform}</span>
        {architecture ? <span className="home-architecture">{architecture}</span> : null}
      </header>
      <div className="home-source">
        <div>
          <span>{t("settings.source.header")}</span>
          <strong>{source}</strong>
        </div>
        <button className="home-source-settings" onClick={onOpenSettings} disabled={settingsDisabled}>
          <Icon name="gear" /> {t("nav.settings")}
        </button>
      </div>
      {showInstalled && rows.some(row => row.value) ? (
        <details className="home-properties">
          <summary>Codex {version}{latestVersion && ` → ${latestVersion}`} · {lang.startsWith("zh") ? "安装详情" : "Installation details"}</summary>
          <dl>
            {rows.map(({ label, value, format }) => value ? (
              <div key={label + format}>
                <dt>{label}</dt>
                <dd className={format}>{value}</dd>
              </div>
            ) : null)}
          </dl>
        </details>
      ) : null}
    </section>
  );
}
