import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { BrowserRouter } from "react-router-dom";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import "./index.css";
import { App } from "./App";
import { ViewPrefsProvider } from "./lib/viewprefs";
import { ClientContext } from "./api/hooks";
import { WsClient, defaultWsUrl } from "./api/ws";
import { probeAuth } from "./api/http";

// Same-origin, relative URLs only (works from any host on the LAN).
const client = new WsClient({ url: defaultWsUrl(), probeAuth });
// Ask whether we're logged in before opening the socket, so a logged-out
// browser goes straight to the login page.
void probeAuth().then((r) => {
  if (r === "unauthorized") client.markUnauthorized();
  else client.start();
});
// Come back quickly after sleep / network changes instead of waiting out the backoff.
window.addEventListener("online", () => client.reconnectNow());
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible") client.reconnectNow();
});

// Links are never dragged anywhere.
document.addEventListener("dragstart", (e) => {
  if ((e.target as Element).closest?.("a[href]")) e.preventDefault();
});

const queryClient = new QueryClient({
  defaultOptions: {
    queries: { retry: 1, refetchOnWindowFocus: false, staleTime: 10_000 },
  },
});

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <ClientContext.Provider value={client}>
        <BrowserRouter>
          <ViewPrefsProvider>
            <App />
          </ViewPrefsProvider>
        </BrowserRouter>
      </ClientContext.Provider>
    </QueryClientProvider>
  </StrictMode>,
);
