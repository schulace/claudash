import { expect, test } from "bun:test";
import { menuPos } from "./Floating";

test("menus stay on screen and open towards the room", () => {
  // Near the right edge: pulled in so the whole width fits.
  expect(menuPos(990, 100, 300, 1000, 800)).toEqual({
    x: 692,
    top: 100,
    maxH: 692,
  });
  // Low on the page: opens upwards, as tall as the room above.
  expect(menuPos(10, 700, 300, 1000, 800)).toEqual({
    x: 10,
    bottom: 100,
    maxH: 692,
  });
  // Mid-page with enough room below: downwards.
  expect(menuPos(10, 300, 300, 1000, 800).top).toBe(300);
});
