// Reading producer-supplied run attrs (`RunSummary.attrs`, `api::attrs`).
// They're untrusted text: only shown as text, never as HTML.
import type { JsonValue } from "../gen/serde_json/JsonValue";

/** A trimmed, non-empty string attr, or null. */
export function attrText(v: JsonValue | undefined): string | null {
  return typeof v === "string" && v.trim() ? v.trim() : null;
}

/** What the run is working towards (`attrs.goal`, one sentence), or null. */
export function runGoal(attrs: { [k: string]: JsonValue }): string | null {
  return attrText(attrs.goal);
}
