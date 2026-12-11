import { Fragment, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import {
  Check,
  ClockCounterClockwise,
  FolderOpen,
  GitBranch,
  HardDrives,
  House,
  Stack,
  TerminalWindow,
} from "@phosphor-icons/react";

import {
  CommandDialog,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import {
  getPref,
  listHosts,
  listShells,
  setPref,
  type Host,
  type ShellOption,
} from "../lib/ipc";
import { basename, cn } from "@/lib/utils";
import { Kbd } from "@/components/ui/kbd";
import { PLATE, PLATE_FLOAT, PLATE_LINE } from "@/components/plate";
import { useRemoteDaemons } from "../lib/useRemoteDaemons";
import { listAccountProfiles, resolveAccountProfiles, type ProfileRef } from "../lib/accountProfile";
import { ProfileChip } from "./ProfileChip";
import { hostColor, RemoteDaemonItems } from "./RemoteDaemonItems";

const LAST_DIR_KEY = "pref.last_session_dir";
const EMPTY: ReadonlySet<string> = new Set();
const DEFAULT_DIR_KEY = "pref.default_session_dir";
/** A pasta pessoal, como o core a entende (`expand_home`). */
const HOME = "~";

/** Perfis (P4b): o perfil que a pasta pega, à direita do item. Quem resolve é
 *  o core; sem perfil, nada — menos na pasta pessoal, que diz "sem perfil". */
function ProfileMark({ profile, none }: { profile: ProfileRef | null | undefined; none?: string }) {
  if (profile) return <ProfileChip name={profile.name} color={profile.color} small />;
  return none && profile === null ? <span>{none}</span> : null;
}

interface Props {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreate: (
    cwd: string | null,
    name: string,
    isolate: boolean,
    shell?: string,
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
  const [hasProfiles, setHasProfiles] = useState(false);
  const [marks, setMarks] = useState<Record<string, ProfileRef | null>>({});

  useEffect(() => {
    if (!open) return;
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
      .then((list) => setHasProfiles(list.length > 0))
      .catch(() => setHasProfiles(false));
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
    onCreate(dir, dir ? basename(dir) : "shell", isolate, shellId ?? undefined);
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
      {shells.length > 1 && (
        <div className="flex items-center gap-1.5 tyba-divide-b px-3 py-1.5">
          <TerminalWindow size={13} className="shrink-0 text-tyba-text-faint" />
          <div className="flex min-w-0 flex-wrap gap-1">
            {shells.map((s) => (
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
                {marks[defaultDir] && (
                  <>
                    <span aria-hidden>·</span>
                    <ProfileMark profile={marks[defaultDir]} />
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
                {marks[lastDir] && (
                  <>
                    <span aria-hidden>·</span>
                    <ProfileMark profile={marks[lastDir]} />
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
              <ProfileMark profile={marks[HOME]} none={t("profileNone")} />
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
