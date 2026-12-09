import { Trans, useTranslation } from "react-i18next";
import {
  ArrowClockwise,
  ArrowsLeftRight,
  CaretDown,
  CaretRight,
  Info,
  Plus,
  Trash,
  UploadSimple,
  Warning,
} from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";
import type { RemoteHostDaemon } from "../../lib/ipc";
import {
  checkedAt,
  daemonRow,
  liveCounts,
  remoteSessionRows,
  removableSessions,
  socketDirLabel,
} from "../../lib/remoteDaemon";
import { SettingButton, SettingStatus } from "./rows";

/** O `code.c` do quadro: mono, fundo leve. */
export const CODE = "rounded-[4px] bg-tyba-text/5 px-[5px] py-px font-mono text-[.95em] text-tyba-text";
const C = <code className={CODE} />;

/** Botão pequeno do detalhe (`mbtn sm` do quadro: 28px). */
const SM = "h-7 rounded-[8px] px-2.5 text-[12px] has-[>svg]:px-2.5";

/** À direita da linha do Host: estado do daemon e o botão que cabe (quadro 2). */
export function DaemonStatusRight({
  daemon,
  busy,
  onInstall,
  onAllow,
}: {
  daemon: RemoteHostDaemon | undefined;
  busy: boolean;
  onInstall: () => void;
  onAllow: () => void;
}) {
  const { t } = useTranslation();
  const row = daemonRow(daemon);
  return (
    <>
      <SettingStatus tone={row.tone} hollow={row.hollow}>
        {t(row.labelKey, row.labelParams)}
      </SettingStatus>
      {row.action === "install" && (
        <SettingButton icon={<UploadSimple size={16} />} onClick={onInstall} disabled={busy}>
          {t("remoteDaemonInstall")}
        </SettingButton>
      )}
      {row.action === "allow" && (
        <SettingButton onClick={onAllow} disabled={busy}>
          {t("remoteDaemonAllow")}
        </SettingButton>
      )}
    </>
  );
}

/** A seta do detalhe, depois do Editar, só com o daemon instalado. */
export function DaemonCaret({
  daemon,
  open,
  onToggle,
}: {
  daemon: RemoteHostDaemon | undefined;
  open: boolean;
  onToggle: () => void;
}) {
  const { t } = useTranslation();
  if (!daemonRow(daemon).detail) return null;
  return (
    <Button
      type="button"
      variant="ghost"
      size="icon-sm"
      onClick={onToggle}
      aria-expanded={open}
      aria-label={t(open ? "remoteDaemonDetailClose" : "remoteDaemonDetailOpen")}
    >
      {open ? <CaretDown size={16} /> : <CaretRight size={16} />}
    </Button>
  );
}

/** O motivo na linha de baixo (`below`), sem caixa: não suportado, inseguro.
 * Na falha só da pasta de hooks, o "Remover do servidor" do detalhe (quadro
 * 4) vem junto: é o reparo de uma pasta mexida. */
export function DaemonReason({
  daemon,
  busy,
  onCheck,
  onRemove,
}: {
  daemon: RemoteHostDaemon | undefined;
  busy: boolean;
  onCheck: () => void;
  onRemove: () => void;
}) {
  const { t } = useTranslation();
  const row = daemonRow(daemon);
  const reason = row.reason;
  if (!reason) return null;
  const params = { ...reason.params, why: reason.params?.why ? t(reason.params.why) : undefined };
  return (
    <div className="flex items-center gap-3 text-[12.5px] leading-[18px] text-tyba-text-muted">
      <span className="min-w-0 flex-1 break-words">
        <Trans i18nKey={reason.key} values={params} components={{ c: C }} />
      </span>
      {reason.recheck && (
        <Button type="button" variant="outline" className={SM} onClick={onCheck} disabled={busy}>
          <ArrowClockwise size={14} />
          {t("remoteDaemonRecheck")}
        </Button>
      )}
      {row.remove && (
        <Button type="button" variant="destructive" className={SM} onClick={onRemove} disabled={busy}>
          <Trash size={14} />
          {t("remoteDaemonRemove")}
        </Button>
      )}
    </div>
  );
}

/** O detalhe do host instalado (quadros 4 e 5), aberto pela seta. */
export function DaemonDetail({
  daemon,
  user,
  busy,
  onCheck,
  onRemove,
  here,
  onOpen,
}: {
  daemon: RemoteHostDaemon;
  user: string | null;
  busy: boolean;
  onCheck: () => void;
  onRemove: () => void;
  /** Ids das sessões deste app: a que já está numa aba diz "na aba". */
  here: ReadonlySet<string>;
  /** R2: "Abrir" por linha e "Nova sessão no daemon" (`id` nulo). Sem ela,
   * a tabela é só leitura. */
  onOpen?: (id: string | null) => void;
}) {
  const { t } = useTranslation();
  const checked = daemon.checked;
  if (checked?.daemon.state !== "installed") return null;
  const d = checked.daemon;
  const when = checkedAt(checked.at_ms);
  const consent =
    daemon.consent.kind === "always"
      ? t("remoteDaemonConsentAlways")
      : daemon.consent.kind === "version"
        ? t("remoteDaemonConsentVersion", { version: daemon.consent.version })
        : t("remoteDaemonConsentAsk");
  const kv: [string, React.ReactNode, boolean][] = [
    [t("remoteDaemonKvBinary"), d.path, true],
    [t("remoteDaemonKvChecked"), t(when.key, when), false],
  ];
  if (d.socket_dir) kv.push([t("remoteDaemonKvSocket"), d.socket_dir, true]);
  if (d.link)
    kv.push([
      t("remoteDaemonKvLink"),
      t(d.link === "bridged" ? "remoteDaemonLinkBridged" : "remoteDaemonLinkForwarded"),
      false,
    ]);
  // Instalado só fica com a pasta de hooks conferida (R2 bloco 7): sem ela o
  // estado é a falha, com "Remover do servidor".
  kv.push([t("remoteDaemonKvGuard"), t("remoteDaemonGuardChecked"), false]);
  // SSH fase 2 (quadro SshAgenteRemoto, S4): instalado também só fica com a
  // pasta do agente conferida, então a linha é sempre a verde.
  kv.push([
    t("remoteDaemonKvAgent"),
    <>
      <span className="font-semibold text-tyba-green">{t("remoteDaemonAgentChecked")}</span>
      {` · ${t("remoteDaemonAgentSameSha")}`}
    </>,
    false,
  ]);
  kv.push([t("remoteDaemonKvConsent"), consent, false]);
  const sessions = d.sessions;
  const rows = remoteSessionRows(sessions, here);
  return (
    <div className="my-0.5 grid gap-3">
      <dl className="m-0 grid grid-cols-[120px_minmax(0,1fr)] gap-x-3.5 gap-y-[5px] text-[12.5px] leading-[18px]">
        {kv.map(([k, v, mono]) => (
          <div key={k} className="contents">
            <dt className="text-tyba-text-faint">{k}</dt>
            <dd className={`m-0 min-w-0 truncate text-tyba-text-muted ${mono ? "font-mono" : ""}`}>{v}</dd>
          </div>
        ))}
      </dl>
      <div className="flex items-start gap-2 text-[12.5px] leading-[18px] text-tyba-text-muted">
        <Info size={14} className="mt-px shrink-0 text-tyba-blue" />
        <span>{t("remoteDaemonAgentNote")}</span>
      </div>
      {d.link === "bridged" && (
        <div className="flex items-start gap-2 text-[12.5px] leading-[18px] text-tyba-text-muted">
          <ArrowsLeftRight size={14} className="mt-px shrink-0 text-tyba-blue" />
          <span>
            <Trans
              i18nKey="remoteDaemonBridged"
              components={{ c: C, b: <b className="font-medium text-tyba-text" /> }}
            />
          </span>
        </div>
      )}
      {d.linger === false && (
        <div className="flex items-start gap-2 text-[12.5px] leading-[18px] text-tyba-text-muted">
          <Warning size={14} className="mt-px shrink-0 text-tyba-amber" />
          <span>
            <Trans
              i18nKey="remoteDaemonLingerNote"
              values={{ dir: socketDirLabel(d.socket_dir), cmd: lingerCommand(user) }}
              components={{ c: C }}
            />
          </span>
        </div>
      )}
      {sessions && (
        <>
          <div className="flex items-baseline gap-2.5 text-[12.5px] font-semibold text-tyba-text">
            {t("remoteDaemonSessions")}
            <span className="text-[12px] font-normal text-tyba-text-faint">
              {t("remoteDaemonSessionsMeta", { count: sessions.length })}
            </span>
          </div>
          {rows.length > 0 && (
            <table className="w-full border-collapse text-[12.5px]">
              <thead>
                <tr className="text-left text-[11.5px] text-tyba-text-faint [&>th]:pr-3 [&>th:last-child]:pr-0">
                  <th className="w-[130px] border-b border-[var(--tyba-line)] pb-1.5 font-medium">
                    {t("remoteDaemonColName")}
                  </th>
                  <th className="w-[110px] border-b border-[var(--tyba-line)] pb-1.5 font-medium">
                    {t("remoteDaemonColSession")}
                  </th>
                  <th className="w-[90px] border-b border-[var(--tyba-line)] pb-1.5 font-medium">
                    {t("remoteDaemonColSize")}
                  </th>
                  <th className="w-[150px] border-b border-[var(--tyba-line)] pb-1.5 font-medium">
                    {t("remoteDaemonColState")}
                  </th>
                  <th className="border-b border-[var(--tyba-line)] pb-1.5 font-medium">
                    {t("remoteDaemonColWhere")}
                  </th>
                  <th className="w-[80px] border-b border-[var(--tyba-line)] pb-1.5" />
                </tr>
              </thead>
              <tbody className="[&>tr:last-child>td]:border-b-0">
                {rows.map((r) => (
                  <tr key={r.id} className="[&>td]:border-b [&>td]:border-[var(--tyba-border-soft)] [&>td]:py-[7px] [&>td]:whitespace-nowrap [&>td]:text-tyba-text-muted [&>td]:pr-3 [&>td:last-child]:pr-0">
                    <td className="max-w-[130px] truncate text-tyba-text!">{r.label ?? "—"}</td>
                    <td className="font-mono">{r.shortId}</td>
                    <td className="font-mono">{r.size}</td>
                    <td>
                      {r.alive ? (
                        <SettingStatus tone="green">{t("remoteDaemonAlive")}</SettingStatus>
                      ) : (
                        <SettingStatus tone="faint" hollow>
                          {r.exitCode === null
                            ? t("remoteDaemonExitedNoCode")
                            : t("remoteDaemonExited", { code: r.exitCode })}
                        </SettingStatus>
                      )}
                    </td>
                    <td>
                      {r.where === "here" ? (
                        <span className="text-tyba-cyan">{t("remoteDaemonWhereHere")}</span>
                      ) : r.where === "elsewhere" ? (
                        <span className="text-tyba-blue">{t("remoteDaemonWhereElsewhere")}</span>
                      ) : r.where === "orbit" ? (
                        <span className="text-tyba-text-faint">{t("remoteSessionOrbit")}</span>
                      ) : (
                        <span className="text-tyba-text-faint">—</span>
                      )}
                    </td>
                    <td className="text-right">
                      {r.where === "here" ? (
                        <span className="text-[12px] text-tyba-text-faint">{t("remoteDaemonInTab")}</span>
                      ) : r.canOpen && onOpen ? (
                        <Button
                          type="button"
                          variant="outline"
                          className={SM}
                          onClick={() => onOpen(r.id)}
                          disabled={busy}
                        >
                          {t("remoteDaemonOpen")}
                        </Button>
                      ) : null}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </>
      )}
      <div className="flex items-center gap-2">
        {onOpen && (
          <Button type="button" variant="outline" className={SM} onClick={() => onOpen(null)} disabled={busy}>
            <Plus size={14} />
            {t("remoteDaemonNewSession")}
          </Button>
        )}
        <Button type="button" variant="outline" className={SM} onClick={onCheck} disabled={busy}>
          <ArrowClockwise size={14} />
          {t("remoteDaemonRecheck")}
        </Button>
        <span className="flex-1" />
        <Button type="button" variant="destructive" className={SM} onClick={onRemove} disabled={busy}>
          <Trash size={14} />
          {t("remoteDaemonRemove")}
        </Button>
      </div>
    </div>
  );
}

/** `loginctl enable-linger <usuário>`; sem usuário no cadastro, o do login. */
export function lingerCommand(user: string | null): string {
  return user ? `loginctl enable-linger ${user}` : "loginctl enable-linger";
}

/** O daemon anterior (v7) que segue vivo no host (quadro SshAgenteRemoto,
 * S4, decisão 7): o aviso com a contagem e "Encerrar daemon anterior". */
export function PreviousDaemonNote({
  alias,
  daemon,
  busy,
  onEnd,
}: {
  alias: string;
  daemon: RemoteHostDaemon | undefined;
  busy: boolean;
  onEnd: () => void;
}) {
  const { t } = useTranslation();
  const d = daemon?.checked?.daemon;
  const previous = d?.state === "installed" ? d.previous : undefined;
  if (!previous || previous.alive === 0) return null;
  return (
    <div className="flex items-center gap-2 text-[12.5px] leading-[18px] text-tyba-text-muted">
      <Warning size={14} className="shrink-0 text-tyba-amber" />
      <span className="flex-1">
        {t("remoteDaemonPreviousNote", { host: alias, count: previous.alive })}
      </span>
      <Button type="button" variant="destructive" className={SM} onClick={onEnd} disabled={busy}>
        {t("remoteDaemonPreviousEnd")}
      </Button>
    </div>
  );
}

/** A confirmação do "Encerrar daemon anterior": nada morre sem ela. */
export function EndPreviousDialog({
  alias,
  daemon,
  busy,
  onCancel,
  onConfirm,
}: {
  alias: string;
  daemon: RemoteHostDaemon | undefined;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { t } = useTranslation();
  const d = daemon?.checked?.daemon;
  const previous = d?.state === "installed" ? d.previous : undefined;
  const alive = previous?.alive ?? 0;
  const held = previous?.held ?? 0;
  return (
    <Dialog open onOpenChange={(open) => !open && onCancel()}>
      <DialogContent
        role="alertdialog"
        showCloseButton={false}
        className={`grid w-[460px] max-w-[460px] gap-2.5 rounded-[14px] px-[22px] pt-[22px] pb-[18px] ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`}
      >
        <DialogTitle className="m-0 text-[16px] leading-[22px] font-bold">
          {t("remoteDaemonPreviousTitle", { host: alias })}
        </DialogTitle>
        <DialogDescription asChild>
          <div className="grid gap-2.5 text-[13px] leading-5 text-tyba-text-muted">
            <p className="m-0">
              {t("remoteDaemonPreviousBody", { host: alias, count: alive })}
              {held > 0 && ` ${t("remoteDaemonPreviousHeld", { count: held })}`}
            </p>
          </div>
        </DialogDescription>
        <div className="mt-2 flex justify-end gap-2">
          <Button type="button" variant="outline" size="sm" autoFocus onClick={onCancel}>
            {t("cancel")}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="destructive"
            className="border-transparent bg-tyba-red text-white shadow-none hover:bg-tyba-red/90"
            onClick={onConfirm}
            disabled={busy || alive === 0}
          >
            {t("remoteDaemonPreviousEnd")}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}

/** A confirmação do "Remover do servidor" (quadro 2b). */
export function RemoveDaemonDialog({
  alias,
  daemon,
  busy,
  onCancel,
  onConfirm,
}: {
  alias: string;
  daemon: RemoteHostDaemon | undefined;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { t } = useTranslation();
  const { alive, attached } = liveCounts(removableSessions(daemon));
  const attachedKey =
    attached === 0 ? null : alive === 1 ? "remoteDaemonRemoveAttachedOnly" : "remoteDaemonRemoveAttached";
  return (
    <Dialog open onOpenChange={(open) => !open && onCancel()}>
      <DialogContent
        role="alertdialog"
        showCloseButton={false}
        className={`grid w-[460px] max-w-[460px] gap-2.5 rounded-[14px] px-[22px] pt-[22px] pb-[18px] ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`}
      >
        <DialogTitle className="m-0 text-[16px] leading-[22px] font-bold">
          {t("remoteDaemonRemoveTitle", { host: alias })}
        </DialogTitle>
        <DialogDescription asChild>
          <div className="grid gap-2.5 text-[13px] leading-5 text-tyba-text-muted">
            <p className="m-0">
              <Trans i18nKey="remoteDaemonRemoveBody" values={{ host: alias }} components={{ c: C }} />
              {alive > 0 && (
                <>
                  {" "}
                  <Trans
                    i18nKey="remoteDaemonRemoveLive"
                    count={alive}
                    components={{ b: <b className="font-semibold text-tyba-text" /> }}
                  />
                  {attachedKey && t(attachedKey, { count: attached })}.
                </>
              )}
            </p>
            <p className="m-0">{t("remoteDaemonRemoveAfter", { host: alias })}</p>
          </div>
        </DialogDescription>
        <div className="mt-2 flex justify-end gap-2">
          <Button type="button" variant="outline" size="sm" autoFocus onClick={onCancel}>
            {t("cancel")}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="destructive"
            className="border-transparent bg-tyba-red text-white shadow-none hover:bg-tyba-red/90"
            onClick={onConfirm}
            disabled={busy}
          >
            <Trash size={16} />
            {alive > 0 ? t("remoteDaemonRemoveConfirm", { count: alive }) : t("remoteDaemonRemoveConfirmPlain")}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}

