import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import ReactDOM from "react-dom/client";
import { Trans, useTranslation } from "react-i18next";
import { Check, CircleNotch, Info } from "@phosphor-icons/react";
// A fonte do app (main.tsx): sem ela a janelinha caía numa fonte do sistema.
import "@fontsource/jetbrains-mono/400.css";
import "@fontsource/jetbrains-mono/700.css";
import "./fonts.css";
import "./styles.css";
import "./i18n";
import "./theme";

import { TybaMark } from "@/components/icons/TybaMark";
import { Button } from "@/components/ui/button";
import {
  onPermissionHelperView,
  permissionHelperAct,
  permissionHelperDrag,
  permissionHelperFit,
  permissionHelperView,
  type PermissionHelperAction,
  type PermissionHelperView,
} from "./lib/ipc";
import { helperFooter, movedEnough, returnBar } from "./lib/permissionHelper";

/** O cartão do quadro (`.helper`): 320 px em todos os estados, raio 14, a
 *  placa dos flutuantes do app. A sombra de fora é a da janela nativa: a
 *  janela tem o tamanho do cartão. */
const CARD =
  "grid w-[320px] gap-3 overflow-hidden rounded-[14px] bg-tyba-overlay p-4 text-[13px] text-tyba-text [box-shadow:var(--tyba-edge),inset_0_0_0_1px_var(--tyba-border),var(--tyba-shadow-lg)]";

/** Aviso de fundo suave (`.tip`). */
const TIP =
  "flex items-start gap-2 rounded-[10px] bg-[color-mix(in_srgb,var(--tyba-text)_5%,transparent)] px-2.5 py-[9px] text-[12px] leading-normal text-tyba-text-muted";

/**
 * A janelinha encostada nos Ajustes do Sistema (quadro Permissões do Mac
 * 2.2: P2 esperando, P3 pronto, P4 manual). Tudo vem do core
 * (`permissions::helper`): qual permissão, se o macOS já confirmou e a
 * contagem até voltar ao TYBA. Daqui só saem intenções: arrastar o app,
 * cancelar (Cancelar, Ficar e Pronto, liguei) e voltar (só Voltar agora).
 */
function PermissionHelper() {
  const { t } = useTranslation();
  const [view, setView] = useState<PermissionHelperView | null>(null);
  const card = useRef<HTMLDivElement>(null);
  const press = useRef<{ x: number; y: number } | null>(null);
  const dragging = useRef(false);
  const [dragFailed, setDragFailed] = useState(false);

  useEffect(() => {
    void permissionHelperView().then((v) => v && setView(v));
    const off = onPermissionHelperView(setView);
    return () => void off.then((f) => f());
  }, []);

  // A janela fica do tamanho do cartão (o core fixa a largura e limita a altura).
  useLayoutEffect(() => {
    const el = card.current;
    if (!el) return;
    const fit = () => void permissionHelperFit(el.offsetHeight).catch(() => {});
    fit();
    const observer = new ResizeObserver(fit);
    observer.observe(el);
    return () => observer.disconnect();
  }, [view?.granted]);

  if (!view) return null;
  const footer = helperFooter(view);
  const act = (action: PermissionHelperAction) => void permissionHelperAct(action).catch(() => {});

  if (footer === "done") {
    return (
      <div ref={card} className={CARD}>
        <div className="mt-1 grid size-12 place-items-center justify-self-center rounded-full bg-[var(--tyba-green-fill)] text-white shadow-[0_0_0_6px_color-mix(in_srgb,var(--tyba-green)_16%,transparent)]">
          <Check size={26} weight="bold" />
        </div>
        <div className="text-center text-[14px] font-bold whitespace-nowrap">{t(`permHelperDone_${view.id}`)}</div>
        <div className="-mt-1.5 text-center text-[13px] leading-normal text-tyba-text-muted">
          {/* Com panes velhos, "agentes já leem" seria falso: o aviso abaixo completa. */}
          {t(view.stale_panes > 0 ? "permHelperDoneSubStale" : `permHelperDoneSub_${view.id}`)}
        </div>
        {view.stale_panes > 0 && (
          <div className={TIP}>
            <Info size={14} className="mt-0.5 shrink-0" />
            <span>{t("permHelperStale", { count: view.stale_panes })}</span>
          </div>
        )}
        <div className="grid gap-2">
          {view.return_in !== null && (
            <div className="flex items-center gap-2.5 text-[12px] whitespace-nowrap text-tyba-text-faint">
              <span>{t("permHelperReturnIn", { count: view.return_in })}</span>
              <ReturnBar returnIn={view.return_in} />
            </div>
          )}
          <div className="grid grid-cols-2 gap-2">
            <Button type="button" size="sm" variant="outline" className="w-full" onClick={() => act("cancel")}>
              {t("permHelperStay")}
            </Button>
            <Button type="button" size="sm" className="w-full" onClick={() => act("return")}>
              {t("permHelperReturn")}
            </Button>
          </div>
        </div>
      </div>
    );
  }

  // O arraste de verdade é nativo (o caminho do .app): começa quando o mouse
  // anda com o botão apertado, para o AppKit receber um evento de arraste.
  const onPointerDown = (e: React.PointerEvent) => {
    if (e.button !== 0) return;
    press.current = { x: e.clientX, y: e.clientY };
    // O cursor sai do ícone logo no começo do gesto: com a captura os
    // movimentos continuam chegando e uma recusa tenta de novo.
    e.currentTarget.setPointerCapture(e.pointerId);
  };
  // O core só aceita com um clique em andamento; se recusar (arraste rápido
  // demais), o gesto tenta de novo no próximo movimento e a falha aparece.
  const onPointerMove = (e: React.PointerEvent) => {
    const start = press.current;
    const icon = e.currentTarget;
    const pointer = e.pointerId;
    // O arraste nativo engole o pointerup: sem soltar a captura, o próximo
    // clique (em "Cancelar") iria para o ícone.
    const release = () => {
      if (icon.hasPointerCapture(pointer)) icon.releasePointerCapture(pointer);
    };
    if (!start || (e.buttons & 1) === 0) {
      press.current = null;
      release();
      return;
    }
    if (dragging.current || !movedEnough(start, { x: e.clientX, y: e.clientY })) return;
    dragging.current = true;
    void permissionHelperDrag()
      .then(() => {
        press.current = null;
        release();
        setDragFailed(false);
      })
      // Recusado, o gesto segue: a captura fica para tentar de novo, e o
      // pointerup, que aí chega, a solta.
      .catch((err) => {
        console.warn("[tyba] arraste do app recusado:", err);
        setDragFailed(true);
      })
      .finally(() => (dragging.current = false));
  };

  return (
    <div ref={card} className={CARD}>
      <div className="flex items-center gap-2 text-[14px] font-semibold whitespace-nowrap">
        <TybaMark size={18} />
        {t(`perm_${view.id}`)}
      </div>
      <div
        className="grid size-16 cursor-grab touch-none place-items-center justify-self-center rounded-[15px] bg-[#0b0f1a] shadow-[0_6px_18px_rgba(0,0,0,.3),0_0_0_1px_rgba(255,255,255,.08)] select-none [-webkit-user-drag:none]"
        title={t("permHelperDragHint")}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={() => (press.current = null)}
        onDragStart={(e) => e.preventDefault()}
      >
        <TybaMark size={40} />
      </div>
      <div className="-mt-1.5 justify-self-center text-[12px] text-tyba-text-faint">{t("permHelperDragCaption")}</div>
      <ol className="m-0 list-decimal pl-5 text-[13px] leading-[1.6] whitespace-nowrap text-tyba-text-muted [&_b]:font-bold [&_b]:text-tyba-text">
        <li>
          <Trans i18nKey="permHelperStep1" components={{ b: <b /> }} />
        </li>
        <li>{t("permHelperStep2")}</li>
        <li>{t("permHelperStep3")}</li>
      </ol>
      {dragFailed && <div className="text-[12px] leading-normal text-tyba-amber">{t("permHelperDragFailed")}</div>}
      {footer === "waiting" ? (
        <div className="flex items-center gap-2 pt-3 text-[12px] whitespace-nowrap text-tyba-text-faint shadow-[inset_0_1px_0_var(--tyba-line)]">
          <CircleNotch size={13} weight="bold" className="animate-spin motion-reduce:animate-none" />
          <span>{t("permHelperWaiting")}</span>
          <span className="flex-1" />
          <Button type="button" size="sm" variant="ghost" onClick={() => act("cancel")}>
            {t("permHelperCancel")}
          </Button>
        </div>
      ) : (
        <>
          <div className={TIP}>
            <Info size={14} className="mt-0.5 shrink-0" />
            <span>{t("permHelperManualTip")}</span>
          </div>
          <div className="grid grid-cols-2 gap-2">
            <Button type="button" size="sm" variant="ghost" className="w-full" onClick={() => act("cancel")}>
              {t("permHelperCancel")}
            </Button>
            {/* Só fecha: quem traz o TYBA é "Voltar agora" e o fim da contagem. */}
            <Button type="button" size="sm" className="w-full" onClick={() => act("cancel")}>
              {t("permHelperManualDone")}
            </Button>
          </div>
        </>
      )}
    </div>
  );
}

/** A barra da P3: anda do ponto da contagem até encher quando o core fecha
 *  a janelinha. Os números saem na montagem; a contagem que chega depois
 *  não reinicia a animação. */
function ReturnBar({ returnIn }: { returnIn: number }) {
  const [bar] = useState(() => returnBar(returnIn));
  return (
    <span className="h-[3px] flex-1 overflow-hidden rounded-[3px] bg-[color-mix(in_srgb,var(--tyba-text)_10%,transparent)]">
      <i
        className="tyba-perm-return block h-full bg-[var(--tyba-green)]"
        style={
          {
            "--tyba-return-from": `${bar.from * 100}%`,
            animationDuration: `${bar.seconds}s`,
          } as React.CSSProperties
        }
      />
    </span>
  );
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <PermissionHelper />
  </React.StrictMode>,
);
