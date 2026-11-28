import { useState } from "react";
import { login } from "../api/http";
import { ClaudashError } from "../api/types";

/** Swap the UI token for the session cookie. The token is never stored by the page. */
function loginError(x: unknown): string {
  if (x instanceof ClaudashError && x.code === "unauthorized")
    return "That token didn't work.";
  if (x instanceof Error) return x.message;
  return String(x);
}

export function Login({ onDone }: { onDone: () => void }) {
  const [token, setToken] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setErr(null);
    try {
      await login(token.trim());
      setToken("");
      onDone();
    } catch (x) {
      setErr(loginError(x));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="flex min-h-dvh items-center justify-center bg-base px-4">
      <form
        onSubmit={(e) => void submit(e)}
        className="w-full max-w-sm rounded-lg border border-surface0 bg-mantle p-5"
      >
        <h1 className="m-0 mb-1 text-lg font-semibold">claudash</h1>
        <p className="mt-0 text-sm text-subtext1">
          Enter the UI token from the server's config (or the one it printed on
          first start).
        </p>
        <label className="mb-1 block text-sm" htmlFor="token">
          UI token
        </label>
        <input
          id="token"
          className="field mb-3 w-full font-mono"
          type="password"
          autoComplete="current-password"
          value={token}
          onChange={(e) => setToken(e.target.value)}
          autoFocus
        />
        {err && (
          <div className="mb-2 text-sm text-red" role="alert">
            {err}
          </div>
        )}
        <button
          className="btn btn-primary w-full"
          disabled={busy || !token.trim()}
        >
          {busy ? "Logging in…" : "Log in"}
        </button>
      </form>
    </div>
  );
}
