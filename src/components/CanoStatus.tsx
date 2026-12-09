import { useState } from "react";
import {
  ArrowClockwise,
  CircleNotch,
  Copy,
  GearSix,
  PencilSimple,
  Warning,
  WarningOctagon,
} from "@phosphor-icons/react";

import i18n from "../i18n";
import { PLATE, PLATE_FLOAT, PLATE_LINE } from "./plate";
import { writeClipboardText } from "../lib/clipboard";
import { canoDisplay, failureCopy, nextInDrop } from "../lib/canoFailure";
import type { CanoFailure, ConnectionState, RemoteInstall } from "../lib/ipc";

export interface CanoRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

interface Props {
  rect: CanoRect | null;
  visible: boolean;
  connection: ConnectionState | undefined;
  failure: CanoFailure | null | undefined;
  /** `ssh-keygen -R …` do Host, para a digital trocada. */
  knownHostsCommand: string | null;
  onRetry?: () => void;
  onEditHost?: () => void;
  /** Sessão no daemon deste Host (R2, quadro 2): os textos dizem o Host, e
   * o "Reconectar" vale também enquanto a volta espera. */
  host?: string | null;
  /** S3d: o agente da aba de host esperava quando a conexão caiu. */
  agentWait?: "permission" | "reply" | null;
  /** S5: o connect da aba de host instala o agente do TYBA (ou falhou). */
  install?: RemoteInstall | null;
  /** S5b: "Configurações" (Hosts SSH). */
  onOpenSettings?: () => void;
}

const paneBox = (rect: CanoRect) => ({
  position: "absolute" as const,
  left: `${rect.left}%`,
  top: `${rect.top}%`,
  width: `${rect.width}%`,
  height: `${rect.height}%`,
});

function CopyCommand({ command }: { command: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <div className="flex items-center gap-1.5 rounded-[3px] border border-tyba-red/30 bg-tyba-bg px-2 py-1">
      <code className="min-w-0 flex-1 select-all truncate font-mono text-[11px] text-tyba-text">
        {command}
      </code>
      <button
        type="button"
        onClick={() =>
          void writeClipboardText(command)
            .then(() => setCopied(true))
            .catch(() => {})
        }
        className="flex shrink-0 items-center gap-1 font-mono text-[10px] text-tyba-text-faint hover:text-tyba-text"
      >
        <Copy size={11} />
        {i18n.t(copied ? "canoCopied" : "canoCopyCommand")}
      </button>
    </div>
  );
}

export function CanoStatus({
  rect: paneRect,
  visible,
  connection,
  failure,
  knownHostsCommand,
  onRetry,
  onEditHost,
  host = null,
  agentWait = null,
  install = null,
  onOpenSettings,
}: Props) {
  // Ajuste de estado durante o render: a fase anterior decide se um
  // `connecting` é tentativa dentro de uma queda.
  const [track, setTrack] = useState({ connection, inDrop: false });
  let inDrop = track.inDrop;
  if (track.connection !== connection) {
    inDrop = nextInDrop(track.inDrop, connection);
    setTrack({ connection, inDrop });
  }

  const display = canoDisplay(connection, failure, inDrop);
  // Na aba do daemon, "conectando a <host>…" e "desconectada" (quadro 2a/2d).
  const label = (key: string) =>
    host && key === "sshConnecting"
      ? i18n.t("remoteConnecting", { host })
      : host && key === "sshDropped"
        ? i18n.t("remoteDropped")
        : i18n.t(key);

  if (host && install && connection !== "live" && visible && paneRect) {
    return install.state === "installing" ? (
      <div
        className="z-10 flex flex-col items-center justify-center gap-2 bg-tyba-paper-solid/90"
        style={paneBox(paneRect)}
      >
        <CircleNotch
          size={14}
          className="animate-spin text-tyba-text-faint"
          weight="bold"
        />
        <span className="font-mono text-[11px] text-tyba-text-faint">
          {i18n.t("remoteInstalling", { host })}
        </span>
        <span className="font-mono text-[10px] text-tyba-text-faint/70">
          {i18n.t("remoteInstallingSub")}
        </span>
      </div>
    ) : (
      <div
        className="pointer-events-none z-10 flex items-end justify-center p-3"
        style={paneBox(paneRect)}
      >
        <div
          role="alert"
          className={`pointer-events-auto flex w-full max-w-xl flex-col gap-2 p-3 ${PLATE} ${PLATE_FLOAT} border-tyba-red/60`}
        >
          <div className="flex items-start gap-2">
            <Warning size={16} weight="fill" className="mt-0.5 shrink-0 text-tyba-red" />
            <div className="min-w-0 flex-1">
              <p className="text-[13px] font-semibold text-tyba-red">
                {i18n.t("remoteInstallFailed", { host })}
              </p>
              <p className="mt-0.5 text-[12px] text-tyba-text-muted">
                {i18n.t("remoteInstallFailedHint")}
              </p>
            </div>
          </div>
          {install.detail && (
            <p className="break-words font-mono text-[10px] text-tyba-text-faint">
              {install.detail}
            </p>
          )}
          <div className="flex items-center justify-end gap-1.5">
            {onOpenSettings && (
              <button
                type="button"
                onClick={onOpenSettings}
                className="flex items-center gap-1 rounded-[6px] border border-tyba-border px-2 py-1 font-mono text-[10px] text-tyba-text hover:bg-tyba-raised"
              >
                <GearSix size={11} />
                {i18n.t("settings")}
              </button>
            )}
            {onRetry && (
              <button
                type="button"
                onClick={onRetry}
                className="flex items-center gap-1 rounded-[6px] border border-transparent bg-[var(--tyba-primary)] px-2 py-1 font-mono text-[10px] text-tyba-text-inverse hover:brightness-95"
              >
                <ArrowClockwise size={11} />
                {i18n.t("canoRetry")}
              </button>
            )}
          </div>
        </div>
      </div>
    );
  }

  if (display.kind === "none" || !visible || !paneRect) return null;
  const rect = paneRect;

  if (display.kind === "strip") {
    // Embaixo e sem capturar clique: o prompt de senha/passphrase nasce no
    // topo de um pane recém-aberto e precisa continuar visível e digitável.
    return (
      <div
        className="pointer-events-none z-10 flex items-end justify-center"
        style={paneBox(rect)}
      >
        <div className={`mb-2 flex items-center gap-2 rounded-[6px] border ${PLATE_LINE} ${PLATE_FLOAT} px-2.5 py-1`}>
          <CircleNotch
            size={12}
            className="animate-spin text-tyba-text-faint"
            weight="bold"
          />
          <span className="font-mono text-[11px] text-tyba-text-faint">
            {label(display.labelKey)}
          </span>
        </div>
      </div>
    );
  }

  if (display.kind === "overlay") {
    return (
      <div
        className="z-10 flex flex-col items-center justify-center gap-2 bg-tyba-paper-solid/90"
        style={paneBox(rect)}
      >
        {display.spinner && (
          <CircleNotch
            size={14}
            className="animate-spin text-tyba-text-faint"
            weight="bold"
          />
        )}
        <span className="font-mono text-[11px] text-tyba-text-faint">
          {label(display.labelKey)}
        </span>
        <span className="font-mono text-[10px] text-tyba-text-faint/70">
          {host
            ? [
                agentWait === "permission"
                  ? i18n.t("remoteAgentAskedOnDrop")
                  : agentWait === "reply"
                    ? i18n.t("remoteAgentWaitedOnDrop")
                    : null,
                i18n.t("remoteSessionAliveOn", { host }),
              ]
                .filter(Boolean)
                .join(" · ")
            : i18n.t("sshSessionAlive")}
        </span>
        {(display.retry || host) && onRetry && (
          <button
            type="button"
            onClick={onRetry}
            className="mt-1 flex items-center gap-1 rounded-[6px] border border-tyba-border px-2 py-1 font-mono text-[10px] text-tyba-text hover:bg-tyba-raised"
          >
            {host && <ArrowClockwise size={11} />}
            {i18n.t("sshReconnect")}
          </button>
        )}
      </div>
    );
  }

  const { reason, detail } = display.failure;
  const copy = failureCopy(reason);
  const danger = copy.tone === "danger";
  // Cartão embaixo: a saída do `ssh` que explica a falha fica visível acima.
  return (
    <div
      className="pointer-events-none z-10 flex items-end justify-center p-3"
      style={paneBox(rect)}
    >
      <div
        role="alert"
        className={`pointer-events-auto flex w-full max-w-xl flex-col gap-2 p-3 ${PLATE} ${PLATE_FLOAT} ${
          danger ? "border-tyba-red/60" : "border-tyba-amber/50"
        }`}
      >
        <div className="flex items-start gap-2">
          {danger ? (
            <WarningOctagon size={16} weight="fill" className="mt-0.5 shrink-0 text-tyba-red" />
          ) : (
            <Warning size={16} weight="fill" className="mt-0.5 shrink-0 text-tyba-amber" />
          )}
          <div className="min-w-0 flex-1">
            <p
              className={`text-[13px] font-semibold ${
                danger ? "text-tyba-red" : "text-tyba-text"
              }`}
            >
              {i18n.t(copy.titleKey)}
            </p>
            <p className="mt-0.5 text-[12px] text-tyba-text-muted">
              {i18n.t(copy.hintKey)}
            </p>
          </div>
        </div>

        {/* Regra 21: só o comando para copiar; nada aqui aceita ou remove digital. */}
        {reason === "host_key_changed" && knownHostsCommand && (
          <CopyCommand command={knownHostsCommand} />
        )}

        {detail && (
          <p className="break-words font-mono text-[10px] text-tyba-text-faint">
            {detail}
          </p>
        )}

        <div className="flex items-center justify-between gap-2">
          <span className="text-[10px] text-tyba-text-faint">
            {i18n.t("canoNoAutoRetry")}
          </span>
          <div className="flex shrink-0 items-center gap-1.5">
            {onEditHost && (
              <button
                type="button"
                onClick={onEditHost}
                className="flex items-center gap-1 rounded-[6px] border border-tyba-border px-2 py-1 font-mono text-[10px] text-tyba-text hover:bg-tyba-raised"
              >
                <PencilSimple size={11} />
                {i18n.t("canoEditHost")}
              </button>
            )}
            {onRetry && (
              <button
                type="button"
                onClick={onRetry}
                className="flex items-center gap-1 rounded-[6px] border border-tyba-border px-2 py-1 font-mono text-[10px] text-tyba-text hover:bg-tyba-raised"
              >
                <ArrowClockwise size={11} />
                {i18n.t("canoRetry")}
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
