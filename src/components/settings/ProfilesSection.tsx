import { useCallback, useEffect, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import {
  ArrowClockwise,
  CaretDown,
  CaretRight,
  Copy,
  GithubLogo,
  Info,
  PenNib,
  Plus,
  ShieldCheck,
  SignIn,
  Trash,
  X,
} from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { agentGlyph } from "../icons/agentGlyph";
import { GitIcon } from "../icons/GitIcon";
import { ProfileChip } from "../ProfileChip";
import {
  accountProfileLogout,
  accountProfilePublicKey,
  accountProfileStatus,
  deleteAccountProfile,
  listAccountProfiles,
  onAccountProfilesChanged,
  saveAccountProfile,
  type AccountProfileView,
  type AccountStatus,
  type GitAccess,
  type ProfileAccount,
} from "../../lib/accountProfile";
import {
  accountRow,
  accountsSummary,
  accountWho,
  profileInput,
  type AccountRowKind,
} from "../../lib/accountProfileView";
import { writeClipboardText } from "../../lib/clipboard";
import { translateError } from "../../lib/errors";
import { pushToast, toastError } from "../../lib/toast";
import { CODE } from "./RemoteDaemon";
import { PROFILE_DIALOG, ProfileDialog, ProfileFieldsDialog, type ProfileDialogState } from "./ProfileDialog";
import { SettingButton, SettingGroup, SettingLine, SettingNote, SettingSegment, SettingStatus } from "./rows";

/** Botão pequeno do detalhe (`mbtn sm` do quadro: 28px), como no daemon remoto. */
const SM = "h-7 rounded-[8px] px-2.5 text-[12px] has-[>svg]:px-2.5";

const C = <code className={CODE} />;

const ACCOUNTS: { kind: AccountRowKind; labelKey: string; icon: React.ReactNode }[] = [
  { kind: "claude", labelKey: "profileAccountClaude", icon: agentGlyph("claude", 14) },
  { kind: "codex", labelKey: "profileAccountCodex", icon: agentGlyph("codex", 14) },
  { kind: "gh", labelKey: "profileAccountGh", icon: <GithubLogo size={14} /> },
  { kind: "git", labelKey: "profileAccountGit", icon: <GitIcon size={14} /> },
];

export interface ProfileActions {
  /** "Nova sessão neste perfil": a sessão nasce na primeira pasta dele. */
  onNewSession: (profile: AccountProfileView) => void;
  /** "Entrar": a aba de login no env do perfil (P3). */
  onLogin: (profile: AccountProfileView, account: ProfileAccount) => Promise<void>;
}

/**
 * Configurações › Perfis (quadro Perfis, P1). A lista e o estado das contas
 * vêm do core (`account_profile`); aqui só se desenha e se pede mudança.
 * O estado relê ao abrir a seção (a volta da aba de login remonta a tela),
 * a cada `account_profiles_changed` e depois de um Sair.
 */
export function ProfilesSection({ actions }: { actions?: ProfileActions }) {
  const { t } = useTranslation();
  const [profiles, setProfiles] = useState<AccountProfileView[] | null>(null);
  const [statuses, setStatuses] = useState<Record<string, AccountStatus>>({});
  const [open, setOpen] = useState<Set<string>>(new Set());
  const [dialog, setDialog] = useState<ProfileDialogState>(null);
  const [removing, setRemoving] = useState<AccountProfileView | null>(null);
  const [busy, setBusy] = useState<Set<string>>(new Set());

  const readStatus = useCallback((id: string) => {
    void accountProfileStatus(id)
      .then((s) => setStatuses((prev) => ({ ...prev, [id]: s })))
      .catch(() => {});
  }, []);

  const load = useCallback(() => {
    void listAccountProfiles()
      .then((list) => {
        setProfiles(list);
        for (const p of list) readStatus(p.id);
      })
      .catch(() => setProfiles([]));
  }, [readStatus]);

  useEffect(() => {
    load();
    const unlisten = onAccountProfilesChanged(load);
    return () => {
      void unlisten.then((off) => off());
    };
  }, [load]);

  const run = async (id: string, call: () => Promise<unknown>) => {
    setBusy((prev) => new Set(prev).add(id));
    try {
      await call();
    } catch (e) {
      toastError(t("profileActionFailed"), translateError(e, t));
    } finally {
      setBusy((prev) => {
        const next = new Set(prev);
        next.delete(id);
        return next;
      });
    }
  };

  const toggle = (id: string) =>
    setOpen((prev) => {
      const next = new Set(prev);
      if (!next.delete(id)) next.add(id);
      return next;
    });

  return (
    <SettingGroup
      title={t("cfgGroupProfiles")}
      note={
        <SettingButton icon={<Plus size={14} />} onClick={() => setDialog({ mode: "create" })}>
          {t("profileNew")}
        </SettingButton>
      }
    >
      <SettingLine label={t("profileDefault")} hint={t("profileDefaultHint")}>
        <span className="text-[12.5px] text-tyba-text-faint">{t("profileDefaultRight")}</span>
      </SettingLine>
      {(profiles ?? []).map((p) => {
        const status = statuses[p.id];
        const summary = status ? accountsSummary(status) : null;
        const isOpen = open.has(p.id);
        return (
          <SettingLine
            key={p.id}
            label={<ProfileChip name={p.name} color={p.color} />}
            hint={
              <span className="font-mono">
                {p.folders.length === 0
                  ? t("profileNoFolders")
                  : p.folders.length === 1
                    ? p.folders[0]
                    : t("profileFoldersMore", { first: p.folders[0], count: p.folders.length })}
              </span>
            }
            below={
              isOpen ? (
                <ProfileDetail
                  profile={p}
                  status={status}
                  busy={busy.has(p.id)}
                  actions={actions}
                  run={(call) => run(p.id, call)}
                  onRefresh={() => readStatus(p.id)}
                  onReload={load}
                  onRemove={() => setRemoving(p)}
                />
              ) : undefined
            }
          >
            {summary && (
              <SettingStatus tone={summary.tone} hollow={summary.hollow}>
                {t("profileAccountsCount", { count: summary.count, total: summary.total })}
              </SettingStatus>
            )}
            <SettingButton
              tone="ghost"
              icon={<PenNib size={16} />}
              onClick={() => setDialog({ mode: "edit", profile: p })}
              aria-label={t("profileEditAria", { name: p.name })}
            >
              {t("profileEdit")}
            </SettingButton>
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              onClick={() => toggle(p.id)}
              aria-expanded={isOpen}
              aria-label={t(isOpen ? "profileDetailClose" : "profileDetailOpen")}
            >
              {isOpen ? <CaretDown size={16} /> : <CaretRight size={16} />}
            </Button>
          </SettingLine>
        );
      })}
      <SettingNote>
        <span className="flex items-start gap-2">
          <ShieldCheck size={14} className="mt-0.5 shrink-0" />
          {t("profileIsolationNote")}
        </span>
      </SettingNote>
      <ProfileDialog
        state={dialog}
        onClose={() => setDialog(null)}
        onSaved={(saved) => {
          const created = dialog?.mode === "create";
          setDialog(null);
          load();
          // Perfil novo abre o detalhe: o passo seguinte é entrar nas contas.
          if (created) setOpen((prev) => new Set(prev).add(saved.id));
        }}
      />
      {removing && (
        <RemoveProfileDialog
          profile={removing}
          onCancel={() => setRemoving(null)}
          onConfirm={() => {
            const p = removing;
            setRemoving(null);
            void run(p.id, () => deleteAccountProfile(p.id)).then(load);
          }}
        />
      )}
    </SettingGroup>
  );
}

/** O detalhe do perfil, aberto pela seta (como o do Host SSH). */
function ProfileDetail({
  profile,
  status,
  busy,
  actions,
  run,
  onRefresh,
  onReload,
  onRemove,
}: {
  profile: AccountProfileView;
  status: AccountStatus | undefined;
  busy: boolean;
  actions?: ProfileActions;
  run: (call: () => Promise<unknown>) => Promise<void>;
  onRefresh: () => void;
  /** Relê a lista depois de gravar (o evento também relê; isto não espera por ele). */
  onReload: () => void;
  onRemove: () => void;
}) {
  const { t } = useTranslation();
  const [editing, setEditing] = useState<"git" | "var" | null>(null);
  const [publicKey, setPublicKey] = useState<string | null>(null);

  const ssh = profile.git_access === "ssh";
  useEffect(() => {
    if (!ssh) {
      setPublicKey(null);
      return;
    }
    void accountProfilePublicKey(profile.id)
      .then(setPublicKey)
      .catch(() => setPublicKey(null));
  }, [ssh, profile.id]);

  const save = (input: Parameters<typeof saveAccountProfile>[0]) =>
    saveAccountProfile(input).then(onReload);
  const kv: [string, string][] = [
    [t("profileKvFolders"), profile.folders.join(" · ") || "—"],
    [t("profileKvDir"), profile.dir],
  ];

  return (
    <div className="my-0.5 grid gap-3">
      <dl className="m-0 grid grid-cols-[120px_minmax(0,1fr)] gap-x-3.5 gap-y-[5px] text-[12.5px] leading-[18px]">
        {kv.map(([k, v]) => (
          <div key={k} className="contents">
            <dt className="text-tyba-text-faint">{k}</dt>
            <dd className="m-0 min-w-0 truncate font-mono text-tyba-text-muted">{v}</dd>
          </div>
        ))}
        {profile.vars.length > 0 && (
          <div className="contents">
            <dt className="text-tyba-text-faint">{t("profileKvVars")}</dt>
            <dd className="m-0 flex min-w-0 flex-wrap gap-x-3 gap-y-1 font-mono text-tyba-text-muted">
              {profile.vars.map((v) => (
                <span key={v.name} className="inline-flex items-center gap-1">
                  {v.name}
                  <button
                    type="button"
                    aria-label={t("profileVarRemove", { name: v.name })}
                    disabled={busy}
                    onClick={() => void run(() => save(profileInput(profile, {}, { dropVar: v.name })))}
                    className="text-tyba-text-faint hover:text-tyba-text"
                  >
                    <X size={11} />
                  </button>
                </span>
              ))}
            </dd>
          </div>
        )}
      </dl>
      <div className="flex items-baseline gap-2.5 text-[12.5px] font-semibold text-tyba-text">
        {t("profileAccounts")}
        <span className="text-[12px] font-normal text-tyba-text-faint">{t("profileAccountsMeta")}</span>
      </div>
      <table className="w-full border-collapse text-[12.5px]">
        <thead>
          <tr className="text-left text-[11.5px] text-tyba-text-faint">
            <th className="w-[170px] border-b border-[var(--tyba-line)] pb-1.5 font-medium">{t("profileColAccount")}</th>
            <th className="border-b border-[var(--tyba-line)] pb-1.5 font-medium">{t("profileColWho")}</th>
            <th className="w-[130px] border-b border-[var(--tyba-line)] pb-1.5 font-medium">{t("profileColState")}</th>
            <th className="w-[90px] border-b border-[var(--tyba-line)] pb-1.5" />
          </tr>
        </thead>
        <tbody className="[&>tr:last-child>td]:border-b-0">
          {ACCOUNTS.map(({ kind, labelKey, icon }) => {
            const view = status?.[kind];
            const row = view ? accountRow(kind, view) : null;
            return (
              <tr
                key={kind}
                className="[&>td]:border-b [&>td]:border-[var(--tyba-border-soft)] [&>td]:py-[7px] [&>td]:pr-3 [&>td:last-child]:pr-0"
              >
                <td>
                  <span className="inline-flex items-center gap-2 font-medium text-tyba-text">
                    {icon}
                    {t(labelKey)}
                  </span>
                </td>
                <td className="max-w-0 truncate font-mono text-tyba-text-muted">
                  {view
                    ? accountWho(kind, view, { name: profile.git_name, email: profile.git_email })
                    : "—"}
                </td>
                <td>
                  {row && (
                    <SettingStatus tone={row.tone} hollow={row.hollow}>
                      {t(row.labelKey)}
                    </SettingStatus>
                  )}
                </td>
                <td className="text-right">
                  {row?.action === "login" && kind !== "git" && actions && (
                    <Button
                      type="button"
                      variant="outline"
                      className={SM}
                      disabled={busy}
                      onClick={() => void run(() => actions.onLogin(profile, kind))}
                    >
                      <SignIn size={13} />
                      {t("profileLogin")}
                    </Button>
                  )}
                  {row?.action === "logout" && kind !== "git" && (
                    <Button
                      type="button"
                      variant="ghost"
                      className={SM}
                      disabled={busy}
                      onClick={() =>
                        void run(() => accountProfileLogout(profile.id, kind)).then(onRefresh)
                      }
                    >
                      {t("profileLogout")}
                    </Button>
                  )}
                  {row?.action === "recheck" && (
                    <Button type="button" variant="outline" className={SM} disabled={busy} onClick={onRefresh}>
                      <ArrowClockwise size={13} />
                      {t("profileRecheck")}
                    </Button>
                  )}
                  {row?.action === "edit" && (
                    <Button
                      type="button"
                      variant="ghost"
                      className={SM}
                      disabled={busy}
                      onClick={() => setEditing("git")}
                    >
                      <PenNib size={13} />
                      {t("profileEdit")}
                    </Button>
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      <div className="flex flex-wrap items-center gap-x-8 gap-y-2">
        <div className="flex min-w-[240px] flex-1 flex-col gap-0.5">
          <span className="text-[12.5px] font-semibold text-tyba-text">{t("profileGitAccess")}</span>
          <span className="text-[12.5px] leading-[18px] text-tyba-text-muted">{t("profileGitAccessHint")}</span>
        </div>
        <SettingSegment<GitAccess>
          label={t("profileGitAccess")}
          options={[
            { value: "https_gh", label: t("profileGitHttps") },
            { value: "ssh", label: t("profileGitSsh") },
          ]}
          value={profile.git_access}
          onChange={(git_access) => {
            if (git_access !== profile.git_access)
              void run(() => save(profileInput(profile, { git_access })));
          }}
        />
      </div>
      {ssh && publicKey && (
        <div className="grid gap-1.5">
          <span className="text-[12.5px] leading-[18px] text-tyba-text-muted">{t("profileSshKeyHint")}</span>
          <div className="flex items-center gap-2">
            <code className={`${CODE} min-w-0 flex-1 truncate py-1`} title={publicKey}>
              {publicKey}
            </code>
            <Button
              type="button"
              variant="outline"
              className={SM}
              onClick={() =>
                void writeClipboardText(publicKey)
                  .then(() => pushToast({ title: t("profileKeyCopied") }))
                  .catch(() => {})
              }
            >
              <Copy size={13} />
              {t("profileCopy")}
            </Button>
          </div>
        </div>
      )}
      <div className="flex items-start gap-2 text-[12.5px] leading-[18px] text-tyba-text-muted">
        <Info size={14} className="mt-px shrink-0" />
        <span>
          <Trans i18nKey="profileShellVarsNote" components={{ c: C }} />
        </span>
      </div>
      <div className="flex items-center gap-2">
        {actions && (
          <Button
            type="button"
            variant="outline"
            className={SM}
            disabled={busy}
            onClick={() => actions.onNewSession(profile)}
          >
            <Plus size={14} />
            {t("profileNewSession")}
          </Button>
        )}
        <Button type="button" variant="outline" className={SM} disabled={busy} onClick={() => setEditing("var")}>
          <Plus size={14} />
          {t("profileVar")}
        </Button>
        <span className="flex-1" />
        <Button type="button" variant="destructive" className={SM} disabled={busy} onClick={onRemove}>
          <Trash size={14} />
          {t("profileRemove")}
        </Button>
      </div>
      {editing === "git" && (
        <ProfileFieldsDialog
          title={t("profileGitTitle")}
          hint={t("profileGitHint")}
          fields={[t("profileGitName"), t("profileGitEmail")]}
          initial={[profile.git_name ?? "", profile.git_email ?? ""]}
          onClose={() => setEditing(null)}
          onSave={async (name, email) => {
            await save(profileInput(profile, { git_name: name || null, git_email: email || null }));
            setEditing(null);
            onRefresh();
          }}
        />
      )}
      {editing === "var" && (
        <ProfileFieldsDialog
          title={t("profileVarTitle")}
          hint={t("profileVarHint")}
          fields={[t("profileVarName"), t("profileVarValue")]}
          initial={["", ""]}
          secret
          onClose={() => setEditing(null)}
          onSave={async (name, value) => {
            await save(profileInput(profile, {}, { setVar: { name, value } }));
            setEditing(null);
          }}
        />
      )}
    </div>
  );
}

/** A confirmação do "Remover perfil": nada sai sem ela. */
function RemoveProfileDialog({
  profile,
  onCancel,
  onConfirm,
}: {
  profile: AccountProfileView;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Dialog open onOpenChange={(open) => !open && onCancel()}>
      <DialogContent role="alertdialog" showCloseButton={false} className={`w-[460px] max-w-[460px] ${PROFILE_DIALOG}`}>
        <DialogTitle className="m-0 text-[16px] leading-[22px] font-bold">
          {t("profileRemoveTitle", { name: profile.name })}
        </DialogTitle>
        <DialogDescription className="m-0 text-[13px] leading-5 text-tyba-text-muted">
          {t("profileRemoveBody", { dir: profile.dir })}
        </DialogDescription>
        <div className="mt-2 flex justify-end gap-2">
          <Button type="button" variant="outline" size="sm" autoFocus onClick={onCancel}>
            {t("cancel")}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="destructive"
            className="border-transparent bg-tyba-red text-white shadow-none hover:bg-tyba-red/90"
            onClick={onConfirm}
          >
            {t("profileRemove")}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
