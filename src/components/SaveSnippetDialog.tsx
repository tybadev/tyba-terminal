import { useEffect, useMemo, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import {
  BookmarkSimple,
  Check,
  Globe,
  Hash,
  Info,
  Lock,
  Warning,
  X,
} from "@phosphor-icons/react";

import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Kbd } from "@/components/ui/kbd";
import {
  snippetAliasStatus,
  snippetSaveSuggested,
  snippetSuggest,
  snippetSuggestPreview,
  type SessionId,
  type SnippetAliasStatus,
  type SnippetChoice,
  type SnippetSuggestField,
} from "@/lib/ipc";
import { toastError } from "@/lib/toast";

/**
 * Quadro B de `SalvarCurlAlias`: alias, descrição, prévia do comando que fica
 * salvo e os campos sugeridos.
 *
 * O core faz tudo que é parser — acha segredo, host e ids, aplica as escolhas
 * e grava. Daqui saem só o alias, a descrição e qual opção o dono marcou em
 * cada campo. Segredo chega mascarado e não tem a opção Fixo.
 */
export function SaveSnippetDialog({
  command,
  sessionId,
  paletteCombo,
  onClose,
  onSaved,
}: {
  /** O comando do bloco ou do histórico, já redigido pelo core. */
  command: string;
  /** A sessão em que o alias vai ser digitado: o conflito com o shell é dela. */
  sessionId: SessionId | null;
  /** O atalho da paleta de snippets, já formatado (é rebindável). */
  paletteCombo: string;
  onClose: () => void;
  onSaved?: () => void;
}) {
  const { t } = useTranslation();
  const [fields, setFields] = useState<SnippetSuggestField[] | null>(null);
  const [choices, setChoices] = useState<SnippetChoice[]>([]);
  const [alias, setAlias] = useState("");
  const [description, setDescription] = useState("");
  const [status, setStatus] = useState<SnippetAliasStatus>("invalid");
  const [preview, setPreview] = useState("");
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let alive = true;
    void snippetSuggest(command)
      .then((found) => {
        if (!alive) return;
        setFields(found.fields);
        // O diálogo abre com tudo como campo (notas do quadro B).
        setChoices(found.fields.map(() => "field"));
        setAlias(found.alias);
      })
      .catch((error) => {
        toastError(t("snippetSaveFailed"), error);
        onClose();
      });
    return () => {
      alive = false;
    };
  }, [command, onClose, t]);

  useEffect(() => {
    let alive = true;
    const timer = window.setTimeout(() => {
      void snippetAliasStatus(sessionId, alias)
        .then((next) => alive && setStatus(next))
        .catch(() => alive && setStatus("invalid"));
    }, 120);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  }, [alias, sessionId]);

  useEffect(() => {
    if (!fields) return;
    let alive = true;
    void snippetSuggestPreview(command, choices)
      .then((text) => alive && setPreview(text))
      .catch(() => alive && setPreview(command));
    return () => {
      alive = false;
    };
  }, [command, choices, fields]);

  const choose = (index: number, choice: SnippetChoice) =>
    setChoices((prev) => prev.map((c, i) => (i === index ? choice : c)));

  // O exemplo do aviso: o alias seguido dos valores que viram campo pela
  // posição (os comuns; segredo nunca vem pela linha).
  const example = useMemo(() => {
    const args = (fields ?? [])
      .filter((f, i) => f.kind !== "secret" && choices[i] === "field")
      .map((f) => f.value);
    return [alias || "…", ...args].join(" ");
  }, [alias, fields, choices]);

  const canSave = fields !== null && (status === "free" || status === "shell") && !saving;
  const save = () => {
    if (!canSave) return;
    setSaving(true);
    void snippetSaveSuggested(command, alias, description.trim() || null, choices)
      .then(() => {
        onSaved?.();
        onClose();
      })
      .catch((error) => toastError(t("snippetSaveFailed"), error))
      .finally(() => setSaving(false));
  };

  const secretNames = new Set(
    (fields ?? []).filter((f) => f.kind === "secret").map((f) => f.name),
  );
  const envs = new Set(
    (fields ?? []).flatMap((f) => (f.kind === "secret" && f.env ? [f.env] : [])),
  );
  const fixedValues = (fields ?? [])
    .filter((f, i) => f.kind !== "secret" && choices[i] === "fixed")
    .map((f) => f.value);

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent
        showCloseButton={false}
        aria-describedby={undefined}
        className="top-[12%] w-[660px] max-w-[calc(100%-2rem)] translate-y-0 gap-0 overflow-hidden rounded-[12px] p-0"
      >
        <div className="flex h-[46px] items-center gap-[9px] pr-2.5 pl-4 shadow-[inset_0_-1px_0_var(--tyba-line)]">
          <BookmarkSimple size={16} className="text-tyba-violet" />
          <DialogTitle className="text-[13.5px] font-medium text-tyba-text">
            {t("snippetSaveTitle")}
          </DialogTitle>
          <span className="flex-1" />
          <button
            type="button"
            onClick={onClose}
            aria-label={t("cancel")}
            className="flex size-6 items-center justify-center rounded-[5px] text-tyba-text-faint hover:text-tyba-text"
          >
            <X size={13} />
          </button>
        </div>
        <div className="flex flex-col gap-3 px-4 pt-3.5 pb-1.5">
          <div className="grid grid-cols-[220px_minmax(0,1fr)] gap-3">
            <label className="flex flex-col gap-[5px]">
              <span className="text-[11.5px] text-tyba-text-muted">{t("snippetSaveAlias")}</span>
              <span className="flex h-[30px] items-center gap-2 rounded-[5px] bg-tyba-text/[.02] px-2.5 shadow-[inset_0_0_0_1px_var(--tyba-border-field)] focus-within:shadow-[inset_0_0_0_1px_var(--tyba-green-fill),0_0_0_3px_color-mix(in_srgb,var(--tyba-green-fill)_18%,transparent)]">
                <input
                  autoFocus
                  spellCheck={false}
                  autoCapitalize="off"
                  autoCorrect="off"
                  value={alias}
                  onChange={(e) => setAlias(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      save();
                    }
                  }}
                  className="min-w-0 flex-1 bg-transparent font-mono text-[12.5px] text-tyba-text outline-none"
                />
                <AliasBadge status={status} />
              </span>
            </label>
            <label className="flex flex-col gap-[5px]">
              <span className="flex items-baseline gap-2 text-[11.5px] text-tyba-text-muted">
                {t("snippetSaveDescription")}
                <span className="text-[11px] text-tyba-text-faint">{t("snippetSaveOptional")}</span>
              </span>
              <input
                autoCapitalize="sentences"
                autoCorrect="on"
                spellCheck
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                className="h-[30px] rounded-[5px] bg-tyba-text/[.02] px-2.5 text-[12.5px] text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-field)] outline-none"
              />
            </label>
          </div>
          <p className="-mt-1 mb-0 text-[11px] leading-4 text-tyba-text-faint">
            <Trans
              i18nKey="snippetSaveHintType"
              values={{ example }}
              components={{ c: <span className="font-mono text-tyba-text-muted" /> }}
            />{" "}
            {t(
              status === "free"
                ? "snippetSaveHintFree"
                : status === "shell"
                  ? "snippetSaveHintShell"
                  : status === "snippet"
                    ? "snippetSaveHintTaken"
                    : "snippetSaveHintInvalid",
            )}
          </p>
          <div className="flex flex-col gap-[5px]">
            <span className="text-[11.5px] text-tyba-text-muted">{t("snippetSaveCommand")}</span>
            <div className="rounded-[6px] bg-tyba-text/[.03] px-[11px] py-[9px] font-mono text-[12px] leading-5 break-all whitespace-pre-wrap text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border)]">
              <Marked text={preview} secrets={secretNames} envs={envs} fixed={fixedValues} />
            </div>
          </div>
          {fields && fields.length > 0 && (
            <div className="flex flex-col gap-[5px]">
              <span className="text-[11.5px] text-tyba-text-muted">{t("snippetSaveFields")}</span>
              <div>
                {fields.map((field, i) => (
                  <FieldRow
                    key={field.name}
                    field={field}
                    choice={choices[i] ?? "field"}
                    onChoose={(c) => choose(i, c)}
                  />
                ))}
              </div>
            </div>
          )}
        </div>
        <div className="mt-1.5 flex items-center gap-2 px-4 pt-3 pb-3.5 shadow-[inset_0_1px_0_var(--tyba-border-soft)]">
          <span className="flex items-center gap-1.5 text-[11px] text-tyba-text-faint">
            <Info size={13} />
            {t("snippetSaveWhere")}
            {paletteCombo && <Kbd>{paletteCombo}</Kbd>}
          </span>
          <span className="flex-1" />
          <button
            type="button"
            onClick={onClose}
            className="inline-flex h-7 items-center rounded-[6px] px-3 text-[12px] text-tyba-text-muted hover:text-tyba-text"
          >
            {t("cancel")}
          </button>
          <button
            type="button"
            disabled={!canSave}
            onClick={save}
            className="inline-flex h-7 items-center rounded-[6px] bg-tyba-green px-3 text-[12px] font-medium text-tyba-text-inverse hover:bg-tyba-green/90 disabled:opacity-50"
          >
            {t("snippetSaveSubmit")}
          </button>
        </div>
      </DialogContent>
    </Dialog>
  );
}

function AliasBadge({ status }: { status: SnippetAliasStatus }) {
  const { t } = useTranslation();
  if (status === "free") {
    return (
      <span className="flex items-center gap-1 text-[11px] text-tyba-green">
        <Check size={12} />
        {t("snippetAliasFree")}
      </span>
    );
  }
  const label =
    status === "shell"
      ? t("snippetAliasShell")
      : status === "snippet"
        ? t("snippetAliasTaken")
        : t("snippetAliasInvalid");
  return (
    <span
      className={`flex shrink-0 items-center gap-1 text-[11px] ${
        status === "shell" ? "text-tyba-amber" : "text-tyba-red"
      }`}
    >
      <Warning size={12} />
      {label}
    </span>
  );
}

const ICONS = { secret: Lock, host: Globe, id: Hash } as const;
const TONES = {
  secret: "text-tyba-amber",
  host: "text-tyba-blue",
  id: "text-tyba-violet",
} as const;

function FieldRow({
  field,
  choice,
  onChoose,
}: {
  field: SnippetSuggestField;
  choice: SnippetChoice;
  onChoose: (choice: SnippetChoice) => void;
}) {
  const { t } = useTranslation();
  const Icon = ICONS[field.kind];
  const title =
    field.kind === "secret"
      ? t("snippetFieldSecret")
      : field.kind === "host"
        ? t("snippetFieldHost")
        : t("snippetFieldId");
  const placeholder = `{{${field.name}}}`;
  const options: Array<{ id: SnippetChoice; label: string; mono: boolean; off?: boolean }> =
    field.kind === "secret"
      ? [
          { id: "field", label: t("snippetChoiceAsk", { field: placeholder }), mono: true },
          { id: "env", label: `$${field.env ?? "API_TOKEN"}`, mono: true },
          // Segredo fixo não existe: a opção aparece riscada e não responde.
          { id: "fixed", label: t("snippetChoiceFixed"), mono: false, off: true },
        ]
      : [
          { id: "field", label: placeholder, mono: true },
          { id: "fixed", label: t("snippetChoiceFixed"), mono: false },
        ];
  return (
    <div className="grid grid-cols-[24px_minmax(0,1fr)_auto] items-center gap-x-2.5 gap-y-1 border-t border-tyba-border-soft py-2">
      <span
        className={`flex size-6 items-center justify-center rounded-[6px] bg-current/[.12] ${TONES[field.kind]}`}
      >
        <Icon size={13} />
      </span>
      <span className="flex min-w-0 flex-col gap-px">
        <span className="text-[11px] text-tyba-text-faint">
          {field.detail ? `${title} · ${field.detail}` : title}
        </span>
        <span className="truncate font-mono text-[12px] text-tyba-text">{field.value}</span>
      </span>
      <span className="flex gap-0.5 rounded-[7px] bg-tyba-text/[.05] p-0.5">
        {options.map((option) => (
          <button
            key={option.id}
            type="button"
            disabled={option.off}
            onClick={() => onChoose(option.id)}
            className={`flex h-6 items-center gap-[5px] rounded-[5px] px-2.5 text-[11.5px] whitespace-nowrap ${
              option.mono ? "font-mono" : ""
            } ${
              option.off
                ? "cursor-not-allowed text-tyba-text-ghost line-through"
                : choice === option.id
                  ? "bg-[var(--tyba-glass-active)] [background-image:var(--tyba-pill-sheen)] text-tyba-text shadow-[var(--tyba-pill-on)]"
                  : "text-tyba-text-faint hover:text-tyba-text-muted"
            }`}
          >
            {option.label}
          </button>
        ))}
      </span>
      {field.kind === "secret" && (
        <span className="col-start-2 col-end-[-1] flex items-center gap-1.5 text-[11px] text-tyba-amber">
          <Lock size={11} />
          {t("snippetSecretNote")}
        </span>
      )}
    </div>
  );
}

/**
 * A prévia com cada campo marcado: segredo (`{{token}}` ou `$VARIAVEL`) em
 * âmbar, os outros campos em violeta e o que ficou fixo sublinhado.
 */
function Marked({
  text,
  secrets,
  envs,
  fixed,
}: {
  text: string;
  secrets: ReadonlySet<string>;
  /** Só as variáveis que o diálogo pôs: `$HOME` do comando não é campo. */
  envs: ReadonlySet<string>;
  fixed: string[];
}) {
  const parts = text.split(/(\{\{[A-Za-z0-9_-]+\}\}|\$\{?[A-Z_][A-Z0-9_]*\}?)/);
  return (
    <>
      {parts.map((part, i) => {
        const env = part.startsWith("$") ? part.replace(/[${}]/g, "") : null;
        if (i % 2 === 1 && (env === null || envs.has(env))) {
          const name = part.startsWith("{{") ? part.slice(2, -2) : null;
          const secret = name === null || secrets.has(name);
          return (
            <span
              key={i}
              className={`rounded-[4px] px-1 py-px font-medium ${
                secret
                  ? "bg-tyba-amber/[.13] text-tyba-amber"
                  : "bg-tyba-violet/[.13] text-tyba-violet"
              }`}
            >
              {part}
            </span>
          );
        }
        return <Fixed key={i} text={part} fixed={fixed} />;
      })}
    </>
  );
}

function Fixed({ text, fixed }: { text: string; fixed: string[] }) {
  const hit = fixed.find((value) => value && text.includes(value));
  if (!hit) return <>{text}</>;
  const at = text.indexOf(hit);
  return (
    <>
      {text.slice(0, at)}
      <span className="text-tyba-text shadow-[inset_0_-1px_0_var(--tyba-border-strong)]">{hit}</span>
      <Fixed text={text.slice(at + hit.length)} fixed={fixed} />
    </>
  );
}
