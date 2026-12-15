import { useTranslation } from "react-i18next";
import { Devices, Laptop } from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import type { PresentDevice } from "../lib/tailnet";
import { clockTime } from "../lib/tailnet";

/**
 * "X aqui" na barra de cima (quadro T4g, escolha 23): só com alguém aqui.
 * Abre "Quem está aqui" com "Derrubar" por aparelho. Derrubar só fecha a
 * conexão (escolha 24); quem decide é o core.
 */
export function TailnetHerePill({
  present,
  onDrop,
  open,
  onOpenChange,
}: {
  present: PresentDevice[];
  onDrop: (device: string) => void;
  /** Aberto também pelo "Derrubar" da faixa com mais de um aparelho. */
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { t } = useTranslation();
  if (present.length === 0) return null;
  const nameOf = (d: PresentDevice) => d.name ?? t("tailnetDeviceFallback");
  const label =
    present.length === 1
      ? t("tailnetHerePill", { name: nameOf(present[0]) })
      : t("tailnetHerePillMany", { count: present.length });
  return (
    <Popover open={open} onOpenChange={onOpenChange}>
      <PopoverTrigger asChild>
        <button
          type="button"
          // `.here` do quadro: fundo azul a 12% e contorno azul de 1px.
          className="ml-2 inline-flex h-[26px] shrink-0 items-center gap-1.5 rounded-full bg-tyba-blue/12 px-2.5 text-[12px] font-medium text-tyba-blue shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-blue)_35%,transparent)] transition-colors hover:bg-tyba-blue/18"
        >
          <Laptop size={13} />
          <span className="max-w-[160px] truncate">{label}</span>
        </button>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-80 p-0">
        <div className="flex items-center gap-2 px-3 pt-3 pb-2 text-[13px] font-semibold">
          <Devices size={15} className="text-tyba-blue" />
          {t("tailnetHereTitle")}
        </div>
        {present.map((d) => (
          <div key={d.device} className="flex items-center gap-2.5 px-3 py-2">
            <span className="grid size-[30px] shrink-0 place-items-center rounded-[9px] bg-tyba-blue/12 text-tyba-blue">
              <Laptop size={15} />
            </span>
            <div className="min-w-0 flex-1">
              <div className="truncate text-[13px] text-tyba-text">{nameOf(d)}</div>
              <div className="truncate text-[11px] text-tyba-text-faint">
                {[
                  d.login,
                  d.since !== null ? t("tailnetHereSince", { time: clockTime(d.since) }) : null,
                  t("tailnetHereSessions", { count: d.sessions.length }),
                ]
                  .filter(Boolean)
                  .join(" · ")}
              </div>
            </div>
            <Button size="sm" variant="destructive" onClick={() => onDrop(d.device)}>
              {t("tailnetDrop")}
            </Button>
          </div>
        ))}
        <p className="m-0 px-3 pt-1 pb-3 text-[11.5px] leading-snug text-tyba-text-faint">
          {t("tailnetHereFoot")}
        </p>
      </PopoverContent>
    </Popover>
  );
}
