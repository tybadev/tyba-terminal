import { useMemo } from "react";
import { useTranslation } from "react-i18next";

import {
  disambiguators,
  needsYou,
  railDotMark,
  tokenValues,
  type RailDotMark,
} from "../lib/agentsSidebar";
import { agentLabelOf, type AgentRow } from "../lib/agentsBoard";
import { formatElapsed } from "../lib/agentTree";
import { buildSubagentTree, type SubagentTreeRow } from "../lib/subagentTree";
import { turnElapsedMs } from "../lib/sessionStatus";
import { useNow } from "./ui/loading";
import { HoverCard, HoverCardContent, HoverCardTrigger } from "./ui/hover-card";
import type { SessionId, SubagentSnapshot } from "../lib/ipc";
import type { SessionPlace } from "../lib/agentsBoard";

interface Props {
  rows: AgentRow[];
  /** Barra lateral aberta. Fechada, sobra o trilho: só os pontos. */
  open: boolean;
  onSelect: (sessionId: SessionId, place: SessionPlace) => void;
  /** Subagentes de cada sessão, para a árvore do cartão. */
  subagents?: Map<SessionId, SubagentSnapshot>;
  /** Clique numa linha de subagente: abre aquele subagente no pane. */
  onSelectSubagent?: (sessionId: SessionId, place: SessionPlace, agentId: string) => void;
  /** Janela separada (item 21): o nome da janela dona do workspace quando
   * ela não é esta. A seção segue global. */
  windowOf?: (workspaceId: string) => string | null;
}

/**
 * O robô de agente (decisão do dono, 2026-11-15: o do `bemmedical-rpa-platform`,
 * "esse mesmo, não tem problema que foge do Phosphor"), com o piscar de olho.
 * As cores são do desenho, não do tema: é ilustração, como a logo do Claude.
 */
export function RobotIcon({ size = 16 }: { size?: number }) {
  const still =
    typeof window !== "undefined" &&
    window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
  const eye = (x: number) => (
    <rect x={x} y="35" width="12" height="16" rx="6" fill="#2A2275">
      {!still && (
        <>
          <animate
            attributeName="height"
            values="16;16;2;16"
            keyTimes="0;0.92;0.95;1"
            dur="3.4s"
            repeatCount="indefinite"
          />
          <animate
            attributeName="y"
            values="35;35;42;35"
            keyTimes="0;0.92;0.95;1"
            dur="3.4s"
            repeatCount="indefinite"
          />
        </>
      )}
    </rect>
  );
  return (
    <svg
      viewBox="4 -8 76 92"
      width={size}
      height={size}
      aria-hidden
      className="shrink-0"
    >
      <rect x="39" y="0" width="6" height="14" rx="3" fill="#A08AF5" />
      <circle cx="42" cy="2" r="8" fill="#A08AF5" />
      <rect x="6" y="14" width="72" height="58" rx="20" fill="#E6E1F7" />
      {eye(23)}
      {eye(49)}
      <rect x="22" y="74" width="40" height="8" rx="4" fill="#574898" />
    </svg>
  );
}

/** Nome do agente como o quadro escreve: "Claude Code", "Codex". */
function agentName(row: AgentRow): string | null {
  const raw = (() => {
    if (row.observed) return agentLabelOf(row.observed.agent);
    const kind = row.session.kind;
    if (kind.type !== "agent") return null;
    if (kind.runner === "claude_code") return "claude";
    if (kind.runner === "codex") return "codex";
    if (kind.runner === "opencode") return "opencode";
    return kind.runner.custom;
  })();
  if (raw === "claude") return "Claude Code";
  if (raw === "codex") return "Codex";
  return raw;
}

/** "há 40s", "há 12 min": só de um instante que o core mandou. */
function ago(ms: number, now: number): string {
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min`;
  return `${Math.round(m / 60)} h`;
}

const capitalize = (text: string) =>
  text ? text[0].toUpperCase() + text.slice(1) : text;

const SUB_DOT: Record<SubagentTreeRow["light"], string> = {
  running: "bg-tyba-green-fill",
  waiting: "bg-tyba-text-ghost",
  blocked: "bg-tyba-amber-fill",
};

// A guia do recuo é neutra e é só da linha (quadro AgentesLateral22): um
// nível, dois níveis; mais fundo que isso o core da árvore já achatou.
const SUB_INDENT = [
  "-mx-[5px] rounded-[5px] px-[5px]",
  "-mr-[5px] ml-[7px] rounded-r-[5px] pl-[9px] pr-[5px] shadow-[inset_1px_0_0_var(--tyba-line)]",
  "-mr-[5px] ml-[19px] rounded-r-[5px] pl-[9px] pr-[5px] shadow-[inset_1px_0_0_var(--tyba-line)]",
] as const;

/**
 * Uma linha da árvore de subagentes: ponto do estado, tipo, o que faz e, à
 * direita, o tempo de quem roda ou "parado". Com id, é um botão que abre o
 * subagente no pane; o pedido de spawn ainda sem id é só texto.
 */
function SubagentLine({
  row,
  now,
  onOpen,
}: {
  row: SubagentTreeRow;
  now: number;
  onOpen?: (agentId: string) => void;
}) {
  const { t } = useTranslation();
  const { run } = row;
  const aside =
    row.light === "blocked"
      ? t("subagentsStatusBlocked")
      : row.light === "running"
        ? formatElapsed(now - run.started_at_ms)
        : null;
  const body = (
    <>
      <span aria-hidden className={`size-[5px] shrink-0 rounded-full ${SUB_DOT[row.light]}`} />
      <b className="shrink-0 font-semibold text-tyba-text">{run.agent_type}</b>
      <span className="min-w-0 truncate">{run.description}</span>
      {aside && (
        <span
          className={`ml-auto shrink-0 pl-1.5 ${
            row.light === "blocked" ? "text-tyba-amber" : "text-tyba-text-faint"
          }`}
        >
          {aside}
        </span>
      )}
    </>
  );
  const shape = `flex h-[19px] min-w-0 items-center gap-1.5 whitespace-nowrap text-left font-mono text-[10.5px] text-tyba-text-muted ${SUB_INDENT[row.depth]}`;
  const agentId = run.agent_id;
  if (!agentId || !onOpen) return <span className={shape}>{body}</span>;
  return (
    <button
      type="button"
      onClick={() => onOpen(agentId)}
      className={`${shape} relative z-[1] hover:bg-tyba-text/[.07] hover:text-tyba-text`}
    >
      {body}
    </button>
  );
}

// Marca do ponto no trilho (quadro AgentesLateral22): cor sozinha em 6px não
// se lê de relance. Vai num círculo próprio, por baixo do ponto, para não
// disputar o `box-shadow` com o brilho de estado dele.
/** Do ponto até o cartão flutuante: a folga do trilho mais os 8px do quadro. */
const RAIL_FLOAT_GAP = 12;

const RAIL_MARK: Record<NonNullable<RailDotMark>, string> = {
  ring: "shadow-[0_0_0_3px_color-mix(in_srgb,var(--tyba-amber-fill)_30%,transparent),0_0_0_1px_var(--tyba-amber-fill)]",
  halo: "shadow-[0_0_0_2.5px_color-mix(in_srgb,var(--tyba-text)_14%,transparent)]",
};

/**
 * O cartão de um agente: estado e tempo, robô + agente · sessão, o que ele faz
 * e a árvore de subagentes. É o mesmo na lateral aberta e no cartão flutuante
 * do trilho (`floating`), onde quem dá o fundo e a borda é a caixa de fora.
 */
function AgentCard({
  row,
  values,
  now,
  subagents,
  elsewhere,
  floating = false,
  onSelect,
  onSelectSubagent,
}: {
  row: AgentRow;
  values: ReturnType<typeof tokenValues>;
  now: number;
  subagents: SubagentSnapshot | undefined;
  elsewhere: string | null;
  floating?: boolean;
  onSelect: Props["onSelect"];
  onSelectSubagent: Props["onSelectSubagent"];
}) {
  const { t } = useTranslation();
  const marca = needsYou(row);
  const status = row.session.status;
  const turn = row.session.last_turn;
  // Tempo só do que o core mediu: esperando o dono, desde quando ele
  // passou a esperar; rodando, desde o começo do turno aberto; parado,
  // desde o fim do último turno.
  const running = turnElapsedMs(row.session, now);
  const waitingSince = row.session.waiting_since_ms;
  const time =
    marca && waitingSince != null
      ? t("agentAgo", { time: ago(waitingSince, now) })
      : running !== null
      ? formatElapsed(running)
      : status.state !== "running" && turn
        ? t("agentAgo", { time: ago(turn.ended_at_ms, now) })
        : null;
  const name = agentName(row);
  // Quadro Sidebar: "quer rodar bun run test" quando pede permissão;
  // rodando, o que ele faz e o saldo de linhas ("editando handoff.rs ·
  // +18 −4"), só do que o core mandou.
  const usage = row.session.agent_usage;
  const lines =
    status.state === "running" && (usage?.lines_added || usage?.lines_removed)
      ? `+${usage?.lines_added ?? 0} −${usage?.lines_removed ?? 0}`
      : null;
  const asks =
    status.state === "awaiting_input" && status.reason !== "reply" && status.hint
      ? t("agentWantsToRun", { command: status.hint })
      : null;
  const detail =
    asks ??
    ([values.detail ?? row.session.status_note, lines].filter(Boolean).join(" · ") ||
      null);
  const stateText =
    row.visual.labelKey === "sessionInProgress" ? t("sidebarRunning") : values.state_text;
  const tree = buildSubagentTree(subagents?.subagents ?? []);
  return (
    /* O cartão não é mais um botão: as linhas de subagente são botões,
       e botão dentro de botão não existe. O botão do agente cobre o
       cartão inteiro por baixo (`after:inset-0`) e as linhas ficam por
       cima dele. */
    <div
      className={`relative flex shrink-0 flex-col gap-1 rounded-[10px] px-3 py-2.5 text-left transition-colors ${
        floating
          ? ""
          : marca
            ? "tyba-pill-on outline outline-[1.5px] -outline-offset-[1.5px] outline-tyba-amber-fill"
            : "bg-[var(--tyba-mk-ag-bg,color-mix(in_oklab,var(--tyba-raised)_60%,transparent))] shadow-[inset_0_0_0_1px_var(--tyba-line)] hover:bg-tyba-raised/80"
      }`}
    >
      <button
        type="button"
        onClick={() => onSelect(row.session.id, row.place)}
        aria-label={`${values.workspace} — ${values.state_text}`}
        className="flex min-w-0 flex-col gap-1 text-left after:absolute after:inset-0 after:rounded-[10px]"
      >
        <span
          className={`flex min-w-0 items-center gap-1.5 text-[11.5px] font-semibold ${
            marca ? "text-tyba-amber" : row.visual.textClass
          }`}
        >
          <span
            aria-hidden
            className={`size-[7px] shrink-0 rounded-full ${row.visual.dotClass}`}
          />
          <span className="min-w-0 truncate">
            {marca ? t("agentNeedsYou") : capitalize(stateText)}
            {time && ` · ${time}`}
          </span>
          {elsewhere && (
            <span className="ml-auto shrink-0 text-[11px] font-medium text-tyba-text-faint">
              {elsewhere}
            </span>
          )}
        </span>
        <span className="flex min-w-0 items-center gap-1.5 text-[13px] font-semibold text-tyba-text">
          <RobotIcon />
          <span className="min-w-0 truncate">
            {name ? `${name} · ${values.workspace}` : values.workspace}
          </span>
        </span>
        {detail && (
          <span className="min-w-0 truncate font-mono text-[10.5px] leading-[15px] text-tyba-text-muted">
            {detail}
          </span>
        )}
      </button>
      {tree.rows.length > 0 && (
        <span className="mt-0.5 grid gap-px">
          {tree.rows.map((sub) => (
            <SubagentLine
              key={sub.key}
              row={sub}
              now={now}
              onOpen={
                onSelectSubagent &&
                ((agentId) => onSelectSubagent(row.session.id, row.place, agentId))
              }
            />
          ))}
          {tree.more > 0 && (
            <span className="flex h-[19px] items-center font-mono text-[10.5px] text-tyba-text-faint">
              {t("agentsMoreSubagents", { count: tree.more })}
            </span>
          )}
        </span>
      )}
    </div>
  );
}

/**
 * A frota, sempre visível — o painel de agentes do herdr, na língua do TYBA,
 * no cartão do quadro aprovado (Sidebar, 2026-11-15): estado e tempo em cima,
 * robô + agente · sessão, o que ele faz e os subagentes. Quem precisa de você
 * é o cartão branco com contorno amarelo.
 *
 * Mostra **todos** os agentes, não só quem espera: a visão de frota é o que
 * responde "o que está acontecendo agora". A seção inteira desaparece quando
 * não há agente nenhum.
 */
export function AgentsSidebar({
  rows,
  open,
  onSelect,
  subagents,
  onSelectSubagent,
  windowOf,
}: Props) {
  const { t } = useTranslation();
  // Calculado sobre a lista inteira, e não por linha: saber se uma linha é
  // ambígua exige olhar as outras.
  const marcas = useMemo(() => disambiguators(rows), [rows]);
  // Com algum turno rodando, redesenha a cada segundo para o tempo andar.
  useNow(
    rows.some(
      (row) => turnElapsedMs(row.session, 0) !== null || row.session.waiting_since_ms != null,
    ),
  );
  if (rows.length === 0) {
    // Vazia, a caixa tracejada do quadro SidebarVazia, com o robô. No trilho
    // fechado não sobra lugar para texto.
    if (!open) return null;
    return (
      <div className="tyba-vz mx-1 mb-1 mt-0.5 flex items-start gap-2.5 rounded-[12px] px-3 py-3.5 text-[12px] leading-[17px] text-tyba-text-muted">
        <span className="opacity-80">
          <RobotIcon size={22} />
        </span>
        <span className="flex flex-col gap-[3px]">
          <b className="text-[12.5px] font-semibold text-tyba-text">{t("agentsEmptyTitle")}</b>
          <span>{t("agentsEmptyHint")}</span>
        </span>
      </div>
    );
  }
  const now = Date.now();

  return (
    <section className={`flex shrink-0 flex-col ${open ? "gap-1.5 px-0.5" : "gap-0.5"}`}>
      {rows.map((row) => {
        const values = tokenValues(row, t, marcas.get(row.session.id) ?? null);
        const marca = needsYou(row);
        const elsewhere = windowOf?.(row.place.workspaceId) ?? null;
        const snapshot = subagents?.get(row.session.id);
        if (!open) {
          /* No trilho fechado sobra o ponto: nome truncado em duas letras
             não identifica ninguém. Quem é e o que faz aparece no cartão ao
             lado, com o ponteiro parado no ponto; o clique segue pulando
             para o agente. */
          const tree = buildSubagentTree(snapshot?.subagents ?? []);
          const mark = railDotMark(marca, tree.rows.length + tree.more);
          return (
            <HoverCard key={row.session.id} openDelay={300}>
              <HoverCardTrigger asChild>
                <button
                  type="button"
                  onClick={() => onSelect(row.session.id, row.place)}
                  aria-label={`${values.workspace} — ${values.state_text}`}
                  className="flex h-6 shrink-0 items-center justify-center rounded-[6px] hover:bg-tyba-text/[.07] data-[state=open]:bg-tyba-text/[.07]"
                >
                  <span className="relative flex" aria-hidden>
                    {mark && (
                      <span className={`absolute inset-0 rounded-full ${RAIL_MARK[mark]}`} />
                    )}
                    <span className={`size-1.5 rounded-full ${row.visual.dotClass}`} />
                  </span>
                </button>
              </HoverCardTrigger>
              {/* Em portal (o `HoverCardContent` já é um): a lateral e a
                  lista cortam e mascaram o que transborda. */}
              <HoverCardContent
                side="right"
                align="start"
                sideOffset={RAIL_FLOAT_GAP}
                alignOffset={-6}
                className="tyba-agent-float w-[248px] overflow-visible rounded-[12px] border-0 bg-tyba-raised p-1"
              >
                <AgentCard
                  row={row}
                  values={values}
                  now={now}
                  subagents={snapshot}
                  elsewhere={elsewhere}
                  floating
                  onSelect={onSelect}
                  onSelectSubagent={onSelectSubagent}
                />
              </HoverCardContent>
            </HoverCard>
          );
        }
        return (
          <AgentCard
            key={row.session.id}
            row={row}
            values={values}
            now={now}
            subagents={snapshot}
            elsewhere={elsewhere}
            onSelect={onSelect}
            onSelectSubagent={onSelectSubagent}
          />
        );
      })}
    </section>
  );
}
