import { memo, useEffect, useRef, useState, type ReactNode } from "react";
import type { ProjectInfo } from "../gen/ProjectInfo";
import type { ProjectPriority } from "../gen/ProjectPriority";
import type { Command } from "../gen/Command";
import { useCommand } from "../api/hooks";
import { NO_PROJECT, PRIORITIES, PRIORITY_MARK } from "../lib/projects";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { ErrorNote } from "./bits";
import { ProjectActions } from "./actions";

/**
 * The `PutProject` command for a change. PutProject replaces both fields,
 * so a priority change keeps the current label and vice versa; an empty
 * label clears it.
 */
export function putProjectCommand(
  p: Pick<ProjectInfo, "id" | "priority" | "label">,
  change: { priority?: ProjectPriority; label?: string },
): Extract<Command, { cmd: "put_project" }> {
  const priority = change.priority ?? p.priority;
  const label =
    change.label !== undefined ? change.label.trim() : (p.label ?? "");
  return {
    cmd: "put_project",
    id: p.id,
    priority,
    ...(label ? { label } : {}),
  };
}

/**
 * Priority + label editor (`Command::PutProject`). A priority click is
 * sent at once (shown as selected right away, reverted if it fails); the
 * label is saved with the button, Enter, or leaving the field.
 */
export function ProjectSettingsForm({ p }: { p: ProjectInfo }) {
  const cmd = useCommand();
  const [priority, setPriority] = useState<ProjectPriority>(p.priority);
  const [label, setLabel] = useState(p.label ?? "");
  useEffect(() => setPriority(p.priority), [p.priority]);
  useEffect(() => setLabel(p.label ?? ""), [p.label]);
  const pick = (x: ProjectPriority) => {
    if (x === priority) return;
    const before = priority;
    setPriority(x);
    void cmd
      .run(putProjectCommand({ ...p, priority: before }, { priority: x }))
      .catch(() => setPriority(before));
  };
  const labelDirty = label.trim() !== (p.label ?? "");
  const saveLabel = () => {
    if (labelDirty && !cmd.pending)
      void cmd
        .run(putProjectCommand({ ...p, priority }, { label }))
        .catch(() => {});
  };
  return (
    <div className="flex flex-col gap-2 text-sm">
      <div
        className="flex flex-wrap gap-1"
        role="radiogroup"
        aria-label="priority"
      >
        {PRIORITIES.map((x) => (
          <Button
            key={x}
            role="radio"
            aria-checked={priority === x}
            size="sm"
            variant={priority === x ? "default" : "outline"}
            onClick={() => pick(x)}
          >
            {PRIORITY_MARK[x]} {x}
          </Button>
        ))}
      </div>
      {priority === "hidden" && (
        <div className="text-xs text-muted-foreground">
          Hidden: folded away.
        </div>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Input
          className="min-w-0 flex-1"
          placeholder={`label (default: ${p.label ? p.id.split("/").pop() : p.name})`}
          value={label}
          onChange={(e) => setLabel(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && saveLabel()}
          onBlur={saveLabel}
          aria-label="label"
        />
        <Button
          size="sm"
          disabled={!labelDirty || cmd.pending}
          onClick={saveLabel}
        >
          save label
        </Button>
      </div>
      <ErrorNote error={cmd.error} />
    </div>
  );
}

function Popover({
  children,
  onClose,
}: {
  children: ReactNode;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const onDown = (e: PointerEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) onClose();
    };
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    document.addEventListener("pointerdown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [onClose]);
  return (
    <div
      ref={ref}
      className="fixed inset-x-4 top-24 z-30 rounded-lg border border-surface1 bg-mantle p-3 shadow-lg sm:absolute sm:inset-x-auto sm:left-0 sm:top-full sm:mt-1 sm:w-80"
      role="dialog"
    >
      {children}
    </div>
  );
}

function Chip({
  active,
  onSelect,
  onMenu,
  children,
  dim,
  title,
}: {
  active: boolean;
  onSelect: () => void;
  onMenu?: () => void;
  children: ReactNode;
  dim?: boolean;
  title?: string;
}) {
  // Long-press (touch) opens the menu, like right-click on desktop.
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const long = useRef(false);
  const start = () => {
    if (!onMenu) return;
    long.current = false;
    timer.current = setTimeout(() => {
      long.current = true;
      onMenu();
    }, 550);
  };
  const stop = () => {
    if (timer.current) clearTimeout(timer.current);
    timer.current = null;
  };
  return (
    <span
      className={`inline-flex shrink-0 items-stretch overflow-hidden rounded-full border text-sm ${active ? "border-blue bg-blue/15" : "border-surface1 bg-mantle"} ${dim ? "opacity-60" : ""}`}
    >
      <button
        className="flex cursor-pointer items-center gap-1 border-0 bg-transparent py-1 pl-3 pr-2 whitespace-nowrap"
        aria-pressed={active}
        data-tip={title}
        data-longpress={onMenu ? "" : undefined}
        onClick={() => {
          if (long.current) {
            long.current = false;
            return;
          }
          onSelect();
        }}
        onPointerDown={start}
        onPointerUp={stop}
        onPointerLeave={stop}
        onContextMenu={(e) => {
          if (!onMenu) return;
          e.preventDefault();
          onMenu();
        }}
      >
        {children}
      </button>
      {onMenu && (
        <button
          className="cursor-pointer border-0 border-l border-surface1 bg-transparent px-2 text-muted-foreground hover:text-text"
          onClick={onMenu}
          aria-label="project settings"
          data-tip="priority and label"
        >
          ⋯
        </button>
      )}
    </span>
  );
}

function NeedsBadge({ n }: { n: number }) {
  if (!n) return null;
  return (
    <span
      className="rounded-full px-1.5 text-[11px] font-semibold"
      style={{
        background: "rgb(var(--ctp-mauve))",
        color: "rgb(var(--on-mauve))",
      }}
      data-tip={`${n} need you`}
    >
      {n}
    </span>
  );
}

/**
 * Project chips (server order) with "needs you" counts and priority marks,
 * plus "All" and "No project". Scrolls sideways on its own on a phone.
 */
export function ProjectBar({
  projects,
  selected,
  onSelect,
  allNeeds,
  needsBy,
}: {
  projects: readonly ProjectInfo[];
  selected: string | null;
  onSelect: (id: string | null) => void;
  allNeeds: number;
  /** "Needs you" per project (`null`: no project), from the app-wide list. */
  needsBy: ReadonlyMap<string | null, number>;
}) {
  const [menu, setMenu] = useState<string | null>(null);
  const menuProject = projects.find((p) => p.id === menu);
  return (
    <div className="relative mb-4">
      <div
        className="-mx-4 flex gap-2 overflow-x-auto px-4 pb-1 [scrollbar-width:thin]"
        role="toolbar"
        aria-label="projects"
      >
        <Chip active={selected === null} onSelect={() => onSelect(null)}>
          All <NeedsBadge n={allNeeds} />
        </Chip>
        {projects.map((p) => (
          <Chip
            key={p.id}
            active={selected === p.id}
            onSelect={() => onSelect(p.id)}
            onMenu={() => setMenu(menu === p.id ? null : p.id)}
            dim={p.priority === "hidden" || p.archived}
            title={`${p.id}\n${p.priority} · ${p.active} active · ${p.runs} runs`}
          >
            {PRIORITY_MARK[p.priority] && (
              <span aria-label={p.priority}>{PRIORITY_MARK[p.priority]}</span>
            )}
            <span className="max-w-[14rem] truncate">{p.name}</span>
            {p.archived && (
              <span className="text-[10px] uppercase text-muted-foreground">
                archived
              </span>
            )}
            <NeedsBadge n={needsBy.get(p.id) ?? 0} />
          </Chip>
        ))}
        <Chip
          active={selected === NO_PROJECT}
          onSelect={() => onSelect(NO_PROJECT)}
          title="runs without a project"
        >
          <span className="text-muted-foreground">No project</span>{" "}
          <NeedsBadge n={needsBy.get(null) ?? 0} />
        </Chip>
      </div>
      {menuProject && (
        <Popover onClose={() => setMenu(null)}>
          <div className="mb-2 flex items-baseline justify-between gap-2">
            <span className="truncate font-semibold" data-tip={menuProject.id}>
              {menuProject.name}
            </span>
            <Button size="sm" onClick={() => setMenu(null)} aria-label="close">
              ✕
            </Button>
          </div>
          <div
            className="mb-2 truncate text-xs text-muted-foreground"
            data-tip={menuProject.id}
          >
            {menuProject.id}
          </div>
          <ProjectSettingsForm p={menuProject} />
          <div className="mt-3 border-t border-surface1 pt-2">
            <ProjectActions p={menuProject} onDeleted={() => setMenu(null)} />
          </div>
        </Popover>
      )}
    </div>
  );
}

/** What the bar shows of a project; `last_seen`-only updates don't re-render it. */
function barKey(p: ProjectInfo): string {
  return `${p.id}\u0000${p.name}\u0000${p.priority}\u0000${p.label ?? ""}\u0000${p.active}\u0000${p.runs}\u0000${p.archived}`;
}

type BarProps = Parameters<typeof ProjectBar>[0];

/** `ProjectBar` that skips renders when nothing it shows changed (pass a stable `onSelect`). */
export const ProjectBarMemo = memo(
  ProjectBar,
  (a: BarProps, b: BarProps) =>
    a.selected === b.selected &&
    a.allNeeds === b.allNeeds &&
    a.needsBy.size === b.needsBy.size &&
    [...a.needsBy].every(([id, n]) => b.needsBy.get(id) === n) &&
    a.onSelect === b.onSelect &&
    a.projects.length === b.projects.length &&
    a.projects.every((p, i) => barKey(p) === barKey(b.projects[i]!)),
);
