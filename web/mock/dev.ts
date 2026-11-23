export {};
// `bun run dev:mock`: start the mock server and the Vite dev server pointed at it.
const port = process.env.MOCK_PORT ?? "7799";
const env = {
  ...process.env,
  MOCK_PORT: port,
  CLAUDASH_API: `http://127.0.0.1:${port}`,
};
const mock = Bun.spawn([process.execPath, "run", "mock/server.ts"], {
  env,
  stdout: "inherit",
  stderr: "inherit",
});
await Bun.sleep(400);
const vite = Bun.spawn(
  [process.execPath, "x", "--bun", "vite", ...process.argv.slice(2)],
  { env, stdout: "inherit", stderr: "inherit", stdin: "inherit" },
);
const stop = () => {
  mock.kill();
  vite.kill();
  process.exit(0);
};
process.on("SIGINT", stop);
process.on("SIGTERM", stop);
await Promise.race([mock.exited, vite.exited]);
stop();
