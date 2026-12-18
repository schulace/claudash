// Live-test helper (not part of the adapter): a plugin approval like the one
// enclave-exec raises for ssh/sudo. Plugin approvals reach no agent-event
// stream by themselves, so, like enclave-exec should, it publishes
// approval-requested / approval-resolved on its own stream
// ("claudash-test-approval"), which the claudash plugin subscribes to.
type Api = {
  on: (
    n: string,
    h: (
      e: {
        toolName: string;
        params?: { command?: unknown };
        runId?: string;
        toolCallId?: string;
      },
      ctx: { sessionKey?: string; runId?: string; toolCallId?: string },
    ) => unknown,
  ) => void;
  agent: {
    events: {
      emitAgentEvent: (p: {
        runId: string;
        stream: string;
        data: unknown;
        sessionKey?: string;
      }) => unknown;
    };
  };
};

export default {
  id: "claudash-test-approval",
  name: "claudash test approval",
  register(api: Api) {
    const STREAM = "claudash-test-approval";
    api.on("before_tool_call", (e, ctx) => {
      const cmd = typeof e.params?.command === "string" ? e.params.command : "";
      if (e.toolName !== "exec" || !cmd.includes("NEEDS_APPROVAL"))
        return undefined;
      const runId = e.runId ?? ctx.runId;
      const toolCallId = e.toolCallId ?? ctx.toolCallId;
      const emit = (phase: string, extra: Record<string, unknown> = {}) => {
        try {
          if (runId)
            api.agent.events.emitAgentEvent({
              runId,
              stream: STREAM,
              sessionKey: ctx.sessionKey,
              data: {
                phase,
                toolCallId: toolCallId ?? null,
                command: cmd,
                ...extra,
              },
            });
        } catch {
          // test helper: ignore
        }
      };
      emit("approval-requested");
      return {
        requireApproval: {
          title: "Test approval",
          description: cmd,
          severity: "warning",
          timeoutMs: 120_000,
          onResolution: (decision: string) =>
            emit("approval-resolved", { decision }),
        },
      };
    });
  },
};
