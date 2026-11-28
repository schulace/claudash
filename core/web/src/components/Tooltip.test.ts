import { expect, test } from "bun:test";
import { tipWinsPress } from "./Tooltip";

/** A stand-in element whose `contains` is itself or any descendant. */
function el(...children: Element[]): Element {
  const node = {
    contains: (o: Element): boolean =>
      o === (node as unknown) || children.some((c) => c.contains(o)),
  };
  return node as unknown as Element;
}

test("a long press goes to the innermost of tooltip and menu owner", () => {
  const badge = el();
  const card = el(badge);
  const around = el(card);
  expect(tipWinsPress(null, card)).toBe(false); // nothing to show
  expect(tipWinsPress(badge, null)).toBe(true); // no menu around it
  expect(tipWinsPress(badge, card)).toBe(true); // a badge on a card
  expect(tipWinsPress(card, card)).toBe(false); // a chip with both: its menu
  expect(tipWinsPress(around, card)).toBe(false); // the menu is inside the tip
});
