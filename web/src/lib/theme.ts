// Theme: auto (follows prefers-color-scheme) / Frappé (dark) / Latte (light).
// The choice is remembered in localStorage (not a secret).
import { useEffect, useState, useSyncExternalStore } from "react";
import { cycleNext } from "./exhaustive";

export type ThemeChoice = "auto" | "frappe" | "latte";
export type Flavor = "frappe" | "latte";
const KEY = "claudash.theme";

const listeners = new Set<() => void>();

export function loadTheme(): ThemeChoice {
  try {
    const v = localStorage.getItem(KEY);
    return v === "frappe" || v === "latte" ? v : "auto";
  } catch {
    return "auto";
  }
}

let current: ThemeChoice = typeof window === "undefined" ? "auto" : loadTheme();

export function setTheme(t: ThemeChoice): void {
  current = t;
  try {
    if (t === "auto") localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, t);
  } catch {
    /* private mode etc.: just don't remember */
  }
  if (t === "auto") delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = t;
  for (const fn of listeners) fn();
}

export function useThemeChoice(): ThemeChoice {
  return useSyncExternalStore(
    (fn) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    () => current,
  );
}

/** Theme choices in the order the toolbar button cycles through them. */
const THEME_CYCLE: [ThemeChoice, ...ThemeChoice[]] = [
  "auto",
  "frappe",
  "latte",
];

/** The toolbar button shows the icon of the theme in use. */
export const THEME_ICON: Record<ThemeChoice, string> = {
  auto: "◐",
  frappe: "☾",
  latte: "☀",
};

/** The theme after `tc` in the cycle. */
export function nextTheme(tc: ThemeChoice): ThemeChoice {
  return cycleNext(THEME_CYCLE, tc);
}

function systemDark(): boolean {
  return (
    typeof matchMedia !== "undefined" &&
    matchMedia("(prefers-color-scheme: dark)").matches
  );
}

/** The flavor actually shown. */
export function useFlavor(): Flavor {
  const choice = useThemeChoice();
  const [dark, setDark] = useState(systemDark);
  useEffect(() => {
    const mq = matchMedia("(prefers-color-scheme: dark)");
    const on = () => setDark(mq.matches);
    mq.addEventListener("change", on);
    return () => mq.removeEventListener("change", on);
  }, []);
  if (choice !== "auto") return choice;
  return dark ? "frappe" : "latte";
}

/** A palette color as CSS `rgb(...)`, read from the live CSS variables. */
export function ctp(name: string, alpha?: number): string {
  const raw = getComputedStyle(document.documentElement)
    .getPropertyValue(`--ctp-${name}`)
    .trim();
  if (!raw) return alpha === undefined ? "gray" : `rgba(128,128,128,${alpha})`;
  return alpha === undefined ? `rgb(${raw})` : `rgb(${raw} / ${alpha})`;
}

/** Chart series colors per flavor, ordered for distinctness and contrast on `base`. */
export const SERIES_ACCENTS: { [F in Flavor]: string[] } = {
  frappe: [
    "blue",
    "peach",
    "green",
    "mauve",
    "teal",
    "red",
    "yellow",
    "pink",
    "sky",
    "lavender",
  ],
  latte: [
    "blue",
    "red",
    "green",
    "mauve",
    "teal",
    "peach",
    "maroon",
    "sapphire",
    "pink",
    "lavender",
  ],
};

export function seriesColor(flavor: Flavor, i: number): string {
  const list = SERIES_ACCENTS[flavor];
  return ctp(list[i % list.length]!);
}
