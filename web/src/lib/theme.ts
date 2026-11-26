// Theme: auto (follows prefers-color-scheme) / Frappé (dark) / Latte (light).
// The choice is remembered in localStorage (not a secret).
import { useEffect, useState } from "react";
import { cycleNext } from "./exhaustive";
import { stored } from "./stored";

export type ThemeChoice = "auto" | "frappe" | "latte";
export type Flavor = "frappe" | "latte";
const choice = stored<ThemeChoice>(
  "claudash.theme",
  (raw) => (raw === "frappe" || raw === "latte" ? raw : "auto"),
  (t) => (t === "auto" ? null : t),
);

export function setTheme(t: ThemeChoice): void {
  choice.set(t);
  // index.html applies the saved one before first paint.
  if (t === "auto") delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = t;
}

export const useThemeChoice = choice.use;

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
