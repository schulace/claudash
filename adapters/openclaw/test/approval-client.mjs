// Live-test stand-in for the phone / Control UI: connects to the test gateway
// as an approval-capable operator client (scope operator.approvals, cap
// "approvals"), so a plugin approval has a route and stays pending instead
// of failing at once. Each request is held for HOLD seconds (the dashboard
// should show needs_input meanwhile), then allowed once.
//   node approval-client.mjs <openclaw package dir> <port> <token> [holdSeconds] [lifetimeSeconds]
// Uses OpenClaw's own GatewayClient (openclaw/plugin-sdk/gateway-runtime).
import { pathToFileURL } from "node:url";

const [pkg, port, token, hold = "6", lifetime = "120"] = process.argv.slice(2);
const { GatewayClient } = await import(
  pathToFileURL(`${pkg}/dist/plugin-sdk/gateway-runtime.js`).href
);

const log = (...a) => console.log(new Date().toISOString().slice(11, 23), ...a);
const client = new GatewayClient({
  url: `ws://127.0.0.1:${port}`,
  token,
  clientName: "gateway-client",
  clientDisplayName: "claudash live-test approver",
  mode: "backend",
  caps: ["approvals", "session-scoped-events"],
  scopes: ["operator.approvals", "operator.admin"],
  onHelloOk: () => log("approval client connected"),
  onConnectError: (e) => log("connect error:", e?.message ?? e),
  onEvent: (evt) => {
    if (
      evt.event !== "plugin.approval.requested" &&
      evt.event !== "exec.approval.requested"
    )
      return;
    const p = evt.payload ?? {};
    const id = p.id ?? p.request?.id;
    log(
      `${evt.event} id=${id} title=${JSON.stringify(p.request?.title ?? p.title ?? "")}; holding ${hold}s`,
    );
    const resolveLater = async () => {
      const method = evt.event.startsWith("plugin")
        ? "plugin.approval.resolve"
        : "exec.approval.resolve";
      try {
        await client.request(method, { id, decision: "allow-once" });
        log(`${method} ${id} allow-once: ok`);
      } catch (e) {
        log(`${method} ${id} failed:`, e?.message ?? e);
      }
    };
    setTimeout(
      () => {
        void resolveLater();
      },
      Number(hold) * 1000,
    );
  },
});
client.start();
setTimeout(
  () => {
    client.stop();
    process.exit(0);
  },
  Number(lifetime) * 1000,
);
