import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Info, PenNib, Plus, X } from "@phosphor-icons/react";

import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { HostFormDialog, type HostDialogState } from "../HostFormDialog";
import {
  listHostGroups,
  listHosts,
  onHostsChanged,
  onRemoteDaemonChanged,
  remoteDaemonCheck,
  remoteDaemonConsent,
  remoteDaemonEndPrevious,
  remoteDaemonInstall,
  remoteDaemonRemove,
  remoteDaemonStates,
  type Host,
  type HostGroup,
  type RemoteHostDaemon,
  sshTypedAllow,
  sshTypedDeny,
  sshTypedPrefs,
  sshTypedSet,
  type TypedSshMode,
  type TypedSshPrefs,
} from "../../lib/ipc";
import { dayMonth, targetLabel } from "../../lib/typedSsh";
import { toastError } from "../../lib/toast";
import { errorCode, translateError } from "../../lib/errors";
import { confirmedSessionIds } from "../../lib/remoteDaemon";
import { IS_WINDOWS } from "../../lib/platform";
import {
  DaemonCaret,
  DaemonDetail,
  DaemonReason,
  DaemonStatusRight,
  EndPreviousDialog,
  PreviousDaemonNote,
  RemoveDaemonDialog,
} from "./RemoteDaemon";
import { SETTING_FIELD, SettingButton, SettingGroup, SettingLine, SettingNote, SettingSegment } from "./rows";

const NO_IDS: ReadonlySet<string> = new Set();

const MODES: { id: TypedSshMode; label: string }[] = [
  { id: "ask", label: "sshTypedAsk" },
  { id: "open", label: "sshTypedOpen" },
  { id: "never", label: "sshTypedNever" },
];

/**
 * Configurações › Integrações › Hosts SSH (quadro "Configurações (aprovada)";
 * conteúdo do quadro 2 de SshVariaveisFila): o `ssh` digitado. O
 * estado mora no core (`ssh::typed_prefs`), que é quem decide se o aviso sai;
 * aqui só se lê e se pede mudança.
 */
export function SshSection({
  remote,
}: {
  /** R2: abrir a sessão do daemon do Host como aba (`id` nulo: nova). */
  remote?: { hereIds: ReadonlySet<string>; onOpen: (hostId: string, id: string | null) => void };
} = {}) {
  const { t } = useTranslation();
  const [prefs, setPrefs] = useState<TypedSshPrefs | null>(null);
  const [draft, setDraft] = useState("");
  // Os Hosts cadastrados (quadro: lista com Editar e "Adicionar host"). O
  // core é dono da lista e avisa a cada gravação (`ssh://hosts-changed`).
  const [hosts, setHosts] = useState<Host[]>([]);
  const [groups, setGroups] = useState<HostGroup[]>([]);
  const [editor, setEditor] = useState<HostDialogState>(null);
  // O daemon remoto de cada Host (quadro RemotoR1): a última conferência que
  // o core guardou, sem conectar a nada ao abrir. `null` no Windows: a parte
  // do daemon não aparece (escolha 10).
  const [daemons, setDaemons] = useState<Record<string, RemoteHostDaemon> | null>(
    IS_WINDOWS ? null : {},
  );
  const [openDetail, setOpenDetail] = useState<Set<string>>(new Set());
  const [busyHosts, setBusyHosts] = useState<Set<string>>(new Set());
  const [removing, setRemoving] = useState<Host | null>(null);
  const [endingPrevious, setEndingPrevious] = useState<Host | null>(null);

  useEffect(() => {
    if (IS_WINDOWS) return;
    void remoteDaemonStates()
      .then(setDaemons)
      .catch(() => {});
    const unlisten = onRemoteDaemonChanged((e) =>
      setDaemons((prev) => ({ ...(prev ?? {}), [e.host_id]: e.daemon })),
    );
    return () => {
      void unlisten.then((off) => off());
    };
  }, []);

  const runDaemon = (
    hostId: string,
    call: () => Promise<RemoteHostDaemon>,
    onSessionsChanged?: () => void,
  ) => {
    setBusyHosts((prev) => new Set(prev).add(hostId));
    void call()
      .then((next) => setDaemons((prev) => ({ ...(prev ?? {}), [hostId]: next })))
      .catch((e) => {
        // As vivas mudaram desde a confirmação: nada parou, e ela reabre
        // com o número novo (o estado já chegou pelo `changed`).
        if (onSessionsChanged && errorCode(e) === "remote.sessions_changed") {
          onSessionsChanged();
          return;
        }
        toastError(t("remoteDaemonActionFailed"), translateError(e, t));
      })
      .finally(() =>
        setBusyHosts((prev) => {
          const next = new Set(prev);
          next.delete(hostId);
          return next;
        }),
      );
  };

  useEffect(() => {
    void sshTypedPrefs()
      .then(setPrefs)
      .catch(() => {});
  }, []);

  useEffect(() => {
    const load = () => {
      void listHosts()
        .then(setHosts)
        .catch(() => {});
      void listHostGroups()
        .then(setGroups)
        .catch(() => {});
    };
    load();
    const unlisten = onHostsChanged(load);
    return () => {
      void unlisten.then((off) => off());
    };
  }, []);

  const apply = (call: Promise<TypedSshPrefs>, onOk?: () => void) =>
    void call
      .then((next) => {
        setPrefs(next);
        onOk?.();
      })
      .catch((e) => toastError(t("sshTypedSaveFailed"), e));

  const add = () => {
    if (!draft.trim()) return;
    apply(sshTypedDeny(draft), () => setDraft(""));
  };

  if (!prefs) return null;
  return (
    <SettingGroup title={t("cfgGroupSsh")}>
      {hosts.map((host) => {
        const daemon = daemons?.[host.id];
        const open = openDetail.has(host.id);
        const busy = busyHosts.has(host.id);
        return (
          <div key={host.id} className="contents">
          <SettingLine
            label={host.alias}
            hint={
              <span className="font-mono">
                {host.username ? `${host.username}@` : ""}
                {host.hostname}
                {host.port ? `:${host.port}` : ""}
              </span>
            }
            below={
              daemons &&
              (open && daemon ? (
                <DaemonDetail
                  daemon={daemon}
                  user={host.username}
                  busy={busy}
                  onCheck={() => runDaemon(host.id, () => remoteDaemonCheck(host.id))}
                  onRemove={() => setRemoving(host)}
                  here={remote?.hereIds ?? NO_IDS}
                  onOpen={remote ? (id) => remote.onOpen(host.id, id) : undefined}
                />
              ) : (
                <DaemonReason
                  daemon={daemon}
                  busy={busy}
                  onCheck={() => runDaemon(host.id, () => remoteDaemonCheck(host.id))}
                  onRemove={() => setRemoving(host)}
                />
              ))
            }
          >
            {daemons && (
              <DaemonStatusRight
                daemon={daemon}
                busy={busy}
                onInstall={() => runDaemon(host.id, () => remoteDaemonInstall(host.id, "once"))}
                onAllow={() => runDaemon(host.id, () => remoteDaemonConsent(host.id, "ask"))}
              />
            )}
            <SettingButton
              tone="ghost"
              icon={<PenNib size={16} />}
              onClick={() => setEditor({ mode: "edit", host })}
              aria-label={t("cfgSshHostEditAria", { host: host.alias })}
            >
              {t("cfgSshHostEdit")}
            </SettingButton>
            {daemons && (
              <DaemonCaret
                daemon={daemon}
                open={open}
                onToggle={() =>
                  setOpenDetail((prev) => {
                    const next = new Set(prev);
                    if (!next.delete(host.id)) next.add(host.id);
                    return next;
                  })
                }
              />
            )}
          </SettingLine>
          {daemons && (
            <PreviousDaemonNote
              alias={host.alias}
              daemon={daemon}
              busy={busy}
              onEnd={() => setEndingPrevious(host)}
            />
          )}
          </div>
        );
      })}
      {endingPrevious && (
        <EndPreviousDialog
          alias={endingPrevious.alias}
          daemon={daemons?.[endingPrevious.id]}
          busy={busyHosts.has(endingPrevious.id)}
          onCancel={() => setEndingPrevious(null)}
          onConfirm={() => {
            const host = endingPrevious;
            setEndingPrevious(null);
            runDaemon(host.id, () => remoteDaemonEndPrevious(host.id));
          }}
        />
      )}
      {removing && (
        <RemoveDaemonDialog
          alias={removing.alias}
          daemon={daemons?.[removing.id]}
          busy={busyHosts.has(removing.id)}
          onCancel={() => setRemoving(null)}
          onConfirm={() => {
            const host = removing;
            const ids = confirmedSessionIds(daemons?.[host.id]);
            setRemoving(null);
            runDaemon(
              host.id,
              () => remoteDaemonRemove(host.id, ids),
              () => setRemoving(host),
            );
          }}
        />
      )}
      <SettingLine>
        <SettingButton icon={<Plus size={16} />} onClick={() => setEditor({ mode: "create" })}>
          {t("cfgSshHostAdd")}
        </SettingButton>
      </SettingLine>
      <HostFormDialog
        state={editor}
        groups={groups}
        onClose={() => setEditor(null)}
        onSaved={() => setEditor(null)}
      />
      <SettingLine label={t("sshTypedDetect")} hint={t("sshTypedDetectHint")}>
        <Switch
          checked={prefs.detect}
          onCheckedChange={(detect) => apply(sshTypedSet({ detect }))}
          aria-label={t("sshTypedDetect")}
        />
      </SettingLine>
      <SettingLine label={t("sshTypedWhen")} hint={t("sshTypedWhenHint")}>
        <SettingSegment
          label={t("sshTypedWhen")}
          options={MODES.map((m) => ({ value: m.id, label: t(m.label) }))}
          value={prefs.mode}
          onChange={(mode) => apply(sshTypedSet({ mode }))}
        />
      </SettingLine>
      <SettingNote>
        <span className="flex items-start gap-2">
          <Info size={14} className="mt-0.5 shrink-0" />
          {t("sshTypedRcNote")}
        </span>
      </SettingNote>
      {prefs.denied.map((d) => {
        const label = targetLabel(d);
        return (
          <SettingLine
            key={label}
            label={<span className="font-mono text-[13px]">{label}</span>}
            hint={t("cfgSshDeniedSince", { date: dayMonth(d.since_ms) })}
          >
            <SettingButton
              tone="ghost"
              icon={<X size={14} />}
              onClick={() => apply(sshTypedAllow(label))}
              aria-label={t("sshDeniedRemove", { host: label })}
            >
              {t("cfgRemove")}
            </SettingButton>
          </SettingLine>
        );
      })}
      <SettingLine hint={t("cfgSshDenyHint")}>
        <Input
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") add();
          }}
          placeholder={t("sshDeniedPlaceholder")}
          aria-label={t("sshDeniedPlaceholder")}
          className={`${SETTING_FIELD} pl-[var(--tyba-mk-field-pl,12px)] font-mono text-[12.5px] placeholder:text-tyba-text-ghost`}
        />
        <SettingButton icon={<Plus size={14} />} onClick={add}>
          {t("cfgSshDenyAdd")}
        </SettingButton>
      </SettingLine>
    </SettingGroup>
  );
}
