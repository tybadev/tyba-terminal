import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowRight,
  CaretDown,
  CaretRight,
  CircleNotch,
  Desktop,
  Devices,
  DotsThree,
  FolderPlus,
  FolderSimple,
  MagnifyingGlass,
  PencilSimple,
  Plug,
  Plugs,
  Plus,
  Rows,
  Trash,
  Warning,
} from "@phosphor-icons/react";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import {
  Toast,
  ToastDescription,
  ToastProvider,
  ToastTitle,
  ToastViewport,
} from "@/components/ui/toast";
import { translateError } from "@/lib/errors";
import { formatLastConnected } from "@/lib/relativeTime";
import { filterHosts, hostAuthLabel } from "@/lib/connections";
import {
  listHosts,
  listHostGroups,
  onHostsChanged,
  deleteHost,
  createHostGroup,
  updateHostGroup,
  deleteHostGroup,
  type Host,
  type HostGroup,
  type HostGroupInput,
  type SessionId,
  onTailnetDevices,
  onTailnetState,
  tailnetDevices,
  tailnetRevoke,
  tailnetStatus,
  type TailnetDevice,
  type TailnetStatus,
} from "@/lib/ipc";
import { TailnetPairDialog } from "@/components/settings/TailnetPair";
import { TailnetOpenDialog } from "@/components/TailnetOpenDialog";
import { TailnetRevokeDialog } from "@/components/settings/TailnetSection";
import { useTailnetHere } from "@/lib/useTailnetHere";
import { accessesThis, deviceAction, deviceName, reachableFromHere } from "@/lib/tailnet";
import {
  ColorPicker,
  FormField,
  HostFormDialog,
  type HostDialogState,
} from "@/components/HostFormDialog";

const UNGROUPED_KEY = "__ungrouped__";
const ACTION_ERROR_MS = 8000;

interface Props {
  onConnect: (host: Host) => void;
  /** Hosts com conexão em voo (estado do core): o card trava em "Conectando…". */
  connectingHostIds?: ReadonlySet<string>;
  /** Abre o grupo como panes de um workspace só (base do broadcast). */
  onConnectGroup?: (group: HostGroup | null, hosts: Host[]) => void;
  /** SSH Sessions conectadas por Host (estado do core): "Conectado · N sessões". */
  liveSessions?: ReadonlyMap<string, SessionId[]>;
  /** "Abrir" de um Host conectado: vai para a sessão dele. */
  onOpenSession?: (id: SessionId) => void;
  /** Abas daqui abertas em cada aparelho do tailnet (T4a): "N sessões". */
  liveDevices?: ReadonlyMap<string, SessionId[]>;
  /** Ids das sessões deste app, para "Abrir" não oferecer o que já tem aba. */
  hereIds?: ReadonlySet<string>;
  /** Abre (ou cria, `id` nulo) uma sessão no daemon de um aparelho (T4b). */
  onOpenRemote?: (hostId: string, id: string | null) => void;
}

interface HostGroupFormValues {
  name: string;
  color: string | null;
  notes: string;
}

type GroupDialogState =
  | { mode: "create" }
  | { mode: "edit"; group: HostGroup }
  | null;

function emptyGroupForm(): HostGroupFormValues {
  return { name: "", color: null, notes: "" };
}

function groupToForm(group: HostGroup): HostGroupFormValues {
  return { name: group.name, color: group.color, notes: group.notes ?? "" };
}

function PanelAction({
  label,
  onClick,
  destructive,
  children,
}: {
  label: string;
  onClick: () => void;
  destructive?: boolean;
  children: React.ReactNode;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          aria-label={label}
          onClick={onClick}
          className={`rounded-[3px] p-1 transition-colors ${
            destructive
              ? "text-tyba-text-faint hover:text-tyba-red"
              : "text-tyba-text-faint hover:text-tyba-text"
          }`}
        >
          {children}
        </button>
      </TooltipTrigger>
      <TooltipContent side="bottom">{label}</TooltipContent>
    </Tooltip>
  );
}

function GroupDialog({
  state,
  onClose,
  onSaved,
}: {
  state: GroupDialogState;
  onClose: () => void;
  onSaved: () => void;
}) {
  const { t } = useTranslation();
  const [values, setValues] = useState<HostGroupFormValues>(emptyGroupForm());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (state === null) return;
    setValues(state.mode === "edit" ? groupToForm(state.group) : emptyGroupForm());
    setError(null);
    setBusy(false);
  }, [state]);

  if (state === null) return null;

  const save = async () => {
    const name = values.name.trim();
    if (!name) {
      setError(t("groupFieldNameRequired"));
      return;
    }
    const notes = values.notes.trim() || null;

    setBusy(true);
    setError(null);
    try {
      if (state.mode === "create") {
        const input: HostGroupInput = { name, color: values.color, notes };
        await createHostGroup(input);
      } else {
        const updated: HostGroup = {
          ...state.group,
          name,
          color: values.color,
          notes,
        };
        await updateHostGroup(updated);
      }
      onSaved();
    } catch (e) {
      setError(translateError(e, t));
      setBusy(false);
    }
  };

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent className="max-w-[420px] border-tyba-border-strong bg-tyba-surface">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 text-[14px]">
            <FolderPlus size={16} className="text-tyba-cyan" />
            {state.mode === "create"
              ? t("groupDialogTitleCreate")
              : t("groupDialogTitleEdit")}
          </DialogTitle>
        </DialogHeader>

        <FormField label={t("groupFieldName")} htmlFor="group-name">
          <Input
            id="group-name"
            autoFocus
            value={values.name}
            placeholder={t("groupFieldNamePlaceholder")}
            onChange={(e) => setValues((v) => ({ ...v, name: e.target.value }))}
          />
        </FormField>

        <FormField label={t("groupFieldColor")} htmlFor="group-color">
          <ColorPicker
            value={values.color}
            onChange={(color) => setValues((v) => ({ ...v, color }))}
            noColorLabel={t("noColor")}
          />
        </FormField>

        <FormField label={t("groupFieldNotes")} htmlFor="group-notes">
          <Textarea
            id="group-notes"
            rows={2}
            autoCapitalize="sentences"
            autoCorrect="on"
            spellCheck
            value={values.notes}
            placeholder={t("groupFieldNotesPlaceholder")}
            onChange={(e) => setValues((v) => ({ ...v, notes: e.target.value }))}
          />
        </FormField>

        {error && (
          <div className="rounded-[4px] border border-tyba-red/40 bg-tyba-red/10 p-2 text-[12px] text-tyba-red">
            {error}
          </div>
        )}

        <div className="flex justify-end gap-2">
          <Button variant="ghost" size="sm" onClick={onClose} disabled={busy}>
            {t("cancel")}
          </Button>
          <Button size="sm" onClick={() => void save()} disabled={busy}>
            {busy ? t("connectionsSaving") : t("connectionsSave")}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}

/** Os aparelhos pareados, com o nó de pé (T4a); vazio fora. */
function useTailnetDevices(running: boolean): TailnetDevice[] {
  const [devices, setDevices] = useState<TailnetDevice[]>([]);
  useEffect(() => {
    if (!running) {
      setDevices([]);
      return;
    }
    // Resposta que chega depois de desmontar (ou de o nó cair) não vale.
    let alive = true;
    const load = () =>
      void tailnetDevices()
        // Só vira cartão o aparelho que este acessa (quadro ParearAparelho22, Q4c).
        .then((list) => alive && setDevices(list.filter(reachableFromHere)))
        .catch(() => alive && setDevices([]));
    load();
    const off = onTailnetDevices(load);
    return () => {
      alive = false;
      void off.then((f) => f());
    };
  }, [running]);
  return devices;
}

/** O nó deste aparelho quando o tailnet está de pé; `null` sem a flag ou fora. */
function useTailnetRunning(): string | null {
  const [node, setNode] = useState<string | null>(null);
  useEffect(() => {
    const apply = (s: TailnetStatus) =>
      setNode(s.enabled && s.node.state === "running" ? (s.hostname ?? null) : null);
    tailnetStatus()
      .then(apply)
      .catch(() => setNode(null));
    const off = onTailnetState(apply);
    return () => void off.then((f) => f());
  }, []);
  return node;
}

export function ConnectionsView({
  onConnect,
  connectingHostIds,
  onConnectGroup,
  liveSessions,
  onOpenSession,
  liveDevices,
  hereIds,
  onOpenRemote,
}: Props) {
  const { t, i18n } = useTranslation();
  const [hosts, setHosts] = useState<Host[] | null>(null);
  const [groups, setGroups] = useState<HostGroup[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  // "Parear aparelho" (T3, quem pede): só com o nó do tailnet de pé.
  const tailnet = useTailnetRunning();
  const devices = useTailnetDevices(tailnet !== null);
  const [pairing, setPairing] = useState(false);
  const [opening, setOpening] = useState<TailnetDevice | null>(null);
  const [repairing, setRepairing] = useState<string | null>(null);
  const [revoking, setRevoking] = useState<TailnetDevice | null>(null);
  const [revokeBusy, setRevokeBusy] = useState(false);
  const tailnetHere = useTailnetHere();
  const [confirmingDeleteHost, setConfirmingDeleteHost] = useState<
    string | null
  >(null);
  const [confirmingDeleteGroup, setConfirmingDeleteGroup] = useState<
    string | null
  >(null);
  const [hostDialog, setHostDialog] = useState<HostDialogState>(null);
  const [groupDialog, setGroupDialog] = useState<GroupDialogState>(null);
  const [filter, setFilter] = useState("");

  const load = useCallback(async () => {
    try {
      const [hostList, groupList] = await Promise.all([
        listHosts(),
        listHostGroups(),
      ]);
      setHosts(hostList);
      setGroups(groupList);
      setLoadError(null);
    } catch (e) {
      setLoadError(translateError(e, t));
    }
  }, [t]);

  useEffect(() => {
    void load();
  }, [load]);

  // Edição feita pelo pane não passa por aqui; só o evento do core avisa.
  useEffect(() => {
    const unlisten = onHostsChanged(() => void load());
    return () => {
      void unlisten.then((off) => off());
    };
  }, [load]);

  useEffect(() => {
    if (actionError === null) return;
    const timer = window.setTimeout(
      () => setActionError(null),
      ACTION_ERROR_MS,
    );
    return () => window.clearTimeout(timer);
  }, [actionError]);

  const failAction = useCallback(
    (e: unknown) => setActionError(translateError(e, t)),
    [t],
  );

  const sections = useMemo(() => {
    if (!hosts || !groups) return [];
    const byGroup = new Map<string, Host[]>();
    const filtering = filter.trim() !== "";
    for (const h of filterHosts(hosts, filter)) {
      const key = h.group_id ?? UNGROUPED_KEY;
      byGroup.set(key, [...(byGroup.get(key) ?? []), h]);
    }
    const sortHosts = (list: Host[]) =>
      [...list].sort((a, b) => a.position - b.position);
    const groupSections = [...groups]
      .sort((a, b) => a.position - b.position)
      .map((group) => ({
        key: group.id,
        group,
        items: sortHosts(byGroup.get(group.id) ?? []),
      }));
    const ungrouped = sortHosts(byGroup.get(UNGROUPED_KEY) ?? []);
    const all =
      ungrouped.length > 0
        ? [...groupSections, { key: UNGROUPED_KEY, group: null, items: ungrouped }]
        : groupSections;
    return filtering ? all.filter((sec) => sec.items.length > 0) : all;
  }, [hosts, groups, filter]);

  const requestDeleteHost = useCallback(
    (id: string) => {
      if (confirmingDeleteHost !== id) {
        setConfirmingDeleteHost(id);
        setConfirmingDeleteGroup(null);
        return;
      }
      setConfirmingDeleteHost(null);
      void deleteHost(id)
        .catch(failAction)
        .finally(() => void load());
    },
    [confirmingDeleteHost, failAction, load],
  );

  const requestDeleteGroup = useCallback(
    (id: string) => {
      if (confirmingDeleteGroup !== id) {
        setConfirmingDeleteGroup(id);
        setConfirmingDeleteHost(null);
        return;
      }
      setConfirmingDeleteGroup(null);
      void deleteHostGroup(id)
        .catch(failAction)
        .finally(() => void load());
    },
    [confirmingDeleteGroup, failAction, load],
  );

  const renderHostCard = (host: Host) => {
    const accent = host.color ? `var(--tyba-${host.color})` : undefined;
    const connecting = connectingHostIds?.has(host.id) ?? false;
    const live = liveSessions?.get(host.id) ?? [];
    const isOn = live.length > 0;
    const connect = () => {
      if (!connecting) onConnect(host);
    };
    // Conectado: "Abrir" vai para a sessão que já existe, não abre outra.
    const primary = () => {
      if (isOn && onOpenSession) onOpenSession(live[0]);
      else connect();
    };
    const auth = hostAuthLabel(host);
    return (
      <div
        key={host.id}
        role="button"
        tabIndex={0}
        aria-busy={connecting}
        onDoubleClick={(e) => {
          // Duplo clique nos botões do card (Conectar, editar, apagar) também
          // borbulha até aqui: era o clique duplo no "Conectar" virando três
          // conexões (dois `click` + este `dblclick`).
          if ((e.target as HTMLElement).closest("button")) return;
          primary();
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" && e.target === e.currentTarget && !e.repeat) {
            primary();
          }
        }}
        // Quadro SshHosts (`.q-host`): 14 de respiro, raio 14, vidro .62 com
        // o fio de dentro; o conectado (`.is-on`) acende para o branco .96 com
        // a sombra do knob. No escuro, a placa #0f0f10 com o fio de luz.
        className={`flex flex-col gap-3 rounded-[14px] p-3.5 outline-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring ${
          isOn
            ? "bg-[var(--tyba-mk-raised,color-mix(in_srgb,var(--tyba-text)_9%,transparent))] [box-shadow:var(--tyba-mk-hover-shadow,var(--tyba-edge),inset_0_0_0_1px_var(--tyba-line))]"
            : "bg-[var(--tyba-mk-ag-bg,var(--tyba-raised))] [box-shadow:inset_0_0_0_1px_var(--tyba-line),var(--tyba-mk-shadow-glass,var(--tyba-edge))]"
        }`}
      >
        <div className="flex items-start gap-3">
          <span
            className={`grid size-[34px] shrink-0 place-items-center rounded-[10px] ${
              isOn
                ? "bg-[var(--tyba-brand-soft,color-mix(in_srgb,var(--tyba-primary)_14%,transparent))] text-[var(--tyba-primary)]"
                : "bg-[var(--tyba-mk-neutral-soft,color-mix(in_srgb,var(--tyba-text)_5%,transparent))] text-tyba-text-muted"
            }`}
          >
            <Rows size={17} />
          </span>
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <div className="flex items-center gap-[7px]">
              <span
                className="size-[7px] shrink-0 rounded-full"
                style={{ background: accent ?? "var(--tyba-text-faint)" }}
              />
              <span className="truncate text-[14px] font-semibold text-tyba-text">
                {host.alias}
              </span>
            </div>
            <div className="truncate font-mono text-[12px] text-tyba-text-muted">
              {host.username ? `${host.username}@` : ""}
              {host.hostname}
            </div>
            <div className="truncate font-mono text-[11px] text-tyba-text-faint">
              {t("connectionsPort", { port: host.port ?? 22 })}
              {` · ${t(auth.key, auth.key === "connectionsAuthKey" ? { name: auth.name } : {})}`}
              {host.proxy_jump ? ` · ${host.proxy_jump}` : ""}
              {host.tunnels.length > 0
                ? ` · ${t("connectionsTunnels", { count: host.tunnels.length })}`
                : ""}
            </div>
          </div>
          <DropdownMenu
            onOpenChange={(open) => {
              if (!open && confirmingDeleteHost === host.id) {
                setConfirmingDeleteHost(null);
              }
            }}
          >
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={t("connectionsMoreActions", { alias: host.alias })}
              >
                <DotsThree weight="bold" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem
                onSelect={() => setHostDialog({ mode: "edit", host })}
              >
                <PencilSimple />
                {t("connectionsEditHost")}
              </DropdownMenuItem>
              <DropdownMenuItem
                variant="destructive"
                onSelect={(e) => {
                  // O primeiro clique só arma; o menu fica aberto para confirmar.
                  if (confirmingDeleteHost !== host.id) e.preventDefault();
                  requestDeleteHost(host.id);
                }}
              >
                <Trash />
                {confirmingDeleteHost === host.id
                  ? t("connectionsDeleteHostConfirm")
                  : t("connectionsDeleteHost")}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
        <div className="flex items-center gap-2 text-[12px] text-tyba-text-muted">
          {isOn ? (
            <span className="inline-flex min-w-0 items-center gap-1.5 truncate font-semibold text-tyba-green">
              <i className="block size-[7px] shrink-0 rounded-full bg-tyba-green" />
              {t("connectionsLiveSessions", { count: live.length })}
            </span>
          ) : (
            <span className="min-w-0 truncate">
              {host.last_connected_at
                ? t("connectionsLastConnected", {
                    when: formatLastConnected(
                      host.last_connected_at,
                      i18n.language,
                    ),
                  })
                : t("connectionsNeverConnected")}
            </span>
          )}
          <Button
            variant="outline"
            size="sm"
            onClick={primary}
            disabled={connecting && !isOn}
            className="ml-auto"
          >
            {isOn ? (
              <ArrowRight />
            ) : connecting ? (
              <CircleNotch className="animate-spin" weight="bold" />
            ) : (
              <Plug />
            )}
            {isOn
              ? t("connectionsOpen")
              : connecting
                ? t("connectionsConnecting")
                : t("connectionsConnect")}
          </Button>
        </div>
      </div>
    );
  };

  // Quadro T4a: o mesmo cartão do host, com o aparelho pareado. Abrir (com
  // abas daqui), Conectar (sem) e Parear (o nó mudou, escolha 14). O auxiliar
  // não diz quem está fora do tailnet agora nem o caminho (direto/relay):
  // o cartão mostra só o nó.
  const renderDeviceCard = (d: TailnetDevice) => {
    const live = liveDevices?.get(d.id) ?? [];
    const action = deviceAction(d, live.length);
    const isOn = action === "open";
    const name = deviceName(d);
    const primary = () => {
      // O nó já preenchido: é ele que precisa parear de novo.
      if (action === "pair") {
        setRepairing(d.name ?? "");
        setPairing(true);
      } else setOpening(d);
    };
    return (
      <div
        key={d.id}
        role="button"
        tabIndex={0}
        onDoubleClick={(e) => {
          if ((e.target as HTMLElement).closest("button")) return;
          primary();
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" && e.target === e.currentTarget && !e.repeat) primary();
        }}
        className={`flex flex-col gap-3 rounded-[14px] p-3.5 outline-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring ${
          isOn
            ? "bg-[var(--tyba-mk-raised,color-mix(in_srgb,var(--tyba-text)_9%,transparent))] [box-shadow:var(--tyba-mk-hover-shadow,var(--tyba-edge),inset_0_0_0_1px_var(--tyba-line))]"
            : action === "pair"
              ? // `.hc.need` do quadro: o contorno âmbar inteiro.
                "bg-[var(--tyba-mk-ag-bg,var(--tyba-raised))] [box-shadow:inset_0_0_0_1px_color-mix(in_srgb,var(--tyba-amber-fill)_55%,transparent),var(--tyba-mk-shadow-glass,var(--tyba-edge))]"
              : "bg-[var(--tyba-mk-ag-bg,var(--tyba-raised))] [box-shadow:inset_0_0_0_1px_var(--tyba-line),var(--tyba-mk-shadow-glass,var(--tyba-edge))]"
        }`}
      >
        <div className="flex items-start gap-3">
          <span
            className={`grid size-[34px] shrink-0 place-items-center rounded-[10px] ${
              isOn
                ? "bg-[var(--tyba-brand-soft,color-mix(in_srgb,var(--tyba-primary)_14%,transparent))] text-[var(--tyba-primary)]"
                : "bg-[var(--tyba-mk-neutral-soft,color-mix(in_srgb,var(--tyba-text)_5%,transparent))] text-tyba-text-muted"
            }`}
          >
            <Desktop size={17} />
          </span>
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <div className="flex items-center gap-[7px]">
              <span
                className="size-[7px] shrink-0 rounded-full"
                style={{
                  background: d.needsRepair ? "var(--tyba-amber-fill)" : "var(--tyba-blue)",
                }}
              />
              <span className="truncate text-[14px] font-semibold text-tyba-text">{name}</span>
            </div>
            <div className="truncate font-mono text-[12px] text-tyba-text-muted">{d.login}</div>
            <div className="truncate font-mono text-[11px] text-tyba-text-faint">
              {d.needsRepair ? t("tailnetCardNodeChanged") : (d.name ?? d.stableNodeId)}
            </div>
          </div>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="ghost" size="icon-sm" aria-label={t("connectionsMoreActions", { alias: name })}>
                <DotsThree weight="bold" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {/* O mesmo diálogo das Configurações: nomeia o que fecha. */}
              <DropdownMenuItem variant="destructive" onSelect={() => setRevoking(d)}>
                <Trash />
                {t(accessesThis(d) ? "tailnetRevoke" : "tailnetRemove")}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
        <div className="flex items-center gap-2 text-[12px] text-tyba-text-muted">
          {isOn ? (
            <span className="inline-flex min-w-0 items-center gap-1.5 truncate font-semibold text-tyba-green">
              <i className="block size-[7px] shrink-0 rounded-full bg-tyba-green" />
              {t("tailnetCardSessions", { count: live.length })}
            </span>
          ) : action === "pair" ? (
            <span className="min-w-0 truncate font-semibold text-tyba-amber">{t("tailnetStateRepair")}</span>
          ) : (
            <span className="min-w-0 truncate">
              {d.lastUsedAt
                ? t("connectionsLastConnected", {
                    when: formatLastConnected(d.lastUsedAt * 1000, i18n.language),
                  })
                : t("connectionsNeverConnected")}
            </span>
          )}
          <Button variant="outline" size="sm" onClick={primary} className="ml-auto">
            {action === "open" ? <ArrowRight /> : action === "connect" ? <Plug /> : <Devices />}
            {action === "open"
              ? t("connectionsOpen")
              : action === "connect"
                ? t("connectionsConnect")
                : t("tailnetCardPair")}
          </Button>
        </div>
      </div>
    );
  };

  const devicesSection =
    tailnet && devices.length > 0 ? (
      <section key="__tailnet__" className="group/section flex flex-col">
        <div className="flex h-7 items-center gap-2">
          <button
            type="button"
            aria-expanded={!(collapsed.__tailnet__ ?? false)}
            onClick={() => setCollapsed((prev) => ({ ...prev, __tailnet__: !(prev.__tailnet__ ?? false) }))}
            className="flex min-w-0 items-center gap-2 rounded-[6px] text-left text-tyba-text-muted outline-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
          >
            {collapsed.__tailnet__ ? (
              <CaretRight size={13} className="shrink-0" />
            ) : (
              <CaretDown size={13} className="shrink-0" />
            )}
            <span className="size-2 shrink-0 rounded-[3px]" style={{ background: "var(--tyba-blue)" }} />
            <span className="min-w-0 truncate text-[12.5px] font-semibold text-tyba-text">
              {t("tailnetDevicesGroup")}
            </span>
            <span className="shrink-0 font-mono text-[11px] text-tyba-text-faint">{devices.length}</span>
          </button>
          <span className="h-px min-w-0 flex-1 bg-[var(--tyba-line)]" />
        </div>
        {!collapsed.__tailnet__ && (
          <div className="mt-2 grid grid-cols-3 gap-3 @max-3xl:grid-cols-2 @max-lg:grid-cols-1">
            {devices.map(renderDeviceCard)}
          </div>
        )}
      </section>
    ) : null;

  const renderSection = (section: {
    key: string;
    group: HostGroup | null;
    items: Host[];
  }) => {
    const isCollapsed = collapsed[section.key] ?? false;
    const accent = section.group?.color
      ? `var(--tyba-${section.group.color})`
      : "var(--tyba-text-faint)";
    return (
      <section key={section.key} className="group/section flex flex-col">
        {/* Quadro SshHosts (`.q-grp-h`): 28 de altura, gap 8, caret 13,
            quadradinho do grupo 8×8 raio 3, nome 12.5/600, contagem mono 11
            e o fio logo depois; as ações do grupo ficam no fim e só aparecem no
            hover. */}
        <div className="flex h-7 items-center gap-2">
          <button
            type="button"
            aria-expanded={!isCollapsed}
            onClick={() =>
              setCollapsed((prev) => ({ ...prev, [section.key]: !isCollapsed }))
            }
            className="flex min-w-0 items-center gap-2 rounded-[6px] text-left text-tyba-text-muted outline-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
          >
            {isCollapsed ? (
              <CaretRight size={13} className="shrink-0" />
            ) : (
              <CaretDown size={13} className="shrink-0" />
            )}
            <span
              className="size-2 shrink-0 rounded-[3px]"
              style={{ background: accent }}
            />
            <span className="min-w-0 truncate text-[12.5px] font-semibold text-tyba-text">
              {section.group ? section.group.name : t("connectionsNoGroup")}
            </span>
            <span className="shrink-0 font-mono text-[11px] text-tyba-text-faint">
              {section.items.length}
            </span>
          </button>
          <span className="h-px min-w-0 flex-1 bg-[var(--tyba-line)]" />
          {onConnectGroup && section.items.length > 1 && (
            <Button
              size="xs"
              variant="outline"
              onClick={() => onConnectGroup(section.group, section.items)}
              className="hidden shrink-0 group-focus-within/section:inline-flex group-hover/section:inline-flex"
            >
              <Plug size={10} />
              {t("connectionsConnectGroup", { count: section.items.length })}
            </Button>
          )}
          {section.group && (
            <span className="hidden shrink-0 items-center gap-0.5 group-focus-within/section:flex group-hover/section:flex">
              {confirmingDeleteGroup === section.group.id ? (
                <button
                  type="button"
                  onClick={() => requestDeleteGroup(section.group!.id)}
                  className="rounded-[3px] bg-tyba-red px-1.5 py-0.5 text-[10px] font-medium text-white hover:bg-tyba-red/90"
                >
                  {t("connectionsDeleteGroupConfirm")}
                </button>
              ) : (
                <>
                  <PanelAction
                    label={t("connectionsEditGroup")}
                    onClick={() =>
                      setGroupDialog({ mode: "edit", group: section.group! })
                    }
                  >
                    <PencilSimple size={13} />
                  </PanelAction>
                  <PanelAction
                    label={t("connectionsDeleteGroup")}
                    destructive
                    onClick={() => requestDeleteGroup(section.group!.id)}
                  >
                    <Trash size={13} />
                  </PanelAction>
                </>
              )}
            </span>
          )}
        </div>
        {!isCollapsed && (
          // Três colunas, gap 12, 8 abaixo do cabeçalho (quadro `.q-grid`);
          // a tela estreita cai para duas e uma.
          <div className="mt-2 grid grid-cols-3 gap-3 @max-3xl:grid-cols-2 @max-lg:grid-cols-1">
            {section.items.map(renderHostCard)}
          </div>
        )}
      </section>
    );
  };

  const isLoading = hosts === null || groups === null;
  const isEmpty = !isLoading && hosts.length === 0 && groups.length === 0;
  const connectedCount =
    (hosts ?? []).filter((h) => (liveSessions?.get(h.id)?.length ?? 0) > 0).length +
    devices.filter((d) => (liveDevices?.get(d.id)?.length ?? 0) > 0).length;

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      {/* Barra do quadro SshHosts (`.q-ssh-bar`): 46 de altura, 0 24, gap 10;
          título 15/700, resumo 12.5 e, à direita, filtro de 220 e os botões. */}
      <header className="flex h-[46px] shrink-0 items-center gap-2.5 tyba-divide-b px-6">
        <Rows size={16} className="shrink-0 text-[var(--tyba-primary)]" />
        <h1 className="m-0 shrink-0 text-[15px] leading-5 font-bold tracking-[-0.01em] text-tyba-text">
          {t(devicesSection ? "connectionsTitleAll" : "connectionsTitle")}
        </h1>
        {hosts !== null && (
          <span className="min-w-0 truncate text-[12.5px] text-tyba-text-muted">
            {devicesSection
              ? t("connectionsAllCount", { count: hosts.length + devices.length })
              : t("connectionsHostCount", { count: hosts.length })}
            {" · "}
            {t("connectionsConnectedCount", { count: connectedCount })}
          </span>
        )}
        <span className="ml-auto flex shrink-0 items-center gap-2">
          <Input
            icon={<MagnifyingGlass size={16} />}
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            placeholder={t("connectionsFilter")}
            aria-label={t("connectionsFilter")}
            // Na altura dos botões ao lado (32): com os 40 do campo padrão ele
            // encostava nas duas bordas da barra de 46.
            className="h-8 w-[220px]"
          />
          {tailnet && (
            <Button size="sm" variant="outline" onClick={() => setPairing(true)}>
              <Devices />
              {t("tailnetPairDevice")}
            </Button>
          )}
          <Button
            size="sm"
            variant="outline"
            onClick={() => setGroupDialog({ mode: "create" })}
          >
            <FolderSimple />
            {t("connectionsNewGroup")}
          </Button>
          <Button size="sm" onClick={() => setHostDialog({ mode: "create" })}>
            <Plus />
            {t("connectionsNewHost")}
          </Button>
        </span>
      </header>
      {pairing && tailnet && (
        <TailnetPairDialog
          // O "Parear" de um cartão já vem em "Acessar outro computador" (2.2 Q4);
          // o botão da barra abre a pergunta da direção (Q2).
          side={repairing !== null ? "initiate" : undefined}
          selfName={tailnet}
          node={tailnet}
          host={repairing ?? ""}
          onOpenSession={onOpenRemote ? setOpening : undefined}
          onClose={() => {
            setPairing(false);
            setRepairing(null);
          }}
        />
      )}
      {revoking && (
        <TailnetRevokeDialog
          device={revoking}
          here={tailnetHere}
          busy={revokeBusy}
          onCancel={() => setRevoking(null)}
          onConfirm={() => {
            const id = revoking.id;
            setRevokeBusy(true);
            void tailnetRevoke(id)
              .catch(failAction)
              .finally(() => {
                setRevokeBusy(false);
                setRevoking(null);
              });
          }}
        />
      )}
      {opening && onOpenRemote && (
        <TailnetOpenDialog
          device={opening.id}
          name={deviceName(opening)}
          here={hereIds ?? new Set()}
          onOpen={onOpenRemote}
          onClose={() => setOpening(null)}
        />
      )}
      <div className="@container flex min-h-0 flex-1 flex-col overflow-y-auto px-6 py-[18px]">

        {loadError !== null ? (
          <div className="flex flex-col items-center gap-3 px-3 py-6 text-center">
            <p className="text-xs text-tyba-text-faint">
              {t("connectionsLoadError")}
            </p>
            <p className="max-w-full truncate font-mono text-[10px] text-tyba-text-faint">
              {loadError}
            </p>
            <Button
              size="sm"
              variant="outline"
              onClick={() => void load()}
              className="h-6 rounded-[4px] px-2.5 text-[11px] text-tyba-text-muted"
            >
              {t("retry")}
            </Button>
          </div>
        ) : isLoading ? (
          <div className="flex flex-col gap-1 p-2">
            {[0, 1, 2].map((i) => (
              <div
                key={i}
                className="h-9 animate-pulse rounded-md bg-tyba-text/[.03]"
              />
            ))}
          </div>
        ) : isEmpty && !devicesSection ? (
          <div className="flex flex-col items-center gap-2 px-3 py-10 text-center">
            <Plugs size={22} className="text-tyba-text-faint" />
            <p className="text-xs text-tyba-text-faint">
              {t("connectionsEmpty")}
            </p>
            <p className="max-w-xs text-[11px] text-tyba-text-faint">
              {t("connectionsEmptyHint")}
            </p>
          </div>
        ) : sections.length === 0 && !devicesSection ? (
          <p className="px-3 py-10 text-center text-xs text-tyba-text-faint">
            {t("hostPickerEmpty")}
          </p>
        ) : (
          // Quadro T4a: os aparelhos do tailnet em cima, o SSH embaixo.
          <div className="flex flex-col gap-[18px]">
            {devicesSection}
            {sections.map(renderSection)}
          </div>
        )}
      </div>

      <HostFormDialog
        state={hostDialog}
        groups={groups ?? []}
        onClose={() => setHostDialog(null)}
        onSaved={() => {
          setHostDialog(null);
          void load();
        }}
      />
      <GroupDialog
        state={groupDialog}
        onClose={() => setGroupDialog(null)}
        onSaved={() => {
          setGroupDialog(null);
          void load();
        }}
      />

      <ToastProvider swipeDirection="right" duration={Infinity}>
        {actionError !== null && (
          <Toast
            onOpenChange={(nextOpen) => {
              if (!nextOpen) setActionError(null);
            }}
          >
            <div className="flex items-start gap-2">
              <Warning
                aria-hidden="true"
                size={16}
                weight="fill"
                className="mt-0.5 shrink-0 text-tyba-amber"
              />
              <div className="min-w-0 flex-1">
                <ToastTitle>{t("connectionsActionFailed")}</ToastTitle>
                <ToastDescription>
                  <span className="block break-words font-mono text-xs">
                    {actionError}
                  </span>
                </ToastDescription>
              </div>
            </div>
          </Toast>
        )}
        <ToastViewport className="bottom-4 top-auto" />
      </ToastProvider>
    </div>
  );
}
