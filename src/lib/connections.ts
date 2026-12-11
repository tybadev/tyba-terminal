// Tela Conexões SSH: o que o cartão mostra a partir do `Host` do core.
// Só apresentação — nada aqui decide conexão.

import type { Host } from "./ipc";
import { basename } from "./utils";

/** Rótulo da autenticação na linha de detalhe do cartão (quadro SshHosts). */
export type HostAuthLabel =
  | { key: "connectionsAuthKey"; name: string }
  | { key: "connectionsAuthAgent" | "connectionsAuthPassword" | "connectionsAuthAuto" };

export function hostAuthLabel(host: Host): HostAuthLabel {
  const declared = host.auth_method ?? "auto";
  // `auto` com arquivo é resto de antes do campo (mesma regra de hostToForm).
  if ((declared === "file" || declared === "auto") && host.identity_file) {
    return { key: "connectionsAuthKey", name: basename(host.identity_file) };
  }
  switch (declared) {
    case "agent":
      return { key: "connectionsAuthAgent" };
    case "password":
      return { key: "connectionsAuthPassword" };
    default:
      return { key: "connectionsAuthAuto" };
  }
}

/** O campo "Filtrar hosts": apelido, host ou usuário, sem caixa. */
export function filterHosts(hosts: Host[], query: string): Host[] {
  const q = query.trim().toLowerCase();
  if (!q) return hosts;
  return hosts.filter((h) =>
    [h.alias, h.hostname, h.username ?? ""].some((v) =>
      v.toLowerCase().includes(q),
    ),
  );
}
