import { useEffect, type ReactNode } from "react";

import { installWindowDragHandler } from "./windowDrag";

export function WindowModeProvider({ children }: { children: ReactNode }) {
  useEffect(() => {
    document.documentElement.dataset.windowMode = "expanded";
    return installWindowDragHandler();
  }, []);
  return children;
}
