import { describe, it, expect, vi, afterEach } from "vitest";
import Prism from "prismjs";
import { highlightWithPrism } from "../prism-utils";

// Importing prism-utils loads the stored theme from a CDN; keep tests offline.
vi.mock("../prism-theme-utils", () => ({
  getStoredPrismTheme: () => "prism-tomorrow",
  loadPrismTheme: () => {},
}));

describe("highlightWithPrism", () => {
  afterEach(() => vi.restoreAllMocks());

  it("escapes paste content when highlighting fails", () => {
    vi.spyOn(Prism, "highlight").mockImplementation(() => {
      throw new Error("grammar blew up");
    });
    vi.spyOn(console, "error").mockImplementation(() => {});

    const html = highlightWithPrism('<img src=x onerror="alert(1)">', "javascript");

    expect(html).not.toContain("<img");
    expect(html).toBe("&lt;img src=x onerror=&quot;alert(1)&quot;&gt;");
  });
});
