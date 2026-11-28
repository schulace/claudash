import { NavLink, Route, Routes } from "react-router-dom";
import { useClient, useConnState } from "./api/hooks";
import { useNeedsYou } from "./api/needs";
import { THEME_ICON, nextTheme, setTheme, useThemeChoice } from "./lib/theme";
import { Overview } from "./pages/Overview";
import { RunPage } from "./pages/Run";
import { FieldsPage } from "./pages/Fields";
import { ResourcesPage } from "./pages/Resources";
import { AlertsPage } from "./pages/Alerts";
import { SettingsPage } from "./pages/Settings";
import { LogsPage } from "./pages/Logs";
import { ArchivedPage } from "./pages/Archived";
import { Login } from "./pages/Login";
import { Notifier } from "./components/Notifier";
import { TooltipLayer } from "./components/Tooltip";
import { Empty } from "./components/bits";
import type { ConnState } from "./api/ws";

const CONN_COLOR: Record<ConnState, string> = {
  open: "green",
  unauthorized: "red",
  reconnecting: "yellow",
  connecting: "yellow",
};

const CONN_LABEL: Record<ConnState, string> = {
  open: "live",
  connecting: "connecting",
  reconnecting: "reconnecting...",
  unauthorized: "logged out",
};

function ConnDot() {
  const s = useConnState();
  const [color, label] = [CONN_COLOR[s], CONN_LABEL[s]];
  return (
    <span
      className="flex items-center gap-1 text-xs text-muted"
      data-tip={`live connection: ${s}`}
    >
      <span
        className={`inline-block size-2 rounded-full ${s === "open" ? "" : "animate-pulse"}`}
        style={{ background: `rgb(var(--ctp-${color}))` }}
      />
      <span className="hidden sm:inline">{label}</span>
    </span>
  );
}

function ThemeButton() {
  const t = useThemeChoice();
  const next = nextTheme(t);
  const icon = THEME_ICON[t];
  return (
    <button
      className="btn px-2 text-sm"
      onClick={() => setTheme(next)}
      data-tip={`theme: ${t} (click for ${next})`}
      aria-label={`theme ${t}, switch to ${next}`}
    >
      {icon}
    </button>
  );
}

/** How many runs need you: the same list as the overview's "Needs you". */
function NeedsYouCount() {
  const n = useNeedsYou().runs.length;
  if (!n) return null;
  return (
    <span
      data-tip={`${n} ${n === 1 ? "run needs" : "runs need"} you`}
      className="ml-1 rounded-full px-1.5 text-[11px] font-semibold"
      style={{ background: "rgb(var(--ctp-red))", color: "rgb(var(--on-red))" }}
    >
      {n}
    </span>
  );
}

const linkCls = ({ isActive }: { isActive: boolean }) =>
  `rounded px-2 py-1 text-sm no-underline ${isActive ? "bg-surface0 text-text font-semibold" : "text-subtext1 hover:text-text"}`;

function Nav() {
  return (
    <header className="sticky top-0 z-10 border-b border-surface0 bg-mantle/95 backdrop-blur">
      <div className="mx-auto flex max-w-[1600px] flex-wrap items-center gap-x-2 gap-y-1 px-4 py-2">
        <NavLink to="/" className="mr-2 font-bold text-text no-underline">
          claudash
        </NavLink>
        <nav className="flex flex-wrap items-center gap-1">
          <NavLink to="/" end className={linkCls}>
            Overview
          </NavLink>
          <NavLink to="/resources" className={linkCls}>
            Resources
          </NavLink>
          <NavLink to="/logs" className={linkCls}>
            Logs
          </NavLink>
          <NavLink to="/alerts" className={linkCls}>
            Alerts
            <NeedsYouCount />
          </NavLink>
          <NavLink to="/settings" className={linkCls}>
            Settings
          </NavLink>
        </nav>
        <div className="ml-auto flex items-center gap-2">
          <ConnDot />
          <ThemeButton />
        </div>
      </div>
    </header>
  );
}

/** A dot in the bottom-right corner on dev builds (`bun run dev`, also via
 * `ui_dev`). Vite turns `import.meta.env.DEV` into `false` in release
 * builds, so the embedded UI has none of this. */
function DevDot() {
  if (!import.meta.env.DEV) return null;
  return (
    <div
      className="pointer-events-none fixed z-50 size-2.5 rounded-full"
      style={{
        right: "max(0.5rem, env(safe-area-inset-right))",
        bottom: "max(0.5rem, env(safe-area-inset-bottom))",
        background: "rgb(var(--ctp-peach))",
      }}
      aria-label="dev build"
    />
  );
}

export function App() {
  const state = useConnState();
  const client = useClient();
  if (state === "unauthorized")
    return <Login onDone={() => client.reconnectNow()} />;
  return (
    <div className="min-h-dvh bg-base">
      <Nav />
      <Notifier />
      <TooltipLayer />
      <DevDot />
      <main className="mx-auto max-w-[1600px] px-4 py-4">
        <Routes>
          <Route path="/" element={<Overview />} />
          <Route path="/run" element={<RunPage />} />
          <Route path="/fields/:source" element={<FieldsPage />} />
          <Route path="/resources" element={<ResourcesPage />} />
          <Route path="/alerts" element={<AlertsPage />} />
          <Route path="/logs" element={<LogsPage />} />
          <Route path="/archived" element={<ArchivedPage />} />
          <Route path="/settings" element={<SettingsPage />} />
          <Route path="*" element={<Empty>Page not found.</Empty>} />
        </Routes>
      </main>
    </div>
  );
}
