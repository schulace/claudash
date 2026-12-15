// Runs in the Control UI. Inside the OpenClaw Mac app, opens the session
// the claudash dashboard asked for (../../src/open.ts). Does nothing in a
// browser tab. Hand-written, not built: OpenClaw only
// serves UI code from a dist/ subdirectory.

/** The Mac app's webview has this message handler; browsers don't. */
const inMacApp = () => Boolean(globalThis.webkit?.messageHandlers?.openclawCommands);

export default {
  id: "claudash",
  activate(host) {
    if (!inMacApp()) return;
    const take = async () => {
      try {
        const target = await host.request("claudash.open.take");
        if (target?.sessionKey) host.sessions.open(target);
      } catch (e) {
        console.warn("[claudash] couldn't open the session", e);
      }
    };
    // On connecting: a request made while the app was closed or offline.
    let connected = false;
    const onConnection = () => {
      const was = connected;
      connected = host.connection.connected;
      if (connected && !was) void take();
    };
    const disposers = [host.onEvent("plugin.claudash.open", () => void take()), host.subscribe(onConnection)];
    onConnection();
    return () => disposers.forEach((d) => d());
  },
};
