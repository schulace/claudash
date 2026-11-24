import type { Value } from "../gen/Value";
import type { Scalar } from "../gen/Scalar";
import type { JsonValue } from "../gen/serde_json/JsonValue";

/** A metric value as a JS number: bools → 0/1, `"NaN"`/`"Inf"`/`"-Inf"` → non-finite. */
export function valueToNumber(v: Value | undefined | null): number {
  if (v === undefined || v === null) return NaN;
  if (typeof v === "number") return v;
  if (typeof v === "boolean") return v ? 1 : 0;
  if (v === "Inf") return Infinity;
  if (v === "-Inf") return -Infinity;
  return NaN;
}

export function scalarToString(s: Scalar): string {
  return typeof s === "string" ? JSON.stringify(s) : String(s);
}

export function jsonToString(v: JsonValue | undefined): string {
  if (v === undefined) return "";
  if (typeof v === "string") return v;
  return JSON.stringify(v);
}

/** Compact number: 4 significant digits, thousands separators, SI-ish for big/small. */
export function formatNumber(x: number, digits = 4): string {
  if (Number.isNaN(x)) return "NaN";
  if (x === Infinity) return "∞";
  if (x === -Infinity) return "-∞";
  if (x === 0) return "0";
  const a = Math.abs(x);
  if (Number.isInteger(x) && a < 1e9) return x.toLocaleString("en-US");
  if (a >= 1e9 || a < 1e-3)
    return x.toExponential(digits - 1).replace(/\.?0+e/, "e");
  const s = x.toPrecision(digits);
  return s.includes(".") ? s.replace(/\.?0+$/, "") : s;
}

/** The sum of `xs` (0 for none). */
export function sum(xs: readonly number[]): number {
  return xs.reduce((a, b) => a + b, 0);
}
