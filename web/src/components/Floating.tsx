// Menus that open where you right-click (or long-press on touch).
import { useEffect, useRef, useState, type ReactNode } from "react";
import { LONG_PRESS_ATTR, LONG_PRESS_MS, pressIsForTip } from "./Tooltip";

/** Gap kept between a menu and the window's edges. */
const EDGE = 8;

/** Below this much room under the pointer, a menu opens upwards if there's more above. */
const ROOM_BELOW = 320;

/**
 * Where a menu sits: its left edge, its top or bottom, and the height it
 * may grow to (it scrolls beyond that).
 */
export type Pos = { x: number; top?: number; bottom?: number; maxH: number };

/**
 * A menu `width` wide opened at (x, y): kept inside the window sideways,
 * opening downwards unless there's little room below and more above.
 */
export function menuPos(
  x: number,
  y: number,
  width: number,
  vw: number,
  vh: number,
): Pos {
  const left = Math.max(EDGE, Math.min(x, vw - width - EDGE));
  const below = vh - y - EDGE;
  const above = y - EDGE;
  return below < ROOM_BELOW && above > below
    ? { x: left, bottom: vh - y, maxH: above }
    : { x: left, top: y, maxH: below };
}

/**
 * Open state for a right-click menu of `width`: spread `handlers` on the
 * element it belongs to; `openAt` opens it from a button.
 */
export function useContextMenu(width: number) {
  const [pos, setPos] = useState<Pos | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const openAt = (x: number, y: number) =>
    setPos(menuPos(x, y, width, window.innerWidth, window.innerHeight));
  const cancelPress = () => {
    if (timer.current) clearTimeout(timer.current);
    timer.current = null;
  };
  const handlers = {
    onContextMenu: (e: React.MouseEvent) => {
      e.preventDefault();
      e.stopPropagation();
      openAt(e.clientX, e.clientY);
    },
    // Tells the tooltip layer this element has a long-press menu.
    [LONG_PRESS_ATTR]: "",
    onPointerDown: (e: React.PointerEvent) => {
      // A press on a tooltip element inside (a badge on the card) shows its tooltip.
      if (e.pointerType !== "touch" || pressIsForTip(e, e.currentTarget))
        return;
      const { clientX, clientY } = e;
      timer.current = setTimeout(() => openAt(clientX, clientY), LONG_PRESS_MS);
    },
    onPointerUp: cancelPress,
    onPointerMove: cancelPress,
    onPointerCancel: cancelPress,
  };
  return { pos, openAt, close: () => setPos(null), handlers };
}

/** The menu box: closes on a click outside, Escape, or scrolling the page. */
export function Floating({
  pos,
  width,
  onClose,
  label,
  children,
}: {
  pos: Pos;
  width: number;
  onClose: () => void;
  label: string;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const onDown = (e: PointerEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) onClose();
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    // Scrolling inside the menu (a long list) doesn't close it.
    const onScroll = (e: Event) => {
      if (!ref.current?.contains(e.target as Node)) onClose();
    };
    document.addEventListener("pointerdown", onDown);
    document.addEventListener("keydown", onKey);
    window.addEventListener("scroll", onScroll, {
      passive: true,
      capture: true,
    });
    return () => {
      document.removeEventListener("pointerdown", onDown);
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("scroll", onScroll, { capture: true });
    };
  }, [onClose]);
  return (
    <div
      ref={ref}
      role="menu"
      aria-label={label}
      className="fixed z-40 flex flex-col rounded-lg border border-surface1 bg-mantle py-1 text-sm shadow-lg"
      style={{
        left: pos.x,
        top: pos.top,
        bottom: pos.bottom,
        maxHeight: pos.maxH,
        width,
      }}
      // A right-click inside the menu shouldn't open the page's menu.
      onContextMenu={(e) => e.preventDefault()}
    >
      {children}
    </div>
  );
}
