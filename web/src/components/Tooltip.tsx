// Styled tooltips for any element with `data-tip="…"`, in place of the
// browser's small `title` tooltips. One layer for the whole app: it shows
// on mouse hover, keyboard focus, and long-press on touch screens.
import {
  arrow,
  autoUpdate,
  flip,
  FloatingArrow,
  FloatingPortal,
  hide,
  offset,
  shift,
  useFloating,
} from "@floating-ui/react";
import { useEffect, useId, useRef, useState } from "react";

/** Hover delay before a tooltip opens. */
const HOVER_MS = 250;
/** How long a touch must be held to show a tooltip (as the long-press menus). */
export const LONG_PRESS_MS = 550;
/** A touch that moves further than this is a scroll, not a press. */
const MOVE_SLOP_PX = 10;
/** Gap between the tooltip and its element (room for the arrow). */
const GAP = 8;
/** Space kept from the window's edges. */
const EDGE = 8;

/** Elements that open their own menu on a long press mark themselves so. */
export const LONG_PRESS_ATTR = "data-longpress";

/** The nearest element with a tooltip at or above `t`. */
export const tipOf = (t: EventTarget | null): HTMLElement | null =>
  t instanceof Element ? t.closest<HTMLElement>("[data-tip]") : null;

/**
 * Who a long press belongs to: the innermost of the tooltip element and
 * the long-press owner. A badge inside a card shows its tooltip; the card
 * elsewhere (or a chip that has both) opens its menu.
 */
export function tipWinsPress(
  tip: Element | null,
  owner: Element | null,
): boolean {
  return (
    tip !== null && (owner === null || (owner !== tip && owner.contains(tip)))
  );
}

/**
 * For long-press owners: should this press be left to a tooltip inside
 * `owner`? Then the owner doesn't start its own timer.
 */
export const pressIsForTip = (
  e: { target: EventTarget | null },
  owner: Element,
) => tipWinsPress(tipOf(e.target), owner);

type Open = { el: HTMLElement; text: string };

/** Mount once, near the root. */
export function TooltipLayer() {
  const [open, setOpen] = useState<Open | null>(null);
  const id = useId();
  const arrowRef = useRef<SVGSVGElement>(null);
  const { refs, floatingStyles, context, middlewareData } = useFloating({
    open: open !== null,
    placement: "top",
    whileElementsMounted: autoUpdate,
    middleware: [
      offset(GAP),
      flip({ padding: EDGE }),
      shift({ padding: EDGE }),
      arrow({ element: arrowRef }),
      hide(),
    ],
  });

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    // A touch held on a tooltip element, not yet long enough.
    let press: { x: number; y: number; el: HTMLElement } | null = null;
    // Set once a long press showed a tooltip: the click (or menu) that
    // follows the release is swallowed.
    let pressed = false;
    const clear = () => {
      clearTimeout(timer);
      timer = undefined;
    };
    const show = (el: HTMLElement) => {
      const text = el.getAttribute("data-tip");
      if (!text) return;
      refs.setReference(el);
      setOpen({ el, text });
    };
    const close = () => {
      clear();
      setOpen(null);
    };

    const onOver = (e: PointerEvent) => {
      if (e.pointerType === "touch") return;
      const el = tipOf(e.target);
      clear();
      if (el) timer = setTimeout(() => show(el), HOVER_MS);
    };
    const onOut = (e: PointerEvent) => {
      if (e.pointerType === "touch") return;
      const el = tipOf(e.target);
      if (el && !el.contains(e.relatedTarget as Node | null)) close();
    };
    const onDown = (e: PointerEvent) => {
      close();
      pressed = false;
      if (e.pointerType !== "touch") return;
      const el = tipOf(e.target);
      const owner =
        e.target instanceof Element
          ? e.target.closest(`[${LONG_PRESS_ATTR}]`)
          : null;
      if (!el || !tipWinsPress(el, owner)) return;
      press = { x: e.clientX, y: e.clientY, el };
      timer = setTimeout(() => longPressed(el), LONG_PRESS_MS);
    };
    const longPressed = (el: HTMLElement) => {
      press = null;
      pressed = true;
      show(el);
    };
    const onMove = (e: PointerEvent) => {
      if (
        press &&
        Math.hypot(e.clientX - press.x, e.clientY - press.y) > MOVE_SLOP_PX
      ) {
        press = null;
        clear();
      }
    };
    const onUp = () => {
      press = null;
      if (!pressed) clear();
    };
    // After a long press: no click, no browser or app menu. Android sends
    // its long-press `contextmenu` before our timer: that is the long press.
    const swallow = (e: Event) => {
      if (e.type === "contextmenu" && press) {
        clear();
        longPressed(press.el);
      }
      if (!pressed) return;
      e.preventDefault();
      e.stopPropagation();
      if (e.type === "click") pressed = false;
    };
    const onFocus = (e: FocusEvent) => {
      const el = tipOf(e.target);
      if (el && el.matches(":focus-visible")) show(el);
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && close();

    const listeners: [
      keyof DocumentEventMap,
      (e: never) => void,
      AddEventListenerOptions?,
    ][] = [
      ["pointerover", onOver],
      ["pointerout", onOut],
      ["pointerdown", onDown, { capture: true }],
      ["pointermove", onMove, { passive: true }],
      ["pointerup", onUp],
      ["pointercancel", onUp],
      ["click", swallow, { capture: true }],
      ["contextmenu", swallow, { capture: true }],
      ["focusin", onFocus],
      ["focusout", close],
      ["keydown", onKey],
      ["scroll", close, { capture: true, passive: true }],
    ];
    listeners.forEach(([type, fn, opts]) =>
      document.addEventListener(type, fn as EventListener, opts),
    );
    return () => {
      clear();
      listeners.forEach(([type, fn, opts]) =>
        document.removeEventListener(type, fn as EventListener, opts),
      );
    };
  }, [refs]);

  // Screen readers: the element is described by the open tooltip.
  useEffect(() => {
    if (!open) return;
    open.el.setAttribute("aria-describedby", id);
    return () => open.el.removeAttribute("aria-describedby");
  }, [open, id]);

  if (!open || middlewareData.hide?.referenceHidden || !open.el.isConnected)
    return null;
  return (
    <FloatingPortal>
      <div
        ref={refs.setFloating}
        id={id}
        role="tooltip"
        style={floatingStyles}
        className="tooltip pointer-events-none z-50 max-w-sm rounded-md px-3 py-2 text-sm leading-snug whitespace-pre-line shadow-lg"
      >
        {open.text}
        <FloatingArrow
          ref={arrowRef}
          context={context}
          className="tooltip-arrow"
          strokeWidth={1}
        />
      </div>
    </FloatingPortal>
  );
}
