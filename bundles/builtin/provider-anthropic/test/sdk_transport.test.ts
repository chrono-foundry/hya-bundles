import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { ProviderRpcServer } from "../src/rpc";
import { randomUUID } from "node:crypto";
import type {
  McpSdkServerConfigWithInstance,
  Options as SdkOptions,
  Query,
  SDKMessage,
  SDKUserMessage,
} from "@anthropic-ai/claude-agent-sdk";
import {
  loadBundleConfig,
  parseBundleConfigToml,
  resolveClaudeExecutable,
  selectTransport,
} from "../src/config";
import {
  buildColdStartUserMessage,
  SdkSessionManager,
  type SdkQueryFn,
} from "../src/transport_sdk";
import type { Message, ProviderEvent, ProviderStreamStartParams } from "../src/types";

const SESSION = "hysec_0123456789abcdefghij";

interface MockMcpTransport {
  sent: unknown[];
  closed: boolean;
  onmessage?: (msg: unknown) => void;
  onclose?: () => void;
  onerror?: (err: Error) => void;
  start: () => Promise<void>;
  send: (msg: unknown) => Promise<void>;
  close: () => Promise<void>;
  request: (method: string, params?: unknown) => Promise<Record<string, unknown>>;
}

function createMockMcpTransport(): MockMcpTransport {
  let nextId = 1;
  const pending = new Map<number, (msg: Record<string, unknown>) => void>();
  const transport: MockMcpTransport = {
    sent: [],
    closed: false,
    async start() {},
    async send(msg: unknown) {
      this.sent.push(msg);
      const rec = msg as Record<string, unknown>;
      if (typeof rec.id === "number" && pending.has(rec.id)) {
        const resolve = pending.get(rec.id)!;
        pending.delete(rec.id);
        resolve(rec);
      }
    },
    async close() {
      this.closed = true;
      this.onclose?.();
    },
    request(method: string, params?: unknown) {
      const id = nextId++;
      return new Promise((resolve) => {
        pending.set(id, resolve);
        this.onmessage?.({ jsonrpc: "2.0", id, method, params });
      });
    },
  };
  return transport;
}

function createMockQueryHandle(
  generator: AsyncGenerator<SDKMessage, void>,
  extras: {
    models?: Awaited<ReturnType<Query["supportedModels"]>>;
    account?: Awaited<ReturnType<Query["accountInfo"]>>;
    onClose?: () => void;
  } = {},
): Query {
  const handle = {
    [Symbol.asyncIterator]: () => generator,
    next: (...args: [] | [unknown]) => generator.next(...args),
    return: (val: void) => generator.return(val),
    throw: (err: unknown) => generator.throw(err),
    close: () => {
      extras.onClose?.();
      void generator.return(undefined);
    },
    supportedModels: async () => extras.models ?? [],
    accountInfo: async () => extras.account ?? {},
  };
  return handle as unknown as Query;
}

function sdkParams(overrides: Partial<ProviderStreamStartParams> = {}): ProviderStreamStartParams {
  return {
    stream_id: randomUUID(),
    kind: "anthropic",
    provider_id: "anthropic",
    base_url: "https://api.anthropic.com/v1",
    credential: null,
    session: SESSION,
    message: randomUUID(),
    model: "claude-opus-4-6",
    system: "You are Hya.",
    messages: [
      {
        role: "user",
        id: randomUUID(),
        parts: [{ type: "text", id: randomUUID(), text: "Read proof.txt" }],
      },
    ],
    tools: [
      {
        name: "read",
        description: "Read a local file",
        input_schema: {
          type: "object",
          properties: {
            path: { type: "string", description: "Path to read" },
          },
          required: ["path"],
          additionalProperties: false,
        },
      },
    ],
    reasoning_effort: "high",
    images: true,
    prompt_cache: true,
    ...overrides,
  };
}

describe("Config, transport selection, and Claude executable resolution", () => {
  test("parses TOML bundle config and selects transport accurately", () => {
    const cfg = parseBundleConfigToml(`
      # comment
      transport = "sdk" # inline comment
      claude_executable = "/opt/bin/claude"
    `);
    expect(cfg).toEqual({ transport: "sdk", claude_executable: "/opt/bin/claude" });

    // Default URL + no credential -> sdk
    expect(
      selectTransport({
        kind: "anthropic",
        baseUrl: "https://api.anthropic.com/v1",
        hasCredential: false,
      }),
    ).toBe("sdk");
    expect(
      selectTransport({
        kind: "anthropic",
        baseUrl: "https://api.anthropic.com",
        hasCredential: false,
      }),
    ).toBe("sdk");

    // API key or custom base_url -> messages
    expect(
      selectTransport({
        kind: "anthropic",
        baseUrl: "https://api.anthropic.com/v1",
        hasCredential: true,
      }),
    ).toBe("messages");
    expect(
      selectTransport({
        kind: "anthropic",
        baseUrl: "http://127.0.0.1:8080/anthropic/v1",
        hasCredential: false,
      }),
    ).toBe("messages");

    // Explicit alias or config override -> sdk
    expect(
      selectTransport({
        kind: "claude-sdk",
        baseUrl: "https://api.anthropic.com/v1",
        hasCredential: true,
      }),
    ).toBe("sdk");
    expect(
      selectTransport({
        kind: "anthropic-sdk",
        baseUrl: "http://127.0.0.1:8080/v1",
        hasCredential: true,
      }),
    ).toBe("sdk");
    expect(
      selectTransport({
        kind: "anthropic",
        baseUrl: "https://api.anthropic.com/v1",
        hasCredential: true,
        config: { transport: "sdk" },
      }),
    ).toBe("sdk");
    expect(
      selectTransport({
        kind: "anthropic",
        baseUrl: "https://api.anthropic.com/v1",
        hasCredential: false,
        config: { transport: "messages" },
      }),
    ).toBe("messages");
  });

  test("resolves claude executable with precedence: config > env > PATH", () => {
    const exists = (p: string) => p.startsWith("/valid/");
    expect(
      resolveClaudeExecutable(
        { transport: "auto", claude_executable: "/valid/from-config" },
        {
          env: { CLAUDE_CODE_EXECUTABLE: "/valid/from-env" },
          which: () => "/valid/from-path",
          exists,
        },
      ),
    ).toBe("/valid/from-config");

    expect(
      resolveClaudeExecutable(
        { transport: "auto", claude_executable: "/missing/claude" },
        {
          env: { CLAUDE_CODE_EXECUTABLE: "/valid/from-env" },
          which: () => "/valid/from-path",
          exists,
        },
      ),
    ).toBe("/valid/from-env");

    expect(
      resolveClaudeExecutable(
        { transport: "auto" },
        { env: {}, which: () => "/valid/from-path", exists },
      ),
    ).toBe("/valid/from-path");
  });
});

describe("Claude Agent SDK transport (mock SDK)", () => {
  test("passes hardened SDK options, serves raw JSON Schema MCP tools/list, and bridges multi-round deferred tools/call", async () => {
    let capturedOptions: SdkOptions | undefined;
    let queryStartCount = 0;
    let queryClosed = false;
    let mcpToolsListResult: Record<string, unknown> | undefined;
    let mcpCallResultFromRound2: Record<string, unknown> | undefined;
    const receivedPrompts: SDKUserMessage[] = [];

    const mockQuery: SdkQueryFn = ({ prompt, options }) => {
      queryStartCount++;
      capturedOptions = options;
      const mcpConfig = options?.mcpServers?.hya as McpSdkServerConfigWithInstance;
      const transport = createMockMcpTransport();

      async function* run(): AsyncGenerator<SDKMessage, void> {
        // Connect in-process MCP server and exercise initialize + tools/list.
        await mcpConfig.instance.connect(transport as unknown as Parameters<typeof mcpConfig.instance.connect>[0]);
        const initResp = await transport.request("initialize", { protocolVersion: "2025-11-25" });
        expect((initResp.result as Record<string, unknown>).serverInfo).toEqual({
          name: "hya",
          version: "0.3.0",
        });
        mcpToolsListResult = await transport.request("tools/list");

        const iter = (prompt as AsyncIterable<SDKUserMessage>)[Symbol.asyncIterator]();
        const firstUser = await iter.next();
        if (!firstUser.done) receivedPrompts.push(firstUser.value);

        // Round 1: stream thinking + mcp__hya__read tool_use.
        yield {
          type: "stream_event",
          event: { type: "message_start", message: { usage: { input_tokens: 20 } } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "content_block_start", index: 0, content_block: { type: "thinking" } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "need file" } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "content_block_delta", index: 0, delta: { type: "signature_delta", signature: "sig_sdk" } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "content_block_stop", index: 0 },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: {
            type: "content_block_start",
            index: 1,
            content_block: { type: "tool_use", id: "toolu_sdk_1", name: "mcp__hya__read" },
          },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: {
            type: "content_block_delta",
            index: 1,
            delta: { type: "input_json_delta", partial_json: '{"path":"proof.txt"}' },
          },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "content_block_stop", index: 1 },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "message_delta", delta: { stop_reason: "tool_use" }, usage: { output_tokens: 9 } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "message_stop" },
        } as unknown as SDKMessage;

        // Claude Code now calls our in-process MCP server and awaits Hya's host tool execution!
        mcpCallResultFromRound2 = await transport.request("tools/call", {
          name: "read",
          arguments: { path: "proof.txt" },
          _meta: { "claudecode/toolUseId": "toolu_sdk_1" },
        });

        // Round 2: after Hya resolves the deferred MCP promise, Claude streams the final answer.
        yield {
          type: "stream_event",
          event: { type: "message_start", message: { usage: { input_tokens: 55 } } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "content_block_start", index: 0, content_block: { type: "text" } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "File says: hello" } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "content_block_stop", index: 0 },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 7 } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "message_stop" },
        } as unknown as SDKMessage;
        yield {
          type: "result",
          subtype: "success",
          is_error: false,
          result: "File says: hello",
        } as unknown as SDKMessage;

        // Turn 2: await next user prompt pushed into the SAME Query's input channel!
        const secondUser = await iter.next();
        if (!secondUser.done) {
          receivedPrompts.push(secondUser.value);
          yield {
            type: "stream_event",
            event: { type: "content_block_start", index: 0, content_block: { type: "text" } },
          } as unknown as SDKMessage;
          yield {
            type: "stream_event",
            event: { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Turn 2 reply" } },
          } as unknown as SDKMessage;
          yield {
            type: "stream_event",
            event: { type: "content_block_stop", index: 0 },
          } as unknown as SDKMessage;
          yield {
            type: "stream_event",
            event: { type: "message_delta", delta: { stop_reason: "end_turn" } },
          } as unknown as SDKMessage;
          yield {
            type: "stream_event",
            event: { type: "message_stop" },
          } as unknown as SDKMessage;
          yield {
            type: "result",
            subtype: "success",
            is_error: false,
            result: "Turn 2 reply",
          } as unknown as SDKMessage;
        }
      }

      return createMockQueryHandle(run(), {
        onClose: () => {
          queryClosed = true;
        },
      });
    };

    const manager = new SdkSessionManager({
      queryFn: mockQuery,
      executableDeps: { which: () => "/usr/local/bin/claude", exists: () => true },
    });

    const round1Params = sdkParams();
    const round1Events: ProviderEvent[] = [];
    await manager.stream(
      round1Params,
      { transport: "sdk" },
      (evs) => {
        round1Events.push(...evs);
      },
      new AbortController().signal,
    );

    // Assert hardened options passed to query().
    expect(capturedOptions?.tools).toEqual([]);
    expect(capturedOptions?.allowedTools).toEqual(["mcp__hya__*"]);
    expect(capturedOptions?.settingSources).toEqual([]);
    expect(capturedOptions?.strictMcpConfig).toBe(true);
    expect(capturedOptions?.persistSession).toBe(false);
    expect(capturedOptions?.verbatimPrompts).toBe(true);
    expect(capturedOptions?.includePartialMessages).toBe(true);
    expect(capturedOptions?.pathToClaudeCodeExecutable).toBe("/usr/local/bin/claude");
    expect(capturedOptions?.systemPrompt).toEqual({
      type: "custom",
      prompt: "You are Hya.",
      snapshot: false,
    });
    expect(capturedOptions?.thinking).toEqual({ type: "adaptive", display: "summarized" });
    expect(capturedOptions?.effort).toBe("high");

    // Assert raw JSON Schema passed verbatim with alwaysLoad meta.
    const listedTools = (mcpToolsListResult?.result as { tools: Array<Record<string, unknown>> }).tools;
    expect(listedTools).toEqual([
      {
        name: "read",
        description: "Read a local file",
        inputSchema: round1Params.tools[0].input_schema,
        _meta: { "anthropic/alwaysLoad": true },
      },
    ]);

    // Assert round 1 stripped `mcp__hya__` prefix and ended with tool_calls while keeping Query alive.
    const callEv = round1Events.find(
      (e): e is Extract<ProviderEvent, { type: "tool_call_requested" }> => e.type === "tool_call_requested",
    )!;
    expect(callEv.name).toBe("read");
    expect(callEv.input).toEqual({ path: "proof.txt" });
    expect(callEv.provider_data).toEqual({ call_id: "toolu_sdk_1" });
    expect(queryClosed).toBe(false);
    expect(queryStartCount).toBe(1);

    // Round 2: Hya delivers completed tool result with an attached PNG image.
    const round2Messages: Message[] = [
      ...round1Params.messages,
      {
        role: "assistant",
        id: round1Params.message,
        agent: "build",
        model: round1Params.model,
        last_step_start: 0,
        parts: [
          {
            type: "tool",
            id: callEv.part,
            call_id: callEv.call,
            name: "read",
            provider_data: callEv.provider_data,
            state: {
              phase: "completed",
              input: { path: "proof.txt" },
              output: {
                output: "hello from host tool",
                attachments: [{ mime: "image/png", url: "data:image/png;base64,iVBORw0KGgo=" }],
              },
              time_ms: 4,
            },
          },
        ],
      },
    ];
    const round2Events: ProviderEvent[] = [];
    const round2MsgId = randomUUID();
    await manager.stream(
      sdkParams({ message: round2MsgId, messages: round2Messages }),
      { transport: "sdk" },
      (evs) => {
        round2Events.push(...evs);
      },
      new AbortController().signal,
    );

    // Same Query reused! Deferred MCP call received exact text + base64 image.
    expect(queryStartCount).toBe(1);
    expect(mcpCallResultFromRound2?.result).toEqual({
      content: [
        { type: "text", text: "hello from host tool" },
        { type: "image", mimeType: "image/png", data: "iVBORw0KGgo=" },
      ],
      isError: false,
    });
    expect(round2Events.some((e) => e.type === "text_delta" && e.delta === "File says: hello")).toBe(true);

    // Turn 2: follow-up user turn reuses SAME Query via AsyncInputQueue!
    const turn2Messages: Message[] = [
      ...round2Messages,
      {
        role: "assistant",
        id: round2MsgId,
        agent: "build",
        model: round1Params.model,
        parts: [{ type: "text", id: randomUUID(), text: "File says: hello" }],
      },
      {
        role: "user",
        id: randomUUID(),
        parts: [{ type: "text", id: randomUUID(), text: "Follow up question" }],
      },
    ];
    const turn2Events: ProviderEvent[] = [];
    await manager.stream(
      sdkParams({ message: randomUUID(), messages: turn2Messages }),
      { transport: "sdk" },
      (evs) => {
        turn2Events.push(...evs);
      },
      new AbortController().signal,
    );
    expect(queryStartCount).toBe(1);
    expect(receivedPrompts.length).toBe(2);
    expect(receivedPrompts[1].message.content).toBe("Follow up question");
    expect(turn2Events.some((e) => e.type === "text_delta" && e.delta === "Turn 2 reply")).toBe(true);

    manager.closeAll();
    expect(queryClosed).toBe(true);
    expect(manager.activeSessionCount).toBe(0);
  });

  test("cold-resume, compaction, and model switch close stale Query and replay structured conversation_history", async () => {
    const prompts: SDKUserMessage[] = [];
    let closedCount = 0;

    const mockQuery: SdkQueryFn = ({ prompt }) => {
      async function* run(): AsyncGenerator<SDKMessage, void> {
        const iter = (prompt as AsyncIterable<SDKUserMessage>)[Symbol.asyncIterator]();
        const first = await iter.next();
        if (!first.done) prompts.push(first.value);
        yield {
          type: "stream_event",
          event: { type: "content_block_start", index: 0, content_block: { type: "text" } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "ok" } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "content_block_stop", index: 0 },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "message_delta", delta: { stop_reason: "end_turn" } },
        } as unknown as SDKMessage;
        yield {
          type: "stream_event",
          event: { type: "message_stop" },
        } as unknown as SDKMessage;
        yield {
          type: "result",
          subtype: "success",
          is_error: false,
          result: "ok",
        } as unknown as SDKMessage;
      }
      return createMockQueryHandle(run(), { onClose: () => closedCount++ });
    };

    const manager = new SdkSessionManager({
      queryFn: mockQuery,
      executableDeps: { which: () => "/usr/bin/claude", exists: () => true },
    });

    await manager.stream(sdkParams({ model: "claude-opus-4-6" }), { transport: "sdk" }, () => {}, new AbortController().signal);
    expect(closedCount).toBe(0);

    // Compacted history + image on latest user message + model switch forces fresh Query.
    const compactedMessages: Message[] = [
      { role: "system", id: randomUUID(), content: "HYA_COMPACTED_CONTEXT\nsummary of earlier work" },
      {
        role: "user",
        id: randomUUID(),
        parts: [
          { type: "text", id: randomUUID(), text: "continue with this image" },
          { type: "media", id: randomUUID(), media_type: "image/png", data: "data:image/png;base64,aGVsbG8=" },
        ],
      },
    ];
    await manager.stream(
      sdkParams({ model: "claude-sonnet-4-6", messages: compactedMessages }),
      { transport: "sdk" },
      () => {},
      new AbortController().signal,
    );
    expect(closedCount).toBe(1);
    expect(prompts.length).toBe(2);
    const content = prompts[1].message.content as unknown as Array<Record<string, unknown>>;
    expect(Array.isArray(content)).toBe(true);
    expect(String(content[0].text)).toContain("<conversation_history>");
    expect(String(content[0].text)).toContain("HYA_COMPACTED_CONTEXT");
    expect(content[1]).toEqual({ type: "text", text: "continue with this image" });
    expect(content[2]).toEqual({
      type: "image",
      source: { type: "base64", media_type: "image/png", data: "aGVsbG8=" },
    });

    // Direct helper check for tool call/result history formatting.
    const cold = buildColdStartUserMessage(compactedMessages, SESSION, true);
    expect(Array.isArray(cold.message.content)).toBe(true);
    manager.closeAll();
  });

  test("cancellation closes Query cleanly without leaking sessions", async () => {
    let closed = false;
    const mockQuery: SdkQueryFn = () => {
      async function* neverEnding(): AsyncGenerator<SDKMessage, void> {
        await new Promise(() => {});
      }
      return createMockQueryHandle(neverEnding(), {
        onClose: () => {
          closed = true;
        },
      });
    };

    const manager = new SdkSessionManager({
      queryFn: mockQuery,
      executableDeps: { which: () => "/usr/bin/claude", exists: () => true },
    });

    const controller = new AbortController();
    const p = manager.stream(sdkParams(), { transport: "sdk" }, () => {}, controller.signal);
    setTimeout(() => controller.abort(), 15);
    await expect(p).rejects.toThrow(/cancelled/);
    expect(closed).toBe(true);
    expect(manager.activeSessionCount).toBe(0);
  });

  test("discoverModels maps supportedModels + accountInfo and surfaces auth_required when missing CLI or unsigned in", async () => {
    const signedInManager = new SdkSessionManager({
      queryFn: () =>
        createMockQueryHandle((async function* () {})(), {
          models: [
            {
              value: "opus",
              resolvedModel: "claude-opus-4-6",
              displayName: "Claude Opus 4.6",
              description: "Flagship",
              supportsEffort: true,
              supportedEffortLevels: ["low", "medium", "high", "xhigh", "max"],
              supportsAdaptiveThinking: true,
            },
          ],
          account: { email: "dev@example.com", subscriptionType: "max" },
        }),
      executableDeps: { which: () => "/usr/bin/claude", exists: () => true },
    });

    const ok = await signedInManager.discoverModels(
      { kind: "anthropic", provider_id: "anthropic", base_url: "https://api.anthropic.com/v1" },
      { transport: "sdk" },
    );
    expect(ok).toEqual({
      auth: "credentialed",
      models: [
        {
          id: "claude-opus-4-6",
          display_name: "Claude Opus 4.6",
          reasoning_default: "medium",
          reasoning_variants: ["low", "medium", "high", "xhigh", "max"],
          tools: true,
          image_input: true,
        },
      ],
      error: null,
    });

    const unsignedManager = new SdkSessionManager({
      queryFn: () =>
        createMockQueryHandle((async function* () {})(), {
          models: [],
          account: {},
        }),
      executableDeps: { which: () => "/usr/bin/claude", exists: () => true },
    });
    const unsigned = await unsignedManager.discoverModels(
      { kind: "anthropic", provider_id: "anthropic", base_url: "https://api.anthropic.com/v1" },
      { transport: "sdk" },
    );
    expect(unsigned.auth).toBe("auth_required");
    expect(unsigned.error).toBeNull();

    const missingCliManager = new SdkSessionManager({
      queryFn: () => createMockQueryHandle((async function* () {})()),
      executableDeps: { env: {}, which: () => null, exists: () => false },
    });
    const missing = await missingCliManager.discoverModels(
      { kind: "anthropic", provider_id: "anthropic", base_url: "https://api.anthropic.com/v1" },
      { transport: "sdk" },
    );
    expect(missing.auth).toBe("auth_required");
    expect(missing.error?.kind).toBe("transport");
    expect(missing.error?.message).toContain("claude auth login");
  });
});

test("host config file takes precedence and explicit config errors reach RPC callers", async () => {
  const dir = mkdtempSync(join(import.meta.dir, "config-"));
  const file = join(dir, "inline.toml");
  const legacy = join(dir, "project.toml");
  const env = { HYA_BUNDLE_CONFIG_FILE: file, HYA_BUNDLE_CONFIG_PATH: legacy };
  try {
    writeFileSync(legacy, 'transport = "messages"');
    writeFileSync(file, 'transport = "sdk"');
    expect(loadBundleConfig(env).transport).toBe("sdk");
    expect(loadBundleConfig({ HYA_BUNDLE_CONFIG_PATH: legacy }).transport).toBe("messages");
    for (const content of ['transport = "unknown"', 'transport = "sdk', 'claude_executable = 3']) {
      writeFileSync(file, content);
      expect(() => loadBundleConfig(env)).toThrow("configuration");
    }
    rmSync(file);
    expect(() => loadBundleConfig({ HYA_BUNDLE_CONFIG_PATH: file })).toThrow("configuration");
    const frames: unknown[] = [];
    const server = new ProviderRpcServer({
      loadConfig: () => loadBundleConfig(env), write: frame => { frames.push(frame); },
    });
    for (const method of ["provider/models", "provider/stream_start"]) {
      await server.handleMessage({ jsonrpc: "2.0", id: method, method, params: sdkParams() });
      expect(frames.at(-1)).toMatchObject({ id: method, error: { code: -32603 } });
    }
  } finally {
    rmSync(dir, { recursive: true });
  }
});

test("credentialed SDK alias selects SDK for discovery and streaming, rekeys on rotation", async () => {
  const keys: (string | undefined)[] = [];
  let closed = 0;
  let ended = Promise.withResolvers<unknown>();
  const server = new ProviderRpcServer({
    loadConfig: () => ({ transport: "auto" }),
    sdkDeps: {
      executableDeps: { which: () => "/fixture/claude" },
      queryFn: ({ options }) => {
        keys.push(options?.env?.ANTHROPIC_API_KEY);
        async function* run() {
          yield { type: "result", subtype: "success", result: "ok" } as SDKMessage;
        }
        return createMockQueryHandle(run(), { onClose: () => closed++ });
      },
    },
    write(frame) {
      const msg = frame as { method?: string; params?: { error: unknown } };
      if (msg.method === "provider/stream_end") ended.resolve(msg.params?.error);
    },
  });
  const params = sdkParams({ kind: "claude-sdk", credential: { token: "first", account_id: "a" } });
  try {
    await server.handleMessage({ jsonrpc: "2.0", id: 1, method: "provider/models", params });
    expect(keys).toEqual(["first"]);
    for (const [token, account] of [["first", "a"], ["second", "a"], ["second", "b"]]) {
      params.credential = { token, account_id: account };
      ended = Promise.withResolvers<unknown>();
      await server.handleMessage({ jsonrpc: "2.0", id: 2, method: "provider/stream_start", params });
      expect(await ended.promise).toBeNull();
      params.messages.push({ role: "assistant", id: params.message, model: params.model, agent: "build", parts: [] },
        ...sdkParams().messages);
      params.message = randomUUID();
    }
    expect(keys).toEqual(["first", "first", "second", "second"]);
    expect(closed).toBe(3);
  } finally {
    server.shutdownAll();
  }
});
