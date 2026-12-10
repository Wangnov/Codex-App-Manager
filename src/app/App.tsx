import { useEffect, useRef, useState } from "react";

import { I18nProvider } from "./i18n";
import { ThemeProvider } from "./theme";
import { WindowModeProvider } from "./windowMode";
import { withViewTransition } from "./viewTransition";
import { QuitConfirm } from "./components";
import { ErrorBoundary } from "./ErrorBoundary";
import { Rail } from "./Rail";
import { Home } from "./views/Home";
import { Settings } from "./views/Settings";
import { About } from "./views/About";
import { Uninstall } from "./views/Uninstall";
import { CodexConfig } from "./views/CodexConfig";
import { CodexThemes } from "./views/CodexThemes";
import { Toolbox } from "./views/Toolbox";

type View = "home" | "settings" | "about" | "uninstall" | "config" | "themes" | "toolbox" | "imageStudio";

function focusPageTarget(root: ParentNode | null) {
  if (!root) return;
  const active = document.activeElement;
  if (active && active !== document.body && active !== document.documentElement) {
    if (root instanceof Element && root.contains(active)) return;
    // Focus is still on a control from a view that just unmounted — reclaim it.
  }
  const preferred =
    (root as Element).querySelector?.<HTMLElement>("[data-page-focus]") ??
    (root as Element).querySelector?.<HTMLElement>(
      'button:not(:disabled), [href], input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])',
    );
  preferred?.focus({ preventScroll: true });
}

function Shell() {
  const [history, setHistory] = useState<View[]>(["home"]);
  const view = history[history.length - 1];
  const navigate = (target: View) => {
    setHistory((previous) => {
      if (previous[previous.length - 1] === target) return previous;
      return target === "home" ? ["home"] : [...previous, target];
    });
  };
  const back = () => {
    const pop = () => setHistory((previous) => previous.length > 1 ? previous.slice(0, -1) : previous);
    if (history[history.length - 2] === "home") withViewTransition(pop);
    else pop();
  };
  // Skip the first paint: NavBar / Home already own initial focus; stealing it
  // on mount is noisier than helpful for keyboard users.
  const skipInitialFocus = useRef(true);

  // Home stays mounted (just hidden) so returning to it doesn't re-mount and
  // re-run the network check — it shows its last state instantly. Sub-views
  // overlay it.
  //
  // That same persistence is why returning to Home has no entrance to play
  // (Home neither re-mounts nor re-keys its GSAP scene), so it would hard-cut.
  // Cross-fade the window instead via the shared ::view-transition(root) rule —
  // no re-mount, no re-check. Forward / inter-sub-view nav keeps each view's own
  // staggered `.view` entrance, so only the return Home is wrapped.
  //
  // After a view change, ensure keyboard focus has a definite landing target
  // (NavBar focuses its back control; Home focuses the settings control).
  // Scope by data-view so we never hit the hidden Home .pop while a sub-view
  // is showing (querySelector(".pop") would prefer the still-mounted Home).
  useEffect(() => {
    if (skipInitialFocus.current) {
      skipInitialFocus.current = false;
      return;
    }
    const id = window.requestAnimationFrame(() => {
      focusPageTarget(document.querySelector(`[data-view="${view}"]`));
    });
    return () => window.cancelAnimationFrame(id);
  }, [view]);

  return (
    <>
      {/* Expanded-workbench navigation card; renders nothing while compact.
          Sub-views under Settings (about/uninstall/config) highlight the
          Settings section. Jumping home reuses the same cross-fade as the
          NavBar back path so the two routes feel identical. */}
      <Rail
        section={
          view === "home"
            ? "home"
            : view === "config"
              ? "config"
              : view === "themes"
                ? "themes"
                : view === "toolbox" || view === "imageStudio"
                  ? "toolbox"
                  : "settings"
        }
        onNavigate={(section) => {
          const target: View = section;
          if (target === view) return;
          if (target === "home") withViewTransition(() => navigate("home"));
          else navigate(target);
        }}
      />
      <div data-view="home" style={{ display: view === "home" ? "contents" : "none" }}>
        <Home onOpenSettings={() => navigate("settings")} />
      </div>
      {view === "settings" ? (
        <div data-view="settings" style={{ display: "contents" }}>
          <Settings
            onBack={back}
            onOpenAbout={() => navigate("about")}
            onOpenUninstall={() => navigate("uninstall")}
            onOpenConfig={() => navigate("config")}
            onOpenThemes={() => navigate("themes")}
            onOpenToolbox={() => navigate("toolbox")}
          />
        </div>
      ) : null}
      {view === "themes" ? (
        <div data-view="themes" style={{ display: "contents" }}>
          <CodexThemes onBack={back} />
        </div>
      ) : null}
      {view === "toolbox" || view === "imageStudio" ? (
        <div data-view={view} style={{ display: "contents" }}>
          <Toolbox onBack={back} imageStudioOpen={view === "imageStudio"}
            onOpenStudio={() => navigate("imageStudio")} onOpenConfig={() => navigate("config")} />
        </div>
      ) : null}
      {view === "about" ? (
        <div data-view="about" style={{ display: "contents" }}>
          <About onBack={back} />
        </div>
      ) : null}
      {view === "uninstall" ? (
        <div data-view="uninstall" style={{ display: "contents" }}>
          <Uninstall onBack={back} />
        </div>
      ) : null}
      {view === "config" ? (
        <div data-view="config" style={{ display: "contents" }}>
          <CodexConfig onBack={back} />
        </div>
      ) : null}
    </>
  );
}

export function App() {
  // Keep QuitConfirm outside the rich boundary so native close / Cmd+Q events
  // still have a listener when Shell is replaced by its crash page. The
  // dependency-light RootCrashBoundary in bootstrap.tsx wraps this whole tree,
  // so a provider or QuitConfirm failure still reaches the final fallback.
  return (
    <ThemeProvider>
      <I18nProvider>
        <WindowModeProvider>
          <ErrorBoundary>
            <Shell />
          </ErrorBoundary>
          <QuitConfirm />
        </WindowModeProvider>
      </I18nProvider>
    </ThemeProvider>
  );
}
