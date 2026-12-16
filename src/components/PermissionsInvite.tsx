import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowUpRight } from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { TybaMark } from "@/components/icons/TybaMark";
import { ICON } from "@/components/settings/PermissionsSection";
import { SettingStatus } from "@/components/settings/rows";
import {
  permissionsInvite,
  permissionsOpen,
  permissionsRequest,
  permissionsStatus,
  type PermissionsReport,
} from "@/lib/ipc";
import { inviteRows, permissionAction, type PermissionItem } from "@/lib/macPermissions";
import { useRereadEvery } from "@/lib/rereadEvery";
import { toastError } from "@/lib/toast";
import { useWindowActive } from "@/lib/useWindowActive";

/**
 * O "Ligar" do convite, num ponto só: abre o painel certo dos Ajustes (ou o
 * pedido do próprio macOS, para notificações ainda não pedidas). Nas
 * permissões com lista e "+" o core abre junto a janelinha encostada nos
 * Ajustes (F3, quadro M2), sem nada a trocar aqui.
 */
export function enablePermission(item: PermissionItem): Promise<unknown> {
  return permissionAction(item) === "request"
    ? permissionsRequest(item.id)
    : permissionsOpen(item.id);
}

/** "2.1.0" → "2.1"; o subtítulo do quadro fala só a versão de produto. */
const shortVersion = (v: string) => v.split(".").slice(0, 2).join(".");

/**
 * Convite da primeira abertura no Mac (quadro PermissoesMac, M3): sobre o
 * terminal, as três recomendadas com "Ligar" e o progresso. O core decide se
 * aparece e grava que já apareceu (`permissions_invite`); aqui só se desenha
 * e se relê o estado quando a janela volta dos Ajustes.
 */
export function PermissionsInvite({ version }: { version: string }) {
  const { t } = useTranslation();
  const [report, setReport] = useState<PermissionsReport | null>(null);
  const [open, setOpen] = useState(false);
  const active = useWindowActive();
  const wasActive = useRef(active);

  useEffect(() => {
    void permissionsInvite()
      .then((r) => {
        if (!r) return;
        setReport(r);
        setOpen(true);
      })
      .catch(() => {});
  }, []);

  // A volta dos Ajustes: a linha fica "Pronta" e o progresso anda. Também a
  // cada segundo com o convite aberto: a liberação nem sempre devolve o foco.
  const reread = useCallback(() => permissionsStatus().then(setReport), []);
  useEffect(() => {
    if (open && active && !wasActive.current) void reread().catch(() => {});
    wasActive.current = active;
  }, [open, active, reread]);
  useRereadEvery(1000, reread, open);

  if (!report) return null;

  const enable = (item: PermissionItem) => {
    void enablePermission(item)
      .then(() => (permissionAction(item) === "request" ? permissionsStatus().then(setReport) : undefined))
      .catch((e) => toastError(t("permActionFailed"), e));
  };

  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent showCloseButton={false} className="max-w-[500px] gap-0 rounded-[18px] px-[26px] pt-[26px] pb-5">
        <PermissionsInviteBody
          report={report}
          version={shortVersion(version)}
          onEnable={enable}
          onClose={() => setOpen(false)}
        />
      </DialogContent>
    </Dialog>
  );
}

/** O corpo do convite, sem estado: desenha o relatório que recebe. */
export function PermissionsInviteBody({
  report,
  version,
  onEnable,
  onClose,
}: {
  report: PermissionsReport;
  version: string;
  onEnable: (item: PermissionItem) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const rows = inviteRows(report);
  const ready = rows.filter((i) => i.state === "granted").length;
  // A primeira que falta ganha o botão de marca.
  const brand = rows.find((i) => i.state !== "granted")?.id;

  return (
    <>
      <div className="flex items-center gap-3.5">
        <span className="grid size-12 shrink-0 place-items-center rounded-[13px] bg-[#0b0f1a] shadow-[0_6px_18px_rgba(0,0,0,.3)]">
          <TybaMark size={30} />
        </span>
        <div>
          <DialogTitle className="text-[19px] font-bold tracking-[-.01em] text-tyba-text">
            {t("permInviteTitle")}
          </DialogTitle>
          <div className="mt-0.5 text-[12.5px] text-tyba-text-muted">{t("permInviteSub", { version })}</div>
        </div>
      </div>
      <DialogDescription className="mt-3.5 mb-3 text-[13px] leading-[1.55] text-tyba-text-muted">
        {t("permInviteBody")}
      </DialogDescription>
      <div className="mb-1.5 flex items-center gap-2.5 text-[12px] text-tyba-text-faint">
        <span>{t("permInviteProgress", { count: ready, total: rows.length })}</span>
        <span className="h-1 flex-1 overflow-hidden rounded-[4px] bg-[color-mix(in_srgb,var(--tyba-text)_10%,transparent)]">
          <i
            className="block h-full bg-[var(--tyba-green)] transition-[width] duration-500"
            style={{ width: `${rows.length ? (ready / rows.length) * 100 : 0}%` }}
          />
        </span>
      </div>
      {rows.map((item) => {
        const done = item.state === "granted";
        return (
          <div
            key={item.id}
            data-invite-row={item.id}
            className="flex items-center gap-3 border-b border-[var(--tyba-line)] py-3 last:border-b-0"
          >
            <span
              className="grid size-[30px] shrink-0 place-items-center rounded-[8px] text-white"
              style={{ background: ICON[item.id].bg }}
              aria-hidden
            >
              {ICON[item.id].glyph}
            </span>
            <span
              className={`flex flex-1 flex-col gap-0.5 text-[13.5px] font-semibold ${done ? "text-tyba-text-muted" : "text-tyba-text"}`}
            >
              {t(`perm_${item.id}`)}
              <span className="text-[12.5px] leading-[1.4] font-normal text-tyba-text-muted">
                {t(`permInvite_${item.id}`)}
              </span>
            </span>
            {done ? (
              <SettingStatus tone="green">{t("permInviteReady")}</SettingStatus>
            ) : (
              <Button
                type="button"
                size="sm"
                variant={item.id === brand ? "default" : "outline"}
                className="h-7 rounded-[8px] px-2.5 text-[12px] has-[>svg]:px-2.5"
                onClick={() => onEnable(item)}
              >
                {t("permInviteEnable")}
                <ArrowUpRight size={13} />
              </Button>
            )}
          </div>
        );
      })}
      <div className="mt-4 flex items-center gap-2">
        <span className="text-[12px] text-tyba-text-faint">{t("permInviteLater")}</span>
        <span className="flex-1" />
        <Button type="button" size="sm" variant="ghost" onClick={onClose}>
          {t("permInviteNotNow")}
        </Button>
        <Button type="button" size="sm" variant="outline" onClick={onClose}>
          {t("permInviteDone")}
        </Button>
      </div>
    </>
  );
}
