import { useState } from "react";
import { Card } from "../components/ui/card";
import { Input } from "../components/ui/input";
import { Label } from "../components/ui/label";
import { Button } from "../components/ui/button";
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
      <Card className="w-full max-w-sm gap-0 p-5">
        <form onSubmit={(e) => void submit(e)}>
          <h1 className="m-0 mb-1 text-lg font-semibold">claudash</h1>
          <p className="mt-0 text-sm text-subtext1">
            Enter the UI token from the server's config (or the one it printed
            on first start).
          </p>
          <Label htmlFor="token" className="mb-1 block text-sm">
            UI token
          </Label>
          <Input
            id="token"
            className="mb-3 font-mono"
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
          <Button className="w-full" disabled={busy || !token.trim()}>
            {busy ? "Logging in…" : "Log in"}
          </Button>
        </form>
      </Card>
    </div>
  );
}
