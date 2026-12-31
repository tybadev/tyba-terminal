import { ArrowRight } from "@phosphor-icons/react";
import { useLayoutEffect, useRef, useState } from "react";

import i18n from "../i18n";
import type { ProfileColor } from "../lib/accountProfile";
import { PANE_NOTICE_LAYER } from "../lib/paneLayers";
import { ProfileChip } from "./ProfileChip";
import { buttonVariants } from "./ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "./ui/popover";
import { Toast, ToastClose, ToastDescription, ToastProvider, ToastTitle, ToastViewport } from "./ui/toast";

export interface AgentAccountNoticeProps {
  rect: { left: number; top: number; width: number };
  /** "claude" ou "codex". */
  agent: string;
  /** O perfil em que o agente nasceu; null = Padrão. */
  runsIn: { name: string; color: ProfileColor } | null;
  /** O perfil da pasta em que ele trabalha. */
  folderOf: { name: string; color: ProfileColor };
  onDismiss: () => void;
}

/**
 * O agente roda na conta de um perfil e trabalha na pasta de outro (quadro
 * AvisoContaPerfil22). Um cartão do tamanho do conteúdo no
 * canto superior direito do pane — o `Toast` do design system preso ao pane,
 * não à janela — em vez de uma faixa de largura inteira: o lado esquerdo, onde
 * o terminal escreve, fica livre.
 */
export function AgentAccountNotice({ rect, agent, runsIn, folderOf, onDismiss }: AgentAccountNoticeProps) {
  // As faixas do pane (`SessionNoticeBar`) ocupam o mesmo topo: o cartão
  // desce para baixo da mais alta. Sem deps: faixa entra e sai a cada render.
  const root = useRef<HTMLDivElement>(null);
  const [barHeight, setBarHeight] = useState(0);
  useLayoutEffect(() => {
    const bars = [
      ...(root.current?.parentElement?.querySelectorAll<HTMLElement>(':scope > [data-slot="session-notice"]') ?? []),
    ];
    const measure = () => setBarHeight(Math.max(0, ...bars.map((b) => b.offsetHeight)));
    measure();
    const observer = new ResizeObserver(measure);
    bars.forEach((b) => observer.observe(b));
    return () => observer.disconnect();
  });
  const how = (className: string) => (
    <Popover>
      <PopoverTrigger asChild>
        <button type="button" className={`${buttonVariants({ variant: "outline", size: "sm" })} ${className}`}>
          {i18n.t("agentAccountHow")}
        </button>
      </PopoverTrigger>
      <PopoverContent align="end" sideOffset={16} className="w-80 p-4 text-[13px] leading-relaxed">
        <div className="flex flex-col gap-2">
          <b className="font-semibold">{i18n.t("agentAccountHowTitle", { name: folderOf.name })}</b>
          <ol className="flex list-decimal flex-col gap-1 pl-5 text-tyba-text-muted">
            <li>{i18n.t("agentAccountStep1", { agent })}</li>
            <li>{i18n.t("agentAccountStep2", { name: folderOf.name })}</li>
            <li>{i18n.t("agentAccountStep3", { agent })}</li>
          </ol>
        </div>
      </PopoverContent>
    </Popover>
  );
  return (
    <div
      ref={root}
      data-slot="agent-account-notice"
      className={`${PANE_NOTICE_LAYER} @container pointer-events-none flex justify-end p-2`}
      style={{
        position: "absolute",
        left: `${rect.left}%`,
        top: `${rect.top}%`,
        width: `${rect.width}%`,
        // A faixa e o cartão têm 8px de folga cada: uma só entre os dois.
        marginTop: barHeight ? barHeight - 8 : 0,
      }}
    >
      <ToastProvider duration={Infinity} swipeThreshold={100000}>
        <Toast
          open
          onOpenChange={(open) => {
            if (!open) onDismiss();
          }}
          className="w-auto max-w-full min-w-0 border-tyba-border bg-tyba-overlay py-2 pr-1.5 pl-3.5 data-[swipe=end]:translate-x-0 data-[swipe=move]:translate-x-0 @max-[340px]:pl-2.5"
        >
          <div className="flex min-w-0 items-center gap-2 @max-[340px]:items-start @max-[340px]:gap-1">
            <div className="min-w-0 flex-1">
              <ToastTitle className="flex items-center gap-2 text-[13px] whitespace-nowrap @max-[280px]:whitespace-normal">
                <i aria-hidden className="block size-[7px] shrink-0 rounded-full bg-[var(--tyba-amber-fill,var(--tyba-amber))]" />
                {i18n.t("agentAccountTitle")}
              </ToastTitle>
              <ToastDescription className="mt-1 flex min-w-0 items-center gap-1.5 pl-[15px] text-[12px]">
                <span className="shrink-0 @max-[340px]:hidden">{i18n.t("agentAccountIn", { agent })}</span>
                <ProfileChip small truncate name={runsIn?.name ?? i18n.t("profileDefault")} color={runsIn?.color ?? null} />
                <ArrowRight aria-hidden size={11} className="shrink-0 text-tyba-text-faint" />
                <ProfileChip small truncate name={folderOf.name} color={folderOf.color} />
              </ToastDescription>
              {/* Pane estreito: o botão desce para baixo das etiquetas. */}
              <div className="-mb-1 hidden pl-[3px] @max-[340px]:block">{how("")}</div>
            </div>
            {how("shrink-0 @max-[340px]:hidden")}
            <ToastClose
              aria-label={i18n.t("profileHintDismiss")}
              title={i18n.t("profileHintDismiss")}
              className="static shrink-0 rounded-[8px] p-1.5"
            />
          </div>
        </Toast>
        <ToastViewport className="pointer-events-none static z-auto w-auto max-w-full min-w-0" />
      </ToastProvider>
    </div>
  );
}
