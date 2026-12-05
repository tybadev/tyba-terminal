import { useTranslation } from "react-i18next";
import { Graph, HardDrive, Plus } from "@phosphor-icons/react";

import { CommandItem } from "@/components/ui/command";
import type { Host } from "../lib/ipc";
import { promptSessionRows, remoteSessionRows } from "../lib/remoteDaemon";
import type { ReadyDaemon } from "../lib/useRemoteDaemons";

/** A cor do Host (a mesma do ponto da linha dele). */
export const hostColor = (host: Pick<Host, "color">) =>
  host.color ? `var(--tyba-${host.color})` : "var(--tyba-text-faint)";

/**
 * Os subitens de um Host com daemon pronto no ⌘T e na paleta (quadro 3 do
 * RemotoR2): "Nova sessão no daemon" e as sessões vivas de lá que não estão
 * numa aba daqui. A do Orbit do TYBA de lá aparece apagada, sem abrir
 * (decisão 4).
 */
export function RemoteDaemonItems({
  host,
  daemon,
  here,
  onOpen,
  nested = true,
}: {
  host: Host;
  daemon: ReadyDaemon;
  /** Ids das sessões deste app. */
  here: ReadonlySet<string>;
  /** `id` nulo: sessão nova. */
  onOpen: (hostId: string, id: string | null) => void;
  /** Embaixo da linha do Host (⌘T); na paleta, sem ela. */
  nested?: boolean;
}) {
  const { t } = useTranslation();
  const color = hostColor(host);
  const rows = promptSessionRows(remoteSessionRows(daemon.sessions, here));
  return (
    <>
      <CommandItem
        value={`daemon ${host.alias} ${t("remoteNewSessionIn", { host: host.alias })}`}
        onSelect={() => onOpen(host.id, null)}
        className={nested ? "pl-[34px]" : undefined}
      >
        <Plus size={14} className="shrink-0" style={{ color }} />
        {/* O rótulo vence a dica quando falta largura. */}
        <span className="max-w-[75%] shrink-0 truncate">
          {t("remoteNewSessionIn", { host: host.alias })}
        </span>
        <span className="ml-auto min-w-0 truncate font-mono text-[10px] text-tyba-text-faint">
          {t("remoteNewSessionHint")}
        </span>
      </CommandItem>
      {rows.map((row) => (
        <CommandItem
          key={row.id}
          value={`daemon ${host.alias} ${row.name} ${row.id}`}
          disabled={!row.canOpen}
          onSelect={() => onOpen(host.id, row.id)}
          className={nested ? "pl-[34px]" : undefined}
        >
          {row.where === "orbit" ? (
            <Graph size={14} className="shrink-0" />
          ) : (
            <HardDrive size={14} className="shrink-0" style={{ color }} />
          )}
          <span className="min-w-0 flex-1 truncate">{row.name}</span>
          <span className="ml-auto shrink-0 font-mono text-[10px] text-tyba-text-faint">
            {row.where === "orbit"
              ? t("remoteSessionOrbit")
              : row.where === "elsewhere"
                ? t("remoteSessionAliveElsewhere")
                : t("remoteSessionAliveSize", { size: row.size })}
          </span>
        </CommandItem>
      ))}
    </>
  );
}
