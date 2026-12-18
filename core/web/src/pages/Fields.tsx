import { useEffect, useMemo, useState } from "react";
import { Link, useParams } from "react-router-dom";
import { Button } from "../components/ui/button";
import { Input } from "../components/ui/input";
import { Textarea } from "../components/ui/textarea";
import type { FieldInfo } from "../gen/FieldInfo";
import type { FieldUse } from "../gen/FieldUse";
import type { FieldRule } from "../gen/FieldRule";
import type { IngestRules } from "../gen/IngestRules";
import type { SeriesView } from "../gen/SeriesView";
import type { Display } from "../gen/Display";
import type { TsUnit } from "../gen/TsUnit";
import type { DurUnit } from "../gen/DurUnit";
import type { View } from "../gen/View";
import { useCall, useCommand, useWatch } from "../api/hooks";
import { useViews } from "../lib/hooks";
import {
  cleanFieldName,
  findView,
  formatValue,
  guessDisplay,
  withSeriesView,
} from "../lib/views";
import { scalarToString } from "../lib/values";
import { assertNever } from "../lib/exhaustive";
import { formatAgo, parseTs } from "../lib/time";
import {
  Card,
  Empty,
  ErrorNote,
  Guess,
  Loading,
  Section,
} from "../components/bits";

const USES: FieldUse["as"][] = [
  "default",
  "metric",
  "attr",
  "timestamp",
  "step",
  "level",
  "message",
  "state",
  "ignore",
];
const TS_UNITS: TsUnit[] = [
  "unix_s",
  "unix_ms",
  "unix_us",
  "unix_ns",
  "rfc3339",
];
const DUR_UNITS: DurUnit[] = ["s", "ms", "us", "ns"];
const DISPLAYS: Display["as"][] = [
  "number",
  "timestamp",
  "duration",
  "bytes",
  "percent",
];

export function describeUse(u: FieldUse): string {
  return u.as === "timestamp" ? `timestamp (${u.unit})` : u.as;
}

/** What the default rule does with a field, from the kinds seen (§5.1). */
export function defaultEffect(f: FieldInfo): string {
  const kinds = Object.keys(f.seen);
  const numeric = kinds.some(
    (k) => k === "num" || k === "bool" || k === "nonfinite",
  );
  const str = kinds.includes("str");
  if (/^(ts|time|timestamp)$/.test(f.field) && str && !numeric)
    return "timestamp (if RFC 3339)";
  if (numeric && str) return "metric (numbers) / attr (strings)";
  if (numeric) return "metric";
  return "attr";
}

function makeUse(as: FieldUse["as"], unit: TsUnit): FieldUse {
  switch (as) {
    case "timestamp":
      return { as, unit };
    case "default":
    case "metric":
    case "attr":
    case "step":
    case "level":
    case "message":
    case "state":
    case "ignore":
      return { as };
    default:
      return assertNever(as);
  }
}

function makeDisplay(as: Display["as"], ts: TsUnit, dur: DurUnit): Display {
  switch (as) {
    case "timestamp":
      return { as, unit: ts };
    case "duration":
      return { as, unit: dur };
    case "number":
    case "bytes":
    case "percent":
      return { as };
    default:
      return assertNever(as);
  }
}

/** The timestamp unit to start the "store as" editor with. */
function initialTsUnit(
  rule: FieldRule | null | undefined,
  suggestion: FieldUse | null | undefined,
): TsUnit {
  if (rule?.use.as === "timestamp") return rule.use.unit;
  if (suggestion?.as === "timestamp") return suggestion.unit;
  return "unix_s";
}

export function FieldsPage() {
  const { source = "" } = useParams();
  const fields = useWatch({ q: "fields", source });
  const rules = useCall({ q: "ingest_rules", source });
  const views = useViews();
  const scope = { scope: "source" as const, source };
  const view = findView(views, scope);
  const [filter, setFilter] = useState("");
  const list = useMemo(
    () =>
      (fields.data?.fields ?? [])
        .filter((f) => f.field.includes(filter))
        .sort(
          (a, b) =>
            Number(!!a.rule) - Number(!!b.rule) ||
            a.field.localeCompare(b.field),
        ),
    [fields.data, filter],
  );
  /** No data yet: show the spinner instead of "no fields". */
  const firstLoad = fields.loading && !fields.data;
  return (
    <div>
      <h1 className="m-0 mb-1 text-lg font-semibold">
        Fields of <span className="font-mono">{source}</span>
      </h1>
      <p className="mt-0 text-sm text-muted-foreground">
        Every field this source has sent. Fields without a rule are listed
        first. <Link to="/">Back to overview</Link>
      </p>
      <div className="mb-4 grid grid-cols-1 gap-2 text-sm md:grid-cols-2">
        <Card className="border-l-4 border-l-peach">
          <div className="font-semibold">Store as — ingest rule (server)</div>
          <div className="text-subtext1">
            How new messages are interpreted and stored.{" "}
            <b>Applies to new data only</b>; what's already stored stays as it
            was.
          </div>
        </Card>
        <Card className="border-l-4 border-l-blue">
          <div className="font-semibold">
            Display as — view (this dashboard)
          </div>
          <div className="text-subtext1">
            How stored series are shown. <b>Applies to everything</b>, old data
            included, and changes nothing stored.
          </div>
        </Card>
      </div>
      <Input
        className="mb-3 max-w-sm"
        placeholder="Filter fields…"
        value={filter}
        onChange={(e) => setFilter(e.target.value)}
      />
      <ErrorNote error={fields.error ?? rules.error} />
      {firstLoad && <Loading />}
      {!firstLoad && list.length === 0 && (
        <Empty>No fields seen for {source} yet.</Empty>
      )}
      {!firstLoad && list.length > 0 && (
        <div className="flex flex-col gap-3">
          {list.map((f) => (
            <FieldRow
              key={f.field}
              f={f}
              rules={rules.data}
              view={view}
              scope={scope}
            />
          ))}
        </div>
      )}
      <ViewExtras source={source} view={view} />
    </div>
  );
}

function FieldRow({
  f,
  rules,
  view,
  scope,
}: {
  f: FieldInfo;
  rules: IngestRules | undefined;
  view: View | undefined;
  scope: View["scope"];
}) {
  const cmd = useCommand();
  const rule: FieldRule | null = rules?.fields[f.field] ?? f.rule;
  const metric = rule?.rename ?? cleanFieldName(f.field);
  const saved = view?.series?.[metric];
  const latest = f.samples[f.samples.length - 1];
  const guess = saved
    ? null
    : guessDisplay(metric, typeof latest === "number" ? latest : undefined);
  const effective: SeriesView | undefined = saved ?? guess ?? undefined;
  const numeric = Object.keys(f.seen).some((k) => k !== "str");

  // "Store as" draft
  const [use, setUse] = useState<FieldUse["as"]>(rule?.use.as ?? "default");
  const [tsUnit, setTsUnit] = useState<TsUnit>(
    initialTsUnit(rule, f.suggestion),
  );
  const [rename, setRename] = useState(rule?.rename ?? "");
  useEffect(() => {
    setUse(rule?.use.as ?? "default");
    setRename(rule?.rename ?? "");
    if (rule?.use.as === "timestamp") setTsUnit(rule.use.unit);
  }, [rule]);
  const ruleDirty =
    use !== (rule?.use.as ?? "default") ||
    (use === "timestamp" &&
      rule?.use.as === "timestamp" &&
      rule.use.unit !== tsUnit) ||
    rename !== (rule?.rename ?? "");

  const saveRule = (newUse: FieldUse | null, newRename: string) => {
    const base: IngestRules = rules ?? { source: f.source, fields: {} };
    const fields = { ...base.fields };
    if (newUse === null || (newUse.as === "default" && !newRename))
      delete fields[f.field];
    else
      fields[f.field] = {
        use: newUse,
        ...(newRename ? { rename: newRename } : {}),
      };
    void cmd.run({ cmd: "put_ingest_rules", source: f.source, fields });
  };

  // "Display as" draft
  const d0 = effective?.display ?? { as: "number" as const };
  const [disp, setDisp] = useState<Display["as"]>(d0.as);
  const [dTs, setDTs] = useState<TsUnit>(
    d0.as === "timestamp" ? d0.unit : "unix_s",
  );
  const [dDur, setDDur] = useState<DurUnit>(
    d0.as === "duration" ? d0.unit : "s",
  );
  const [unit, setUnit] = useState(effective?.unit ?? "");
  const [scale, setScale] = useState(
    effective?.scale != null ? String(effective.scale) : "",
  );
  const [label, setLabel] = useState(effective?.label ?? "");
  const [hidden, setHidden] = useState(effective?.hidden ?? false);
  const [log, setLog] = useState(effective?.log_scale ?? false);
  const savedKey = JSON.stringify(saved ?? null);
  useEffect(() => {
    const e = saved ?? guess ?? undefined;
    const d = e?.display ?? { as: "number" as const };
    setDisp(d.as);
    if (d.as === "timestamp") setDTs(d.unit);
    if (d.as === "duration") setDDur(d.unit);
    setUnit(e?.unit ?? "");
    setScale(e?.scale != null ? String(e.scale) : "");
    setLabel(e?.label ?? "");
    setHidden(e?.hidden ?? false);
    setLog(e?.log_scale ?? false);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [savedKey]);
  const scaleNum = scale.trim() === "" ? null : Number(scale);
  const draft: SeriesView = {
    display: makeDisplay(disp, dTs, dDur),
    ...(unit ? { unit } : {}),
    ...(scaleNum !== null && Number.isFinite(scaleNum)
      ? { scale: scaleNum }
      : {}),
    ...(label ? { label } : {}),
    ...(hidden ? { hidden } : {}),
    ...(log ? { log_scale: log } : {}),
  };
  const viewDirty = JSON.stringify(draft) !== JSON.stringify(saved ?? null);
  const saveView = (sv: SeriesView | null) =>
    void cmd.run({
      cmd: "put_view",
      ...withSeriesView(view, scope, metric, sv),
    });
  const setPinned = () =>
    void cmd.run({
      cmd: "put_view",
      ...(view ?? { scope, x_axis: { x: "time" } }),
      pinned: metric,
    });
  const setX = () =>
    void cmd.run({
      cmd: "put_view",
      ...(view ?? { scope, x_axis: { x: "time" } }),
      x_axis: { x: "series", name: metric },
    });

  return (
    <Card className="min-w-0">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <div className="min-w-0">
          <span className="break-all font-mono font-semibold">{f.field}</span>
          {metric !== f.field && (
            <span className="ml-2 text-xs text-muted-foreground">
              → series {metric}
            </span>
          )}
        </div>
        <div className="text-xs text-muted-foreground">
          {Object.entries(f.seen)
            .map(([k, n]) => `${k} ×${n.toLocaleString()}`)
            .join(", ")}{" "}
          · last {formatAgo(parseTs(f.last_seen))}
        </div>
      </div>
      <div
        className="mt-1 truncate font-mono text-xs text-subtext1"
        data-tip={f.samples.map(scalarToString).join(", ")}
      >
        samples: {f.samples.map(scalarToString).join(", ")}
        {effective && typeof latest === "number" && (
          <span className="ml-2 font-sans text-muted-foreground">
            (shown as {formatValue(latest, effective)})
          </span>
        )}
      </div>
      {f.suggestion && (
        <div className="mt-1 flex flex-wrap items-center gap-2 text-xs">
          <span className="rounded bg-yellow/20 px-1.5 py-px">
            suggested: {describeUse(f.suggestion)}
          </span>
          {(rule?.use.as ?? "default") !== f.suggestion.as && (
            <Button
              size="sm"
              disabled={cmd.pending}
              onClick={() => saveRule(f.suggestion, rename)}
            >
              store as {describeUse(f.suggestion)}
            </Button>
          )}
          {f.suggestion.as === "timestamp" && !saved && (
            <Button
              size="sm"
              disabled={cmd.pending}
              onClick={() =>
                saveView({
                  display: {
                    as: "timestamp",
                    unit:
                      f.suggestion?.as === "timestamp"
                        ? f.suggestion.unit
                        : "unix_s",
                  },
                })
              }
            >
              display as time
            </Button>
          )}
        </div>
      )}
      <div className="mt-2 grid grid-cols-1 gap-3 lg:grid-cols-2">
        <fieldset className="m-0 min-w-0 rounded border border-surface1 p-2">
          <legend className="px-1 text-xs font-semibold">
            Store as (new data)
          </legend>
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <select
              className="select-field"
              value={use}
              onChange={(e) => setUse(e.target.value as FieldUse["as"])}
              aria-label="store as"
            >
              {USES.map((u) => (
                <option key={u} value={u}>
                  {u === "default" ? `default (${defaultEffect(f)})` : u}
                </option>
              ))}
            </select>
            {use === "timestamp" && (
              <select
                className="select-field"
                value={tsUnit}
                onChange={(e) => setTsUnit(e.target.value as TsUnit)}
                aria-label="timestamp unit"
              >
                {TS_UNITS.map((u) => (
                  <option key={u}>{u}</option>
                ))}
              </select>
            )}
            {(use === "metric" || use === "attr" || use === "default") && (
              <Input
                className="w-36"
                placeholder="rename (optional)"
                value={rename}
                onChange={(e) => setRename(e.target.value)}
              />
            )}
            {!rule && (
              <Guess title="no rule saved: the default interpretation applies" />
            )}
            <Button
              size="sm"
              disabled={!ruleDirty || cmd.pending}
              onClick={() => saveRule(makeUse(use, tsUnit), rename)}
            >
              save rule
            </Button>
            {rule && (
              <Button
                variant="outline"
                size="sm"
                disabled={cmd.pending}
                onClick={() => saveRule(null, "")}
              >
                remove
              </Button>
            )}
          </div>
        </fieldset>
        <fieldset
          className="m-0 min-w-0 rounded border border-surface1 p-2"
          disabled={!numeric}
        >
          <legend className="px-1 text-xs font-semibold">
            Display as (all data)
          </legend>
          {!numeric ? (
            <div className="text-xs text-muted-foreground">
              Only numeric series have a display. This field is stored as text.
            </div>
          ) : (
            <div className="flex flex-wrap items-center gap-2 text-sm">
              <select
                className="select-field"
                value={disp}
                onChange={(e) => setDisp(e.target.value as Display["as"])}
                aria-label="display as"
              >
                {DISPLAYS.map((d) => (
                  <option key={d}>{d}</option>
                ))}
              </select>
              {disp === "timestamp" && (
                <select
                  className="select-field"
                  value={dTs}
                  onChange={(e) => setDTs(e.target.value as TsUnit)}
                  aria-label="timestamp unit"
                >
                  {TS_UNITS.filter((u) => u !== "rfc3339").map((u) => (
                    <option key={u}>{u}</option>
                  ))}
                </select>
              )}
              {disp === "duration" && (
                <select
                  className="select-field"
                  value={dDur}
                  onChange={(e) => setDDur(e.target.value as DurUnit)}
                  aria-label="duration unit"
                >
                  {DUR_UNITS.map((u) => (
                    <option key={u}>{u}</option>
                  ))}
                </select>
              )}
              <Input
                className="w-20"
                placeholder="unit"
                value={unit}
                onChange={(e) => setUnit(e.target.value)}
                data-tip="unit label, e.g. GB, img/s"
              />
              <Input
                className="w-20"
                placeholder="scale"
                value={scale}
                onChange={(e) => setScale(e.target.value)}
                data-tip="multiply before display"
                inputMode="decimal"
              />
              <Input
                className="w-28"
                placeholder="label"
                value={label}
                onChange={(e) => setLabel(e.target.value)}
              />
              <label className="flex items-center gap-1 text-xs">
                <input
                  type="checkbox"
                  checked={log}
                  onChange={(e) => setLog(e.target.checked)}
                />{" "}
                log
              </label>
              <label className="flex items-center gap-1 text-xs">
                <input
                  type="checkbox"
                  checked={hidden}
                  onChange={(e) => setHidden(e.target.checked)}
                />{" "}
                hidden
              </label>
              {!saved && guess && (
                <Guess title="display guessed from the name and values, not saved" />
              )}
              <Button
                size="sm"
                disabled={!viewDirty || cmd.pending}
                onClick={() => saveView(draft)}
              >
                save display
              </Button>
              {saved && (
                <Button
                  variant="outline"
                  size="sm"
                  disabled={cmd.pending}
                  onClick={() => saveView(null)}
                >
                  reset
                </Button>
              )}
              <span className="flex gap-1">
                <Button
                  variant="outline"
                  size="sm"
                  disabled={cmd.pending || view?.pinned === metric}
                  onClick={setPinned}
                  data-tip="show in the overview sparkline"
                >
                  {view?.pinned === metric ? "pinned" : "pin"}
                </Button>
                <Button
                  variant="outline"
                  size="sm"
                  disabled={
                    cmd.pending ||
                    (view?.x_axis.x === "series" && view.x_axis.name === metric)
                  }
                  onClick={setX}
                  data-tip="use as the default x-axis for this source's charts"
                >
                  x-axis
                </Button>
              </span>
              {disp === "percent" && (
                <span className="w-full text-xs text-muted-foreground">
                  percent: 0.42 → 42%. For 0–100 values set scale 0.01.
                </span>
              )}
            </div>
          )}
        </fieldset>
      </div>
      <ErrorNote error={cmd.error} />
    </Card>
  );
}

/** View-wide settings that aren't per field: default x-axis, progress bars. */
function ViewExtras({
  source,
  view,
}: {
  source: string;
  view: View | undefined;
}) {
  const cmd = useCommand();
  const scope = { scope: "source" as const, source };
  const [json, setJson] = useState("");
  const [parseErr, setParseErr] = useState<string | null>(null);
  useEffect(
    () => setJson(JSON.stringify(view?.progress ?? [], null, 2)),
    [view],
  );
  const save = () => {
    try {
      const progress = JSON.parse(json) as View["progress"];
      if (!Array.isArray(progress))
        throw new Error("must be a list of progress bars");
      setParseErr(null);
      void cmd.run({
        cmd: "put_view",
        ...(view ?? { scope, x_axis: { x: "time" } }),
        progress,
      });
    } catch (e) {
      setParseErr(e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <Section title={`View for ${source}`}>
      <div className="mb-2 text-sm text-subtext1">
        Default x-axis:{" "}
        <b>
          {view
            ? view.x_axis.x === "series"
              ? view.x_axis.name
              : view.x_axis.x
            : "time"}
        </b>
        {!view && <Guess />} · pinned: <b>{view?.pinned ?? "none"}</b>
        {view?.x_axis.x !== "time" && view && (
          <Button
            variant="outline"
            size="sm"
            className="ml-2"
            disabled={cmd.pending}
            onClick={() =>
              void cmd.run({ cmd: "put_view", ...view, x_axis: { x: "time" } })
            }
          >
            x-axis: time
          </Button>
        )}
        {view && (
          <Button
            variant="outline"
            size="sm"
            className="ml-2"
            disabled={cmd.pending}
            onClick={() =>
              confirm(`Delete the ${source} view?`) &&
              void cmd.run({ cmd: "delete_view", scope })
            }
          >
            delete view
          </Button>
        )}
      </div>
      <details>
        <summary className="cursor-pointer text-sm">
          Progress bars (JSON, `ProgressDef[]`)
        </summary>
        <p className="text-xs text-muted-foreground">
          {
            'Each: {name, current, total: {from: "series", name} | {from: "const", value}, within?, zero_based?}. Empty = guessed from series names.'
          }
        </p>
        <Textarea
          className="h-48 w-full font-mono text-xs"
          value={json}
          onChange={(e) => setJson(e.target.value)}
          spellCheck={false}
        />
        <Button
          size="sm"
          className="mt-1"
          disabled={cmd.pending}
          onClick={save}
        >
          save progress bars
        </Button>
        {parseErr && <div className="text-xs text-red">{parseErr}</div>}
      </details>
      <ErrorNote error={cmd.error} />
    </Section>
  );
}
