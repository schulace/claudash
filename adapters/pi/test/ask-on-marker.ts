// Test helper for rpc-smoke.ts: asks for confirmation before any bash
// command containing CLAUDASH_MARKER, and runs it only on a yes.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "bash") return undefined;
    const cmd = String((event.input as { command?: unknown }).command ?? "");
    if (!cmd.includes("CLAUDASH_MARKER")) return undefined;
    const ok = await ctx.ui.confirm("Allow test command?", cmd);
    return ok ? undefined : { block: true, reason: "declined by the test" };
  });
}
