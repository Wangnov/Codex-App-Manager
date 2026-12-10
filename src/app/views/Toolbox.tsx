import { useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";

import { NavBar } from "../components";
import { Icon } from "../icons";
import { useI18n } from "../i18n";
import { navLocked, subscribeNavLock } from "../navLock";
import { TOOLS, type ToolId } from "./toolbox/registry";

interface ToolboxProps {
  onBack: () => void;
  imageStudioOpen?: boolean;
  onOpenStudio?: () => void;
  onOpenConfig?: () => void;
}

export function Toolbox({ onBack, imageStudioOpen = false, onOpenStudio, onOpenConfig }: ToolboxProps) {
  const { t } = useI18n();
  const [localTool, setSelected] = useState<ToolId | null>(null);
  const selected = imageStudioOpen ? "image-studio" : localTool;
  const busy = useSyncExternalStore(subscribeNavLock, navLocked);
  const lastTool = useRef<ToolId | null>(null);
  const container = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (selected) {
      lastTool.current = selected;
      container.current?.querySelector<HTMLElement>("[data-page-focus]")?.focus();
    } else if (lastTool.current) {
      container.current?.querySelector<HTMLElement>(`[data-tool-id="${lastTool.current}"]`)?.focus();
    }
  }, [selected]);
  const selectedTool = TOOLS.find((tool) => tool.id === selected) ?? null;

  if (selectedTool) {
    const Detail = selectedTool.component;
    return (
      <div className="pop" ref={container}>
        <NavBar title={t(selectedTool.titleKey)} disableBack={busy} onBack={imageStudioOpen ? onBack : () => setSelected(null)} />
        <div className="scroll scroll-wide view" data-tool-detail={selectedTool.id}>
          <Detail onOpenConfig={onOpenConfig} />
        </div>
      </div>
    );
  }

  return (
    <div className="pop" ref={container}>
      <NavBar title={t("toolbox.title")} onBack={onBack} />
      <div className="scroll view">
        <section className="group" aria-labelledby="toolbox-heading">
          <h1 className="group-h" id="toolbox-heading">
            {t("toolbox.title")}
          </h1>
          <div className="list toolbox-list">
            {TOOLS.map((tool) => (
              <button
                type="button"
                className="row"
                key={tool.id}
                data-tool-id={tool.id}
                onClick={() => tool.id === "image-studio" && onOpenStudio ? onOpenStudio() : setSelected(tool.id)}
              >
                <Icon name={tool.icon} className="ricon" />
                <span className="rtext">
                  <span className="rtitle">{t(tool.titleKey)}</span>
                  <span className="rsub">{t(tool.descriptionKey)}</span>
                </span>
                <Icon name="chevron" className="chev" />
              </button>
            ))}
          </div>
        </section>
      </div>
    </div>
  );
}
