import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { BrowserRouter } from "react-router-dom";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import "./index.css";
import { App } from "./App";
import { ClientContext } from "./api/hooks";
import { WsClient, defaultWsUrl } from "./api/ws";
import { probeAuth } from "./api/http";

const client = new WsClient({ url: defaultWsUrl(), probeAuth });
client.start();
// Come back quickly after sleep / network changes instead of waiting out the backoff.
window.addEventListener("online", () => client.reconnectNow());
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible") client.reconnectNow();
});

const queryClient = new QueryClient({
  defaultOptions: { queries: { retry: 1, refetchOnWindowFocus: false, staleTime: 10_000 } },
});

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <ClientContext.Provider value={client}>
        <BrowserRouter>
          <App />
        </BrowserRouter>
      </ClientContext.Provider>
    </QueryClientProvider>
  </StrictMode>,
);
