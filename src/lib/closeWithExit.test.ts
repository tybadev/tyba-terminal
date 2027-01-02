import { describe, expect, it } from "bun:test";

import { closeWithExit, withLeaving, type LeavingPane } from "./closeWithExit";
import type { Session } from "./ipc";

function setup() {
  const log: string[] = [];
  const core = Promise.withResolvers<void>();
  const fade = Promise.withResolvers<void>();
  const done = closeWithExit({
    close: () => {
      log.push("core");
      return core.promise;
    },
    show: () => log.push("show"),
    hide: () => log.push("hide"),
    wait: () => fade.promise,
  });
  return { log, core, fade, done };
}
const tick = () => new Promise((r) => setTimeout(r, 0));

describe("closeWithExit", () => {
  it("chama o core no gesto, antes da animação", () => {
    expect(setup().log).toEqual(["core", "show"]);
  });

  it("termina com o core, sem esperar a animação", async () => {
    const { log, core, fade, done } = setup();
    core.resolve();
    await done;
    expect(log).toEqual(["core", "show"]);
    fade.resolve();
    await tick();
    expect(log).toEqual(["core", "show", "hide"]);
  });

  it("com o core lento, o que saiu não volta no fim da animação", async () => {
    const { log, core, fade } = setup();
    fade.resolve();
    await tick();
    expect(log).not.toContain("hide");
    core.resolve();
    await tick();
    expect(log).toContain("hide");
  });

  it("recusa do core: o erro sobe e o que saía volta", async () => {
    const { log, core, fade, done } = setup();
    core.reject(new Error("não"));
    await expect(done).rejects.toThrow("não");
    fade.resolve();
    await tick();
    expect(log).toContain("hide");
  });
});

describe("withLeaving", () => {
  const session = (id: string) => ({ id }) as Session;
  const leaving = (id: string) => ({ session: session(id) }) as LeavingPane;

  it("mantém a sessão que a lista já perdeu, sem repetir a que ainda tem", () => {
    const ids = (out: Session[]) => out.map((s) => s.id);
    expect(ids(withLeaving([session("a")], [leaving("b")]))).toEqual(["a", "b"]);
    expect(ids(withLeaving([session("a"), session("b")], [leaving("b")]))).toEqual(["a", "b"]);
  });
});
