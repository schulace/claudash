// The CSS palette must match @catppuccin/palette exactly, and status colors
// must stay readable in both flavors.
import { describe, expect, test } from "bun:test";
import { flavors } from "@catppuccin/palette";
import { STATUS_COLOR, STATUS_FILLED } from "./lib/status";

const css = await Bun.file(new URL("./theme.css", import.meta.url)).text();

function block(selector: string): string {
  const i = css.indexOf(selector);
  if (i < 0) throw new Error(`no ${selector}`);
  return css.slice(i, css.indexOf("}", i));
}

type RGB = [number, number, number];
function readVars(b: string): Map<string, string> {
  return new Map(
    [...b.matchAll(/--([\w-]+):\s*([^;]+);/g)].map((x) => [
      x[1]!,
      x[2]!.trim(),
    ]),
  );
}
function resolve(vars: Map<string, string>, name: string): RGB {
  let v = vars.get(name)!;
  const ref = /^var\(--([\w-]+)\)$/.exec(v);
  if (ref) v = vars.get(ref[1]!)!;
  return v.split(/\s+/).map(Number) as RGB;
}
function lum([r, g, b]: RGB): number {
  const f = (c: number) =>
    (c /= 255) <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
}
const contrast = (a: RGB, b: RGB) =>
  (Math.max(lum(a), lum(b)) + 0.05) / (Math.min(lum(a), lum(b)) + 0.05);

const FLAVORS = [
  ["frappe", ':root[data-theme="frappe"]'],
  ["latte", ':root[data-theme="latte"]'],
] as const;

describe.each(FLAVORS)("%s", (flavor, selector) => {
  const vars = readVars(block(selector));
  test("palette values match @catppuccin/palette", () => {
    Object.entries(flavors[flavor].colors).forEach(([name, c]) =>
      expect(vars.get(`ctp-${name}`)).toBe(`${c.rgb.r} ${c.rgb.g} ${c.rgb.b}`),
    );
  });
  test("filled status badges have ≥ 4.5:1 text contrast", () => {
    Object.entries(STATUS_COLOR)
      .filter(([status]) => STATUS_FILLED[status as keyof typeof STATUS_FILLED])
      .forEach(([status, color]) => {
        const ratio = contrast(
          resolve(vars, `ctp-${color}`),
          resolve(vars, `on-${color}`),
        );
        expect({ status, ok: ratio >= 4.5 }).toEqual({ status, ok: true });
      });
  });
  test("body text and secondary text are readable on base and mantle", () => {
    // Secondary text is --muted-foreground, mapped to subtext1 in theme.css
    // (Latte subtext0 is only 4.1:1 on mantle).
    const pairs = (
      [
        ["ctp-text", 4.5],
        ["ctp-subtext1", 4.5],
      ] as const
    ).flatMap(([fg, min]) => ["base", "mantle"].map((bg) => ({ fg, bg, min })));
    pairs.forEach(({ fg, bg, min }) =>
      expect(
        contrast(resolve(vars, fg), resolve(vars, `ctp-${bg}`)),
      ).toBeGreaterThanOrEqual(min),
    );
  });
  test("primary button text", () => {
    expect(
      contrast(resolve(vars, "ctp-blue"), resolve(vars, "on-blue")),
    ).toBeGreaterThanOrEqual(4.3);
  });
});

test("auto (dark media query) uses Frappé, default uses Latte", () => {
  expect(
    readVars(block(':root:not([data-theme="latte"])')).get("ctp-base"),
  ).toBe("48 52 70");
  expect(readVars(block(":root {")).get("ctp-base")).toBe("239 241 245");
});

test("shadcn semantic tokens map onto the Catppuccin variables", () => {
  // Defined once in :root; the flavor blocks redefine --ctp-*, so var()
  // substitution switches them without a separate definition.
  const root = readVars(block(":root {"));
  expect(root.get("muted-foreground")).toBe("rgb(var(--ctp-subtext1))");
  expect(root.get("primary")).toBe("rgb(var(--ctp-mauve))");
  expect(root.get("border")).toBe("rgb(var(--ctp-surface0))");
});
