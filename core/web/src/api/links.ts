// The session-link allowlist (`[links] allowed_hosts` plus hosts added
// from the UI), watched once for the whole app.
import { useCallback } from "react";
import { useCommand, useWatch } from "./hooks";

const EMPTY: readonly string[] = [];

/** The allowed hosts (empty until the server answers). */
export function useLinkHosts(): readonly string[] {
  const w = useWatch({ q: "link_hosts" });
  return w.data?.hosts.map((h) => h.host) ?? EMPTY;
}

/** Allow a host (or stop allowing one added from the UI). */
export function useSetLinkHost() {
  const cmd = useCommand();
  const { run } = cmd;
  const set = useCallback(
    (host: string, allowed: boolean) =>
      run({ cmd: "set_link_host", host, allowed }),
    [run],
  );
  return { set, pending: cmd.pending, error: cmd.error };
}
