// A run's right-click menu (long-press on touch, or its ⋯ button).
import type { ReactNode } from "react";
import { Link } from "react-router-dom";
import type { Command } from "../gen/Command";
import type { RunSummary } from "../gen/RunSummary";
import { useCommand } from "../api/hooks";
import { ErrorNote, runPath } from "./bits";
import { Floating, useContextMenu, type Pos } from "./Floating";

/** The menu's width. */
const MENU_W = 240;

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
  const menu = useContextMenu(MENU_W);
  const button = (
    <button
      className="cursor-pointer border-0 bg-transparent px-1 text-muted-foreground hover:text-text"
      aria-label="run actions"
      data-tip="dismiss, archive… (or right-click the card)"
      onClick={(e) => {
        const b = e.currentTarget.getBoundingClientRect();
        menu.openAt(b.left, b.bottom + 4);
      }}
    >
      ⋯
    </button>
  );
  return (
    <div {...menu.handlers}>
      {children(button)}
      {menu.pos && (
        <MenuPanel r={r} pos={menu.pos} onClose={menu.close} onDone={onDone} />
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
  const pick = (item: Item) => {
    void cmd.run(item.cmd(r)).then(() => {
      onDone?.({ r, done: item.done, undo: item.undo(r) });
      onClose();
    });
  };
  return (
    <Floating pos={pos} width={MENU_W} onClose={onClose} label="run actions">
      {ITEMS.map((item) => (
        <button
          key={item.label}
          role="menuitem"
          className="flex cursor-pointer flex-col items-start border-0 bg-transparent px-3 py-1.5 text-left hover:bg-surface0 disabled:opacity-50"
          disabled={cmd.pending}
          onClick={() => pick(item)}
        >
          <span>{item.label}</span>
          <span className="text-xs text-muted-foreground">{item.hint}</span>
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
    </Floating>
  );
}
