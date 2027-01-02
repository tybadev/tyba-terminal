import { useCallback, useEffect, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import {
  ArrowClockwise,
  ArrowUpRight,
  Bell,
  HardDrive,
  Hammer,
  Info,
  Microphone,
  Monitor,
  SquaresFour,
  Warning,
  WifiHigh,
} from "@phosphor-icons/react";

import {
  permissionsConfirm,
  permissionsOpen,
  permissionsReopenStale,
  permissionsRequest,
  permissionsStatus,
  type PermissionId,
  type PermissionsReport,
} from "../../lib/ipc";
import { groupPermissions, newlyGranted, permissionAction, type PermissionItem } from "../../lib/macPermissions";
import { useRereadEvery } from "../../lib/rereadEvery";
import { pushToast, toastError } from "../../lib/toast";
import { useWindowActive } from "../../lib/useWindowActive";
import { SettingButton, SettingGroup, SettingLine, SettingNote, SettingStatus } from "./rows";

/** Ícone colorido de cada permissão no convite da primeira abertura (M3). A
 *  seção não usa mais: o quadro da 2.2 tirou os blocos de ícone das linhas. */
export const ICON: Record<PermissionId, { bg: string; glyph: React.ReactNode }> = {
  full_disk_access: { bg: "#8e8e93", glyph: <HardDrive size={16} /> },
  notifications: { bg: "#f0503c", glyph: <Bell size={16} /> },
  app_data: { bg: "#2f7cf6", glyph: <SquaresFour size={16} /> },
  screen_capture: { bg: "#8b5cf6", glyph: <Monitor size={16} /> },
  microphone: { bg: "#f59e0b", glyph: <Microphone size={16} /> },
  local_network: { bg: "#14b8a6", glyph: <WifiHigh size={16} /> },
  developer_tools: { bg: "#8e8e93", glyph: <Hammer size={16} /> },
};

/** Quanto o contorno verde da M4 fica aceso. */
const LIT_MS = 6000;
/** Releitura enquanto a seção está aberta (ver `useRereadEvery`). */
const REREAD_MS = 1000;

const MONO = <span className="font-mono" />;

/**
 * Configurações › Permissões do Mac (quadro Permissões do Mac 2.2, P1; M4 da
 * 2.1 na volta dos Ajustes). O
 * estado vem do core (`permissions_status`), lido ao abrir a seção e quando
 * a janela volta ao foco (a volta dos Ajustes do Sistema); aqui só se
 * desenha e se pede para abrir o painel ou mostrar o pedido do macOS.
 */
export function PermissionsSection() {
  const { t } = useTranslation();
  const [report, setReport] = useState<PermissionsReport | null>(null);
  // M4: a que acabou de virar "Ligado" e se o contorno ainda está aceso.
  const [fresh, setFresh] = useState<PermissionId | null>(null);
  const [lit, setLit] = useState(false);
  const [reopening, setReopening] = useState(false);
  const prev = useRef<PermissionsReport | null>(null);
  const active = useWindowActive();

  const load = useCallback(
    () =>
      permissionsStatus()
        .then((next) => {
        const turned = newlyGranted(prev.current, next);
        prev.current = next;
        setReport(next);
          if (turned.length > 0) {
            setFresh(turned[0]);
            setLit(true);
          }
        })
        .catch(() => {}),
    [],
  );

  // Lê ao abrir, de novo quando a janela volta ao foco (a volta dos Ajustes) e
  // a cada segundo enquanto a seção está aberta: a liberação nos Ajustes nem
  // sempre devolve o foco ao TYBA. A leitura inteira leva dezenas de ms.
  const wasActive = useRef(active);
  useEffect(() => {
    void load();
  }, [load]);
  useEffect(() => {
    if (active && !wasActive.current) void load();
    wasActive.current = active;
  }, [active, load]);
  useRereadEvery(REREAD_MS, load);

  useEffect(() => {
    if (!lit) return;
    const timer = setTimeout(() => setLit(false), LIT_MS);
    return () => clearTimeout(timer);
  }, [lit, fresh]);

  if (!report) return null;

  const { recommended, whenNeeded } = groupPermissions(report);

  const act = (item: PermissionItem) => {
    const action = permissionAction(item);
    if (action === "request") {
      void permissionsRequest(item.id)
        .then(load)
        .catch((e) => toastError(t("permActionFailed"), e));
    } else {
      void permissionsOpen(item.id).catch((e) => toastError(t("permActionFailed"), e));
    }
  };

  // Reabrir mata e abre de novo na mesma pasta: só pelo botão, nunca sozinho.
  const reopen = () => {
    if (reopening) return;
    setReopening(true);
    void permissionsReopenStale()
      .then((r) => {
        load();
        if (r.skipped_agents > 0)
          pushToast({ tone: "info", title: t("permReopenSkipped", { count: r.skipped_agents }) });
      })
      .catch((e) => toastError(t("permActionFailed"), e))
      .finally(() => setReopening(false));
  };

  const status = (item: PermissionItem, isFresh: boolean) => {
    switch (item.state) {
      case "granted":
        return <SettingStatus tone="green">{t(isFresh ? "permGrantedNow" : "permGranted")}</SettingStatus>;
      case "denied":
        return (
          <SettingStatus tone="amber" hollow>
            {t("permDenied")}
          </SettingStatus>
        );
      case "not_asked":
        return (
          <SettingStatus tone="faint" hollow>
            {t("permNotAsked")}
          </SettingStatus>
        );
      case "unknown":
        // Quadro: "Sem leitura" sem ponto, 500.
        return <span className="text-[13px] font-medium whitespace-nowrap text-tyba-text-faint">{t("permUnknown")}</span>;
      case "confirmed":
        // Palavra do dono, não leitura: sem o verde de "Ligado".
        return <SettingStatus tone="faint">{t("permConfirmed")}</SettingStatus>;
    }
  };

  // "Ligar ↗" abre os Ajustes; sem a seta, é o pedido do próprio macOS.
  const button = (item: PermissionItem) => {
    const action = permissionAction(item);
    if (!action) return null;
    return (
      <SettingButton onClick={() => act(item)}>
        {t("permTurnOn")}
        {action !== "request" && <ArrowUpRight size={16} />}
      </SettingButton>
    );
  };

  // Sem nenhuma forma de leitura, quem diz que ligou é o dono; o core diz em
  // quais vale, guarda e dá para desfazer.
  const confirmButton = (item: PermissionItem) => {
    if (!report.confirmable.includes(item.id)) return null;
    if (item.state !== "unknown" && item.state !== "confirmed") return null;
    const confirmed = item.state === "unknown";
    return (
      <SettingButton
        onClick={() =>
          void permissionsConfirm(item.id, confirmed)
            .then(load)
            .catch((e) => toastError(t("permConfirmFailed"), e))
        }
      >
        {t(confirmed ? "permConfirm" : "permConfirmUndo")}
      </SettingButton>
    );
  };

  const appDataNote = report.local_signature ? (
    <div className="-mt-1 flex items-start gap-2 text-[12.5px] leading-[18px] text-tyba-amber">
      <Warning size={14} className="mt-0.5 shrink-0" />
      <span>{t("permLocalSignature")}</span>
    </div>
  ) : undefined;

  // Com o 1Password instalado, a dica diz o que ligar (as duas linhas dele).
  const hintKey = (id: PermissionId) =>
    id === "app_data" && report.onepassword ? "perm_app_dataHint1Password" : `perm_${id}Hint`;

  const line = (item: PermissionItem) => (
    <SettingLine
      key={item.id}
      label={t(`perm_${item.id}`)}
      hint={<Trans i18nKey={hintKey(item.id)} components={{ m: MONO }} />}
      below={item.id === "app_data" ? appDataNote : undefined}
    >
      {status(item, item.id === fresh)}
      {button(item)}
      {confirmButton(item)}
    </SettingLine>
  );

  // M4: a linha que acabou de virar, com o contorno inteiro (nunca barra de um
  // lado só) e, se for o disco, em quantos panes o que já rodava segue sem.
  const freshBlock = (item: PermissionItem) => {
    const stale = item.id === "full_disk_access" ? report.stale_panes.length : 0;
    return (
      // Aceso, o contorno faz as vezes da divisória (quadro `.lit`); apagado,
      // volta a ser uma linha comum.
      <div
        key={item.id}
        className={`border-b transition-[border-color] duration-700 ${lit ? "border-transparent" : "border-[var(--tyba-line)]"}`}
      >
        <div
          className={`-mx-[18px] rounded-[14px] px-[18px] transition-[background-color,box-shadow] duration-700 [&_[data-setting-row]]:border-b-0 ${
            lit
              ? "bg-[color-mix(in_srgb,var(--tyba-green)_7%,transparent)] shadow-[0_0_0_1px_color-mix(in_srgb,var(--tyba-green)_40%,transparent),0_0_30px_2px_color-mix(in_srgb,var(--tyba-green)_14%,transparent)]"
              : ""
          }`}
        >
          {line(item)}
          {stale > 0 && (
            <div className="mb-3 flex items-center gap-2.5 rounded-[10px] bg-[color-mix(in_srgb,var(--tyba-text)_4%,transparent)] px-3 py-2.5 text-[12.5px] text-tyba-text-muted">
              <Info size={15} className="shrink-0" />
              <span className="flex-1">{t("permStalePanes", { count: stale })}</span>
              <SettingButton onClick={reopen} disabled={reopening}>
                <ArrowClockwise size={13} />
                {t("permReopenPanes", { count: stale })}
              </SettingButton>
            </div>
          )}
        </div>
      </div>
    );
  };

  const rows = (items: PermissionItem[]) => items.map((item) => (item.id === fresh ? freshBlock(item) : line(item)));

  return (
    <>
      <SettingGroup title={t("permGroupRecommended")}>{rows(recommended)}</SettingGroup>
      <SettingGroup title={t("permGroupWhenNeeded")}>
        {rows(whenNeeded)}
        <SettingNote>
          <span className="flex items-start gap-2">
            <Info size={14} className="mt-0.5 shrink-0" />
            <span>{t("permScopeNote")}</span>
          </span>
        </SettingNote>
      </SettingGroup>
    </>
  );
}
