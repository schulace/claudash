import { describe, expect, test } from "bun:test";
import {
  compactReadout,
  gpuIndexes,
  isResourceSeries,
  resourceReadouts,
} from "./resources";
import { defaultDisplay, formatValue, guessDisplay } from "./views";

describe("default display rules (design 7b)", () => {
  test("by name", () => {
    expect(defaultDisplay("proc.rss_bytes")).toEqual({
      display: { as: "bytes" },
    });
    expect(defaultDisplay("proc.read_bytes_per_s")).toEqual({
      display: { as: "bytes" },
      unit: "/s",
    });
    expect(defaultDisplay("proc.cpu_cores")).toEqual({
      display: { as: "number" },
      unit: "cores",
    });
    expect(defaultDisplay("host.cpu_cores_total")?.unit).toBe("cores");
    expect(defaultDisplay("gpu.0.util")).toEqual({
      display: { as: "percent" },
    });
    expect(defaultDisplay("train.samples_per_s")).toEqual({
      display: { as: "number" },
      unit: "/s",
    });
    expect(defaultDisplay("loss")).toBeNull();
    expect(defaultDisplay("utility")).toBeNull();
  });
  test("formatting through the guesses", () => {
    expect(
      formatValue(
        4.2e7,
        guessDisplay("proc.read_bytes_per_s", 4.2e7) ?? undefined,
      ),
    ).toBe("40.1 MiB/s");
    expect(
      formatValue(3.25, guessDisplay("proc.cpu_cores", 3.25) ?? undefined),
    ).toBe("3.25 cores");
    expect(
      formatValue(0.873, guessDisplay("gpu.0.util", 0.873) ?? undefined),
    ).toBe("87.3%");
    expect(formatValue(12, guessDisplay("x_per_s", 12) ?? undefined)).toBe(
      "12/s",
    );
  });
});

describe("resources panel", () => {
  const latest = {
    "proc.rss_bytes": 3.5 * 2 ** 30,
    "proc.rss_peak_bytes": 4 * 2 ** 30,
    "proc.cpu_cores": 2.5,
    "proc.read_bytes_per_s": 2 ** 20,
    "proc.count": 9,
    "gpu.1.util": 0.5,
    "gpu.0.util": 0.91,
    "gpu.0.mem_used_bytes": 7.5 * 2 ** 30,
    "gpu.0.mem_total_bytes": 12 * 2 ** 30,
    loss: 0.3,
  };
  test("tiles, only for what exists, GPUs in order", () => {
    const t = resourceReadouts(latest);
    expect(t.map((x) => [x.label, x.value, x.sub])).toEqual([
      ["Memory (RSS)", "3.50 GiB", "peak 4.00 GiB"],
      ["CPU", "2.5 cores", null],
      ["Disk", "r 1.00 MiB/s", "w 0 B/s"],
      ["Processes", "9", null],
      ["GPU 0", "91%", "7.50 GiB / 12.0 GiB"],
      ["GPU 1", "50%", null],
    ]);
    expect(gpuIndexes(latest)).toEqual([0, 1]);
    expect(resourceReadouts({ loss: 1 })).toEqual([]);
  });
  test("compact overview readout", () => {
    expect(compactReadout(latest)).toBe("3.50 GiB · 2.5 cores");
    expect(compactReadout({ "proc.cpu_cores": 0 })).toBe("0 cores");
    expect(compactReadout({ loss: 1 })).toBeNull();
  });
  test("resource series are kept apart", () => {
    expect(
      [
        "proc.rss_bytes",
        "gpu.0.util",
        "host.mem_used_bytes",
        "loss",
        "processes",
      ].filter(isResourceSeries),
    ).toEqual(["proc.rss_bytes", "gpu.0.util", "host.mem_used_bytes"]);
  });
});
