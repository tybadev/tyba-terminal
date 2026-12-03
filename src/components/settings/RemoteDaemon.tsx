import { Trans, useTranslation } from "react-i18next";
import {
  ArrowClockwise,
  ArrowsLeftRight,
  CaretDown,
  CaretRight,
  Trash,
  UploadSimple,
  Warning,
} from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";
import type { RemoteHostDaemon } from "../../lib/ipc";
import { checkedAt, daemonRow, liveCounts, removableSessions, socketDirLabel } from "../../lib/remoteDaemon";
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
}: {
  daemon: RemoteHostDaemon;
  user: string | null;
  busy: boolean;
  onCheck: () => void;
  onRemove: () => void;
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
  kv.push([t("remoteDaemonKvConsent"), consent, false]);
  const sessions = d.sessions;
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
          {sessions.length > 0 && (
            <table className="w-full border-collapse text-[12.5px]">
              <thead>
                <tr className="text-left text-[11.5px] text-tyba-text-faint">
                  <th className="w-[150px] border-b border-[var(--tyba-line)] pb-1.5 font-medium">
                    {t("remoteDaemonColSession")}
                  </th>
                  <th className="w-[110px] border-b border-[var(--tyba-line)] pb-1.5 font-medium">
                    {t("remoteDaemonColSize")}
                  </th>
                  <th className="w-[170px] border-b border-[var(--tyba-line)] pb-1.5 font-medium">
                    {t("remoteDaemonColState")}
                  </th>
                  <th className="border-b border-[var(--tyba-line)] pb-1.5 font-medium">
                    {t("remoteDaemonColAttached")}
                  </th>
                </tr>
              </thead>
              <tbody className="[&>tr:last-child>td]:border-b-0">
                {sessions.map((s) => (
                  <tr key={s.id} className="[&>td]:border-b [&>td]:border-[var(--tyba-border-soft)] [&>td]:py-[7px] [&>td]:whitespace-nowrap [&>td]:text-tyba-text-muted">
                    <td className="font-mono text-tyba-text!">{s.id.slice(0, 8)}</td>
                    <td className="font-mono">
                      {s.cols}×{s.rows}
                    </td>
                    <td>
                      {s.alive ? (
                        <SettingStatus tone="green">{t("remoteDaemonAlive")}</SettingStatus>
                      ) : (
                        <SettingStatus tone="faint" hollow>
                          {s.exit_code === null
                            ? t("remoteDaemonExitedNoCode")
                            : t("remoteDaemonExited", { code: s.exit_code })}
                        </SettingStatus>
                      )}
                    </td>
                    <td>
                      {s.attached ? (
                        <>
                          <span className="text-tyba-blue">{t("remoteDaemonAttachedYes")}</span>{" "}
                          <span className="text-tyba-text-faint">{t("remoteDaemonAttachedOther")}</span>
                        </>
                      ) : (
                        <span className="text-tyba-text-faint">{t("remoteDaemonAttachedNo")}</span>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </>
      )}
      <div className="flex items-center gap-2">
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

