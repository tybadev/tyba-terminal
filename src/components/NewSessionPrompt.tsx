import { Fragment, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import {
  CaretDown,
  Check,
  ClockCounterClockwise,
  FolderOpen,
  GitBranch,
  HardDrives,
  House,
  PushPin,
  Stack,
  TerminalWindow,
  Users,
} from "@phosphor-icons/react";

import {
  CommandDialog,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  getPref,
  listHosts,
  listShells,
  setPref,
  type Host,
  type ProfileMode,
  type ShellOption,
} from "../lib/ipc";
import { basename, cn } from "@/lib/utils";
import { Kbd } from "@/components/ui/kbd";
import { PLATE, PLATE_FLOAT, PLATE_LINE } from "@/components/plate";
import { useRemoteDaemons } from "../lib/useRemoteDaemons";
import { listAccountProfiles, resolveAccountProfiles, type ProfileRef } from "../lib/accountProfile";
import { ProfileChip } from "./ProfileChip";
import { ProfileMenu } from "./ProfileMenu";
import { profileFill } from "../lib/accountProfileView";
import { AUTO_MODE, choiceMode, folderMark, sessionProfileView } from "../lib/profileMode";
import { hostColor, RemoteDaemonItems } from "./RemoteDaemonItems";

const LAST_DIR_KEY = "pref.last_session_dir";
const EMPTY: ReadonlySet<string> = new Set();
const DEFAULT_DIR_KEY = "pref.default_session_dir";
/** A pasta pessoal, como o core a entende (`expand_home`). */
const HOME = "~";

/** Perfis (P4b): o perfil que a pasta pega, à direita do item. Quem resolve é
 *  o core; sem perfil, nada — menos na pasta pessoal, que diz "sem perfil".
 *  Com um perfil fixado no seletor, toda pasta mostra ele com o pino
 *  (PerfilNaSessao, pranchas 2 e 3). */
function ProfileMark({
  pick,
  profile,
  profiles,
  none,
}: {
  pick: ProfileMode;
  profile: ProfileRef | null | undefined;
  profiles: readonly ProfileRef[];
  none?: string;
}) {
  const { t } = useTranslation();
  const mark = folderMark(pick, profile, profiles, Boolean(none));
  if (!mark) return null;
  if (mark.kind === "profile") {
    return <ProfileChip name={mark.profile.name} color={mark.profile.color} small pinned={mark.pinned} />;
  }
  if (mark.kind === "default") return <ProfileChip name={t("profileDefault")} color={null} small pinned />;
  return <span>{none}</span>;
}

/** O seletor discreto da linha do shell (prancha 1): apagado em Automático;
 *  fixado, ganha o contorno e o fundo na cor do perfil, com o pino. */
function ProfilePicker({
  pick,
  profiles,
  onPick,
}: {
  pick: ProfileMode;
  profiles: readonly ProfileRef[];
  onPick: (mode: ProfileMode) => void;
}) {
  const { t } = useTranslation();
  const view = sessionProfileView({ profile: null, profile_mode: pick }, profiles);
  const pinned = view.kind === "pinned" ? view.profile : null;
  const fill = pinned ? profileFill(pinned.color) : "var(--tyba-text-faint)";
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger
        aria-label={t("profileSession")}
        className={cn(
          "inline-flex shrink-0 items-center gap-[5px] whitespace-nowrap rounded-[4px] py-0.5 pr-1.5 pl-2 text-[11px] outline-none",
          view.kind === "auto" ? "text-tyba-text-faint hover:text-tyba-text" : "text-tyba-text",
        )}
        style={
          view.kind === "auto"
            ? undefined
            : {
                background: `color-mix(in srgb, ${fill} 12%, transparent)`,
                boxShadow: `inset 0 0 0 1px color-mix(in srgb, ${fill} 35%, transparent)`,
              }
        }
      >
        {view.kind === "auto" ? (
          <>
            <Users size={12} />
            {t("profileAuto")}
          </>
        ) : (
          <>
            <span
              aria-hidden
              className="block size-[7px] shrink-0 rounded-full"
              style={pinned ? { background: fill } : { boxShadow: `inset 0 0 0 1.5px ${fill}` }}
            />
            {pinned ? pinned.name : t("profileDefault")}
            <PushPin size={10} weight="bold" style={{ color: fill }} />
          </>
        )}
        <CaretDown size={10} />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-[272px]">
        <ProfileMenu
          compact
          parts={{ Item: DropdownMenuItem, Separator: DropdownMenuSeparator }}
          view={view}
          profiles={profiles}
          onPick={(choice) => onPick(choiceMode(choice))}
        />
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

interface Props {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreate: (
    cwd: string | null,
    name: string,
    isolate: boolean,
    shell?: string,
    /** O perfil da sessão nova (PerfilNaSessao): Automático, a não ser que
     *  alguém fixe no seletor. */
    profileMode?: ProfileMode,
  ) => void;
  isolate: boolean;
  onIsolateChange: (value: boolean) => void;
  /** "Onde a sessão vai trabalhar" inclui os servidores, não só pastas daqui. */
  onConnectHost?: (host: Host) => void;
  /** Em vez de uma sessão de terminal, abre o Orbit. */
  onOpenOrbit?: () => void;
  /** R2: sessão no daemon do Host (`id` nulo: nova). Com ela, o Host com
   * daemon pronto ganha os subitens do quadro 3 do RemotoR2. */
  onOpenRemote?: (hostId: string, id: string | null) => void;
  /** Ids das sessões deste app: a que já está numa aba não aparece. */
  hereIds?: ReadonlySet<string>;
}

export function NewSessionPrompt({
  open,
  onOpenChange,
  onCreate,
  isolate,
  onIsolateChange,
  onConnectHost,
  onOpenOrbit,
  onOpenRemote,
  hereIds,
}: Props) {
  const { t } = useTranslation();
  const daemons = useRemoteDaemons(open && Boolean(onOpenRemote));
  const [hosts, setHosts] = useState<Host[]>([]);
  const [lastDir, setLastDir] = useState<string | null>(null);
  const [defaultDir, setDefaultDir] = useState<string | null>(null);
  const [shells, setShells] = useState<ShellOption[]>([]);
  const [shellId, setShellId] = useState<string | null>(null);
  // Perfis: só com perfil criado o ⌘T pergunta ao core; sem perfil, nada muda.
  const [profiles, setProfiles] = useState<ProfileRef[]>([]);
  const hasProfiles = profiles.length > 0;
  const [marks, setMarks] = useState<Record<string, ProfileRef | null>>({});
  // Sem memória: todo ⌘T abre em Automático (escolha 3 do quadro).
  const [pick, setPick] = useState<ProfileMode>(AUTO_MODE);

  useEffect(() => {
    if (!open) return;
    setPick(AUTO_MODE);
    void listHosts()
      .then(setHosts)
      .catch(() => setHosts([]));
    void getPref(LAST_DIR_KEY)
      .then(setLastDir)
      .catch(() => setLastDir(null));
    void getPref(DEFAULT_DIR_KEY)
      .then((v) => setDefaultDir(v || null))
      .catch(() => setDefaultDir(null));
    void listShells()
      .then((list) => {
        setShells(list);
        setShellId((prev) => prev ?? list[0]?.id ?? null);
      })
      .catch(() => setShells([]));
    void listAccountProfiles()
      .then((list) => setProfiles(list.map(({ id, name, color }) => ({ id, name, color }))))
      .catch(() => setProfiles([]));
  }, [open]);

  useEffect(() => {
    if (!open || !hasProfiles) {
      setMarks({});
      return;
    }
    const paths = [...new Set([defaultDir, lastDir, HOME].filter((p): p is string => Boolean(p)))];
    let alive = true;
    void resolveAccountProfiles(paths)
      .then((refs) => {
        if (alive) setMarks(Object.fromEntries(paths.map((p, i) => [p, refs[i] ?? null])));
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [open, hasProfiles, defaultDir, lastDir]);

  const create = (dir: string | null) => {
    if (dir) void setPref(LAST_DIR_KEY, dir).catch(() => {});
    onCreate(dir, dir ? basename(dir) : "shell", isolate, shellId ?? undefined, pick);
  };

  const chooseFolder = async () => {
    onOpenChange(false);
    const dir = await openFileDialog({ directory: true, multiple: false });
    if (typeof dir === "string") create(dir);
  };

  return (
    <CommandDialog
      open={open}
      onOpenChange={onOpenChange}
      title={t("newSession")}
      description={t("newSessionWhere")}
      showCloseButton={false}
      className={cn(
        "top-28 max-w-[480px] translate-y-0",
        PLATE,
        PLATE_LINE,
        PLATE_FLOAT,
      )}
    >
      <CommandInput placeholder={t("newSessionWhere")} />
      {(shells.length > 1 || hasProfiles) && (
        <div className="flex items-center gap-1.5 tyba-divide-b px-3 py-1.5">
          <TerminalWindow size={13} className="shrink-0 text-tyba-text-faint" />
          <div className="flex min-w-0 flex-wrap gap-1">
            {shells.length > 1 && shells.map((s) => (
              <button
                key={s.id}
                type="button"
                onClick={() => setShellId(s.id)}
                className={cn(
                  "rounded-[4px] px-2 py-0.5 text-[11px] transition-colors",
                  s.id === shellId
                    ? "bg-tyba-green/15 text-tyba-green"
                    : "text-tyba-text-faint hover:text-tyba-text",
                )}
              >
                {s.label}
              </button>
            ))}
          </div>
          {hasProfiles && (
            <>
              <span className="flex-1" />
              <span aria-hidden className="mx-0.5 h-3.5 w-px shrink-0 bg-[var(--tyba-line)]" />
              <ProfilePicker pick={pick} profiles={profiles} onPick={setPick} />
            </>
          )}
        </div>
      )}
      <CommandList>
        <CommandGroup>
          {defaultDir && (
            <CommandItem
              onSelect={() => {
                onOpenChange(false);
                create(defaultDir);
              }}
            >
              <FolderOpen size={15} className="text-tyba-green" />
              <span className="min-w-0 flex-1 truncate" title={defaultDir}>
                {defaultDir.replace(/^\/(Users|home)\/[^/]+/, "~")}
              </span>
              <span className="ml-auto flex shrink-0 items-center gap-1.5 font-mono text-[10px] text-tyba-text-faint">
                {t("defaultFolder")}
                {folderMark(pick, marks[defaultDir], profiles) && (
                  <>
                    <span aria-hidden>·</span>
                    <ProfileMark pick={pick} profile={marks[defaultDir]} profiles={profiles} />
                  </>
                )}
              </span>
            </CommandItem>
          )}
          {lastDir && lastDir !== defaultDir && (
            <CommandItem
              onSelect={() => {
                onOpenChange(false);
                create(lastDir);
              }}
            >
              <ClockCounterClockwise size={15} />
              <span className="min-w-0 flex-1 truncate" title={lastDir}>
                {lastDir.replace(/^\/(Users|home)\/[^/]+/, "~")}
              </span>
              <span className="ml-auto flex shrink-0 items-center gap-1.5 font-mono text-[10px] text-tyba-text-faint">
                {t("lastFolder")}
                {folderMark(pick, marks[lastDir], profiles) && (
                  <>
                    <span aria-hidden>·</span>
                    <ProfileMark pick={pick} profile={marks[lastDir]} profiles={profiles} />
                  </>
                )}
              </span>
            </CommandItem>
          )}
          <CommandItem onSelect={() => void chooseFolder()}>
            <FolderOpen size={15} />
            {t("chooseFolder")}
          </CommandItem>
          <CommandItem onSelect={() => onIsolateChange(!isolate)}>
            <GitBranch
              size={15}
              className={isolate ? "text-tyba-green" : undefined}
            />
            <span className="min-w-0 flex-1">{t("worktreeIsolate")}</span>
            {isolate && <Check size={14} className="ml-auto text-tyba-green" />}
          </CommandItem>
          <CommandItem
            onSelect={() => {
              onOpenChange(false);
              create(null);
            }}
          >
            <House size={15} />
            {t("homeFolder")}
            <span className="ml-auto font-mono text-[10px] text-tyba-text-faint">
              <ProfileMark pick={pick} profile={marks[HOME]} profiles={profiles} none={t("profileNone")} />
            </span>
          </CommandItem>
          {onOpenOrbit && (
            <CommandItem
              onSelect={() => {
                onOpenOrbit();
                onOpenChange(false);
              }}
            >
              <Stack size={15} />
              {t("openOrbit")}
            </CommandItem>
          )}
        </CommandGroup>
        {hosts.length > 0 && onConnectHost && (
          <CommandGroup heading={t("connectionsTitle")}>
            {hosts.map((host) => (
              <Fragment key={host.id}>
                <CommandItem
                  value={`ssh ${host.alias} ${host.hostname}`}
                  onSelect={() => {
                    onOpenChange(false);
                    onConnectHost(host);
                  }}
                >
                  <span
                    className="size-1.5 shrink-0 rounded-full"
                    style={{ background: hostColor(host) }}
                  />
                  <HardDrives size={15} className="shrink-0 opacity-60" />
                  <span className="min-w-0 flex-1 truncate">{host.alias}</span>
                  <span className="ml-auto shrink-0 truncate font-mono text-[10px] text-tyba-text-faint">
                    {host.username ? `${host.username}@` : ""}
                    {host.hostname}
                  </span>
                </CommandItem>
                {onOpenRemote && daemons[host.id] && (
                  <RemoteDaemonItems
                    host={host}
                    daemon={daemons[host.id]}
                    here={hereIds ?? EMPTY}
                    onOpen={(hostId, id) => {
                      onOpenChange(false);
                      onOpenRemote(hostId, id);
                    }}
                  />
                )}
              </Fragment>
            ))}
          </CommandGroup>
        )}
      </CommandList>
      <div className="flex items-center gap-4 px-3 py-1.5 text-[11px] text-tyba-text-faint shadow-[inset_0_1px_0_var(--tyba-line)]">
        <span className="inline-flex items-center gap-1.5">
          <Kbd>↑↓</Kbd>
          {t("hintNavigate")}
        </span>
        <span className="inline-flex items-center gap-1.5">
          <Kbd>↵</Kbd>
          {t("hintRun")}
        </span>
        <span className="ml-auto inline-flex items-center gap-1.5">
          <Kbd>esc</Kbd>
          {t("hintClose")}
        </span>
      </div>
    </CommandDialog>
  );
}
