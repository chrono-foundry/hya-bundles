import { describe, expect, test } from "bun:test";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { join } from "node:path";

const BUNDLE_ROOT = join(import.meta.dir, "..");
const SESSION = "hysec_0123456789abcdefghij";
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

class StdioRpcClient {
  private readonly proc: ReturnType<typeof Bun.spawn>;
  private readonly reader: { read(): Promise<{ value?: Uint8Array; done: boolean }> };
  private readonly utf8 = new TextDecoder();
  private buffer = "";
  private readonly queue: Record<string, unknown>[] = [];
  private readonly waiters: Array<(frame: Record<string, unknown>) => void> = [];

  constructor(entrypoint: string) {
    this.proc = Bun.spawn(["bun", "run", entrypoint], {
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
      env: { ...process.env, HYA_BUNDLE_CONFIG_FILE: undefined, HYA_BUNDLE_CONFIG_PATH: undefined, XDG_CONFIG_HOME: "/nonexistent" },
    });
    this.reader = (this.proc.stdout as ReadableStream<Uint8Array>).getReader();
    void this.pump();
  }

  private async pump(): Promise<void> {
    try {
      while (true) {
        const { value, done } = await this.reader.read();
        if (done) break;
        this.buffer += this.utf8.decode(value, { stream: true });
        let nl = this.buffer.indexOf("\n");
        while (nl !== -1) {
          const line = this.buffer.slice(0, nl).trim();
          this.buffer = this.buffer.slice(nl + 1);
          if (line.length > 0) {
            const parsed = JSON.parse(line) as Record<string, unknown>;
            const waiter = this.waiters.shift();
            if (waiter) waiter(parsed);
            else this.queue.push(parsed);
          }
          nl = this.buffer.indexOf("\n");
        }
      }
    } catch {
      // process closed
    }
  }

  send(frame: unknown): void {
    const stdin = this.proc.stdin as { write: (data: string) => void };
    stdin.write(`${JSON.stringify(frame)}\n`);
  }

  nextFrame(timeoutMs = 5000): Promise<Record<string, unknown>> {
    if (this.queue.length > 0) {
      return Promise.resolve(this.queue.shift()!);
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("Timed out waiting for JSON-RPC frame")), timeoutMs);
      this.waiters.push((frame) => {
        clearTimeout(timer);
        resolve(frame);
      });
    });
  }

  async waitForExit(): Promise<number> {
    return await this.proc.exited;
  }

  kill(): void {
    try {
      this.proc.kill();
    } catch {
      // ignore
    }
  }
}

async function runStdioRoundTrip(entrypoint: string): Promise<void> {
  let releaseHangingStream: (() => void) | undefined;
  const discoveryStarted = Promise.withResolvers<void>();
  const releaseDiscovery = Promise.withResolvers<Response>();
  const mockServer = Bun.serve({
    port: 0,
    fetch(req) {
      const url = new URL(req.url);
      if (url.pathname === "/slow/models") {
        discoveryStarted.resolve();
        return releaseDiscovery.promise;
      }
      if (url.pathname === "/v1/models") {
        return Response.json({
          data: [{ id: "claude-opus-4-6", display_name: "Claude Opus 4.6" }],
          has_more: false,
        });
      }
      if (url.pathname === "/v1/messages") {
        const hang = req.headers.get("x-test-hang") === "1";
        if (hang) {
          const stream = new ReadableStream<Uint8Array>({
            start(controller) {
              controller.enqueue(
                new TextEncoder().encode(
                  `data: {"type":"message_start","message":{}}\r\n\r\n` +
                    `data: {"type":"content_block_start","index":0,"content_block":{"type":"text"}}\r\n\r\n` +
                    `data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"wait"}}\r\n\r\n`,
                ),
              );
              releaseHangingStream = () => {
                try {
                  controller.close();
                } catch {
                  // ignore
                }
              };
            },
          });
          return new Response(stream, {
            status: 200,
            headers: { "content-type": "text/event-stream" },
          });
        }
        const sse = [
          `data: {"type":"message_start","message":{"usage":{"input_tokens":11}}}`,
          `data: {"type":"content_block_start","index":0,"content_block":{"type":"text"}}`,
          `data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello from stdio"}}`,
          `data: {"type":"content_block_stop","index":0}`,
          `data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}`,
          `data: {"type":"message_stop"}`,
        ]
          .map((f) => `${f}\r\n\r\n`)
          .join("");
        return new Response(sse, {
          status: 200,
          headers: { "content-type": "text/event-stream" },
        });
      }
      return new Response("not found", { status: 404 });
    },
  });

  const client = new StdioRpcClient(entrypoint);
  try {
    // 1. initialize
    client.send({
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: { protocol_version: 1, host: { name: "hya-test", version: "0.0.0" } },
    });
    const init = await client.nextFrame();
    expect(init.id).toBe(1);
    expect(init.result).toEqual({
      protocol_version: 1,
      plugin: { id: "provider-anthropic", version: "0.3.0", kind: "bun" },
      hooks: [],
      tools: [],
      providers: [
        {
          kind: "anthropic",
          aliases: ["claude-sdk", "anthropic-sdk"],
          description: "Anthropic Messages & Claude Agent SDK",
          min_output_tokens: 1,
          prompt_cache: true,
          tool_images: true,
          reasoning_replay: "signed_current_turn",
          reasoning_variant_labels: ["low", "medium", "high", "xhigh", "max"],
          supports_subscription_auth: true,
        },
      ],
    });

    // 2. provider/models
    const baseUrl = `http://127.0.0.1:${mockServer.port}/v1`;
    client.send({
      jsonrpc: "2.0",
      id: 2,
      method: "provider/models",
      params: {
        kind: "anthropic",
        provider_id: "anthropic",
        base_url: baseUrl,
        credential: { token: "fixture-key", account_id: null },
        headers: {},
      },
    });
    const modelsResp = await client.nextFrame();
    expect(modelsResp.id).toBe(2);
    expect(modelsResp.result).toEqual({
      auth: "credentialed",
      models: [{ id: "claude-opus-4-6", display_name: "Claude Opus 4.6" }],
      error: null,
    });

    // 3. provider/stream_start -> immediate { ok: true } + stream_event + stream_end
    const streamId = randomUUID();
    const messageId = randomUUID();
    client.send({
      jsonrpc: "2.0",
      id: 3,
      method: "provider/stream_start",
      params: {
        stream_id: streamId,
        kind: "anthropic",
        provider_id: "anthropic",
        base_url: baseUrl,
        credential: { token: "fixture-key", account_id: null },
        session: SESSION,
        message: messageId,
        model: "claude-opus-4-6",
        system: "Be concise",
        messages: [
          {
            role: "user",
            id: randomUUID(),
            parts: [{ type: "text", id: randomUUID(), text: "Say hi" }],
          },
        ],
        tools: [],
        images: false,
        prompt_cache: true,
        headers: {},
      },
    });
    const startAck = await client.nextFrame();
    expect(startAck).toEqual({ jsonrpc: "2.0", id: 3, result: { ok: true } });

    const events: Array<Record<string, unknown>> = [];
    let endFrame: Record<string, unknown> | undefined;
    while (!endFrame) {
      const frame = await client.nextFrame();
      if (frame.method === "provider/stream_event") {
        const params = frame.params as { stream_id: string; events: Array<Record<string, unknown>> };
        expect(params.stream_id).toBe(streamId);
        events.push(...params.events);
      } else if (frame.method === "provider/stream_end") {
        endFrame = frame;
      }
    }
    expect(endFrame.params).toEqual({ stream_id: streamId, error: null });
    expect(events.map((e) => e.type)).toEqual([
      "text_start",
      "text_delta",
      "text_end",
      "message_finished",
    ]);
    expect(events[0].session).toBe(SESSION);
    expect(events[0].message).toBe(messageId);
    expect(UUID_RE.test(String(events[0].part))).toBe(true);
    expect(events[1].delta).toBe("Hello from stdio");
    expect(events[3].finish).toBe("stop");
    expect(events[3].role).toBe("assistant");

    // 4. provider/stream_cancel aborts an active stream cleanly.
    const cancelStreamId = randomUUID();
    client.send({
      jsonrpc: "2.0",
      id: 4,
      method: "provider/stream_start",
      params: {
        stream_id: cancelStreamId,
        kind: "anthropic",
        provider_id: "anthropic",
        base_url: baseUrl,
        credential: { token: "fixture-key", account_id: null },
        session: SESSION,
        message: randomUUID(),
        model: "claude-opus-4-6",
        messages: [
          {
            role: "user",
            id: randomUUID(),
            parts: [{ type: "text", id: randomUUID(), text: "hang" }],
          },
        ],
        tools: [],
        headers: { "x-test-hang": "1" },
      },
    });
    expect(await client.nextFrame()).toEqual({ jsonrpc: "2.0", id: 4, result: { ok: true } });
    // Wait for first event from hanging stream, then cancel it.
    const firstHangEv = await client.nextFrame();
    expect(firstHangEv.method).toBe("provider/stream_event");
    client.send({
      jsonrpc: "2.0",
      method: "provider/stream_cancel",
      params: { stream_id: cancelStreamId },
    });
    let cancelEnd: Record<string, unknown> | undefined;
    while (!cancelEnd) {
      const frame = await client.nextFrame();
      if (frame.method === "provider/stream_end") cancelEnd = frame;
    }
    expect((cancelEnd.params as { stream_id: string }).stream_id).toBe(cancelStreamId);
    expect((cancelEnd.params as { error: { kind: string } }).error.kind).toBe("stream_interrupted");

    // Shutdown must acknowledge and exit even with discovery still waiting for headers.
    client.send({ jsonrpc: "2.0", id: 6, method: "provider/models",
      params: { kind: "anthropic", base_url: `http://127.0.0.1:${mockServer.port}/slow` },
    });
    await discoveryStarted.promise;
    client.send({ jsonrpc: "2.0", id: 5, method: "shutdown", params: {} });
    expect(await client.nextFrame()).toEqual({ jsonrpc: "2.0", id: 5, result: {} });
    expect(await client.waitForExit()).toBe(0);
  } finally {
    releaseDiscovery.resolve(Response.json({ data: [] }));
    releaseHangingStream?.();
    client.kill();
    mockServer.stop(true);
  }
}

describe("NDJSON JSON-RPC 2.0 stdio server round-trip", () => {
  test("src/main.ts handles initialize, models, stream_start, stream_cancel, and shutdown", async () => {
    await runStdioRoundTrip(join(BUNDLE_ROOT, "src/main.ts"));
  });

  test("built dist/main.mjs handles initialize, models, stream_start, stream_cancel, and shutdown", async () => {
    const distPath = join(BUNDLE_ROOT, "dist/main.mjs");
    if (!existsSync(distPath)) {
      return;
    }
    await runStdioRoundTrip(distPath);
  });
});
