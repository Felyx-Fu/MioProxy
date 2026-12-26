export type AppErrorCode =
  | "config"
  | "network"
  | "core"
  | "permission"
  | "subscription"
  | "service"
  | "update"
  | "io"
  | "internal";

export type AppErrorPayload = {
  code: AppErrorCode;
  message: string;
};

const CODES: ReadonlySet<string> = new Set([
  "config",
  "network",
  "core",
  "permission",
  "subscription",
  "service",
  "update",
  "io",
  "internal",
]);

/** Parse a structured Tauri command error `{ code, message }`, if present. */
export function parseAppError(value: unknown): AppErrorPayload | null {
  if (typeof value !== "object" || value === null) return null;
  const record = value as Record<string, unknown>;
  if (typeof record.code !== "string" || !CODES.has(record.code)) return null;
  if (typeof record.message !== "string") return null;
  return { code: record.code as AppErrorCode, message: record.message };
}

export function appErrorCode(value: unknown): AppErrorCode | null {
  return parseAppError(value)?.code ?? null;
}

/**
 * Human-readable error text. Structured errors get a category prefix from
 * i18n (`error.<code>`) when a translator is supplied; the original detailed
 * message is always kept after the prefix. Legacy string/Error values pass
 * through unchanged.
 */
export function formatAppError(
  value: unknown,
  t?: (key: string, params?: Record<string, string>) => string,
): string {
  const parsed = parseAppError(value);
  if (parsed) {
    if (!t) return parsed.message;
    return t(`error.${parsed.code}`, { message: parsed.message });
  }
  return value instanceof Error ? value.message : String(value).replace(/^Error:\s*/, "");
}
