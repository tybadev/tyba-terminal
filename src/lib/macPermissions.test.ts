import { describe, expect, test } from "bun:test";

import type { PermissionId, PermissionsReport, PermissionState } from "./ipc";
import { groupPermissions, inviteRows, newlyGranted, permissionAction } from "./macPermissions";

const report = (states: Partial<Record<PermissionId, PermissionState>>): PermissionsReport => ({
  items: Object.entries(states).map(([id, state]) => ({ id: id as PermissionId, state: state! })),
  local_signature: false,
  onepassword: false,
  stale_panes: [],
  confirmable: ["local_network"],
});

// O estado do quadro M1.
const M1 = report({
  developer_tools: "unknown",
  full_disk_access: "denied",
  notifications: "granted",
  app_data: "unknown",
  screen_capture: "denied",
  microphone: "not_asked",
  local_network: "unknown",
});

describe("groupPermissions", () => {
  test("separa nos dois grupos, na ordem do quadro, seja qual for a do core", () => {
    const { recommended, whenNeeded } = groupPermissions(M1);
    expect(recommended.map((i) => i.id)).toEqual(["full_disk_access", "notifications", "app_data"]);
    expect(whenNeeded.map((i) => i.id)).toEqual([
      "screen_capture",
      "microphone",
      "local_network",
      "developer_tools",
    ]);
  });

  test("permissão que o core não mandou não vira linha", () => {
    const { recommended, whenNeeded } = groupPermissions(report({ notifications: "granted" }));
    expect(recommended).toEqual([{ id: "notifications", state: "granted" }]);
    expect(whenNeeded).toEqual([]);
  });
});

describe("permissionAction", () => {
  test("concedida não tem botão", () => {
    expect(permissionAction({ id: "notifications", state: "granted" })).toBeNull();
  });
  test("confirmada pelo dono não tem botão de ligar", () => {
    expect(permissionAction({ id: "local_network", state: "confirmed" })).toBeNull();
  });
  test("microfone e notificações não pedidos pedem ao macOS", () => {
    expect(permissionAction({ id: "microphone", state: "not_asked" })).toBe("request");
    expect(permissionAction({ id: "notifications", state: "not_asked" })).toBe("request");
  });
  test("microfone negado abre os Ajustes (o macOS não pergunta de novo)", () => {
    expect(permissionAction({ id: "microphone", state: "denied" })).toBe("open");
  });
  test("Dados de outros apps abre Arquivos e pastas", () => {
    expect(permissionAction({ id: "app_data", state: "unknown" })).toBe("open_files");
  });
  test("o resto abre os Ajustes", () => {
    expect(permissionAction({ id: "local_network", state: "unknown" })).toBe("open");
    expect(permissionAction({ id: "full_disk_access", state: "denied" })).toBe("open");
  });
});

describe("newlyGranted", () => {
  test("a primeira leitura não acende nada", () => {
    expect(newlyGranted(null, M1)).toEqual([]);
  });

  test("acende a que passou a concedida", () => {
    const next = report({ full_disk_access: "granted", notifications: "granted", microphone: "not_asked" });
    expect(newlyGranted(M1, next)).toEqual(["full_disk_access"]);
  });

  test("de 'não informa' e de 'não pedido' também conta", () => {
    const next = report({ app_data: "granted", microphone: "granted" });
    expect(newlyGranted(M1, next)).toEqual(["app_data", "microphone"]);
  });

  test("a que já estava concedida, ou que caiu, não acende", () => {
    const next = report({ notifications: "granted", full_disk_access: "denied" });
    expect(newlyGranted(M1, next)).toEqual([]);
    expect(newlyGranted(next, report({ notifications: "denied" }))).toEqual([]);
  });

  test("confirmada pelo dono não conta como concedida", () => {
    expect(newlyGranted(M1, report({ local_network: "confirmed" }))).toEqual([]);
  });

  test("a que não vinha na leitura anterior não acende", () => {
    expect(newlyGranted(report({}), report({ notifications: "granted" }))).toEqual([]);
  });
});

describe("inviteRows", () => {
  test("só as três recomendadas, com as prontas no fim (quadro M3)", () => {
    expect(inviteRows(M1).map((i) => i.id)).toEqual(["full_disk_access", "app_data", "notifications"]);
  });

  test("nenhuma pronta: a ordem do quadro M1", () => {
    const r = report({ app_data: "unknown", notifications: "not_asked", full_disk_access: "denied" });
    expect(inviteRows(r).map((i) => i.id)).toEqual(["full_disk_access", "notifications", "app_data"]);
  });

  test("fora do macOS (relatório vazio) não há linha", () => {
    expect(inviteRows(report({}))).toEqual([]);
  });
});
