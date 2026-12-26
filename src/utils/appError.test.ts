import { describe, expect, it } from "vitest";
import { appErrorCode, formatAppError, parseAppError } from "./appError";

describe("appError", () => {
  it("parses structured Tauri errors", () => {
    expect(parseAppError({ code: "subscription", message: "下载失败" })).toEqual({
      code: "subscription",
      message: "下载失败",
    });
    expect(appErrorCode({ code: "service", message: "ipc" })).toBe("service");
  });

  it("rejects legacy and malformed values", () => {
    expect(parseAppError("plain string")).toBeNull();
    expect(parseAppError({ code: "nope", message: "x" })).toBeNull();
    expect(parseAppError({ code: "core" })).toBeNull();
    expect(parseAppError(null)).toBeNull();
  });

  it("formats with category prefix and keeps detail", () => {
    const t = (key: string, params?: Record<string, string>) =>
      `${key}:${params?.message ?? ""}`;
    expect(formatAppError({ code: "permission", message: "需要管理员" }, t)).toBe(
      "error.permission:需要管理员",
    );
    expect(formatAppError({ code: "core", message: "未运行" })).toBe("未运行");
  });

  it("passes legacy errors through", () => {
    expect(formatAppError(new Error("boom"))).toBe("boom");
    expect(formatAppError("Error: legacy")).toBe("legacy");
  });
});
