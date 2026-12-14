import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import ReactDOM from "react-dom/client";
import { Trans, useTranslation } from "react-i18next";
import { Check, CircleNotch, Info } from "@phosphor-icons/react";
import "@fontsource/inter/400.css";
import "@fontsource/inter/500.css";
import "@fontsource/inter/600.css";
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
  type PermissionHelperView,
} from "./lib/ipc";
import { helperFooter, movedEnough, returnBar } from "./lib/permissionHelper";

/** Os botões pequenos do quadro (`.mbtn.sm`: 28px, 12px, raio 8). */
const SM = "h-7 min-w-0 rounded-[8px] px-2.5 text-[12px] has-[>svg]:px-2.5";

/**
 * A janelinha encostada nos Ajustes do Sistema (quadro PermissoesMac, M2a e
 * M2b). Tudo vem do core (`permissions::helper`): qual permissão, se o macOS
 * já confirmou, a contagem até voltar ao TYBA e de que lado estão os Ajustes.
 * Daqui só saem intenções: arrastar o app, cancelar, ficar, voltar.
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

  // A janela fica do tamanho do cartão (o core limita a faixa).
  useLayoutEffect(() => {
    const el = card.current;
    if (!el) return;
    const fit = () => void permissionHelperFit(el.offsetWidth, el.offsetHeight).catch(() => {});
    fit();
    const observer = new ResizeObserver(fit);
    observer.observe(el);
    return () => observer.disconnect();
  }, [view?.granted]);

  if (!view) return null;
  const footer = helperFooter(view);
  const act = (action: "cancel" | "stay" | "return") => void permissionHelperAct(action).catch(() => {});

  if (view.granted) {
    return (
      <div ref={card} className="w-[360px] px-[18px] pt-[22px] pb-4 text-center text-[13px] text-tyba-text">
        <div className="mx-auto mt-1 mb-2.5 grid size-16 place-items-center rounded-full bg-[var(--tyba-green-fill)] text-white shadow-[0_0_0_8px_color-mix(in_srgb,var(--tyba-green)_18%,transparent),0_0_34px_6px_color-mix(in_srgb,var(--tyba-green)_30%,transparent)]">
          <Check size={34} weight="bold" />
        </div>
        <div className="text-[15px] font-bold">{t(`permHelperDone_${view.id}`)}</div>
        <div className="mt-1 mb-3 text-[12.5px] leading-normal text-tyba-text-muted">
          {t(`permHelperDoneSub_${view.id}`)}
        </div>
        {view.stale_panes > 0 && (
          <div className="flex items-start gap-2 rounded-[10px] bg-[color-mix(in_srgb,var(--tyba-text)_5%,transparent)] px-2.5 py-[9px] text-left text-[12px] leading-[1.45] text-tyba-text-muted">
            <Info size={14} className="mt-px shrink-0" />
            <span>{t("permHelperStale", { count: view.stale_panes })}</span>
          </div>
        )}
        {footer === "counting" && (
          <ReturnBar returnIn={view.return_in ?? 0} />
        )}
        <div className={`flex items-center gap-2 text-[11.5px] whitespace-nowrap text-tyba-text-faint ${footer === "counting" ? "" : "mt-3"}`}>
          {footer === "counting" && <span>{t("permHelperReturnIn", { count: view.return_in ?? 0 })}</span>}
          <span className="flex-1" />
          {footer === "counting" && (
            <Button type="button" size="sm" variant="ghost" className={SM} onClick={() => act("stay")}>
              {t("permHelperStay")}
            </Button>
          )}
          <Button type="button" size="sm" className={SM} onClick={() => act("return")}>
            {t("permHelperReturn")}
          </Button>
        </div>
      </div>
    );
  }

  // O arraste de verdade é nativo (o caminho do .app): começa quando o mouse
  // anda com o botão apertado, para o AppKit receber um evento de arraste.
  const onPointerDown = (e: React.PointerEvent) => {
    if (e.button === 0) press.current = { x: e.clientX, y: e.clientY };
  };
  // O core só aceita com um clique em andamento; se recusar (arraste rápido
  // demais), o gesto tenta de novo no próximo movimento e a falha aparece.
  const onPointerMove = (e: React.PointerEvent) => {
    const start = press.current;
    if (!start || (e.buttons & 1) === 0) {
      press.current = null;
      return;
    }
    if (dragging.current || !movedEnough(start, { x: e.clientX, y: e.clientY })) return;
    dragging.current = true;
    void permissionHelperDrag()
      .then(() => {
        press.current = null;
        setDragFailed(false);
      })
      .catch((err) => {
        console.warn("[tyba] arraste do app recusado:", err);
        setDragFailed(true);
      })
      .finally(() => (dragging.current = false));
  };

  return (
    <div ref={card} className="relative w-[300px] overflow-hidden p-4 text-[13px] text-tyba-text">
      <div className="flex items-center gap-2 text-[13.5px] font-bold">
        <TybaMark size={18} />
        {t(`perm_${view.id}`)}
      </div>
      <div
        className="relative mx-auto mt-3.5 mb-3 grid size-16 cursor-grab touch-none place-items-center rounded-[15px] bg-[#0b0f1a] shadow-[0_6px_18px_rgba(0,0,0,.35),0_0_0_1px_rgba(255,255,255,.08)] select-none [-webkit-user-drag:none]"
        title={t("permHelperDragHint")}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={() => (press.current = null)}
        onDragStart={(e) => e.preventDefault()}
      >
        <TybaMark size={40} />
      </div>
      {/* O fantasma sai do ícone e desliza para o lado dos Ajustes, em laço. */}
      <div
        aria-hidden
        className="tyba-perm-ghost pointer-events-none absolute top-[56px] left-[124px] z-[3] grid size-[52px] place-items-center rounded-[13px] bg-[#0b0f1a] opacity-0 shadow-[0_10px_26px_rgba(0,0,0,.45)]"
        data-side={view.settings_side}
      >
        <TybaMark size={32} />
      </div>
      <ol className="m-0 list-decimal pl-[18px] text-[12.5px] leading-[1.55] text-tyba-text-muted [&_b]:font-semibold [&_b]:text-tyba-text">
        <li>
          <Trans i18nKey="permHelperStep1" components={{ b: <b /> }} />
        </li>
        <li>{t("permHelperStep2")}</li>
        <li>{t("permHelperStep3")}</li>
      </ol>
      {dragFailed && <div className="mt-2 text-[12px] leading-[1.45] text-tyba-amber">{t("permHelperDragFailed")}</div>}
      <div className="mt-3 flex items-center gap-2 text-[12px] text-tyba-text-faint">
        {footer === "waiting" && (
          <>
            <CircleNotch size={11} weight="bold" className="animate-spin motion-reduce:animate-none" />
            <span>{t("permHelperWaiting")}</span>
          </>
        )}
        <span className="flex-1" />
        <Button type="button" size="sm" variant="ghost" className={SM} onClick={() => act("cancel")}>
          {t("permHelperCancel")}
        </Button>
        {footer === "manual" && (
          <Button type="button" size="sm" className={SM} onClick={() => act("return")}>
            {t("permHelperManualDone")}
          </Button>
        )}
      </div>
    </div>
  );
}

/** A barra da M2b: anda do ponto da contagem até encher quando o core fecha
 *  a janelinha. Os números saem na montagem; a contagem que chega depois
 *  não reinicia a animação. */
function ReturnBar({ returnIn }: { returnIn: number }) {
  const [bar] = useState(() => returnBar(returnIn));
  return (
    <div className="mt-3 mb-2.5 h-[3px] overflow-hidden rounded-[3px] bg-[color-mix(in_srgb,var(--tyba-text)_10%,transparent)]">
      <i
        className="tyba-perm-return block h-full rounded-[3px] bg-[var(--tyba-green)]"
        style={
          {
            "--tyba-return-from": `${bar.from * 100}%`,
            animationDuration: `${bar.seconds}s`,
          } as React.CSSProperties
        }
      />
    </div>
  );
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <PermissionHelper />
  </React.StrictMode>,
);
