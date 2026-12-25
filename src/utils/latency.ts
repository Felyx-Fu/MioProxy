import type { ProxiesResponse, ProxyDelayContext, ProxyEntryKind, ProxyGroup } from "../api/mihomo";

export const DEFAULT_DELAY_TEST_URL = "https://www.gstatic.com/generate_204";
export const DELAY_TEST_SETTINGS_STORAGE_KEY = "mioproxy.delayTest.v1";
export const DEFAULT_DELAY_TIMEOUT_MS = 5_000;
export const DELAY_TIMEOUT_MIN_MS = 1_000;
export const DELAY_TIMEOUT_MAX_MS = 10_000;

export type DelayTestSettings = {
  /** Empty means: fall back to the proxy group's testUrl, then the default URL. */
  url: string;
  timeoutMs: number;
};

export type DelayTestSettingsStorage = Pick<Storage, "getItem" | "setItem">;

const PROXY_GROUP_TYPES = new Set([
  "Selector",
  "URLTest",
  "Fallback",
  "LoadBalance",
  "Relay",
]);

const BUILTIN_PROXY_TYPES = new Set([
  "Direct",
  "Reject",
  "RejectDrop",
  "Pass",
  "PassRule",
  "Compatible",
]);

export function effectiveDelayTestUrl(testUrl?: string): string {
  const trimmed = testUrl?.trim();
  return trimmed || DEFAULT_DELAY_TEST_URL;
}

export function clampDelayTimeoutMs(timeoutMs: number | undefined): number {
  if (timeoutMs === undefined || !Number.isFinite(timeoutMs)) return DEFAULT_DELAY_TIMEOUT_MS;
  return Math.min(DELAY_TIMEOUT_MAX_MS, Math.max(DELAY_TIMEOUT_MIN_MS, Math.round(timeoutMs)));
}

/** Only HTTPS test URLs are accepted as a user-configured override. */
export function isValidDelayTestUrl(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed.startsWith("https://")) return false;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === "https:" && Boolean(parsed.hostname);
  } catch {
    return false;
  }
}

function normalizeDelayTestSettings(value: unknown): DelayTestSettings {
  const candidate = value && typeof value === "object"
    ? value as { url?: unknown; timeoutMs?: unknown }
    : {};
  const url = typeof candidate.url === "string" && isValidDelayTestUrl(candidate.url)
    ? candidate.url.trim()
    : "";
  const timeoutMs = typeof candidate.timeoutMs === "number"
    ? clampDelayTimeoutMs(candidate.timeoutMs)
    : DEFAULT_DELAY_TIMEOUT_MS;
  return { url, timeoutMs };
}

function getStorage(): DelayTestSettingsStorage | null {
  if (typeof window === "undefined") return null;
  try {
    const storage = window.localStorage;
    return typeof storage.getItem === "function" && typeof storage.setItem === "function" ? storage : null;
  } catch {
    return null;
  }
}

// App re-reads settings on every render so saving takes effect without a
// restart; cache by the raw stored string so unchanged settings skip the
// JSON parse and keep a stable object identity between renders.
let cachedRaw: string | null | undefined;
let cachedSettings: DelayTestSettings = { url: "", timeoutMs: DEFAULT_DELAY_TIMEOUT_MS };

export function loadDelayTestSettings(
  storage: DelayTestSettingsStorage | null = getStorage(),
): DelayTestSettings {
  if (!storage) return { url: "", timeoutMs: DEFAULT_DELAY_TIMEOUT_MS };
  try {
    const raw = storage.getItem(DELAY_TEST_SETTINGS_STORAGE_KEY);
    if (raw === cachedRaw) return cachedSettings;
    cachedRaw = raw;
    cachedSettings = raw
      ? normalizeDelayTestSettings(JSON.parse(raw) as unknown)
      : { url: "", timeoutMs: DEFAULT_DELAY_TIMEOUT_MS };
    return cachedSettings;
  } catch {
    cachedRaw = undefined;
    return { url: "", timeoutMs: DEFAULT_DELAY_TIMEOUT_MS };
  }
}

export function saveDelayTestSettings(
  settings: DelayTestSettings,
  storage: DelayTestSettingsStorage | null = getStorage(),
): DelayTestSettings {
  const normalized = normalizeDelayTestSettings(settings);
  if (storage) {
    try {
      const raw = JSON.stringify(normalized);
      storage.setItem(DELAY_TEST_SETTINGS_STORAGE_KEY, raw);
      cachedRaw = raw;
      cachedSettings = normalized;
    } catch {
      // Latency testing remains usable when WebView storage is unavailable or full.
    }
  }
  return normalized;
}

export function providerNameForEntry(entry: ProxyGroup | undefined): string | undefined {
  const rawProvider = entry?.["provider-name"]?.trim() || entry?.providerName?.trim();
  return rawProvider || undefined;
}

export function proxyEntryKind(entry: ProxyGroup | undefined): ProxyEntryKind {
  const type = entry?.type;
  if (type && PROXY_GROUP_TYPES.has(type)) return "group";
  if (type && BUILTIN_PROXY_TYPES.has(type)) return "builtin";
  if (providerNameForEntry(entry)) return "provider";
  return "ordinary";
}

export function createProxyDelayContext(
  group: string,
  groupEntry: ProxyGroup | undefined,
  proxy: string,
  proxyEntry: ProxyGroup | undefined,
  settings: DelayTestSettings = loadDelayTestSettings(),
): ProxyDelayContext {
  const memberContext = groupEntry?.memberContexts?.[proxy];
  const kind = memberContext?.kind ?? proxyEntryKind(proxyEntry);
  const provider = memberContext
    ? memberContext.provider
    : kind === "provider"
      ? providerNameForEntry(proxyEntry)
      : undefined;
  // Priority: user-configured URL > group testUrl > backend default
  // (DEFAULT_DELAY_TEST_URL, applied by effectiveDelayTestUrl / the backend).
  const configuredUrl = isValidDelayTestUrl(settings.url) ? settings.url.trim() : "";
  const testUrl = configuredUrl || groupEntry?.testUrl?.trim() || undefined;
  return {
    group,
    proxy,
    ...(provider ? { provider } : {}),
    ...(testUrl ? { testUrl } : {}),
    timeoutMs: clampDelayTimeoutMs(settings.timeoutMs),
    ...(groupEntry?.expectedStatus ? { expectedStatus: groupEntry.expectedStatus } : {}),
    kind,
  };
}

export function currentNodeDelayContext(
  proxies: ProxiesResponse | null,
  group: string | null,
  proxy: string | null,
  settings: DelayTestSettings = loadDelayTestSettings(),
): ProxyDelayContext | null {
  if (!proxies || !group || !proxy) return null;
  return createProxyDelayContext(group, proxies.proxies[group], proxy, proxies.proxies[proxy], settings);
}

export function proxyDelayKey(context: ProxyDelayContext): string {
  return [
    context.group,
    context.proxy,
    context.provider ?? "",
    context.kind,
    effectiveDelayTestUrl(context.testUrl),
    String(clampDelayTimeoutMs(context.timeoutMs)),
    context.expectedStatus ?? "",
  ].map((part) => encodeURIComponent(part)).join("|");
}

export function proxyDelayBusyKey(context: ProxyDelayContext): string {
  return `delay:${proxyDelayKey(context)}`;
}
