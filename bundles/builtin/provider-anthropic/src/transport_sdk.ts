import { createHash } from "node:crypto";
import {
  type AccountInfo,
  type McpSdkServerConfigWithInstance,
  type ModelInfo,
  type Options as SdkOptions,
  type Query,
  query as realSdkQuery,
  type SDKMessage,
  type SDKUserMessage,
} from "@anthropic-ai/claude-agent-sdk";
import { type BundleConfig, type ExecutableResolverDeps, resolveClaudeExecutable } from "./config";
import { AnthropicStreamDecoder } from "./decoder";
import {
  anthropicImageSource,
  bareModelId,
  renderToolResult,
  ToolImageReplay,
  toolInput,
  wireToolCallId,
} from "./media";
import { anthropicBudget, anthropicEffort, usesAnthropicAdaptiveThinking } from "./transport_messages";
import {
  type DiscoveredModelWire,
  type Message,
  type Part,
  ProviderError,
  type ProviderEvent,
  type ProviderModelsParams,
  type ProviderModelsResult,
  type ProviderStreamStartParams,
  type ReasoningEffort,
  type ToolSchema,
} from "./types";

const MCP_SERVER_NAME = "hya";
const MCP_TOOL_TIMEOUT_MS = 3_600_000;
const DEFAULT_IDLE_TTL_MS = 10 * 60 * 1000;

export type SdkQueryFn = (params: {
  prompt: string | AsyncIterable<SDKUserMessage>;
  options?: SdkOptions;
}) => Query;

export interface SdkTransportDeps {
  queryFn?: SdkQueryFn;
  executableDeps?: ExecutableResolverDeps;
  idleTtlMs?: number;
}

interface SdkMcpTransport {
  start(): Promise<void>;
  send(message: unknown): Promise<void>;
  close(): Promise<void>;
  onmessage?: (message: unknown) => void;
  onclose?: () => void;
  onerror?: (error: Error) => void;
}

export interface McpToolCallResult {
  content: Array<
    | { type: "text"; text: string }
    | { type: "image"; data: string; mimeType: string }
  >;
  isError?: boolean;
}

export interface IncomingMcpToolCall {
  name: string;
  args: Record<string, unknown>;
  toolUseId?: string;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * Build a raw-JSON-Schema in-process MCP server (`McpSdkServerConfigWithInstance`)
 * without Zod conversion, so every Hya/MCP tool JSON Schema passes through verbatim
 * with `_meta: { "anthropic/alwaysLoad": true }`.
 */
export function createHyaMcpServer(
  tools: readonly ToolSchema[],
  onToolCall: (call: IncomingMcpToolCall) => Promise<McpToolCallResult>,
  onClose?: () => void,
): McpSdkServerConfigWithInstance {
  const mcpTools = tools.map((t) => ({
    name: t.name,
    description: t.description,
    inputSchema: t.input_schema,
    _meta: { "anthropic/alwaysLoad": true },
  }));

  const instance = {
    async connect(transport: SdkMcpTransport): Promise<void> {
      transport.onclose = () => {
        onClose?.();
      };
      transport.onmessage = (raw: unknown) => {
        if (!isRecord(raw) || typeof raw.method !== "string") return;
        const id = raw.id;
        // Notifications have no id; ignore them without replying.
        if (id === undefined) return;

        const respond = (result: unknown) => {
          void transport.send({ jsonrpc: "2.0", id, result }).catch(() => {});
        };
        const respondError = (code: number, message: string) => {
          void transport.send({ jsonrpc: "2.0", id, error: { code, message } }).catch(() => {});
        };

        switch (raw.method) {
          case "initialize": {
            const params = isRecord(raw.params) ? raw.params : {};
            const protocolVersion =
              typeof params.protocolVersion === "string" ? params.protocolVersion : "2025-11-25";
            respond({
              protocolVersion,
              capabilities: { tools: {} },
              serverInfo: { name: MCP_SERVER_NAME, version: "0.3.0" },
            });
            return;
          }
          case "ping": {
            respond({});
            return;
          }
          case "tools/list": {
            respond({ tools: mcpTools });
            return;
          }
          case "tools/call": {
            const params = isRecord(raw.params) ? raw.params : {};
            const name = typeof params.name === "string" ? params.name : "";
            const args = isRecord(params.arguments) ? params.arguments : {};
            const meta = isRecord(params._meta)
              ? params._meta
              : isRecord(raw._meta)
                ? raw._meta
                : undefined;
            const toolUseId =
              (typeof meta?.["claudecode/toolUseId"] === "string"
                ? meta["claudecode/toolUseId"]
                : undefined) ??
              (typeof meta?.toolUseId === "string" ? meta.toolUseId : undefined);
            onToolCall({ name, args, toolUseId })
              .then((result) => respond(result))
              .catch((err) => {
                respond({
                  content: [
                    {
                      type: "text",
                      text: err instanceof Error ? err.message : String(err),
                    },
                  ],
                  isError: true,
                });
              });
            return;
          }
          default: {
            respondError(-32601, `Method not found: ${raw.method}`);
            return;
          }
        }
      };
      await transport.start();
    },
  };

  return {
    type: "sdk",
    name: MCP_SERVER_NAME,
    timeout: MCP_TOOL_TIMEOUT_MS,
    instance: instance as unknown as McpSdkServerConfigWithInstance["instance"],
  };
}

/**
 * Async push queue feeding `SDKUserMessage` turns into an active `Query`.
 */
class AsyncInputQueue implements AsyncIterable<SDKUserMessage> {
  private readonly items: SDKUserMessage[] = [];
  private readonly waiters: Array<(res: IteratorResult<SDKUserMessage>) => void> = [];
  private closed = false;

  push(item: SDKUserMessage): void {
    if (this.closed) return;
    const waiter = this.waiters.shift();
    if (waiter) {
      waiter({ value: item, done: false });
    } else {
      this.items.push(item);
    }
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    while (this.waiters.length > 0) {
      const waiter = this.waiters.shift();
      waiter?.({ value: undefined, done: true });
    }
  }

  [Symbol.asyncIterator](): AsyncIterator<SDKUserMessage> {
    return {
      next: () => {
        if (this.items.length > 0) {
          return Promise.resolve({ value: this.items.shift()!, done: false });
        }
        if (this.closed) {
          return Promise.resolve({ value: undefined, done: true });
        }
        return new Promise((resolve) => {
          this.waiters.push(resolve);
        });
      },
    };
  }
}

interface PendingMcpCall {
  name: string;
  toolUseId?: string;
  resolve: (result: McpToolCallResult) => void;
  reject: (err: Error) => void;
}

interface BufferedToolResult {
  name: string;
  toolUseId?: string;
  result: McpToolCallResult;
}

/**
 * Race-free rendezvous between Claude Code's in-process MCP `tools/call`
 * invocations and Hya's host-executed tool results delivered on round N+1.
 */
class ToolResultMailbox {
  private readonly waiting: PendingMcpCall[] = [];
  private readonly buffered: BufferedToolResult[] = [];
  private closed = false;

  waitForResult(call: IncomingMcpToolCall): Promise<McpToolCallResult> {
    if (this.closed) {
      return Promise.reject(new Error("SDK session closed"));
    }
    const idx = this.findBufferedIndex(call.name, call.toolUseId);
    if (idx !== -1) {
      const [item] = this.buffered.splice(idx, 1);
      return Promise.resolve(item.result);
    }
    return new Promise<McpToolCallResult>((resolve, reject) => {
      this.waiting.push({
        name: call.name,
        toolUseId: call.toolUseId,
        resolve,
        reject,
      });
    });
  }

  deliverResult(name: string, toolUseId: string | undefined, result: McpToolCallResult): void {
    if (this.closed) return;
    const idx = this.findWaitingIndex(name, toolUseId);
    if (idx !== -1) {
      const [waiter] = this.waiting.splice(idx, 1);
      waiter.resolve(result);
    } else {
      this.buffered.push({ name, toolUseId, result });
    }
  }

  close(reason = "SDK session closed"): void {
    if (this.closed) return;
    this.closed = true;
    this.buffered.length = 0;
    const err = new Error(reason);
    while (this.waiting.length > 0) {
      this.waiting.shift()?.reject(err);
    }
  }

  private findBufferedIndex(name: string, toolUseId?: string): number {
    if (toolUseId) {
      const byId = this.buffered.findIndex((b) => b.toolUseId === toolUseId);
      if (byId !== -1) return byId;
    }
    return this.buffered.findIndex((b) => b.name === name);
  }

  private findWaitingIndex(name: string, toolUseId?: string): number {
    if (toolUseId) {
      const byId = this.waiting.findIndex((w) => w.toolUseId === toolUseId);
      if (byId !== -1) return byId;
    }
    return this.waiting.findIndex((w) => w.name === name);
  }
}

interface ExpectedToolCall {
  callId: string;
  upstreamCallId?: string;
  name: string;
}

interface ActiveSdkSession {
  configHash: string;
  query: Query;
  iterator: AsyncIterator<SDKMessage, void>;
  inputQueue: AsyncInputQueue;
  mailbox: ToolResultMailbox;
  state: "running" | "awaiting_tool_results" | "idle_after_turn";
  /** Message IDs present in the history sent before the last completed round. */
  prefixMessageIds: string[];
  /** Assistant message id emitted by the last round. */
  lastAssistantMessageId: string;
  /** Tool calls requested in the last round (when state === "awaiting_tool_results"). */
  expectedToolCalls: ExpectedToolCall[];
  idleTimer?: ReturnType<typeof setTimeout>;
  close: () => void;
}

function hashSessionConfig(params: ProviderStreamStartParams): string {
  const hash = createHash("sha256");
  hash.update(
    JSON.stringify({
      provider: params.provider_id,
      baseUrl: params.base_url,
      credential: params.credential?.token,
      account: params.credential?.account_id,
      apiKey: process.env.ANTHROPIC_API_KEY,
      authToken: process.env.ANTHROPIC_AUTH_TOKEN,
      oauthToken: process.env.CLAUDE_CODE_OAUTH_TOKEN,
      bedrock: process.env.CLAUDE_CODE_USE_BEDROCK,
      vertex: process.env.CLAUDE_CODE_USE_VERTEX,
      foundry: process.env.CLAUDE_CODE_USE_FOUNDRY,
      model: bareModelId(params.model),
      system: params.system ?? "",
      tools: params.tools,
      reasoning: params.reasoning_effort ?? null,
    }),
  );
  return hash.digest("hex");
}

function buildSdkThinkingOptions(
  model: string,
  effort: ReasoningEffort | null | undefined,
): { thinking?: SdkOptions["thinking"]; effort?: SdkOptions["effort"] } {
  if (!effort) return {};
  if (effort === "off") {
    return { thinking: { type: "disabled" } };
  }
  if (usesAnthropicAdaptiveThinking(model)) {
    const level = anthropicEffort(effort);
    if (!level) return { thinking: { type: "disabled" } };
    return {
      thinking: { type: "adaptive", display: "summarized" },
      effort: level,
    };
  }
  const budgetTokens = anthropicBudget(effort);
  if (budgetTokens === undefined) {
    return { thinking: { type: "disabled" } };
  }
  return {
    thinking: { type: "enabled", budgetTokens, display: "summarized" },
  };
}

function userPartsToContentBlocks(parts: readonly Part[]): Array<Record<string, unknown>> {
  const blocks: Array<Record<string, unknown>> = [];
  for (const part of parts) {
    if (part.type === "text" && part.text.length > 0) {
      blocks.push({ type: "text", text: part.text });
    } else if (part.type === "media") {
      blocks.push({
        type: "image",
        source: anthropicImageSource(part.media_type, part.data),
      });
    }
  }
  return blocks;
}

function renderMessageForHistory(msg: Message, images: ToolImageReplay): string {
  if (msg.role === "system") {
    return msg.content.trim().length > 0 ? `[system]\n${msg.content}` : "";
  }
  if (msg.role === "user") {
    const lines: string[] = [];
    for (const part of msg.parts) {
      if (part.type === "text" && part.text.length > 0) {
        lines.push(part.text);
      } else if (part.type === "media") {
        lines.push(`[attached ${part.media_type}${part.filename ? ` (${part.filename})` : ""}]`);
      }
    }
    return lines.length > 0 ? `[user]\n${lines.join("\n")}` : "";
  }
  const lines: string[] = [];
  for (const part of msg.parts) {
    if (part.type === "text" && part.text.length > 0) {
      lines.push(part.text);
    } else if (part.type === "tool") {
      const inp = JSON.stringify(toolInput(part.state) ?? {});
      const rendered = renderToolResult(part.id, part.state, images);
      lines.push(
        `[tool_call name="${part.name}"] ${inp}\n[tool_result name="${part.name}" is_error=${rendered.isError}]\n${rendered.text}`,
      );
    }
  }
  return lines.length > 0 ? `[assistant]\n${lines.join("\n")}` : "";
}

/**
 * Construct an `SDKUserMessage` for cold-start / resumed / compacted conversations.
 * Preserves native image blocks on the latest user message and serializes prior
 * history (including `HYA_COMPACTED_CONTEXT`, assistant text, and tool call/result
 * pairs) inside `<conversation_history>...</conversation_history>`.
 */
export function buildColdStartUserMessage(
  messages: readonly Message[],
  sessionId: string,
  includeImages: boolean,
): SDKUserMessage {
  const images = new ToolImageReplay(messages, includeImages);

  if (messages.length === 1 && messages[0].role === "user") {
    const blocks = userPartsToContentBlocks(messages[0].parts);
    const content =
      blocks.length === 1 && blocks[0].type === "text"
        ? (blocks[0].text as string)
        : blocks.length > 0
          ? blocks
          : "";
    return {
      type: "user",
      message: { role: "user", content: content as SDKUserMessage["message"]["content"] },
      parent_tool_use_id: null,
      session_id: sessionId,
    };
  }

  const last = messages[messages.length - 1];
  const hasTrailingUser = last?.role === "user";
  const historySlice = hasTrailingUser ? messages.slice(0, -1) : messages;
  const historySegments = historySlice
    .map((m) => renderMessageForHistory(m, images))
    .filter((s) => s.length > 0);

  const blocks: Array<Record<string, unknown>> = [];
  if (historySegments.length > 0) {
    blocks.push({
      type: "text",
      text: `<conversation_history>\n${historySegments.join("\n\n")}\n</conversation_history>`,
    });
  }

  if (hasTrailingUser) {
    blocks.push(...userPartsToContentBlocks(last.parts));
  } else {
    blocks.push({
      type: "text",
      text: "Continue from the conversation history and latest tool results above.",
    });
  }

  const content =
    blocks.length === 1 && blocks[0].type === "text"
      ? (blocks[0].text as string)
      : blocks;

  return {
    type: "user",
    message: { role: "user", content: content as SDKUserMessage["message"]["content"] },
    parent_tool_use_id: null,
    session_id: sessionId,
  };
}

function toMcpToolResult(
  part: Extract<Part, { type: "tool" }>,
  images: ToolImageReplay,
): McpToolCallResult {
  const rendered = renderToolResult(part.id, part.state, images);
  const content: McpToolCallResult["content"] = [];
  if (rendered.text.length > 0 || rendered.images.length === 0) {
    content.push({ type: "text", text: rendered.text });
  }
  for (const img of rendered.images) {
    try {
      const source = anthropicImageSource(img.mime, img.data);
      if (source.type === "base64") {
        content.push({
          type: "image",
          mimeType: source.media_type as string,
          data: source.data as string,
        });
      } else if (source.type === "url") {
        content.push({ type: "text", text: `[image url: ${String(source.url)}]` });
      }
    } catch {
      // ignore invalid image
    }
  }
  return { content, isError: rendered.isError };
}

function checkPrefixMatch(prefixIds: readonly string[], messages: readonly Message[]): boolean {
  if (messages.length < prefixIds.length) return false;
  for (let i = 0; i < prefixIds.length; i++) {
    if (messages[i].id !== prefixIds[i]) return false;
  }
  return true;
}

function nextWithAbort<T>(
  iterator: AsyncIterator<T, void>,
  signal: AbortSignal,
): Promise<IteratorResult<T, void>> {
  if (signal.aborted) {
    return Promise.reject(new ProviderError("stream_interrupted", "stream cancelled"));
  }
  return new Promise<IteratorResult<T, void>>((resolve, reject) => {
    const onAbort = () => {
      reject(new ProviderError("stream_interrupted", "stream cancelled"));
    };
    signal.addEventListener("abort", onAbort, { once: true });
    iterator.next().then(
      (res) => {
        signal.removeEventListener("abort", onAbort);
        resolve(res);
      },
      (err) => {
        signal.removeEventListener("abort", onAbort);
        reject(err);
      },
    );
  });
}

function classifySdkErrorMessage(message: string): ProviderError {
  const lower = message.toLowerCase();
  if (
    lower.includes("not logged in") ||
    lower.includes("authentication") ||
    lower.includes("unauthorized") ||
    lower.includes("login") ||
    lower.includes("invalid api key")
  ) {
    return new ProviderError("http_status", message, { status: 401 });
  }
  if (lower.includes("rate limit") || lower.includes("too many requests") || lower.includes("429")) {
    return new ProviderError("http_status", message, { status: 429 });
  }
  if (lower.includes("overloaded") || lower.includes("529")) {
    return new ProviderError("http_status", message, { status: 529 });
  }
  return new ProviderError("http", message);
}

/**
 * Manages active `@anthropic-ai/claude-agent-sdk` `Query` sessions with
 * two-tier continuity (deferred MCP tool-call bridge + cold-resume fallback),
 * cancellation cleanup, idle TTL eviction, and subscription catalog discovery.
 */
export class SdkSessionManager {
  private readonly sessions = new Map<string, ActiveSdkSession>();
  private readonly queryFn: SdkQueryFn;
  private readonly executableDeps?: ExecutableResolverDeps;
  private readonly idleTtlMs: number;

  constructor(deps?: SdkTransportDeps) {
    this.queryFn = deps?.queryFn ?? realSdkQuery;
    this.executableDeps = deps?.executableDeps;
    this.idleTtlMs = deps?.idleTtlMs ?? DEFAULT_IDLE_TTL_MS;
  }

  get activeSessionCount(): number {
    return this.sessions.size;
  }

  closeSession(sessionId: string): void {
    const existing = this.sessions.get(sessionId);
    if (!existing) return;
    this.sessions.delete(sessionId);
    existing.close();
  }

  closeAll(): void {
    for (const [id, session] of this.sessions.entries()) {
      this.sessions.delete(id);
      session.close();
    }
  }

  private scheduleIdleEviction(sessionId: string, entry: ActiveSdkSession): void {
    if (entry.idleTimer !== undefined) {
      clearTimeout(entry.idleTimer);
    }
    entry.idleTimer = setTimeout(() => {
      if (this.sessions.get(sessionId) === entry) {
        this.closeSession(sessionId);
      }
    }, this.idleTtlMs);
    entry.idleTimer.unref?.();
  }

  private clearIdleEviction(entry: ActiveSdkSession): void {
    if (entry.idleTimer !== undefined) {
      clearTimeout(entry.idleTimer);
      entry.idleTimer = undefined;
    }
  }

  private tryResumeActive(
    params: ProviderStreamStartParams,
    configHash: string,
  ): ActiveSdkSession | undefined {
    const entry = this.sessions.get(params.session);
    if (!entry || entry.configHash !== configHash) return undefined;

    if (entry.state === "awaiting_tool_results") {
      if (!checkPrefixMatch(entry.prefixMessageIds, params.messages)) {
        return undefined;
      }
      // The updated messages must end with the assistant message carrying the tool results.
      const lastMsg = params.messages[params.messages.length - 1];
      if (!lastMsg || lastMsg.role !== "assistant" || lastMsg.id !== entry.lastAssistantMessageId) {
        return undefined;
      }
      const toolPartsByCallId = new Map<string, Extract<Part, { type: "tool" }>>();
      for (const part of lastMsg.parts) {
        if (part.type === "tool") {
          toolPartsByCallId.set(part.call_id, part);
        }
      }
      const matched: Array<{
        expected: ExpectedToolCall;
        part: Extract<Part, { type: "tool" }>;
      }> = [];
      for (const expected of entry.expectedToolCalls) {
        const part = toolPartsByCallId.get(expected.callId);
        if (!part || (part.state.phase !== "completed" && part.state.phase !== "error")) {
          return undefined;
        }
        matched.push({ expected, part });
      }
      const images = new ToolImageReplay(params.messages, Boolean(params.images));
      for (const { expected, part } of matched) {
        const upstreamId =
          expected.upstreamCallId ?? wireToolCallId(part.call_id, part.provider_data, true);
        entry.mailbox.deliverResult(expected.name, upstreamId, toMcpToolResult(part, images));
      }
      entry.expectedToolCalls = [];
      entry.state = "running";
      this.clearIdleEviction(entry);
      return entry;
    }

    if (entry.state === "idle_after_turn") {
      if (!checkPrefixMatch(entry.prefixMessageIds, params.messages)) {
        return undefined;
      }
      const newMessages = params.messages.slice(entry.prefixMessageIds.length);
      if (newMessages.length !== 1 || newMessages[0].role !== "user") {
        return undefined;
      }
      const blocks = userPartsToContentBlocks(newMessages[0].parts);
      const content =
        blocks.length === 1 && blocks[0].type === "text"
          ? (blocks[0].text as string)
          : blocks.length > 0
            ? blocks
            : "";
      entry.inputQueue.push({
        type: "user",
        message: { role: "user", content: content as SDKUserMessage["message"]["content"] },
        parent_tool_use_id: null,
        session_id: params.session,
      });
      entry.state = "running";
      this.clearIdleEviction(entry);
      return entry;
    }

    return undefined;
  }

  private openFreshSession(
    params: ProviderStreamStartParams,
    configHash: string,
    config: BundleConfig,
  ): ActiveSdkSession {
    this.closeSession(params.session);

    const executable = resolveClaudeExecutable(config, this.executableDeps);
    if (!executable) {
      throw new ProviderError(
        "transport",
        "Claude Code CLI not found. Install Claude Code and run `claude auth login`, or set `claude_executable` in ~/.config/hya/bundles/hya/provider-anthropic.toml or CLAUDE_CODE_EXECUTABLE.",
      );
    }

    const inputQueue = new AsyncInputQueue();
    const mailbox = new ToolResultMailbox();
    const mcpServer = createHyaMcpServer(
      params.tools,
      (call) => mailbox.waitForResult(call),
      () => mailbox.close("MCP transport closed"),
    );

    const env: Record<string, string | undefined> = {
      ...process.env,
      MCP_TOOL_TIMEOUT: String(MCP_TOOL_TIMEOUT_MS),
    };
    if (params.credential?.token) {
      env.ANTHROPIC_API_KEY = params.credential.token;
    }

    const thinkingOpts = buildSdkThinkingOptions(params.model, params.reasoning_effort);
    const options: SdkOptions = {
      pathToClaudeCodeExecutable: executable,
      model: bareModelId(params.model),
      tools: [],
      allowedTools: params.tools.length > 0 ? [`mcp__${MCP_SERVER_NAME}__*`] : [],
      settingSources: [],
      strictMcpConfig: true,
      persistSession: false,
      verbatimPrompts: true,
      includePartialMessages: true,
      ...(params.system != null
        ? {
            systemPrompt: {
              type: "custom" as const,
              prompt: params.system,
              snapshot: false as const,
            },
          }
        : {}),
      ...(params.tools.length > 0
        ? { mcpServers: { [MCP_SERVER_NAME]: mcpServer } }
        : {}),
      ...thinkingOpts,
      env,
    };

    const initialMsg = buildColdStartUserMessage(
      params.messages,
      params.session,
      Boolean(params.images),
    );
    inputQueue.push(initialMsg);

    const queryHandle = this.queryFn({ prompt: inputQueue, options });
    const iterator = queryHandle[Symbol.asyncIterator]();

    let closed = false;
    const entry: ActiveSdkSession = {
      configHash,
      query: queryHandle,
      iterator,
      inputQueue,
      mailbox,
      state: "running",
      prefixMessageIds: params.messages.map((m) => m.id),
      lastAssistantMessageId: params.message,
      expectedToolCalls: [],
      close: () => {
        if (closed) return;
        closed = true;
        if (entry.idleTimer !== undefined) {
          clearTimeout(entry.idleTimer);
          entry.idleTimer = undefined;
        }
        mailbox.close("SDK session closed");
        inputQueue.close();
        try {
          queryHandle.close();
        } catch {
          // ignore close errors
        }
      },
    };

    this.sessions.set(params.session, entry);
    return entry;
  }

  async stream(
    params: ProviderStreamStartParams,
    config: BundleConfig,
    emit: (events: ProviderEvent[]) => Promise<void> | void,
    signal: AbortSignal,
  ): Promise<void> {
    const configHash = hashSessionConfig(params);
    let entry = this.tryResumeActive(params, configHash);
    if (!entry) {
      entry = this.openFreshSession(params, configHash, config);
    }

    const decoder = new AnthropicStreamDecoder({
      session: params.session,
      message: params.message,
      reasoningEffort: params.reasoning_effort,
      stripMcpPrefix: true,
    });

    const roundToolCalls: ExpectedToolCall[] = [];
    const onAbort = () => {
      this.closeSession(params.session);
    };
    signal.addEventListener("abort", onAbort, { once: true });

    try {
      while (true) {
        const step = await nextWithAbort(entry.iterator, signal);
        if (step.done) {
          if (!decoder.isFinished) {
            const tail = decoder.finish();
            if (tail.length > 0) await emit(tail);
          }
          this.closeSession(params.session);
          return;
        }

        const msg = step.value;
        if (msg.type === "stream_event") {
          const events = decoder.pushObject(msg.event);
          for (const ev of events) {
            if (ev.type === "tool_call_requested") {
              const upstreamCallId =
                isRecord(ev.provider_data) && typeof ev.provider_data.call_id === "string"
                  ? ev.provider_data.call_id
                  : undefined;
              roundToolCalls.push({
                callId: ev.call,
                upstreamCallId,
                name: ev.name,
              });
            }
          }
          if (events.length > 0) {
            await emit(events);
          }
          if (decoder.isFinished) {
            if (decoder.lastStopReason === "tool_use" || roundToolCalls.length > 0) {
              entry.state = "awaiting_tool_results";
              entry.expectedToolCalls = roundToolCalls;
              entry.lastAssistantMessageId = params.message;
              entry.prefixMessageIds = params.messages.map((m) => m.id);
              this.scheduleIdleEviction(params.session, entry);
              return;
            }
            // Normal end_turn / max_tokens: drain trailing SDK `assistant` + `result`
            // messages for this turn so the next turn starts cleanly.
            await this.drainTurnResult(entry, signal);
            entry.state = "idle_after_turn";
            entry.lastAssistantMessageId = params.message;
            entry.prefixMessageIds = [...params.messages.map((m) => m.id), params.message];
            this.scheduleIdleEviction(params.session, entry);
            return;
          }
        } else if (msg.type === "auth_status" && msg.error) {
          this.closeSession(params.session);
          throw new ProviderError(
            "http_status",
            `Claude subscription authentication required: ${msg.error}`,
            { status: 401 },
          );
        } else if (msg.type === "result") {
          if (msg.is_error || msg.subtype !== "success") {
            const errors =
              "errors" in msg && Array.isArray(msg.errors) && msg.errors.length > 0
                ? msg.errors.join("; ")
                : `Claude Agent SDK error: ${msg.subtype}`;
            this.closeSession(params.session);
            throw classifySdkErrorMessage(errors);
          }
          if (!decoder.isFinished) {
            // Fallback when SDK emits a final result without partial stream events.
            if (typeof msg.result === "string" && msg.result.length > 0) {
              const fallbackEvents = [
                ...decoder.pushObject({
                  type: "content_block_start",
                  index: 0,
                  content_block: { type: "text" },
                }),
                ...decoder.pushObject({
                  type: "content_block_delta",
                  index: 0,
                  delta: { type: "text_delta", text: msg.result },
                }),
                ...decoder.pushObject({ type: "content_block_stop", index: 0 }),
                ...decoder.pushObject({
                  type: "message_delta",
                  delta: { stop_reason: "end_turn" },
                }),
                ...decoder.pushObject({ type: "message_stop" }),
              ];
              if (fallbackEvents.length > 0) await emit(fallbackEvents);
            } else {
              const tail = decoder.finish();
              if (tail.length > 0) await emit(tail);
            }
          }
          entry.state = "idle_after_turn";
          entry.lastAssistantMessageId = params.message;
          entry.prefixMessageIds = [...params.messages.map((m) => m.id), params.message];
          this.scheduleIdleEviction(params.session, entry);
          return;
        }
      }
    } catch (err) {
      this.closeSession(params.session);
      throw err;
    } finally {
      signal.removeEventListener("abort", onAbort);
    }
  }

  private async drainTurnResult(entry: ActiveSdkSession, signal: AbortSignal): Promise<void> {
    while (true) {
      const step = await nextWithAbort(entry.iterator, signal);
      if (step.done) return;
      const msg = step.value;
      if (msg.type === "result") {
        if (msg.is_error || msg.subtype !== "success") {
          const errors =
            "errors" in msg && Array.isArray(msg.errors) && msg.errors.length > 0
              ? msg.errors.join("; ")
              : `Claude Agent SDK error: ${msg.subtype}`;
          throw classifySdkErrorMessage(errors);
        }
        return;
      }
      if (msg.type === "auth_status" && msg.error) {
        throw new ProviderError(
          "http_status",
          `Claude subscription authentication required: ${msg.error}`,
          { status: 401 },
        );
      }
    }
  }

  /**
   * Discover models and subscription auth state via `Query.supportedModels()` + `Query.accountInfo()`.
   */
  async discoverModels(
    params: ProviderModelsParams,
    config: BundleConfig,
    signal?: AbortSignal,
  ): Promise<ProviderModelsResult> {
    const executable = resolveClaudeExecutable(config, this.executableDeps);
    if (!executable) {
      return {
        auth: "auth_required",
        models: [],
        error: {
          kind: "transport",
          message:
            "Claude Code CLI not found. Install Claude Code and run `claude auth login`, or configure `claude_executable` / `CLAUDE_CODE_EXECUTABLE`.",
        },
      };
    }

    const inputQueue = new AsyncInputQueue();
    const env: Record<string, string | undefined> = { ...process.env };
    if (params.credential?.token) {
      env.ANTHROPIC_API_KEY = params.credential.token;
    }

    const queryHandle = this.queryFn({
      prompt: inputQueue,
      options: {
        pathToClaudeCodeExecutable: executable,
        tools: [],
        settingSources: [],
        strictMcpConfig: true,
        persistSession: false,
        env,
      },
    });

    const cancel = () => queryHandle.close();
    signal?.addEventListener("abort", cancel, { once: true });
    try {
      const [rawModels, account] = await Promise.all([
        queryHandle.supportedModels(),
        queryHandle.accountInfo().catch(() => undefined as AccountInfo | undefined),
      ]);

      const signedIn = isAccountSignedIn(account) || Boolean(params.credential?.token);
      const models = mapSdkModels(rawModels);
      return {
        auth: signedIn ? "credentialed" : "auth_required",
        models,
        error: null,
      };
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      const lower = msg.toLowerCase();
      if (
        lower.includes("not logged in") ||
        lower.includes("authentication") ||
        lower.includes("unauthorized") ||
        lower.includes("login")
      ) {
        return {
          auth: "auth_required",
          models: [],
          error: null,
        };
      }
      return {
        auth: "auth_required",
        models: [],
        error: { kind: "transport", message: msg },
      };
    } finally {
      signal?.removeEventListener("abort", cancel);
      inputQueue.close();
      try {
        queryHandle.close();
      } catch {
        // ignore
      }
    }
  }
}

function isAccountSignedIn(account: AccountInfo | undefined): boolean {
  if (!account) return false;
  return Boolean(
    account.email ||
      account.subscriptionType ||
      account.organization ||
      account.tokenSource ||
      account.apiKeySource,
  );
}

function mapSdkModels(items: readonly ModelInfo[]): DiscoveredModelWire[] {
  const out: DiscoveredModelWire[] = [];
  const seen = new Set<string>();
  for (const item of items) {
    const id = (item.resolvedModel || item.value || "").trim();
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const model: DiscoveredModelWire = {
      id,
      tools: true,
      image_input: true,
    };
    if (item.displayName && item.displayName.trim().length > 0) {
      model.display_name = item.displayName.trim();
    }
    if (item.supportedEffortLevels && item.supportedEffortLevels.length > 0) {
      model.reasoning_variants = [...item.supportedEffortLevels];
      if (item.supportedEffortLevels.includes("medium")) {
        model.reasoning_default = "medium";
      }
    }
    out.push(model);
  }
  return out;
}
