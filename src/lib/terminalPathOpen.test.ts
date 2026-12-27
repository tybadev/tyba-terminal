import { describe, expect, it } from "bun:test";

import { openTerminalPath, type TerminalPathOpenDeps } from "./terminalPathOpen";
import type { ToastInput } from "./toast";

function harness(opts: { inFiles: "ok" | "fail"; external?: "ok" | "fail" }) {
  const calls: string[] = [];
  const toasts: ToastInput[] = [];
  const errors: { title: string; error: unknown }[] = [];
  const deps: TerminalPathOpenDeps = {
    openInFiles: async (path, line) => {
      calls.push(`files:${path}:${line ?? ""}`);
      if (opts.inFiles === "fail") throw "arquivo fora da raiz da sessão";
    },
    openExternal: async (path) => {
      calls.push(`external:${path}`);
      if (opts.external === "fail") throw "arquivo de sessão remota não abre no editor externo";
    },
    notify: (input) => toasts.push(input),
    notifyError: (title, error) => errors.push({ title, error }),
    t: (key) => key,
  };
  return { deps, calls, toasts, errors };
}

describe("openTerminalPath", () => {
  it("opens inside the session in the Files screen and stays quiet", async () => {
    const h = harness({ inFiles: "ok" });
    await openTerminalPath("src/app.ts", 12, h.deps);
    expect(h.calls).toEqual(["files:src/app.ts:12"]);
    expect(h.toasts).toEqual([]);
    expect(h.errors).toEqual([]);
  });

  it("falls back to the external editor for an absolute path outside the session, with a notice", async () => {
    const h = harness({ inFiles: "fail", external: "ok" });
    await openTerminalPath("/home/me/notes.md", undefined, h.deps);
    expect(h.calls).toEqual(["files:/home/me/notes.md:", "external:/home/me/notes.md"]);
    expect(h.toasts).toEqual([{ tone: "info", title: "terminalPathOutsideTitle", detail: "/home/me/notes.md" }]);
    expect(h.errors).toEqual([]);
  });

  it("reports the error instead of failing silently when the external open is refused", async () => {
    const h = harness({ inFiles: "fail", external: "fail" });
    await openTerminalPath("/remote/notes.md", undefined, h.deps);
    expect(h.toasts).toEqual([]);
    expect(h.errors).toEqual([
      { title: "filesOpenExternal", error: "arquivo de sessão remota não abre no editor externo" },
    ]);
  });

  it("falls back to the external editor for a home-relative path outside the session", async () => {
    const h = harness({ inFiles: "fail", external: "ok" });
    await openTerminalPath("~/tyba-service/README.md", 3, h.deps);
    expect(h.calls).toEqual(["files:~/tyba-service/README.md:3", "external:~/tyba-service/README.md"]);
    expect(h.toasts).toEqual([
      { tone: "info", title: "terminalPathOutsideTitle", detail: "~/tyba-service/README.md" },
    ]);
    expect(h.errors).toEqual([]);
  });

  it("does not treat another user's home as absolute", async () => {
    const h = harness({ inFiles: "fail" });
    await openTerminalPath("~outro/x.ts", undefined, h.deps);
    expect(h.calls).toEqual(["files:~outro/x.ts:"]);
    expect(h.errors).toEqual([{ title: "editorOpenError", error: "arquivo fora da raiz da sessão" }]);
  });

  it("never goes external for a relative path; it reports the Files error", async () => {
    const h = harness({ inFiles: "fail" });
    await openTerminalPath("../x.ts", undefined, h.deps);
    expect(h.calls).toEqual(["files:../x.ts:"]);
    expect(h.errors).toEqual([{ title: "editorOpenError", error: "arquivo fora da raiz da sessão" }]);
  });
});
