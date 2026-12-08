import { createInterface } from "node:readline";
import { ProviderRpcServer, type RpcServerOptions } from "./rpc";

const CONCURRENT_METHODS = new Set([
  "provider/models",
  "provider/oauth_exchange",
  "provider/oauth_refresh",
]);

function writeStdout(frame: unknown): Promise<void> {
  return new Promise((resolve, reject) => {
    process.stdout.write(`${JSON.stringify(frame)}\n`, (err) => (err ? reject(err) : resolve()));
  });
}

/** Stdout is exclusively NDJSON JSON-RPC 2.0; all diagnostics go to stderr. */
export async function serve(opts?: Pick<RpcServerOptions, "oauthOpts">): Promise<void> {
  const server = new ProviderRpcServer({ ...opts, write: writeStdout });
  const input = createInterface({ input: process.stdin, crlfDelay: Infinity });

  const requests = new Set<Promise<void>>();
  let stopping = false;
  const onSignal = () => {
    stopping = true;
    server.shutdownAll();
    input.close();
  };
  process.on("SIGTERM", onSignal);
  process.on("SIGINT", onSignal);

  try {
    for await (const line of input) {
      if (stopping) break;
      if (line.trim().length === 0) continue;
      let parsed: unknown;
      try {
        parsed = JSON.parse(line);
      } catch {
        await writeStdout({
          jsonrpc: "2.0",
          id: null,
          error: { code: -32700, message: "Parse error" },
        });
        continue;
      }
      if (typeof parsed === "object" && parsed !== null && "method" in parsed &&
          typeof parsed.method === "string" && CONCURRENT_METHODS.has(parsed.method)) {
        const task = server.handleMessage(parsed)
          .then(() => {})
          .catch((err: unknown) => {
            console.error("Concurrent RPC failed", err);
            process.exitCode = 1;
            onSignal();
          })
          .finally(() => requests.delete(task));
        requests.add(task);
        continue;
      }
      const shouldShutdown = await server.handleMessage(parsed);
      if (shouldShutdown) {
        stopping = true;
        break;
      }
    }
    // A piped client can close stdin while still waiting for its responses.
    if (!stopping) await Promise.all(requests);
  } finally {
    process.off("SIGTERM", onSignal);
    process.off("SIGINT", onSignal);
    server.shutdownAll();
    await Promise.all(requests);
    await server.flush();
    input.close();
  }
}

if (import.meta.main) {
  serve().catch((err: unknown) => {
    console.error(err instanceof Error ? err.stack || err.message : String(err));
    process.exitCode = 1;
  });
}
