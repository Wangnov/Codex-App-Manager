import { useSyncExternalStore } from "react";

import { CodexMark, Icon, type IconName } from "./icons";
import { useI18n } from "./i18n";
import { navLocked, subscribeNavLock } from "./navLock";
import { useWindowModeOptional } from "./windowMode";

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
  const { t } = useI18n();
  const windowMode = useWindowModeOptional();
  // An in-flight operation (ProgressScreen mounted) pulls the rail's exits:
  // its compact counterpart offers none, and leaving would allow concurrent
  // operations or unmount the view holding the progress events. Collapsing
  // the window stays allowed — it changes shape, not the mounted view.
  const locked = useSyncExternalStore(subscribeNavLock, navLocked);
  if (windowMode?.mode !== "expanded") return null;

  const items: Array<{ key: RailSection; icon: IconName; label: string }> = [
    { key: "home", icon: "house", label: t("rail.home") },
    { key: "config", icon: "key", label: t("config.title") },
    { key: "imageStudio", icon: "image", label: t("toolbox.images.title") },
    { key: "submission", icon: "send", label: t("submission.title") },
    { key: "toolbox", icon: "sliders", label: t("toolbox.title") },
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
          <button
            key={item.key}
            className={`rail-item${section === item.key ? " active" : ""}`}
            data-section={item.key}
            aria-current={section === item.key ? "page" : undefined}
            disabled={locked}
            onClick={() => onNavigate(item.key)}
          >
            <Icon name={item.icon} />
            {item.label}
          </button>
        ))}
      </nav>
      <button className="rail-item rail-collapse" onClick={() => windowMode.setMode("compact")}>
        <Icon name="collapse" />
        {t("nav.collapse")}
      </button>
    </aside>
  );
}
