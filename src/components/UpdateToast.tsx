import { useState } from "react";
import { useTranslation } from "react-i18next";
import { openUrl } from "@tauri-apps/plugin-opener";
import { ArrowClockwise, ArrowSquareOut, Sparkle } from "@phosphor-icons/react";

import {
  Toast,
  ToastAction,
  ToastDescription,
  ToastProvider,
  ToastTitle,
  ToastViewport,
} from "@/components/ui/toast";
import { changelogUrl } from "@/lib/changelog";
import type { UpdateToastView } from "@/lib/updateToast";

const NEVER_AUTO_DISMISS_MS = 24 * 60 * 60 * 1000;

const BUTTON =
  "mt-2 flex h-6 items-center gap-1.5 rounded-[4px] border border-tyba-border px-2 text-[11px] text-tyba-text-muted transition-colors hover:bg-tyba-text/[.06] hover:text-tyba-text";

interface Props {
  view: UpdateToastView;
  onDismiss: (version: string) => void;
  /** Só o clique em "Reiniciar" instala. */
  onRestart: () => Promise<void>;
}

export function UpdateToast({ view, onDismiss, onRestart }: Props) {
  const { t, i18n } = useTranslation();
  const [restarting, setRestarting] = useState(false);
  const open = view.kind !== "hidden";
  const version = view.kind === "hidden" ? "" : view.version;
  const href = changelogUrl(i18n.language);

  return (
    <ToastProvider swipeDirection="left">
      <Toast
        open={open}
        duration={NEVER_AUTO_DISMISS_MS}
        onOpenChange={(o) => {
          if (!o) onDismiss(version);
        }}
      >
        <div className="flex items-start gap-2.5">
          <Sparkle
            size={15}
            weight="fill"
            className="mt-0.5 shrink-0 text-tyba-violet"
          />
          <div className="min-w-0 flex-1">
            <ToastTitle className="text-[12px]">
              {view.kind === "ready"
                ? t("updateReady", { version })
                : t("updateAvailable", { version })}
            </ToastTitle>
            <ToastDescription className="text-[11px] text-tyba-text-faint">
              {view.kind === "ready"
                ? t(
                    view.terminals === "closed"
                      ? "updateRestartClosesTerminals"
                      : "updateRestartLeavesTerminals",
                  )
                : t(view.kind === "notice" && view.failed ? "updateFailedHint" : "updateHint")}
              {view.kind === "ready" && view.adminPassword
                ? ` ${t("updateRestartAsksAdminPassword")}`
                : null}
            </ToastDescription>
            {view.kind === "ready" ? (
              // Botões comuns, não `ToastAction`: a ação do Radix fecha o
              // toast, e fechar é dispensar (apaga o pacote baixado).
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  className={BUTTON}
                  onClick={() => void openUrl(href).catch(() => {})}
                >
                  <ArrowSquareOut size={12} />
                  {t("updateWhatChanged")}
                </button>
                <button
                  type="button"
                  disabled={restarting}
                  className={`${BUTTON} border-tyba-violet/50 text-tyba-violet disabled:opacity-60`}
                  onClick={() => {
                    setRestarting(true);
                    void onRestart().finally(() => setRestarting(false));
                  }}
                >
                  <ArrowClockwise size={12} />
                  {t("updateRestart")}
                </button>
              </div>
            ) : (
              <ToastAction
                altText={t("updateOpenChangelog")}
                className={BUTTON}
                onClick={() => {
                  void openUrl(href).catch(() => {});
                  onDismiss(version);
                }}
              >
                <ArrowSquareOut size={12} />
                {t("updateOpenChangelog")}
              </ToastAction>
            )}
          </div>
        </div>
      </Toast>
      <ToastViewport className="bottom-4 left-4 right-auto top-auto" />
    </ToastProvider>
  );
}
