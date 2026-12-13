// Live-test helper (not part of the adapter): a plugin approval like the one
// enclave-exec raises for ssh/sudo, so the claudash plugin's needs_input path
// can be seen end to end.
export default {
  id: "claudash-test-approval",
  name: "claudash test approval",
  register(api: { on: (n: string, h: (e: { toolName: string; params?: { command?: unknown } }) => unknown) => void }) {
    api.on("before_tool_call", (e) => {
      const cmd = typeof e.params?.command === "string" ? e.params.command : "";
      if (e.toolName !== "exec" || !cmd.includes("NEEDS_APPROVAL")) return undefined;
      return { requireApproval: { title: "Test approval", description: cmd, severity: "warning", timeoutMs: 120_000 } };
    });
  },
};
