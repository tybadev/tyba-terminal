import type { PermissionId, PermissionsReport, PermissionState } from "./ipc";

/**
 * Configurações › Permissões do Mac (quadro PermissoesMac, M1 e M4): o que
 * a tela decide a partir do relatório do core. O estado vem pronto de lá;
 * aqui só se agrupa, se escolhe o botão e se nota o que acabou de virar.
 */

/** Quadro M1, na ordem das linhas. */
export const RECOMMENDED: PermissionId[] = ["full_disk_access", "notifications", "app_data"];
export const WHEN_NEEDED: PermissionId[] = ["screen_capture", "microphone", "local_network", "developer_tools"];

export interface PermissionItem {
  id: PermissionId;
  state: PermissionState;
}

/** Os dois grupos na ordem do quadro. Permissão que o core não mandou não
 *  ganha linha: nunca chutar um estado que o sistema não deu. */
export function groupPermissions(report: PermissionsReport): {
  recommended: PermissionItem[];
  whenNeeded: PermissionItem[];
} {
  const state = new Map(report.items.map((i) => [i.id, i.state]));
  const pick = (ids: PermissionId[]) =>
    ids.flatMap((id) => {
      const s = state.get(id);
      return s ? [{ id, state: s }] : [];
    });
  return { recommended: pick(RECOMMENDED), whenNeeded: pick(WHEN_NEEDED) };
}

/** A recomendada pendente que vem primeiro: é a que ganha o botão de marca
 *  (M1) e a "Próxima recomendada" (M4). "O macOS não informa" conta como
 *  pendente: o quadro M4 dá o botão de marca a Dados de outros apps. */
export function primaryPending(report: PermissionsReport, skip?: PermissionId): PermissionId | null {
  const { recommended } = groupPermissions(report);
  return recommended.find((i) => i.state !== "granted" && i.id !== skip)?.id ?? null;
}

export type PermissionAction = "open" | "open_files" | "request";

/** O botão da linha: concedida não tem; "Não pedido" de microfone e de
 *  notificações pede ao próprio macOS (os Ajustes nem listam o app antes do
 *  primeiro pedido); Dados de outros apps abre Arquivos e pastas. */
export function permissionAction(item: PermissionItem): PermissionAction | null {
  if (item.state === "granted") return null;
  if (item.state === "not_asked" && (item.id === "microphone" || item.id === "notifications")) {
    return "request";
  }
  return item.id === "app_data" ? "open_files" : "open";
}

/** As que passaram de não-concedida a concedida entre duas leituras, na
 *  ordem do quadro. A primeira leitura não acende nada. */
export function newlyGranted(prev: PermissionsReport | null, next: PermissionsReport): PermissionId[] {
  if (!prev) return [];
  const before = new Map(prev.items.map((i) => [i.id, i.state]));
  const order = [...RECOMMENDED, ...WHEN_NEEDED];
  return next.items
    .filter((i) => i.state === "granted" && before.has(i.id) && before.get(i.id) !== "granted")
    .map((i) => i.id)
    .sort((a, b) => order.indexOf(a) - order.indexOf(b));
}

/** O convite da primeira abertura (quadro M3): só as três recomendadas, na
 *  ordem do quadro, com as prontas descendo para o fim. */
export function inviteRows(report: PermissionsReport): PermissionItem[] {
  const { recommended } = groupPermissions(report);
  const ready = (i: PermissionItem) => i.state === "granted";
  return [...recommended.filter((i) => !ready(i)), ...recommended.filter(ready)];
}
