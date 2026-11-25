// A readable hover/focus tooltip (the browser's `title` is small and slow).
import {
  autoUpdate,
  flip,
  FloatingArrow,
  FloatingPortal,
  offset,
  shift,
  arrow,
  useDismiss,
  useFocus,
  useFloating,
  useHover,
  useInteractions,
  useRole,
} from "@floating-ui/react";
import { useRef, useState, type ReactNode } from "react";

/** Hover delay before it opens, and grace before it closes. */
const DELAY = { open: 250, close: 80 };
/** Gap between the tooltip and its element (room for the arrow). */
const GAP = 8;
/** Space kept from the window's edges. */
const EDGE = 8;

/**
 * Shows `content` above `children` on hover or keyboard focus (below when
 * there's no room). `children` is wrapped in an inline span that gets the
 * hover and focus handlers.
 */
export function Tooltip({
  content,
  children,
}: {
  content: ReactNode;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const arrowRef = useRef<SVGSVGElement>(null);
  const { refs, floatingStyles, context } = useFloating({
    open,
    onOpenChange: setOpen,
    placement: "top",
    whileElementsMounted: autoUpdate,
    middleware: [
      offset(GAP),
      flip({ padding: EDGE }),
      shift({ padding: EDGE }),
      arrow({ element: arrowRef }),
    ],
  });
  const { getReferenceProps, getFloatingProps } = useInteractions([
    useHover(context, { delay: DELAY, move: false }),
    useFocus(context),
    useDismiss(context),
    useRole(context, { role: "tooltip" }),
  ]);
  return (
    <>
      <span
        ref={refs.setReference}
        className="inline-flex"
        {...getReferenceProps()}
      >
        {children}
      </span>
      {open && (
        <FloatingPortal>
          <div
            ref={refs.setFloating}
            style={floatingStyles}
            className="tooltip z-50 max-w-sm rounded-md px-3 py-2 text-sm leading-snug shadow-lg"
            {...getFloatingProps()}
          >
            {content}
            <FloatingArrow
              ref={arrowRef}
              context={context}
              className="tooltip-arrow"
              strokeWidth={1}
            />
          </div>
        </FloatingPortal>
      )}
    </>
  );
}
