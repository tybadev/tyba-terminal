import { Trans, useTranslation } from "react-i18next";
import { Eject } from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";

export type RemoteCloseAnswer = "cancel" | "detach" | "end";

/**
 * Fechar a aba de uma sessão de host com outro TYBA nela (decisão 5 do R2,
 * quadro 6 do RemotoR2). Cancelar é o padrão: Return e Esc não encerram.
 * Mesmo desenho da confirmação do "Remover do servidor" (RemotoR1).
 */
export function RemoteCloseDialog({
  name,
  host,
  onAnswer,
}: {
  name: string;
  host: string;
  onAnswer: (answer: RemoteCloseAnswer) => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open onOpenChange={(open) => !open && onAnswer("cancel")}>
      <DialogContent
        role="alertdialog"
        showCloseButton={false}
        className={`grid w-[460px] max-w-[460px] gap-2.5 rounded-[14px] px-[22px] pt-[22px] pb-[18px] ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`}
      >
        <DialogTitle className="m-0 text-[16px] leading-[22px] font-bold">
          {t("remoteCloseTitle", { name, host })}
        </DialogTitle>
        <DialogDescription asChild>
          <div className="grid gap-2.5 text-[13px] leading-5 text-tyba-text-muted">
            <p className="m-0">{t("remoteCloseBody")}</p>
            <p className="m-0">
              <Trans
                i18nKey="remoteCloseDetachHint"
                values={{ host }}
                components={{ b: <b className="font-semibold text-tyba-text" /> }}
              />
            </p>
          </div>
        </DialogDescription>
        <div className="mt-2 flex justify-end gap-2">
          <Button type="button" variant="outline" size="sm" autoFocus onClick={() => onAnswer("cancel")}>
            {t("cancel")}
          </Button>
          <Button type="button" variant="outline" size="sm" onClick={() => onAnswer("detach")}>
            <Eject size={15} />
            {t("remoteDetach")}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="destructive"
            className="border-transparent bg-tyba-red text-white shadow-none hover:bg-tyba-red/90"
            onClick={() => onAnswer("end")}
          >
            {t("remoteCloseEnd")}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
