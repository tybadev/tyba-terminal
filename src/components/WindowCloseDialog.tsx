import { Trans, useTranslation } from "react-i18next";
import { AppWindow } from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";

export type WindowCloseAnswer = "cancel" | "move" | "kill";

/** Uma sessão viva da janela: o ponto de estado, o nome e o que ela faz. */
export interface WindowCloseRow {
  id: string;
  name: string;
  state: "working" | "waiting" | "idle";
  note: string;
}

const DOT: Record<WindowCloseRow["state"], string> = {
  working: "bg-tyba-blue",
  waiting: "bg-tyba-amber",
  idle: "bg-tyba-text-faint",
};

/**
 * Fechar uma janela com sessões vivas (item 21, Q5 do quadro
 * JanelaSeparada22). Mesmo desenho do RemoteCloseDialog: Cancelar é o
 * padrão — Return e Esc não fecham nada. Mover leva todas, rodando, para a
 * janela sugerida pelo core; Encerrar é o vermelho (killpg de cada uma).
 */
export function WindowCloseDialog({
  name,
  rows,
  target,
  onAnswer,
}: {
  name: string;
  rows: WindowCloseRow[];
  target: string;
  onAnswer: (answer: WindowCloseAnswer) => void;
}) {
  const { t } = useTranslation();
  const count = rows.length;
  return (
    <Dialog open onOpenChange={(open) => !open && onAnswer("cancel")}>
      <DialogContent
        role="alertdialog"
        showCloseButton={false}
        className={`grid w-[600px] max-w-[600px] gap-2.5 rounded-[14px] px-[22px] pt-[22px] pb-[18px] ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`}
      >
        <DialogTitle className="m-0 text-[16px] leading-[22px] font-bold">
          {t("windowCloseTitle", { name })}
        </DialogTitle>
        <DialogDescription asChild>
          <div className="grid gap-2.5 text-[13px] leading-5 text-tyba-text-muted">
            <p className="m-0">{t("windowCloseBody", { count })}</p>
            <div className="grid gap-0.5 rounded-[10px] border border-[var(--tyba-line)] p-1.5">
              {rows.map((r) => (
                <div key={r.id} className="flex h-[30px] items-center gap-2.5 px-2">
                  <span aria-hidden className={`size-2 shrink-0 rounded-full ${DOT[r.state]}`} />
                  <span className="font-semibold text-tyba-text">{r.name}</span>
                  <span className="min-w-0 flex-1 truncate text-right text-[12px] text-tyba-text-faint">
                    {r.note}
                  </span>
                </div>
              ))}
            </div>
            <p className="m-0">
              <Trans
                i18nKey="windowCloseHint"
                values={{ target }}
                components={{ b: <b className="font-semibold text-tyba-text" /> }}
              />
            </p>
          </div>
        </DialogDescription>
        <div className="mt-2 flex justify-end gap-2">
          <Button type="button" variant="outline" size="sm" autoFocus onClick={() => onAnswer("cancel")}>
            {t("cancel")}
          </Button>
          <Button type="button" variant="outline" size="sm" onClick={() => onAnswer("move")}>
            <AppWindow size={15} />
            {t("windowCloseMove", { name: target })}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="destructive"
            className="border-transparent bg-tyba-red text-white shadow-none hover:bg-tyba-red/90"
            onClick={() => onAnswer("kill")}
          >
            {t("windowCloseKill", { count })}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
