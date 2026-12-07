import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

export type TransportMode = "auto" | "sdk" | "messages";
export type ResolvedTransport = "sdk" | "messages";

export interface BundleConfig {
  transport: TransportMode;
  claude_executable?: string;
}

const DEFAULT_ANTHROPIC_HOSTS = new Set(["api.anthropic.com"]);
const SDK_ALIASES = new Set(["claude-sdk", "anthropic-sdk"]);

/**
 * Resolve the config file path for `hya/provider-anthropic`.
 * Checks `HYA_BUNDLE_CONFIG_FILE`, then `HYA_BUNDLE_CONFIG_PATH`, then `$XDG_CONFIG_HOME/hya/bundles/hya/provider-anthropic.toml`,
 * then `~/.config/hya/bundles/hya/provider-anthropic.toml`.
 */
export function bundleConfigPath(env: Record<string, string | undefined> = process.env): string {
  const explicit = env.HYA_BUNDLE_CONFIG_FILE ?? env.HYA_BUNDLE_CONFIG_PATH;
  if (explicit !== undefined) return explicit;
  const configHome = env.XDG_CONFIG_HOME || join(env.HOME || homedir(), ".config");
  return join(configHome, "hya", "bundles", "hya", "provider-anthropic.toml");
}

/**
 * Parse a flat TOML bundle config file (handling comments and quoted strings).
 */
export function parseBundleConfigToml(raw: string): BundleConfig {
  const fields = Bun.TOML.parse(raw) as Record<string, unknown>;
  const transport = typeof fields.transport === "string"
    ? fields.transport.toLowerCase() : fields.transport;
  if (transport !== undefined && transport !== "auto" && transport !== "sdk" && transport !== "messages") {
    throw new Error("Invalid transport");
  }
  const executable = fields.claude_executable;
  if (executable !== undefined && (typeof executable !== "string" || !executable.trim())) {
    throw new Error("Invalid claude_executable");
  }
  return { transport: transport ?? "auto", claude_executable: executable };
}

export function loadBundleConfig(env: Record<string, string | undefined> = process.env): BundleConfig {
  const path = bundleConfigPath(env);
  try {
    return parseBundleConfigToml(readFileSync(path, "utf8"));
  } catch (err) {
    const explicit = env.HYA_BUNDLE_CONFIG_FILE ?? env.HYA_BUNDLE_CONFIG_PATH;
    if (explicit === undefined && (err as NodeJS.ErrnoException).code === "ENOENT") {
      return { transport: "auto" };
    }
    throw new Error(`Cannot read or parse Anthropic bundle configuration at ${path}`);
  }
}

export function isDefaultAnthropicUrl(baseUrl: string): boolean {
  const trimmed = baseUrl.trim();
  if (!trimmed) return true;
  try {
    const url = new URL(trimmed);
    if (url.protocol !== "https:") return false;
    if (!DEFAULT_ANTHROPIC_HOSTS.has(url.hostname.toLowerCase())) return false;
    if (url.port && url.port !== "443") return false;
    const normalizedPath = url.pathname.replace(/\/+$/, "");
    return normalizedPath === "" || normalizedPath === "/v1";
  } catch {
    return false;
  }
}

export interface TransportSelectionInput {
  kind: string;
  baseUrl: string;
  hasCredential: boolean;
  config?: BundleConfig;
}

/**
 * Select between `sdk` (`@anthropic-ai/claude-agent-sdk`) and `messages` (direct HTTP/SSE).
 *
 * Rules:
 * - `sdk` when `kind` is `"claude-sdk"` or `"anthropic-sdk"`.
 * - `sdk` when bundle config explicitly sets `transport = "sdk"`.
 * - `messages` when bundle config explicitly sets `transport = "messages"`.
 * - Otherwise (`transport = "auto"`):
 *   - `sdk` when there is NO API key credential AND `baseUrl` is the default Anthropic URL
 *     (`https://api.anthropic.com` or `https://api.anthropic.com/v1` or empty).
 *   - `messages` when an API key is provided OR a custom non-default `base_url` is configured.
 */
export function selectTransport(input: TransportSelectionInput): ResolvedTransport {
  const kind = input.kind.trim().toLowerCase();
  if (SDK_ALIASES.has(kind)) {
    return "sdk";
  }
  const mode = input.config?.transport ?? "auto";
  if (mode === "sdk") return "sdk";
  if (mode === "messages") return "messages";
  if (!input.hasCredential && isDefaultAnthropicUrl(input.baseUrl)) {
    return "sdk";
  }
  return "messages";
}

export interface ExecutableResolverDeps {
  env?: Record<string, string | undefined>;
  which?: (name: string) => string | null;
  exists?: (path: string) => boolean;
}

/**
 * Resolve `pathToClaudeCodeExecutable` at runtime in precedence order:
 * 1. Bundle config `claude_executable`
 * 2. `CLAUDE_CODE_EXECUTABLE` env var
 * 3. `Bun.which("claude")`
 */
export function resolveClaudeExecutable(
  config: BundleConfig,
  deps?: ExecutableResolverDeps,
): string | undefined {
  const env = deps?.env ?? process.env;
  const which = deps?.which ?? ((name: string) => Bun.which(name));
  const exists = deps?.exists ?? existsSync;

  const fromConfig = config.claude_executable?.trim();
  if (fromConfig && exists(fromConfig)) {
    return fromConfig;
  }
  const fromEnv = env.CLAUDE_CODE_EXECUTABLE?.trim();
  if (fromEnv && exists(fromEnv)) {
    return fromEnv;
  }
  const found = which("claude");
  return found ?? undefined;
}
