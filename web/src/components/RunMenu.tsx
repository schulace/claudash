// A run's right-click menu (long-press on touch, or its ⋯ button).
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Link } from "react-router-dom";
import type { Command } from "../gen/Command";
import type { RunSummary } from "../gen/RunSummary";
import { useCommand } from "../api/hooks";
import { ErrorNote, runPath } from "./bits";

/** How long a touch must be held to open the menu. */
const LONG_PRESS_MS = 550;
/** The menu's width, to keep it on screen near the right edge. */
const MENU_W = 240;

type Pos = { x: number; y: number };
type Item = {
  label: string;
  hint: string;
  /** What it did, for the undo line. */
  done: string;
  cmd: (r: RunSummary) => Command;
  undo: (r: RunSummary) => Command;
};

/** A pick that went through, with the command that takes it back. */
export type Undoable = { r: RunSummary; done: string; undo: Command };

/** What the menu offers, in order. */
const ITEMS: readonly Item[] = [
  {
    label: "Dismiss",
    hint: "out of “needs you” until its status changes",
    done: "Dismissed",
    cmd: (r) => ({ cmd: "dismiss_run", run: r.run, dismissed: true }),
    undo: (r) => ({ cmd: "dismiss_run", run: r.run, dismissed: false }),
  },
  {
    label: "Archive",
    hint: "hide it from the overview (data kept)",
    done: "Archived",
    cmd: (r) => ({ cmd: "archive_run", run: r.run, archived: true }),
    undo: (r) => ({ cmd: "archive_run", run: r.run, archived: false }),
  },
];

/** Where the menu opens: at the pointer, kept inside the window. */
export function menuPos(x: number, y: number, vw: number): Pos {
  return { x: Math.max(8, Math.min(x, vw - MENU_W - 8)), y };
}

/**
 * Wraps a run's card: right-click or long-press opens its menu, and
 * `menuButton` (rendered by the card) opens it from a button.
 * `onDone` gets each pick that went through (the caller offers undo).
 */
export function RunMenu({
  r,
  onDone,
  children,
}: {
  r: RunSummary;
  onDone?: (u: Undoable) => void;
  children: (menuButton: ReactNode) => ReactNode;
}) {
  const [pos, setPos] = useState<Pos | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const open = (x: number, y: number) =>
    setPos(menuPos(x, y, window.innerWidth));
  const cancelPress = () => {
    if (timer.current) clearTimeout(timer.current);
    timer.current = null;
  };
  const button = (
    <button
      className="cursor-pointer border-0 bg-transparent px-1 text-muted hover:text-text"
      aria-label="run actions"
      title="dismiss, archive… (or right-click the card)"
      onClick={(e) => {
        const b = e.currentTarget.getBoundingClientRect();
        open(b.left, b.bottom + 4);
      }}
    >
      ⋯
    </button>
  );
  return (
    <div
      onContextMenu={(e) => {
        e.preventDefault();
        open(e.clientX, e.clientY);
      }}
      onPointerDown={(e) => {
        if (e.pointerType !== "touch") return;
        const { clientX, clientY } = e;
        timer.current = setTimeout(() => open(clientX, clientY), LONG_PRESS_MS);
      }}
      onPointerUp={cancelPress}
      onPointerMove={cancelPress}
      onPointerCancel={cancelPress}
    >
      {children(button)}
      {pos && (
        <MenuPanel
          r={r}
          pos={pos}
          onClose={() => setPos(null)}
          onDone={onDone}
        />
      )}
    </div>
  );
}

function MenuPanel({
  r,
  pos,
  onClose,
  onDone,
}: {
  r: RunSummary;
  pos: Pos;
  onClose: () => void;
  onDone?: (u: Undoable) => void;
}) {
  const cmd = useCommand();
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const onDown = (e: PointerEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) onClose();
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    document.addEventListener("pointerdown", onDown);
    document.addEventListener("keydown", onKey);
    window.addEventListener("scroll", onClose, { passive: true });
    return () => {
      document.removeEventListener("pointerdown", onDown);
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("scroll", onClose);
    };
  }, [onClose]);
  const pick = (item: Item) => {
    void cmd.run(item.cmd(r)).then(() => {
      onDone?.({ r, done: item.done, undo: item.undo(r) });
      onClose();
    });
  };
  return (
    <div
      ref={ref}
      role="menu"
      className="fixed z-40 flex flex-col rounded-lg border border-surface1 bg-mantle py-1 text-sm shadow-lg"
      style={{ left: pos.x, top: pos.y, width: MENU_W }}
    >
      {ITEMS.map((item) => (
        <button
          key={item.label}
          role="menuitem"
          className="flex cursor-pointer flex-col items-start border-0 bg-transparent px-3 py-1.5 text-left hover:bg-surface0 disabled:opacity-50"
          disabled={cmd.pending}
          onClick={() => pick(item)}
        >
          <span>{item.label}</span>
          <span className="text-xs text-muted">{item.hint}</span>
        </button>
      ))}
      <Link
        role="menuitem"
        to={runPath(r.run)}
        className="px-3 py-1.5 text-text no-underline hover:bg-surface0"
        onClick={onClose}
      >
        Open
      </Link>
      <div className="px-3 empty:hidden">
        <ErrorNote error={cmd.error} />
      </div>
    </div>
  );
}
