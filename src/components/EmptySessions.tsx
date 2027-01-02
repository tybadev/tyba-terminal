import {
  forwardRef,
  useCallback,
  useEffect,
  useRef,
  useState,
  type ComponentProps,
  type KeyboardEvent,
  type ReactElement,
  type ReactNode,
} from "react";
import { ArrowRight, CircleNotch, FolderSimple, HardDrives, Monitor, Plus } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";

import { agentGlyph } from "@/components/icons/agentGlyph";
import { ClaudeIcon } from "@/components/icons/ClaudeIcon";
import { OpenAIIcon } from "@/components/icons/OpenAIIcon";
import { ShellGlyph } from "@/components/icons/ShellGlyph";
import { TybaMark } from "@/components/icons/TybaMark";
import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";
import { Button } from "@/components/ui/button";
import { Shortcut } from "@/components/ui/kbd";
import { SegmentedControl } from "@/components/ui/segmented";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { cn } from "@/lib/utils";
import {
  INITIAL_CHOICE,
  agentsAllowed,
  chosenHost,
  effectiveWhat,
  hostAddress,
  launchPlan,
  launchSummary,
  pickFolder,
  pickHost,
  recentHosts,
  recentPlan,
  recentWhat,
  RECENT_MAX,
  type LaunchChoice,
  type LaunchPlan,
  type LaunchWhat,
  type LaunchWhere,
} from "@/lib/emptySessions";
import { listRecentFolders, type Host, type RecentFolder } from "@/lib/ipc";
import { comboOf, formatCombo, SEND_PROMPT_COMBO, type Bindings } from "@/lib/keys";
import { formatLastConnected } from "@/lib/relativeTime";
import { compactPath, dirLabel } from "@/lib/workspaceCwd";

export interface EmptySessionsProps {
  /** Há workspace aberto (só faltam abas) ou a janela está vazia de vez. */
  hasWorkspaces: boolean;
  /** Os atalhos do usuário; a tela nunca mostra tecla fixa. */
  bindings: Pick<Bindings, "newTab">;
  /** Hosts SSH salvos: o host do formulário e a coluna de recentes. */
  hosts: Host[];
  /** Abre o recente clicado ou o que o formulário escolheu, pelas intenções
   *  que o App já tem. Resolve quando a abertura termina, com ou sem erro. */
  onLaunch: (plan: LaunchPlan) => Promise<void>;
  /** O diálogo de pasta do sistema; `null` se a pessoa cancelou. */
  onChooseFolder: () => Promise<string | null>;
  onNewTab: () => void;
  /** Abre o seletor de host, ou a tela de Conexões SSH se não houver host. */
  onConnectSsh: () => void;
}

// Linha de recente: clicar abre. No hover, o branco .96 com a sombra do knob.
const ROW =
  "flex h-10 w-full items-center gap-2.5 rounded-[10px] px-3 text-left text-tyba-text outline-none transition-colors hover:bg-[var(--tyba-mk-raised,var(--tyba-hover))] hover:[box-shadow:var(--tyba-mk-hover-shadow,none)] focus-visible:[box-shadow:var(--tyba-focus-ring)] disabled:pointer-events-none";

// O formulário abaixo dos recentes: vidro com o fio, sem a sombra da placa.
const QUIET =
  "rounded-[14px] bg-[var(--tyba-mk-glass-soft,var(--tyba-glass-section))] shadow-[inset_0_0_0_1px_var(--tyba-line)] backdrop-blur-[28px] backdrop-saturate-150";

// Linha do formulário: na janela estreita o rótulo sobe para cima do controle.
const FIELD = "flex flex-wrap items-center gap-x-3 gap-y-1.5";
const FIELD_LABEL = "w-[76px] text-[13px] font-medium text-tyba-text-muted";

/** A chave de `opening` quando quem abre é o formulário. */
const FORM = "form";

const SPIN = "animate-spin motion-reduce:animate-none";

const CARD = cn(PLATE, PLATE_LINE, PLATE_ACRYLIC, "is-strong rounded-[14px]");

/** Setas andam o foco dentro do grupo, como num radiogroup nativo. */
function moveFocus(e: KeyboardEvent<HTMLDivElement>) {
  const step =
    e.key === "ArrowRight" || e.key === "ArrowDown"
      ? 1
      : e.key === "ArrowLeft" || e.key === "ArrowUp"
        ? -1
        : 0;
  if (step === 0) return;
  const radios = Array.from(
    e.currentTarget.querySelectorAll<HTMLButtonElement>('[role="radio"]:not(:disabled)'),
  );
  const at = radios.indexOf(document.activeElement as HTMLButtonElement);
  if (at < 0 || radios.length === 0) return;
  e.preventDefault();
  radios[(at + step + radios.length) % radios.length].focus();
}

function RecentColumn({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="min-w-0">
      <div className="tyba-label px-1 pb-1.5">{title}</div>
      <div className={cn(CARD, "flex flex-col p-1")}>{children}</div>
    </section>
  );
}

/** O endereço do host só para quem passa o mouse: nem nome nem descrição
 *  acessível (o Radix ligaria os dois ao conteúdo), para o leitor de tela não
 *  dizer `usuário@endereço` em voz alta. */
function HostAddressTip({ host, children }: { host: Host; children: ReactElement }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild aria-describedby={undefined}>
        {children}
      </TooltipTrigger>
      <TooltipContent side="bottom" aria-label={host.alias}>
        <span aria-hidden>{hostAddress(host)}</span>
      </TooltipContent>
    </Tooltip>
  );
}

interface RecentRowProps
  extends Omit<ComponentProps<"button">, "title" | "disabled"> {
  icon: ReactNode;
  name: string;
  detail?: string;
  when: string;
  /** O glifo do que vai abrir; sem ele, a linha não diz o modo. */
  mode?: ReactNode;
  title?: string;
  /** Nome acessível, quando não é o texto da linha. */
  label?: string;
  /** Há uma abertura em andamento (desta linha ou de outra). */
  disabled: boolean;
  /** A abertura em andamento é a desta linha. */
  opening: boolean;
  onOpen: () => void;
}

// `ref` e o resto das props: o gatilho do Tooltip entrega por eles.
const RecentRow = forwardRef<HTMLButtonElement, RecentRowProps>(function RecentRow(
  {
    icon,
    name,
    detail,
    when,
    mode,
    title,
    label,
    disabled,
    opening,
    onOpen,
    ...trigger
  },
  ref,
) {
  const { t } = useTranslation();
  return (
    <button
      {...trigger}
      ref={ref}
      type="button"
      title={title}
      aria-label={label}
      aria-busy={opening || undefined}
      disabled={disabled}
      // O segundo clique de um duplo clique não abre outra sessão.
      onClick={(e) => e.detail <= 1 && onOpen()}
      className={cn(ROW, disabled && !opening && "opacity-50")}
    >
      <span className="shrink-0 text-tyba-text-muted">{icon}</span>
      <span className={cn("truncate text-[13.5px] font-semibold", detail ? "max-w-[60%] shrink-0" : "flex-1")}>
        {name}
      </span>
      {detail && (
        <span className="min-w-0 flex-1 truncate text-[12px] text-tyba-text-muted">{detail}</span>
      )}
      <span className="shrink-0 text-[12px] text-tyba-text-muted">
        {opening ? t("startOpening") : when}
      </span>
      {(opening || mode) && (
        <span className="shrink-0 text-tyba-text-muted">
          {opening ? <CircleNotch size={14} weight="bold" className={SPIN} /> : mode}
        </span>
      )}
    </button>
  );
});

/**
 * A tela inicial sem sessão: os recentes em cima, que abrem com um clique, e
 * abaixo o formulário Onde × Com quê para abrir em outro lugar. Sem recentes,
 * o formulário é o conteúdo principal. Com workspace e sem aba, a mesma tela
 * com "Nova tab" no fim.
 */
export function EmptySessions({
  hasWorkspaces,
  bindings,
  hosts,
  onLaunch,
  onChooseFolder,
  onNewTab,
  onConnectSsh,
}: EmptySessionsProps) {
  const { t, i18n } = useTranslation();
  const [choice, setChoice] = useState<LaunchChoice>(INITIAL_CHOICE);
  const [folders, setFolders] = useState<RecentFolder[]>([]);
  // O que está abrindo: a linha clicada ou o formulário. Quem garante uma
  // abertura por vez é o core; aqui a tela para de aceitar clique. O ref vale
  // já no mesmo tique, antes do render.
  const [opening, setOpening] = useState<string | null>(null);
  const busy = useRef(false);

  useEffect(() => {
    let alive = true;
    // Sem o command no core (ainda), a coluna não aparece.
    listRecentFolders()
      .then((list) => alive && setFolders(list.slice(0, RECENT_MAX)))
      .catch(() => alive && setFolders([]));
    return () => {
      alive = false;
    };
  }, []);

  const recent = recentHosts(hosts);
  const host = chosenHost(choice, hosts);
  const what = effectiveWhat(choice);
  const remote = !agentsAllowed(choice);
  const plan = launchPlan(choice, hosts);
  const summary = launchSummary(choice, hosts);
  const hasRecents = recent.length > 0 || folders.length > 0;

  const open = useCallback(
    async (key: string, target: LaunchPlan) => {
      if (busy.current) return;
      busy.current = true;
      setOpening(key);
      try {
        await onLaunch(target);
      } finally {
        busy.current = false;
        setOpening(null);
      }
    },
    [onLaunch],
  );

  const launch = () => {
    if (plan) void open(FORM, plan);
  };

  // ⌘⏎ abre de qualquer ponto da tela; dentro de um diálogo é dele.
  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (comboOf(e) !== SEND_PROMPT_COMBO) return;
      if ((e.target as Element | null)?.closest?.('[role="dialog"]')) return;
      if (!plan) return;
      e.preventDefault();
      void open(FORM, plan);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [plan, open]);

  const chooseFolder = async () => {
    const dir = await onChooseFolder();
    if (dir) setChoice((c) => pickFolder(c, dir));
  };

  // Pasta: sem pasta (ou já escolhida) abre o diálogo; com pasta, só escolhe.
  // Host: o último escolhido, senão o mais recente, senão o primeiro salvo;
  // sem host salvo, a tela de Conexões SSH.
  const pickWhere = (where: LaunchWhere) => {
    if (where === "folder" && (choice.where === "folder" || !choice.folder)) {
      void chooseFolder();
    } else if (where === "host") {
      const target = host ?? recent[0] ?? hosts[0] ?? null;
      if (target) setChoice((c) => pickHost(c, target.id));
      else onConnectSsh();
    } else {
      setChoice((c) => ({ ...c, where }));
    }
  };

  const pickWhat = (w: LaunchWhat) => setChoice((c) => ({ ...c, what: w }));

  const place = (
    <span className="min-w-0 truncate text-[13px] text-tyba-text-muted">
      {summary.place
        ? t("startSummary", { what: summary.what, place: summary.place })
        : t("startHostPick")}
    </span>
  );

  return (
    <div className="flex max-h-full w-[752px] max-w-full flex-col items-center gap-5 overflow-y-auto px-4 py-8 lg:w-[800px] lg:px-10">
      <div className="flex shrink-0 flex-col items-center gap-1.5 text-center">
        <TybaMark size={44} />
        <h1 className="mt-1 text-[26px] leading-[32px] font-bold tracking-[-0.02em] text-tyba-text">
          {t("startTitle")}
        </h1>
        <p className="text-[14px] leading-[21px] text-tyba-text-muted">
          {hasRecents
            ? t("startRecentHint")
            : t("startHint", { combo: formatCombo(SEND_PROMPT_COMBO) })}
        </p>
      </div>

      {hasRecents && (
        <div className="grid w-full shrink-0 grid-cols-[repeat(auto-fit,minmax(min(260px,100%),1fr))] gap-3">
          {folders.length > 0 && (
            <RecentColumn title={t("recentFoldersTitle")}>
              {folders.map((f) => (
                <RecentRow
                  key={f.path}
                  icon={<FolderSimple size={16} />}
                  name={dirLabel(f.path)}
                  detail={compactPath(f.path)}
                  when={formatLastConnected(f.last_opened_at_ms, i18n.language)}
                  mode={
                    f.kind.type === "agent" ? (
                      agentGlyph(recentWhat(f), 14)
                    ) : (
                      <ShellGlyph size={14} />
                    )
                  }
                  title={t("startSummary", { what: recentWhat(f), place: compactPath(f.path) })}
                  disabled={opening !== null}
                  opening={opening === `folder:${f.path}`}
                  onOpen={() => void open(`folder:${f.path}`, recentPlan(f))}
                />
              ))}
            </RecentColumn>
          )}
          {recent.length > 0 && (
            <RecentColumn title={t("recentHostsTitle")}>
              {recent.map((h) => (
                // O endereço só no hover: a tela aparece em print e em
                // compartilhamento.
                <HostAddressTip key={h.id} host={h}>
                  <RecentRow
                    icon={<HardDrives size={16} />}
                    name={h.alias}
                    label={h.alias}
                    when={formatLastConnected(h.last_connected_at ?? "", i18n.language)}
                    disabled={opening !== null}
                    opening={opening === `host:${h.id}`}
                    onOpen={() => void open(`host:${h.id}`, { kind: "ssh", host: h })}
                  />
                </HostAddressTip>
              ))}
            </RecentColumn>
          )}
        </div>
      )}

      <section aria-label={t("startCard")} className="w-full shrink-0">
        {hasRecents && <div className="tyba-label px-1 pb-1.5">{t("startElsewhere")}</div>}
        <div className={cn(hasRecents ? QUIET : CARD, "flex flex-col gap-3 px-4 py-3.5")}>
          <div onKeyDown={moveFocus} className={FIELD}>
            <span className={FIELD_LABEL}>{t("startWhere")}</span>
            <SegmentedControl<LaunchWhere>
              className="[&_button]:px-3"
              aria-label={t("startWhere")}
              value={choice.where}
              onChange={pickWhere}
              options={[
                { value: "local", label: t("startLocal"), icon: <Monitor /> },
                { value: "folder", label: t("startFolder"), icon: <FolderSimple /> },
                { value: "host", label: t("startHost"), icon: <HardDrives /> },
              ]}
            />
          </div>
          <div onKeyDown={moveFocus} className={FIELD}>
            <span className={FIELD_LABEL}>{t("startWhat")}</span>
            <SegmentedControl<LaunchWhat>
              className="[&_button]:px-3"
              aria-label={t("startWhat")}
              value={what}
              onChange={pickWhat}
              options={[
                { value: "shell", label: t("startShell"), icon: <ShellGlyph size={16} /> },
                {
                  value: "claude",
                  label: "Claude Code",
                  icon: <ClaudeIcon size={16} style={{ color: "#d97757" }} />,
                  disabled: remote,
                },
                {
                  value: "codex",
                  label: "Codex",
                  icon: <OpenAIIcon size={16} className="text-tyba-text" />,
                  disabled: remote,
                },
              ]}
            />
          </div>
          {remote && (
            <span className="text-[12px] text-tyba-text-muted">{t("startRemoteNote")}</span>
          )}
          <div className="flex items-center gap-3 border-t border-[var(--tyba-line)] pt-3">
            {remote && host ? <HostAddressTip host={host}>{place}</HostAddressTip> : place}
            {choice.where !== "local" && (
              <Button
                type="button"
                variant="ghost"
                size="xs"
                onClick={remote ? onConnectSsh : () => void chooseFolder()}
              >
                {t(remote ? "startOtherHost" : "startOtherFolder")}
              </Button>
            )}
            <Button
              type="button"
              className="ml-auto"
              disabled={!plan || opening !== null}
              aria-busy={opening === FORM || undefined}
              onClick={launch}
            >
              {opening === FORM ? <CircleNotch weight="bold" className={SPIN} /> : <ArrowRight />}
              {t("startOpen")}
              <Shortcut combo={SEND_PROMPT_COMBO} joined />
            </Button>
          </div>
        </div>
      </section>

      {hasWorkspaces && (
        <Button type="button" variant="ghost" size="sm" disabled={opening !== null} onClick={onNewTab}>
          <Plus />
          {t("newTab")}
          <Shortcut combo={bindings.newTab} joined />
        </Button>
      )}
    </div>
  );
}
