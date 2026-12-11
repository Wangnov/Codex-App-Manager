import { useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";

import { NavBar } from "../components";
import { Icon } from "../icons";
import { useI18n } from "../i18n";
import { navLocked, subscribeNavLock } from "../navLock";
import { TOOLS, type ToolId } from "./toolbox/registry";
import "./toolbox/toolboxNavigation.css";

interface ToolboxProps {
  onBack: () => void;
  openTool?: ToolId;
  onOpenWorkspace?: (id: "image-studio" | "submission") => void;
  onOpenConfig?: () => void;
}

export function Toolbox({ onBack, openTool, onOpenWorkspace, onOpenConfig }: ToolboxProps) {
  const { t, lang } = useI18n();
  const [localTool, setSelected] = useState<ToolId | null>(null);
  const selected = openTool ?? localTool;
  const busy = useSyncExternalStore(subscribeNavLock, navLocked);
  const lastTool = useRef<ToolId | null>(null);
  const container = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (selected) {
      lastTool.current = selected;
      container.current?.querySelector<HTMLElement>("[data-tool-detail] [data-page-focus]")?.focus();
    } else if (lastTool.current) {
      container.current?.querySelector<HTMLElement>(`[data-tool-id="${lastTool.current}"]`)?.focus();
    }
  }, [selected]);
  const selectedTool = TOOLS.find((tool) => tool.id === selected) ?? null;

  if (selectedTool) {
    const Detail = selectedTool.component;
    return (
      <div className="pop" ref={container}>
        <NavBar title={t(selectedTool.titleKey)} disableBack={busy} onBack={openTool ? onBack : () => setSelected(null)} />
        <div className="scroll scroll-wide view" data-tool-detail={selectedTool.id}>
          <Detail onOpenConfig={onOpenConfig} />
        </div>
      </div>
    );
  }

  return (
    <div className="pop" ref={container}>
      <NavBar title={t("toolbox.title")} onBack={onBack} />
      <div className="scroll view toolbox-catalog">
        <section className="group" aria-labelledby="toolbox-heading">
          <h1 className="group-h" id="toolbox-heading">
            {t("toolbox.title")}
          </h1>
          {[true, false].map(workspace => <div key={String(workspace)} className="toolbox-group">
            <h2>{workspace ? (lang.startsWith("zh") ? "创作与投稿" : "Writing and images") :
              (lang.startsWith("zh") ? "Codex 本机工具" : "Local Codex tools")}</h2>
            <div className="list toolbox-list">
            {TOOLS.filter(tool => ["image-studio", "submission"].includes(tool.id) === workspace).map((tool) => (
              <button
                type="button"
                className="row"
                key={tool.id}
                data-tool-id={tool.id}
                onClick={() => {
                  if (onOpenWorkspace && (tool.id === "image-studio" || tool.id === "submission")) onOpenWorkspace(tool.id);
                  else setSelected(tool.id);
                }}
              >
                <span className="toolbox-icon" aria-hidden="true"><Icon name={tool.icon} /></span>
                <span className="rtext">
                  <span className="rtitle">{t(tool.titleKey)}</span>
                  <span className="rsub">{t(tool.descriptionKey)}</span>
                </span>
                <Icon name="chevron" className="chev" />
              </button>
            ))}
            </div>
          </div>)}
        </section>
      </div>
    </div>
  );
}
