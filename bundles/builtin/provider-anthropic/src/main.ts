import { createInterface } from "node:readline";
import { ProviderRpcServer } from "./rpc";

function writeStdout(frame: unknown): Promise<void> {
  return new Promise((resolve, reject) => {
    process.stdout.write(`${JSON.stringify(frame)}\n`, (err) => (err ? reject(err) : resolve()));
  });
}

/** Stdout is exclusively NDJSON JSON-RPC 2.0; all diagnostics go to stderr. */
export async function serve(): Promise<void> {
  const server = new ProviderRpcServer({ write: writeStdout });
  const input = createInterface({ input: process.stdin, crlfDelay: Infinity });

  const onSignal = () => {
    server.shutdownAll();
    input.close();
  };
  process.on("SIGTERM", onSignal);
  process.on("SIGINT", onSignal);

  try {
    for await (const line of input) {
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
      const shouldShutdown = await server.handleMessage(parsed);
      if (shouldShutdown) break;
    }
  } finally {
    process.off("SIGTERM", onSignal);
    process.off("SIGINT", onSignal);
    server.shutdownAll();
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
