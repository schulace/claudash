import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { fileURLToPath } from "node:url";

// Where `/api` (HTTP and WebSocket) is proxied in dev. Point it at the mock
// with CLAUDASH_API=http://127.0.0.1:7799 (what `bun run dev:mock` does).
const target = process.env.CLAUDASH_API ?? "http://127.0.0.1:7700";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) },
  },
  build: { outDir: "dist", emptyOutDir: true, chunkSizeWarningLimit: 800 },
  server: {
    // Loopback only by default (no firewall prompt); HOST=0.0.0.0 to try from the LAN.
    host: process.env.HOST ?? "127.0.0.1",
    port: Number(process.env.PORT ?? 5173),
    proxy: {
      "/api": { target, ws: true, changeOrigin: false },
    },
  },
});
