import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { CircleNotch, Plus } from "@phosphor-icons/react";

import { CommandDialog, CommandGroup, CommandInput, CommandItem, CommandList } from "@/components/ui/command";
import { Kbd } from "@/components/ui/kbd";
import { PLATE, PLATE_FLOAT, PLATE_LINE } from "@/components/plate";
import { cn } from "@/lib/utils";
import { tailnetDeviceSessions, type RemoteSession } from "../lib/ipc";
import { translateError } from "../lib/errors";
import { promptSessionRows, remoteSessionRows } from "../lib/remoteDaemon";
import { openableSessions } from "../lib/tailnet";

/**
 * "Abrir" de um aparelho pareado (quadro T4b, escolha 15): as sessões de lá
 * (menos as do Orbit) e "Nova sessão em X", no desenho do ⌘T. A lista vem do
 * core (`tailnet_device_sessions`, que disca pelo tailnet); abrir é o mesmo
 * caminho do R2 (`remote_session_open`/`create` com o `hostId` do aparelho).
 */
export function TailnetOpenDialog({
  device,
  name,
  here,
  onOpen,
  onClose,
}: {
  /** `tailnet:<chave>`. */
  device: string;
  name: string;
  /** Ids das sessões deste app (não oferecer o que já tem aba). */
  here: ReadonlySet<string>;
  /** `id` nulo: sessão nova. */
  onOpen: (hostId: string, id: string | null) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [sessions, setSessions] = useState<RemoteSession[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    tailnetDeviceSessions(device)
      .then((list) => alive && setSessions(openableSessions(list)))
      .catch((e) => {
        if (!alive) return;
        setSessions([]);
        setError(translateError(e, t));
      });
    return () => {
      alive = false;
    };
  }, [device, t]);

  const rows = promptSessionRows(remoteSessionRows(sessions, here));
  const open = (id: string | null) => {
    onClose();
    onOpen(device, id);
  };

  return (
    <CommandDialog
      open
      onOpenChange={(o) => !o && onClose()}
      title={t("tailnetOpenTitle", { name })}
      description={t("tailnetOpenTitle", { name })}
      showCloseButton={false}
      className={cn("top-28 max-w-[480px] translate-y-0", PLATE, PLATE_LINE, PLATE_FLOAT)}
    >
      <CommandInput placeholder={t("tailnetOpenTitle", { name })} />
      <CommandList>
        <CommandGroup heading={t("tailnetOpenThere")}>
          {sessions === null ? (
            <div className="flex items-center gap-2 px-2 py-2 text-[12px] text-tyba-text-faint">
              <CircleNotch size={13} className="animate-spin" />
              {t("tailnetOpenLoading", { name })}
            </div>
          ) : error ? (
            <div className="px-2 py-2 font-mono text-[11px] break-words text-tyba-red" role="alert">
              {error}
            </div>
          ) : rows.length === 0 ? (
            <div className="px-2 py-2 text-[12px] text-tyba-text-faint">{t("tailnetOpenNone")}</div>
          ) : (
            rows.map((row) => (
              <CommandItem
                key={row.id}
                value={`${row.name} ${row.id}`}
                disabled={!row.canOpen}
                onSelect={() => open(row.id)}
              >
                <span className="size-[7px] shrink-0 rounded-full bg-tyba-blue" />
                <span className="min-w-0 flex-1 truncate">{row.name}</span>
                <span className="ml-auto shrink-0 font-mono text-[10px] text-tyba-text-faint">
                  {row.where === "elsewhere"
                    ? t("remoteSessionAliveElsewhere")
                    : t("remoteSessionAliveSize", { size: row.size })}
                </span>
              </CommandItem>
            ))
          )}
        </CommandGroup>
        <CommandGroup heading={t("tailnetOpenNew")}>
          <CommandItem value={`new ${name}`} onSelect={() => open(null)}>
            <Plus size={15} className="shrink-0" />
            <span className="max-w-[75%] shrink-0 truncate">{t("tailnetOpenNewIn", { name })}</span>
            <span className="ml-auto min-w-0 truncate font-mono text-[10px] text-tyba-text-faint">
              {t("tailnetOpenNewHint")}
            </span>
          </CommandItem>
        </CommandGroup>
      </CommandList>
      <div className="flex items-center gap-4 px-3 py-1.5 text-[11px] text-tyba-text-faint shadow-[inset_0_1px_0_var(--tyba-line)]">
        <span className="inline-flex items-center gap-1.5">
          <Kbd>↑↓</Kbd>
          {t("hintNavigate")}
        </span>
        <span className="inline-flex items-center gap-1.5">
          <Kbd>↵</Kbd>
          {t("tailnetOpenHintOpen")}
        </span>
        <span className="ml-auto inline-flex items-center gap-1.5">
          <Kbd>esc</Kbd>
          {t("hintClose")}
        </span>
      </div>
    </CommandDialog>
  );
}
