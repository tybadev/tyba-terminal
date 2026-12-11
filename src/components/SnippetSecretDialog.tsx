import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { BookmarkSimple, Eye, EyeSlash, Lock, Warning, X } from "@phosphor-icons/react";

import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Kbd } from "@/components/ui/kbd";
import {
  runSnippet,
  snippetAskPreview,
  type SessionId,
  type SnippetAsk,
} from "@/lib/ipc";
import { toastError } from "@/lib/toast";

/**
 * Quadro D2 de `SalvarCurlAlias`: o TYBA pede o segredo de um snippet.
 *
 * O segredo é digitado aqui, mascarado, e nunca volta para a linha: **Rodar**
 * manda o id do snippet e os valores ao core, que renderiza, registra o
 * segredo na redação e escreve no PTY pelo mesmo caminho do Enter. Os campos
 * comuns que vieram pela linha (`pedido 4821`) aparecem para conferir.
 */
export function SnippetSecretDialog({
  ask,
  sessionId,
  line,
  onCancel,
  onDone,
}: {
  ask: SnippetAsk;
  sessionId: SessionId;
  /** O que estava na linha, quando o pedido veio do alias. */
  line: string | null;
  onCancel: () => void;
  onDone: () => void;
}) {
  const { t } = useTranslation();
  const [values, setValues] = useState<Record<string, string>>(() =>
    Object.fromEntries(ask.fields.map((f) => [f.name, f.value] as const)),
  );
  const [shown, setShown] = useState<Record<string, boolean>>({});
  const [preview, setPreview] = useState("");
  const [running, setRunning] = useState(false);

  const pairs = (): [string, string][] =>
    ask.fields.map((f) => [f.name, values[f.name] ?? ""]);

  // A prévia só leva os campos comuns: o segredo sai mascarado do core e
  // nunca atravessa a fronteira para isto.
  useEffect(() => {
    let alive = true;
    const plain: [string, string][] = ask.fields
      .filter((f) => !f.secret)
      .map((f) => [f.name, values[f.name] ?? ""]);
    void snippetAskPreview(ask.command, plain)
      .then((text) => alive && setPreview(text))
      .catch(() => alive && setPreview(ask.command));
    return () => {
      alive = false;
    };
  }, [ask, values]);

  const run = () => {
    if (running) return;
    setRunning(true);
    void runSnippet(sessionId, ask.snippetId, pairs())
      .then(onDone)
      .catch((error) => toastError(t("snippetRunFailed"), error))
      .finally(() => setRunning(false));
  };

  const firstSecret = ask.fields.find((f) => f.secret)?.name;

  return (
    <Dialog open onOpenChange={(open) => !open && onCancel()}>
      <DialogContent
        showCloseButton={false}
        aria-describedby={undefined}
        className="top-[18%] w-[560px] max-w-[calc(100%-2rem)] translate-y-0 gap-0 overflow-hidden rounded-[12px] p-0"
      >
        <div className="flex h-[46px] items-center gap-[9px] pr-2.5 pl-4 shadow-[inset_0_-1px_0_var(--tyba-line)]">
          <BookmarkSimple size={16} className="text-tyba-violet" />
          <DialogTitle className="font-mono text-[13.5px] font-medium text-tyba-text">
            {ask.name}
          </DialogTitle>
          {ask.description && (
            <span className="min-w-0 truncate text-[12px] text-tyba-text-faint">
              {ask.description}
            </span>
          )}
          <span className="flex-1" />
          <button
            type="button"
            onClick={onCancel}
            aria-label={t("cancel")}
            className="flex size-6 items-center justify-center rounded-[5px] text-tyba-text-faint hover:text-tyba-text"
          >
            <X size={13} />
          </button>
        </div>
        <form
          className="flex flex-col gap-3 px-4 pt-3.5 pb-1.5"
          onSubmit={(e) => {
            e.preventDefault();
            run();
          }}
        >
          {ask.source === "repo" && (
            <p className="flex items-start gap-2 text-[11.5px] leading-4 text-tyba-amber">
              <Warning size={13} className="mt-px shrink-0" />
              {ask.repo
                ? t("snippetAskFromRepo", { repo: ask.repo })
                : t("snippetAskFromRepoUnnamed")}
            </p>
          )}
          {ask.fields.map((field) => (
            <label key={field.name} className="flex flex-col gap-[5px]">
              <span className="flex items-baseline gap-2 text-[11.5px] text-tyba-text-muted">
                {field.secret && <Lock size={12} className="self-center text-tyba-amber" />}
                {field.name}
                {field.secret && (
                  <span className="text-[11px] text-tyba-text-faint">{t("snippetSecretTag")}</span>
                )}
              </span>
              <span className="flex h-[30px] items-center gap-2 rounded-[5px] bg-tyba-text/[.02] px-2.5 shadow-[inset_0_0_0_1px_var(--tyba-border-field)] focus-within:shadow-[inset_0_0_0_1px_var(--tyba-green-fill),0_0_0_3px_color-mix(in_srgb,var(--tyba-green-fill)_18%,transparent)]">
                <input
                  type={field.secret && !shown[field.name] ? "password" : "text"}
                  autoFocus={field.name === firstSecret}
                  autoComplete="off"
                  spellCheck={false}
                  autoCapitalize="off"
                  autoCorrect="off"
                  value={values[field.name] ?? ""}
                  onChange={(e) =>
                    setValues((prev) => ({ ...prev, [field.name]: e.target.value }))
                  }
                  className="min-w-0 flex-1 bg-transparent font-mono text-[12.5px] text-tyba-text outline-none"
                />
                {field.secret && (
                  <button
                    type="button"
                    onClick={() =>
                      setShown((prev) => ({ ...prev, [field.name]: !prev[field.name] }))
                    }
                    aria-label={shown[field.name] ? t("snippetHideSecret") : t("snippetShowSecret")}
                    className="flex text-tyba-text-faint hover:text-tyba-text"
                  >
                    {shown[field.name] ? <EyeSlash size={14} /> : <Eye size={14} />}
                  </button>
                )}
              </span>
              {field.secret ? (
                <span className="text-[11px] leading-4 text-tyba-text-faint">
                  {t("snippetSecretOnlyNow")}
                </span>
              ) : (
                line &&
                field.value && (
                  <span className="text-[11px] leading-4 text-tyba-text-faint">
                    {t("snippetFromLine")}{" "}
                    <span className="font-mono text-tyba-text-muted">{line}</span>.
                  </span>
                )
              )}
            </label>
          ))}
          <div className="flex flex-col gap-[5px]">
            <span className="text-[11.5px] text-tyba-text-muted">{t("snippetWillRun")}</span>
            <div className="rounded-[6px] bg-tyba-text/[.03] px-[11px] py-[9px] font-mono text-[12px] leading-5 break-all whitespace-pre-wrap text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border)]">
              {preview.split(/(••••)/).map((part, i) =>
                i % 2 === 1 ? (
                  <span
                    key={i}
                    className="rounded-[4px] bg-tyba-amber/[.13] px-1 py-px font-medium text-tyba-amber"
                  >
                    {part}
                  </span>
                ) : (
                  <span key={i}>{part}</span>
                ),
              )}
            </div>
          </div>
          {/* O Enter num campo submete o formulário: é o "Rodar ↵". */}
          <button type="submit" hidden />
        </form>
        <div className="mt-1.5 flex items-center gap-2 px-4 pt-3 pb-3.5 shadow-[inset_0_1px_0_var(--tyba-border-soft)]">
          <span className="text-[11px] text-tyba-text-faint">{t("snippetBlockMasked")}</span>
          <span className="flex-1" />
          <button
            type="button"
            onClick={onCancel}
            className="inline-flex h-7 items-center rounded-[6px] px-3 text-[12px] text-tyba-text-muted hover:text-tyba-text"
          >
            {t("cancel")}
          </button>
          <button
            type="button"
            disabled={running}
            onClick={run}
            className="inline-flex h-7 items-center gap-1.5 rounded-[6px] bg-tyba-green px-3 text-[12px] font-medium text-tyba-text-inverse hover:bg-tyba-green/90 disabled:opacity-50"
          >
            {t("snippetRun")}
            <Kbd className="text-inherit">↵</Kbd>
          </button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
