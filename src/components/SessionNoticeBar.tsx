import { PANE_NOTICE_LAYER } from "../lib/paneLayers";
import { Banner } from "./ui/banner";
import { Button } from "./ui/button";

export type NoticeTone = "amber" | "cyan" | "red" | "green";

/** O tom de cada faixa no `Banner` do Muriki, que só tem três: o verde (o
 * guarda-corpo ligado no host) é informação, não alerta. */
const BANNER_TONE = {
  amber: "warning",
  cyan: "info",
  red: "error",
  green: "info",
} as const;

export interface SessionNoticeBarProps {
  rect: { left: number; top: number; width: number };
  tone: NoticeTone;
  message: string;
  actionLabel?: string;
  onAction?: () => void;
  dismissLabel?: string;
  onDismiss?: () => void;
}

/**
 * Uma faixa fixa no topo do painel do terminal (`Banner` + `Button` do
 * design system): mensagem e até dois botões opcionais (ação e dispensa),
 * posicionada pelo `rect` do layout de painéis.
 *
 * Acima da lista de blocos: ver `PANE_NOTICE_LAYER`.
 */
export function SessionNoticeBar({
  rect,
  tone,
  message,
  actionLabel,
  onAction,
  dismissLabel,
  onDismiss,
}: SessionNoticeBarProps) {
  return (
    <div
      data-slot="session-notice"
      className={`${PANE_NOTICE_LAYER} p-2`}
      style={{
        position: "absolute",
        left: `${rect.left}%`,
        top: `${rect.top}%`,
        width: `${rect.width}%`,
      }}
    >
      {/* O tom do Banner é translúcido: sem o fundo sólido por baixo, a saída
          do terminal aparece através da faixa. */}
      <div className="rounded-[10px] bg-tyba-paper-solid">
        <Banner
          tone={BANNER_TONE[tone]}
          className="py-2 pr-2"
          action={
            onAction && actionLabel ? (
              <Button size="sm" variant="outline" onClick={onAction}>
                {actionLabel}
              </Button>
            ) : undefined
          }
          close={
            onDismiss && dismissLabel ? (
              <Button size="sm" variant="ghost" onClick={onDismiss}>
                {dismissLabel}
              </Button>
            ) : undefined
          }
        >
          {message}
        </Banner>
      </div>
    </div>
  );
}
