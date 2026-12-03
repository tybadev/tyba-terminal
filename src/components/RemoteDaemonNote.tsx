import { Trans, useTranslation } from "react-i18next";
import { CheckCircle, Copy, HardDrives, Hash, Info, LockSimple, UploadSimple, Warning } from "@phosphor-icons/react";

import { writeClipboardText } from "../lib/clipboard";
import { socketDirLabel, targetLabel, type DaemonNoteAction, type PaneDaemonNote } from "../lib/remoteDaemon";
import { CODE, lingerCommand } from "./settings/RemoteDaemon";

const C = <code className={CODE} />;
const B = <b className="font-medium text-tyba-text" />;

const BTN = "inline-flex h-7 items-center gap-1.5 rounded-[6px] px-3 text-[12px] whitespace-nowrap disabled:opacity-45";
const BTN_PRIMARY = `${BTN} bg-[var(--tyba-primary)] font-medium text-tyba-text-inverse hover:brightness-95`;
const BTN_OUTLINE = `${BTN} text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-field)] hover:bg-tyba-text/5`;
const BTN_GHOST = `${BTN} text-tyba-text-muted hover:text-tyba-text`;
const BTN_QUIET = `${BTN} text-tyba-text-faint hover:text-tyba-text`;
const CHIP =
  "inline-flex h-[22px] items-center gap-1.5 rounded-[5px] px-2 font-mono text-[11.5px] font-normal text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border-field)]";

/**
 * O daemon do TYBA no host, no pane da sessão integrada (quadros 1 e 3 de
 * RemotoR1): a mesma peça do aviso do `ssh` digitado (`SshTypedNote`), sem
 * modal — o shell segue usável enquanto não se responde. Quem decide se o
 * cartão aparece e o que cada botão faz é o core (`remote::flow`).
 */
export function RemoteDaemonNote({
  note,
  alias,
  user,
  onAction,
}: {
  note: PaneDaemonNote;
  alias: string;
  /** O usuário do cadastro do Host; `null` quando o cadastro não diz. */
  user: string | null;
  onAction: (action: DaemonNoteAction) => void;
}) {
  const { t } = useTranslation();
  if (note.kind === "offer") {
    return (
      <div
        role="status"
        className="tyba-piece mx-[18px] mt-3 mb-3 grid max-w-[760px] grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 rounded-[8px] px-3.5 py-3"
      >
        <span className="row-span-5 flex size-7 items-center justify-center rounded-[7px] bg-tyba-blue-tint text-tyba-blue">
          <UploadSimple size={16} />
        </span>
        <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1.5 text-[13px] font-medium text-tyba-text">
          {t("remoteDaemonOfferTitle", { host: alias })}
          <span className={CHIP}>
            <HardDrives size={12} />
            {targetLabel(note.target)}
          </span>
        </div>
        <p className="m-0 text-[12px] leading-[18px] text-tyba-text-muted">
          {t("remoteDaemonOfferText", { host: alias })}
        </p>
        <ul className="m-0 mt-1 grid list-none gap-[3px] p-0 text-[11.5px] leading-[17px] text-tyba-text-muted">
          <li className="flex items-start gap-2">
            <UploadSimple size={12} className="mt-0.5 shrink-0 text-tyba-text-faint" />
            <span>
              <Trans i18nKey="remoteDaemonOfferSend" components={{ c: C }} />
            </span>
          </li>
          <li className="flex items-start gap-2">
            <Hash size={12} className="mt-0.5 shrink-0 text-tyba-text-faint" />
            <span>{t("remoteDaemonOfferHash")}</span>
          </li>
          <li className="flex items-start gap-2">
            <LockSimple size={12} className="mt-0.5 shrink-0 text-tyba-text-faint" />
            <span>
              {user ? (
                <Trans i18nKey="remoteDaemonOfferUser" values={{ user }} components={{ c: C }} />
              ) : (
                t("remoteDaemonOfferUserUnknown")
              )}
            </span>
          </li>
        </ul>
        <div className="mt-2 flex flex-wrap items-center gap-1.5">
          <button className={BTN_PRIMARY} disabled={note.busy} onClick={() => onAction("install")}>
            <UploadSimple size={13} />
            {t("remoteDaemonInstall")}
          </button>
          <button className={BTN_OUTLINE} disabled={note.busy} onClick={() => onAction("always")}>
            {t("remoteDaemonOfferAlways")}
          </button>
          <button className={BTN_GHOST} disabled={note.busy} onClick={() => onAction("not_now")}>
            {t("remoteDaemonOfferNotNow")}
          </button>
          <button className={BTN_QUIET} disabled={note.busy} onClick={() => onAction("never")}>
            {t("remoteDaemonOfferNever")}
          </button>
        </div>
        <p className="m-0 mt-0.5 flex items-center gap-1.5 text-[11.5px] text-tyba-text-faint">
          <Info size={12} className="shrink-0" />
          <span>{t("remoteDaemonOfferFoot")}</span>
        </p>
      </div>
    );
  }

  const d = note.daemon.checked?.daemon;
  if (d?.state !== "installed") return null;
  const cmd = lingerCommand(user);
  return (
    <div
      role="status"
      className="tyba-piece mx-[18px] mt-3 mb-3 grid max-w-[760px] grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 rounded-[8px] px-3.5 py-3"
    >
      <span className="row-span-5 flex size-7 items-center justify-center rounded-[7px] bg-tyba-green-tint text-tyba-green">
        <CheckCircle size={16} />
      </span>
      <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1.5 text-[13px] font-medium text-tyba-text">
        {t("remoteDaemonInstalledTitle", { host: alias })}
        <span className={CHIP}>v{d.version}</span>
        <span className="text-[11.5px] font-normal text-tyba-text-faint">{t("remoteDaemonInstalledHash")}</span>
      </div>
      {d.linger === false && (
        <div className="mt-1.5 grid gap-1.5 rounded-[7px] bg-tyba-amber/[.07] px-3 py-2.5 text-[12px] leading-[18px] text-tyba-text-muted shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-amber-fill)_55%,transparent)]">
          <div className="flex items-center gap-2 font-medium text-tyba-amber">
            <Warning size={14} className="shrink-0" />
            <span>
              {user ? (
                <Trans i18nKey="remoteDaemonLingerTitle" values={{ user }} components={{ c: C }} />
              ) : (
                t("remoteDaemonLingerTitleUnknown")
              )}
            </span>
          </div>
          <div>
            <Trans
              i18nKey="remoteDaemonLingerWhy"
              values={{ dir: socketDirLabel(d.socket_dir), host: alias }}
              components={{ c: C, b: B }}
            />
          </div>
          <div>{t("remoteDaemonLingerHow")}</div>
          <div className="flex items-center gap-2">
            <code className={`${CODE} px-2 py-1`}>{cmd}</code>
            <button
              className={`${BTN_OUTLINE} h-6 px-[9px] text-[11.5px]`}
              onClick={() => void writeClipboardText(cmd).catch(() => {})}
            >
              <Copy size={12} />
              {t("remoteDaemonCopy")}
            </button>
          </div>
        </div>
      )}
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        <button className={BTN_OUTLINE} onClick={() => onAction("got_it")}>
          {t("remoteDaemonGotIt")}
        </button>
        <button className={BTN_QUIET} onClick={() => onAction("quiet")}>
          {t("remoteDaemonQuiet", { host: alias })}
        </button>
      </div>
    </div>
  );
}
