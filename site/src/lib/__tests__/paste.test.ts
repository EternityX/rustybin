// @vitest-environment node
import { afterEach, beforeEach, describe, it, expect, vi } from "vitest";
import { getPaste } from "../paste";
import { encryptData, generateEncryptionKey } from "../enc";

// enc.ts reaches WebCrypto through `window`, which jsdom does not provide.
beforeEach(() => vi.stubGlobal("window", globalThis));
afterEach(() => vi.unstubAllGlobals());

async function loadPaste(fields: Record<string, unknown>) {
  const key = await generateEncryptionKey();
  const data = await encryptData("hello", key);
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => Response.json({ id: "abc123", data, ...fields })),
  );
  return getPaste("abc123", key);
}

describe("getPaste", () => {
  it.each([
    ["missing", {}],
    ["null", { language: null }],
  ])("falls back to plaintext when language is %s", async (_, fields) => {
    const paste = await loadPaste(fields);
    expect(paste.data).toBe("hello");
    expect(paste.language).toBe("plaintext");
    expect(paste.createdAt).toEqual(expect.any(Number));
  });

  it("keeps the language and parses the date sent by the server", async () => {
    const created_at = "2026-01-01T00:00:00Z";
    const paste = await loadPaste({ language: "rust", created_at });
    expect(paste.language).toBe("rust");
    expect(paste.createdAt).toBe(Date.parse(created_at));
  });
});
