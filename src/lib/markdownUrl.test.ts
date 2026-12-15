import { describe, expect, it } from "bun:test";

import { isDangerousUrl, isRemoteUrl, localLinkTarget, safeMarkdownUrl } from "./markdownUrl";

describe("isRemoteUrl", () => {
  it("flags http, https and protocol-relative urls", () => {
    expect(isRemoteUrl("http://evil/x.png")).toBe(true);
    expect(isRemoteUrl("https://evil/x.png")).toBe(true);
    expect(isRemoteUrl("//evil/x.png")).toBe(true);
    expect(isRemoteUrl("  HTTPS://EVIL/x.png  ")).toBe(true);
  });

  it("does not flag inline data urls or relative paths", () => {
    expect(isRemoteUrl("data:image/png;base64,AAAA")).toBe(false);
    expect(isRemoteUrl("./local.png")).toBe(false);
    expect(isRemoteUrl("images/local.png")).toBe(false);
  });
});

describe("safeMarkdownUrl", () => {
  it("blocks a remote image beacon", () => {
    expect(safeMarkdownUrl("http://evil/track.png")).toBe("");
  });

  it("blocks script and inline-html schemes", () => {
    expect(isDangerousUrl("javascript:alert(1)")).toBe(true);
    expect(safeMarkdownUrl("javascript:alert(1)")).toBe("");
    expect(safeMarkdownUrl("data:text/html,<script>x</script>")).toBe("");
  });

  it("keeps inline images and local links", () => {
    expect(safeMarkdownUrl("data:image/png;base64,AAAA")).toBe(
      "data:image/png;base64,AAAA",
    );
    expect(safeMarkdownUrl("./local.png")).toBe("./local.png");
    expect(safeMarkdownUrl("mailto:x@y.z")).toBe("mailto:x@y.z");
  });
});

describe("localLinkTarget", () => {
  it("resolves a relative link against the file's folder", () => {
    expect(localLinkTarget("docs/guide.md", "setup.md")).toBe("docs/setup.md");
    expect(localLinkTarget("docs/guide.md", "./setup.md")).toBe("docs/setup.md");
    expect(localLinkTarget("docs/guide.md", "../README.md")).toBe("README.md");
    expect(localLinkTarget("README.md", "docs/a/b.md")).toBe("docs/a/b.md");
  });

  it("drops the anchor and the query, and decodes the path", () => {
    expect(localLinkTarget("docs/guide.md", "setup.md#install")).toBe("docs/setup.md");
    expect(localLinkTarget("docs/guide.md", "setup.md?plain=1")).toBe("docs/setup.md");
    expect(localLinkTarget("docs/guide.md", "my%20notes.md")).toBe("docs/my notes.md");
  });

  it("treats a leading slash as the session root", () => {
    expect(localLinkTarget("docs/guide.md", "/CHANGELOG.md")).toBe("CHANGELOG.md");
  });

  it("ignores links that are not a local file", () => {
    expect(localLinkTarget("docs/guide.md", "#install")).toBeNull();
    expect(localLinkTarget("docs/guide.md", "")).toBeNull();
    expect(localLinkTarget("docs/guide.md", "https://example.com/a.md")).toBeNull();
    expect(localLinkTarget("docs/guide.md", "//example.com/a.md")).toBeNull();
    expect(localLinkTarget("docs/guide.md", "mailto:someone@example.com")).toBeNull();
    expect(localLinkTarget("docs/guide.md", "javascript:alert(1)")).toBeNull();
    expect(localLinkTarget("docs/guide.md", "%zz.md")).toBeNull();
  });

  it("never leaves the session root", () => {
    expect(localLinkTarget("docs/guide.md", "../../outside.md")).toBeNull();
    expect(localLinkTarget("README.md", "../x.md")).toBeNull();
    expect(localLinkTarget("docs/guide.md", "..")).toBeNull();
  });
});
