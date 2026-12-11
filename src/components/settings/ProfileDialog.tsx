import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Plus, X } from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";
import {
  saveAccountProfile,
  type AccountProfileView,
  type ProfileColor,
} from "../../lib/accountProfile";
import { PROFILE_COLORS, profileFill, profileInput } from "../../lib/accountProfileView";
import { translateError } from "../../lib/errors";

/** A placa dos diálogos de Perfis (`.dlg` do quadro). */
export const PROFILE_DIALOG = `grid gap-3 rounded-[14px] px-[22px] pt-[22px] pb-[18px] ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`;

const COLOR_KEY: Record<ProfileColor, string> = {
  blue: "profileColorBlue",
  green: "profileColorGreen",
  amber: "profileColorAmber",
  red: "profileColorRed",
  violet: "profileColorViolet",
  cyan: "profileColorCyan",
};

export type ProfileDialogState = { mode: "create" } | { mode: "edit"; profile: AccountProfileView } | null;

function Field({ label, children, hint }: { label: string; children: React.ReactNode; hint?: string }) {
  return (
    <div className="grid gap-1.5">
      <span className="text-[12.5px] font-semibold text-tyba-text">{label}</span>
      {children}
      {hint && <span className="text-[12px] leading-[17px] text-tyba-text-faint">{hint}</span>}
    </div>
  );
}

/**
 * P2 do quadro Perfis: Novo perfil (nome, cor, pastas) e o mesmo para Editar.
 * O perfil nasce vazio; as contas se entram depois, no detalhe.
 */
export function ProfileDialog({
  state,
  onClose,
  onSaved,
}: {
  state: ProfileDialogState;
  onClose: () => void;
  onSaved: (profile: AccountProfileView) => void;
}) {
  const { t } = useTranslation();
  const editing = state?.mode === "edit" ? state.profile : null;
  const [name, setName] = useState("");
  const [color, setColor] = useState<ProfileColor>("blue");
  const [folders, setFolders] = useState<string[]>([]);
  const [draft, setDraft] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!state) return;
    setName(editing?.name ?? "");
    setColor(editing?.color ?? "blue");
    setFolders(editing?.folders ?? []);
    setDraft(null);
    setError(null);
  }, [state, editing]);

  if (!state) return null;

  const commitDraft = () => {
    const folder = draft?.trim();
    if (folder && !folders.includes(folder)) setFolders((prev) => [...prev, folder]);
    setDraft(null);
  };

  const save = async () => {
    const pending = draft?.trim();
    const all = pending && !folders.includes(pending) ? [...folders, pending] : folders;
    setBusy(true);
    setError(null);
    try {
      const fields = { name: name.trim(), color, folders: all };
      const saved = await saveAccountProfile(
        editing
          ? profileInput(editing, fields)
          : { ...fields, git_access: "https_gh", git_name: null, git_email: null, vars: [] },
      );
      onSaved(saved);
    } catch (e) {
      setError(translateError(e, t));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent showCloseButton={false} className={`w-[520px] max-w-[520px] ${PROFILE_DIALOG}`}>
        <DialogTitle className="m-0 text-[14px] leading-5 font-bold">
          {editing ? t("profileDialogEdit") : t("profileDialogNew")}
        </DialogTitle>
        <DialogDescription className="m-0 text-[13px] leading-5 text-tyba-text-muted">
          {editing ? t("profileDialogEditHint") : t("profileDialogNewHint")}
        </DialogDescription>
        <Field label={t("profileFieldName")}>
          <Input
            autoFocus
            value={name}
            maxLength={40}
            onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && name.trim()) void save();
            }}
            aria-label={t("profileFieldName")}
          />
        </Field>
        <Field label={t("profileFieldColor")}>
          <div role="radiogroup" aria-label={t("profileFieldColor")} className="flex gap-2">
            {PROFILE_COLORS.map((c) => (
              <button
                key={c}
                type="button"
                role="radio"
                aria-checked={c === color}
                aria-label={t(COLOR_KEY[c])}
                onClick={() => setColor(c)}
                className="block size-[22px] rounded-full"
                style={{
                  background: profileFill(c),
                  boxShadow:
                    c === color
                      ? "0 0 0 2px var(--tyba-glass-float), 0 0 0 4px var(--tyba-text-muted)"
                      : undefined,
                }}
              />
            ))}
          </div>
        </Field>
        <Field label={t("profileFieldFolders")} hint={t("profileFoldersHint")}>
          <div className="flex flex-wrap items-center gap-1.5">
            {folders.map((f) => (
              <span
                key={f}
                className="inline-flex h-7 items-center gap-1.5 rounded-[8px] bg-[var(--tyba-mk-glass-button,var(--tyba-glass-piece))] pr-2 pl-2.5 font-mono text-[12px] text-tyba-text shadow-[0_0_0_1px_var(--tyba-line)]"
              >
                {f}
                <button
                  type="button"
                  aria-label={t("profileRemoveFolder", { folder: f })}
                  onClick={() => setFolders((prev) => prev.filter((x) => x !== f))}
                  className="text-tyba-text-faint hover:text-tyba-text"
                >
                  <X size={12} />
                </button>
              </span>
            ))}
            {draft !== null ? (
              <Input
                autoFocus
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onBlur={commitDraft}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    commitDraft();
                  }
                  if (e.key === "Escape") {
                    e.stopPropagation();
                    setDraft(null);
                  }
                }}
                placeholder="~/acme/*"
                aria-label={t("profileAddFolder")}
                className="h-7 w-[200px] font-mono text-[12px]"
              />
            ) : (
              <Button type="button" variant="ghost" size="xs" className="h-7 px-2" onClick={() => setDraft("")}>
                <Plus size={13} />
                {t("profileAddFolder")}
              </Button>
            )}
          </div>
        </Field>
        {error && <p className="m-0 text-[12.5px] leading-[18px] text-tyba-red">{error}</p>}
        <div className="mt-1 flex justify-end gap-2">
          <Button type="button" variant="ghost" size="sm" onClick={onClose} disabled={busy}>
            {t("cancel")}
          </Button>
          <Button type="button" size="sm" onClick={() => void save()} disabled={busy || !name.trim()}>
            {editing ? t("profileSave") : t("profileCreate")}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}

/** Diálogo curto de dois campos do detalhe: a identidade do git e a
 *  "Variável" (o valor nunca volta para a tela). */
export function ProfileFieldsDialog({
  title,
  hint,
  fields,
  initial,
  secret,
  onClose,
  onSave,
}: {
  title: string;
  hint: string;
  fields: [string, string];
  initial: [string, string];
  /** O segundo campo é segredo (valor da variável): fica mascarado. */
  secret?: boolean;
  onClose: () => void;
  onSave: (a: string, b: string) => Promise<void>;
}) {
  const { t } = useTranslation();
  const [a, setA] = useState(initial[0]);
  const [b, setB] = useState(initial[1]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      await onSave(a.trim(), secret ? b : b.trim());
    } catch (e) {
      setError(translateError(e, t));
      setBusy(false);
    }
  };
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent showCloseButton={false} className={`w-[440px] max-w-[440px] ${PROFILE_DIALOG}`}>
        <DialogTitle className="m-0 text-[14px] leading-5 font-bold">{title}</DialogTitle>
        <DialogDescription className="m-0 text-[13px] leading-5 text-tyba-text-muted">{hint}</DialogDescription>
        <Field label={fields[0]}>
          <Input
            autoFocus
            value={a}
            onChange={(e) => setA(e.target.value)}
            aria-label={fields[0]}
            className={secret ? "font-mono" : undefined}
          />
        </Field>
        <Field label={fields[1]}>
          <Input
            type={secret ? "password" : "text"}
            value={b}
            onChange={(e) => setB(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void save();
            }}
            aria-label={fields[1]}
          />
        </Field>
        {error && <p className="m-0 text-[12.5px] leading-[18px] text-tyba-red">{error}</p>}
        <div className="mt-1 flex justify-end gap-2">
          <Button type="button" variant="ghost" size="sm" onClick={onClose} disabled={busy}>
            {t("cancel")}
          </Button>
          <Button type="button" size="sm" onClick={() => void save()} disabled={busy || !a.trim()}>
            {t("profileSave")}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
