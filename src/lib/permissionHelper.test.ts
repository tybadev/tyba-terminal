import { describe, expect, it } from "bun:test";

import type { PermissionHelperView } from "./ipc";
import { helperFooter, movedEnough, returnBar } from "./permissionHelper";

const view = (over: Partial<PermissionHelperView> = {}): PermissionHelperView => ({
  id: "full_disk_access",
  manual: false,
  granted: false,
  return_in: null,
  stale_panes: 0,
  ...over,
});

describe("helperFooter", () => {
  it("só espera o macOS quando a leitura basta", () => {
    expect(helperFooter(view())).toBe("waiting");
  });

  it("dá 'Pronto, liguei' quando o core pede, até o macOS confirmar", () => {
    expect(helperFooter(view({ id: "developer_tools", manual: true }))).toBe("manual");
    expect(helperFooter(view({ id: "developer_tools", manual: true, granted: true, return_in: 3 }))).toBe("done");
  });

  it("vira 'Pronto' depois da confirmação, com ou sem contagem", () => {
    expect(helperFooter(view({ granted: true, return_in: 3 }))).toBe("done");
    expect(helperFooter(view({ granted: true, return_in: null }))).toBe("done");
  });
});

describe("returnBar", () => {
  it("começa onde a contagem está e enche só no fim dela", () => {
    expect(returnBar(3)).toEqual({ from: 0, seconds: 3 });
    expect(returnBar(2).from).toBeCloseTo(1 / 3);
    expect(returnBar(2).seconds).toBe(2);
    expect(returnBar(1).from).toBeCloseTo(2 / 3);
    expect(returnBar(1).seconds).toBe(1);
  });

  it("nunca sai dos limites", () => {
    expect(returnBar(0)).toEqual({ from: 1, seconds: 0 });
    expect(returnBar(9)).toEqual({ from: 0, seconds: 3 });
  });
});

describe("movedEnough", () => {
  it("só vira arraste depois de alguns pontos", () => {
    expect(movedEnough({ x: 10, y: 10 }, { x: 12, y: 11 })).toBe(false);
    expect(movedEnough({ x: 10, y: 10 }, { x: 14, y: 10 })).toBe(true);
    expect(movedEnough({ x: 10, y: 10 }, { x: 7, y: 7 })).toBe(true);
  });
});
