import { useCallback, useEffect, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { ArrowUpRight, Check, Copy, Info, Warning } from "@phosphor-icons/react";

import { openExternalUrl, writeClipboardText } from "../../lib/clipboard";
import { COMMAND_GROUPS, commandTarget, commandView, TRY_COPY, TRY_LINES } from "../../lib/cliInstall";
import {
  cliInstallCommand,
  cliInstallSkill,
  cliInstallStatus,
  cliUninstallCommand,
  type CliInstallReport,
} from "../../lib/ipc";
import { cliDocsUrl, cliGuideUrl } from "../../lib/links";
import { toastError } from "../../lib/toast";
import { useWindowActive } from "../../lib/useWindowActive";
import { SettingButton, SettingGroup, SettingLine, SettingNote, SettingStatus } from "./rows";

/** O `<code class="cmd">` do quadro: comando curto no meio do texto. */
function Cmd({ children }: { children?: React.ReactNode }) {
  return (
    <code className="rounded-[4px] bg-[color-mix(in_srgb,var(--tyba-text)_5%,transparent)] px-[5px] py-px font-mono text-[.95em] whitespace-nowrap text-tyba-text">
      {children}
    </code>
  );
}

/** A caixa de código do quadro (a do Tailnet). */
const CODE_BOX =
  "overflow-x-auto rounded-[9px] bg-[color-mix(in_srgb,var(--tyba-text)_5%,transparent)] px-3 py-2.5 font-mono text-[12px] leading-[18px] whitespace-pre text-tyba-text-muted";

/** "Copiar" que vira "Copiado" por um instante. */
function CopyButton({ text, onCopied }: { text: string; onCopied?: () => void }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  return (
    <SettingButton
      icon={copied ? <Check size={16} /> : <Copy size={16} />}
      onClick={() =>
        void writeClipboardText(text).then(() => {
          setCopied(true);
          onCopied?.();
          setTimeout(() => setCopied(false), 1500);
        })
      }
    >
      {copied ? t("tailnetCopied") : t("tailnetCopy")}
    </SettingButton>
  );
}

/**
 * Configurações › CLI (quadro "Configurações › CLI · 2.2", S1–S4). O estado
 * vem do core (`cli_install_status`), lido ao abrir a seção e quando a janela
 * volta ao foco (o dono pôs a linha no rc num terminal); aqui só se desenha e
 * se pede instalar, remover ou instalar a skill.
 */
export function CliSection() {
  const { t, i18n } = useTranslation();
  const [report, setReport] = useState<CliInstallReport | null>(null);
  const [busy, setBusy] = useState(false);
  const active = useWindowActive();
  // Copiou a linha do shell: a volta do terminal relê já, sem o intervalo.
  const freshOnFocus = useRef(false);

  const load = useCallback(
    (fresh: boolean) =>
      cliInstallStatus(fresh)
        .then(setReport)
        .catch((e) => toastError(t("cliStatusFailed"), e)),
    [t],
  );
  useEffect(() => {
    if (!active) return;
    void load(freshOnFocus.current);
    freshOnFocus.current = false;
  }, [active, load]);

  const act = (run: () => Promise<void>, failure: string) => {
    setBusy(true);
    run()
      .catch((e) => toastError(t(failure), e))
      .finally(() => {
        setBusy(false);
        void load(true);
      });
  };

  const view = report ? commandView(report) : null;
  // O primeiro estado espera o shell de login (até 3 s).
  const checking = (
    <SettingStatus tone="faint" hollow>
      {t("cliChecking")}
    </SettingStatus>
  );
  const target = report ? commandTarget(report) : null;
  const hint = report?.path_hint;

  const pathBox = hint && (
    <div className="mt-[-4px] grid gap-2.5">
      <div className="flex items-start gap-2 text-[12.5px] leading-[18px] text-tyba-amber">
        <Warning size={14} className="mt-px shrink-0" />
        <span>
          {hint.rc_file
            ? t("cliOffPathNote", { rc: hint.rc_file })
            : t("cliOffPathNoteAny")}
        </span>
      </div>
      <div className="flex items-center gap-2">
        <div className={`${CODE_BOX} flex-1 text-tyba-text`}>{hint.line}</div>
        <CopyButton text={hint.line} onCopied={() => (freshOnFocus.current = true)} />
      </div>
    </div>
  );

  const commandNote = view?.note && (
    <div className="flex items-start gap-2 text-[12.5px] leading-[18px] text-tyba-text-muted">
      <Info size={14} className="mt-px shrink-0" />
      <span className="break-all">{t(view.note, { target })}</span>
    </div>
  );

  return (
    <>
      <SettingGroup title={t("cliGroupInstall")}>
        <SettingLine
          label={<Trans i18nKey="cliCommand" components={{ cmd: <Cmd /> }} />}
          hint={t("cliCommandHint")}
          below={
            view && (view.pathHint || view.note) ? (
              <div className="grid gap-2.5">
                {commandNote}
                {view.pathHint && pathBox}
              </div>
            ) : undefined
          }
        >
          {!report && checking}
          {view && (
            <SettingStatus tone={view.tone} hollow={view.hollow}>
              {t(view.status)}
            </SettingStatus>
          )}
          {view?.action === "install" && (
            <SettingButton disabled={busy} onClick={() => act(cliInstallCommand, "cliInstallFailed")}>
              {t("cliInstall")}
            </SettingButton>
          )}
          {view?.action === "reinstall" && (
            <SettingButton disabled={busy} onClick={() => act(cliInstallCommand, "cliInstallFailed")}>
              {t("cliReinstall")}
            </SettingButton>
          )}
          {view?.action === "remove" && (
            <SettingButton tone="ghost" disabled={busy} onClick={() => act(cliUninstallCommand, "cliRemoveFailed")}>
              {t("cliRemove")}
            </SettingButton>
          )}
        </SettingLine>
        <SettingLine
          label={t("cliSkill")}
          hint={<Trans i18nKey="cliSkillHint" components={{ cmd: <Cmd /> }} />}
        >
          {!report && checking}
          {report?.skill === "installed" && (
            <>
              <SettingStatus tone="green">{t("cliSkillInstalled")}</SettingStatus>
              <SettingButton tone="ghost" disabled={busy} onClick={() => act(cliInstallSkill, "cliSkillFailed")}>
                {t("cliReinstall")}
              </SettingButton>
            </>
          )}
          {report?.skill === "not_installed" && (
            <>
              <SettingStatus tone="faint" hollow>
                {t("cliSkillNotInstalled")}
              </SettingStatus>
              <SettingButton disabled={busy} onClick={() => act(cliInstallSkill, "cliSkillFailed")}>
                {t("cliSkillInstall")}
              </SettingButton>
            </>
          )}
          {report?.skill === "no_agent" && (
            <SettingStatus tone="faint" hollow>
              {t("cliSkillNoAgent")}
            </SettingStatus>
          )}
        </SettingLine>
      </SettingGroup>

      <SettingGroup title={t("cliGroupStart")}>
        <SettingLine
          label={t("cliTry")}
          hint={t("cliTryHint")}
          below={
            <div className={CODE_BOX}>
              {TRY_LINES.map((l) => (
                <div key={l.cmd}>
                  {l.cmd.padEnd(29)}
                  <span className="text-tyba-text-faint"># {t(l.note)}</span>
                </div>
              ))}
            </div>
          }
        >
          <CopyButton text={TRY_COPY} />
        </SettingLine>
        <SettingLine label={t("cliDocs")} hint={t("cliDocsHint")}>
          <SettingButton tone="ghost" onClick={() => void openExternalUrl(cliDocsUrl(i18n.language))}>
            CLI
            <ArrowUpRight size={16} />
          </SettingButton>
          <SettingButton tone="ghost" onClick={() => void openExternalUrl(cliGuideUrl(i18n.language))}>
            {t("cliGuide")}
            <ArrowUpRight size={16} />
          </SettingButton>
        </SettingLine>
      </SettingGroup>

      <SettingGroup title={t("cliGroupCommands")}>
        {COMMAND_GROUPS.map((group) => (
          <SettingLine
            key={group.title}
            label={t(group.title)}
            hint={
              <span className="mt-1 flex flex-wrap gap-1.5">
                {group.commands.map((c) => (
                  <Cmd key={c}>{c}</Cmd>
                ))}
              </span>
            }
          />
        ))}
        <SettingNote>
          <span className="flex items-start gap-2">
            <Info size={14} className="mt-px shrink-0" />
            <span>
              <Trans i18nKey="cliCommandsNote" components={{ cmd: <Cmd /> }} />
            </span>
          </span>
        </SettingNote>
      </SettingGroup>
    </>
  );
}
