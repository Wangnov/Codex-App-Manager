import { Fragment, useSyncExternalStore } from "react";

import { CodexMark, Icon, type IconName } from "./icons";
import { useI18n } from "./i18n";
import { navLocked, subscribeNavLock } from "./navLock";

/** Views the rail can jump to directly. Sub-views that live *under* Settings
 *  (About and Uninstall) highlight the Settings item — the rail
 *  reflects sections, not the full view stack. */
export type RailSection = "home" | "config" | "imageStudio" | "submission" | "toolbox" | "settings";

/** Primary navigation for the expanded desktop window. */
export function Rail({
  section,
  onNavigate,
}: {
  section: RailSection;
  onNavigate: (section: RailSection) => void;
}) {
  const { t, lang } = useI18n();
  const zh = lang.startsWith("zh");
  // Keep the active operation mounted until its progress screen releases navigation.
  const locked = useSyncExternalStore(subscribeNavLock, navLocked);

  const items: Array<{ key: RailSection; icon: IconName; label: string; group?: string }> = [
    { key: "home", icon: "house", label: t("rail.home"), group: zh ? "本机" : "Desktop" },
    { key: "config", icon: "key", label: t("config.title") },
    { key: "imageStudio", icon: "image", label: t("toolbox.images.title"), group: zh ? "创作" : "Studio" },
    { key: "submission", icon: "send", label: t("submission.title") },
    { key: "toolbox", icon: "sliders", label: t("toolbox.title"), group: zh ? "更多" : "More" },
    { key: "settings", icon: "gear", label: t("nav.settings") },
  ];

  return (
    <aside className="pop rail" data-app-drag>
      <div className="rail-brand" data-app-drag>
        <div className="mark" data-app-drag>
          <CodexMark />
        </div>
        <div className="wordmark" data-app-drag>
          {t("app.name")}
        </div>
      </div>
      <nav className="rail-nav" aria-label={t("rail.nav")}>
        {items.map((item) => (
          <Fragment key={item.key}>
            {item.group && <span className="rail-group" data-app-drag>{item.group}</span>}
            <button
              className={`rail-item${section === item.key ? " active" : ""}`}
              data-section={item.key}
              title={item.label}
              aria-label={item.label}
              aria-current={section === item.key ? "page" : undefined}
              disabled={locked}
              onClick={() => onNavigate(item.key)}
            >
              <Icon name={item.icon} />
              <span>{item.label}</span>
            </button>
          </Fragment>
        ))}
      </nav>
    </aside>
  );
}
