import { describe, expect, it } from "bun:test";

import type { WorktreeSetupResult } from "./ipc";
import { toastDuration } from "./toast";
import { worktreeSetupToastInput } from "./worktreeSetupToast";

const t = (key: string, options?: Record<string, unknown>) =>
  options ? `${key}(${JSON.stringify(options)})` : key;

const base: WorktreeSetupResult = {
  session_id: "s1",
  branch: "feat/x",
  ok: true,
  code: null,
  log: "instalado\n",
};

describe("worktreeSetupToastInput", () => {
  it("sucesso é discreto: sem detalhe, sem ação, some sozinho", () => {
    const toast = worktreeSetupToastInput(base, t);
    expect(toast.tone).toBe("success");
    expect(toast.detail).toBeUndefined();
    expect(toast.action).toBeUndefined();
    expect(toastDuration(toast)).not.toBe(Infinity);
  });

  it("falha mostra o código, o fim da saída e copia a saída", () => {
    let copied = "";
    const toast = worktreeSetupToastInput(
      { ...base, ok: false, code: 3, log: "quebrou\n" },
      t,
      (text) => {
        copied = text;
      },
    );
    expect(toast.tone).toBe("error");
    expect(toast.title).toContain('"code":3');
    expect(toast.detail).toBe("quebrou");
    expect(toastDuration(toast)).toBe(Infinity);
    toast.action?.run();
    expect(copied).toBe("quebrou");
  });

  it("falha sem código (sh nem rodou) usa o título próprio", () => {
    const toast = worktreeSetupToastInput({ ...base, ok: false, code: null, log: "" }, t);
    expect(toast.title).toStartWith("worktreeSetupFailedNoCode");
    expect(toast.action).toBeUndefined();
  });
});
