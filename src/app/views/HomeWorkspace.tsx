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
  onOpenConfig, onOpenStudio,
}: {
  onOpenConfig: () => void;
  onOpenStudio: () => void;
}) {
  const { t } = useI18n();
  return (
    <div className="home-tasks">
      <button className="home-task" onClick={onOpenConfig}>
        <Icon name="key" />
        <span>
          <strong>{t("home.tasks.config")}</strong>
          <span>{t("home.tasks.configDetail")}</span>
        </span>
        <Icon name="chevron" />
      </button>
      <button className="home-task" onClick={onOpenStudio}>
        <Icon name="image" />
        <span>
          <strong>{t("home.tasks.image")}</strong>
          <span>{t("toolbox.images.intro")}</span>
        </span>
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
  const { t } = useI18n();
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
    <aside className="home-details" aria-labelledby={titleId}>
      <header className="home-device">
        <Monitor size={19} aria-hidden="true" />
        <h2 id={titleId}>{platform}</h2>
        {architecture ? <span className="home-architecture">{architecture}</span> : null}
      </header>
      {showInstalled ? (
        <dl className="list meta home-properties">
          {rows.map(({ label, value, format }) => value ? (
            <div key={label + format} className="row">
              <dt className="rtitle">{label}</dt>
              <dd className={`rval ${format}`} title={format === "path" ? value : undefined}>
                {value}
              </dd>
            </div>
          ) : null)}
        </dl>
      ) : null}
      <div className="home-source">
        <div>
          <span>{t("settings.source.header")}</span>
          <strong>{source}</strong>
        </div>
        <button className="home-source-settings" onClick={onOpenSettings} disabled={settingsDisabled}>
          <Icon name="gear" /> {t("nav.settings")}
        </button>
      </div>
    </aside>
  );
}
