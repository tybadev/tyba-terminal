import {
  Fragment,
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowClockwise,
  ArrowsOut,
  Broom,
  DotsThree,
  FolderSimple,
  PencilSimple,
  Stop,
  Trash,
} from "@phosphor-icons/react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  Handle,
  NodeResizeControl,
  Position,
  ResizeControlVariant,
  useConnection,
  useStore,
  useUpdateNodeInternals,
  type Node,
  type ResizeDragEvent,
} from "@xyflow/react";

import {
  NEW_IN_HANDLE,
  OUT_HANDLE,
  accepts,
  formatDuration,
  nodeControls,
  staleHintKey,
  nodeElapsed,
  isOrchestrator,
  nodeStatusLabel,
  pickConnection,
  produces,
  creatorBadge,
  createdInOpenRun,
  runCreated,
  shownSession,
  shownStatus,
  terminalRun,
  nodeDir,
  rememberDir,
  shortDir,
  type EdgeKind,
  type FlowNodeData,
  type Graph,
  type Integration,
  type OrbitNode,
  type NodeRun,
  type WaitingYou,
  type NodeStatus,
  type Run,
  type Role,
} from "@/lib/orbit";
import type { ApprovalDecision, ApprovalRequest, SubagentRun } from "@/lib/ipc";
import {
  approvalLine,
  failureFooter,
  headerActions,
  ringState,
  sessionLog,
  waitedFor,
  waitingYouOf,
  type LogTone,
  type AgentTelemetry,
  type RingState,
} from "@/lib/orbitCard";
import { decideApproval } from "@/lib/notifications";
import { sizeLabel } from "@/lib/orbitHandling";

export type OrbitFlowNode = Node<FlowNodeData>;

/**
 * O que os nós precisam da tela, em três partes (canvas-7): as ações e o que
 * quase nunca muda (estável), a execução à vista (reativa, estado que veio do
 * core, só desenhado aqui) e o relógio (só o badge de tempo lê). Arrastar um
 * nó não muda nenhuma delas, e o tique de 1 s só redesenha quem mostra tempo.
 */
export interface CanvasActions {
  integrations: ReadonlyMap<string, Integration>;
  updateNode: (id: string, update: (node: OrbitNode) => OrbitNode) => void;
  /** Pasta padrão do grafo: vale para nó salvo antes da pasta por nó. */
  graphDir: string;
  /** Id do grafo à vista (o navegador nativo é por grafo + nó). */
  graphId: string;
  runNode: (nodeId: string) => void;
  /** Parar só este nó, sem apagar (o core mata o process group dele). */
  stopNode: (nodeId: string) => void;
  /** ↻ Reiniciar o que roda ou rodar de novo o que terminou/falhou. */
  restartNode: (nodeId: string) => void;
  setOpenSubagent: (nodeId: string | null) => void;
  setFocusNode: (nodeId: string | null) => void;
  /** "Abrir no navegador" do processo: o navegador ligado nele, ou um novo. */
  openInBrowser: (fromId: string, url: string) => void;
  /**
   * "Manter": o criado `nodeId` vai para o grafo (rodapé do criado), ou, com
   * `null`, todos os que `orchestrator` criou ("Manter tudo" no ⋯ dele).
   */
  keepCreated: (nodeId: string | null, orchestrator?: string) => void;
  /** Permitir/Negar da cápsula âmbar: resolve o pedido no core. */
  answerApproval: (requestId: number, decision: ApprovalDecision) => void;
  /** Abrir do nó Terminal: o core abre a sessão ao vivo dele (sem ▶). */
  openTerminal: (nodeId: string) => Promise<void>;
  /** ⋯ → Fechar do Terminal: o core mata o shell e fecha a sessão ao vivo. */
  closeTerminal: (nodeId: string) => void;
  /** O id vivo do contêiner que o card do serviço mostra (`null`: saiu). */
  reportContainer: (nodeId: string, containerId: string | null) => void;
  /** A biblioteca de papéis desta máquina (quadro OrbitPapeis). */
  roles: readonly Role[];
  /**
   * Abre o painel Papéis; `newName` já num papel novo com esse nome, e
   * `assignTo` põe o papel salvo nesse nó ("Novo papel…" do card).
   */
  openRoles: (opts?: { newName?: string; assignTo?: string }) => void;
}

export interface CanvasState {
  graph: Pick<Graph, "nodes" | "edges" | "groups">;
  run: Run | null;
  /** Os runs do grafo na tela: o Terminal acha neles a sessão ao vivo dele. */
  runs: readonly Run[];
  /** O run à vista é o mais novo: os terminais vivos são dele. */
  live: boolean;
  /** Subagentes do claude de cada nó com sessão viva (por id de nó). */
  subagents: ReadonlyMap<string, SubagentRun[]>;
  /** Id do nó-filho aberto no painel, ou `null`. */
  openSubagent: string | null;
  /** Nó aberto no modo foco (terminal em tamanho real por cima do canvas), ou `null`. */
  focusNode: string | null;
  /** Nós que um orquestrador criou no run à vista (efêmeros, fora do grafo salvo). */
  createdIds: ReadonlySet<string>;
  /** Quem o orquestrador criou no run à vista (efêmero ou mantido) → criador. */
  createdBy: ReadonlyMap<string, string>;
  /** Pedido de aprovação pendente de cada nó (o mais antigo da sessão dele). */
  approvals: ReadonlyMap<string, ApprovalRequest>;
  /** O que a sessão de cada nó de agente reportou (modelo, contexto, diff). */
  telemetry: ReadonlyMap<string, AgentTelemetry>;
  /** "#N" do run à vista (0 sem run). */
  runNumber: number;
  /** Nota de plano → "#N" da execução mais nova que escreveu nela. */
  planWriters: ReadonlyMap<string, number>;
  /** Nós Agente com rascunho do compositor (B2): a pílula "✎ rascunho". */
  drafts: ReadonlySet<string>;
}

export type OrbitCtx = CanvasActions & CanvasState;

export const CanvasActionsContext = createContext<CanvasActions>({
  integrations: new Map(),
  updateNode: () => {},
  graphDir: "",
  graphId: "",
  runNode: () => {},
  stopNode: () => {},
  restartNode: () => {},
  setOpenSubagent: () => {},
  setFocusNode: () => {},
  openInBrowser: () => {},
  keepCreated: () => {},
  answerApproval: () => {},
  openTerminal: async () => {},
  closeTerminal: () => {},
  reportContainer: () => {},
  roles: [],
  openRoles: () => {},
});

export const CanvasStateContext = createContext<CanvasState>({
  graph: { nodes: [], edges: [] },
  run: null,
  runs: [],
  live: false,
  subagents: new Map(),
  openSubagent: null,
  focusNode: null,
  createdIds: new Set(),
  createdBy: new Map(),
  approvals: new Map(),
  telemetry: new Map(),
  runNumber: 0,
  planWriters: new Map(),
  drafts: new Set(),
});

/**
 * Apagar pela lixeira (quadro OrbitManuseio 4 e 5): o canvas decide se o nó
 * some na hora ou se a cápsula pergunta antes ("Parar e apagar X?"). Quem
 * está perguntando é estado de tela, efêmero.
 */
export interface NodeDelete {
  /** Nó cuja cápsula pergunta agora, ou `null`. */
  asking: string | null;
  request: (nodeId: string) => void;
  confirm: (nodeId: string) => void;
  cancel: () => void;
}

export const NodeDeleteContext = createContext<NodeDelete>({
  asking: null,
  request: () => {},
  confirm: () => {},
  cancel: () => {},
});

/** Relógio dos tempos (ms); só anda enquanto algo roda. */
export const ClockContext = createContext(0);

/** As três partes do contexto do canvas, de fora para dentro. */
export function CanvasProvider({
  actions,
  state,
  now,
  children,
}: {
  actions: CanvasActions;
  state: CanvasState;
  now: number;
  children: ReactNode;
}) {
  return (
    <CanvasActionsContext.Provider value={actions}>
      <CanvasStateContext.Provider value={state}>
        <ClockContext.Provider value={now}>{children}</ClockContext.Provider>
      </CanvasStateContext.Provider>
    </CanvasActionsContext.Provider>
  );
}

/** Só as ações: quem usa isto não redesenha quando a execução muda. */
export const useCanvasActions = () => useContext(CanvasActionsContext);
export const useClock = () => useContext(ClockContext);
export const useOrbit = (): OrbitCtx => ({
  ...useContext(CanvasActionsContext),
  ...useContext(CanvasStateContext),
});

/** Cor de cada tipo de ligação (quadro OrbitHarness). */
export const EDGE_COLOR: Record<EdgeKind, string> = {
  context: "var(--tyba-violet)",
  diff: "var(--tyba-green)",
  file: "var(--tyba-text-muted)",
  log: "var(--tyba-cyan)",
  json: "var(--tyba-blue)",
  url: "var(--tyba-cyan)",
  plan: "var(--tyba-violet)",
  control: "var(--tyba-amber)",
  // Quadro MaestroConversa: conversa âmbar, memória violeta.
  talk: "var(--tyba-amber)",
  memory: "var(--tyba-violet)",
};

/**
 * Cor do texto e do ponto de cada estado: rodando na cor primária (azul no
 * Muriki, o verde de sempre no escuro do TYBA), aguardando âmbar.
 */
export const STATUS_TONE: Record<NodeStatus, { text: string; dot: string }> = {
  waiting: { text: "text-tyba-amber", dot: "border-[1.5px] border-tyba-amber" },
  running: { text: "text-[var(--tyba-primary)]", dot: "bg-[var(--tyba-primary)] tyba-pulse" },
  done: { text: "text-tyba-text-muted", dot: "bg-tyba-green" },
  failed: { text: "text-tyba-red", dot: "bg-tyba-red" },
  skipped: { text: "text-tyba-text-faint", dot: "border-[1.5px] border-tyba-text-faint" },
  stopped: { text: "text-tyba-text-faint", dot: "bg-tyba-text-faint" },
};

/** A pílula "✎ rascunho": contorno inteiro, sem cor de estado (C4). */
export function DraftPill() {
  const { t } = useTranslation();
  return (
    <span className="inline-flex h-5 shrink-0 items-center gap-1 rounded-full px-[7px] text-[10.5px] whitespace-nowrap text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border-field)]">
      <PencilSimple size={11} />
      {t("orbitComposeDraft")}
    </span>
  );
}

/** Estado e tempo do nó na execução à vista (cabeçalho do modo foco). */
export function NodeStatusBadge({ nodeId, nodeRun }: { nodeId: string; nodeRun: NodeRun }) {
  const { t } = useTranslation();
  const { graph, run } = useOrbit();
  const now = useClock();
  const label = run ? nodeStatusLabel(graph, run, nodeId) : null;
  const elapsed = nodeElapsed(nodeRun, now, run);
  const tone = STATUS_TONE[shownStatus(run, nodeRun)];
  return (
    <span
      className={`flex shrink-0 items-center gap-1.5 text-[11.5px] whitespace-nowrap ${tone.text}`}
      title={nodeRun.reason ?? undefined}
    >
      {label &&
        t(label.key, {
          ...label.params,
          ...(label.params?.kind ? { kind: t(`orbitEdge_${label.params.kind}`) } : {}),
        })}
      {elapsed !== null && <span className="text-tyba-text-faint">{formatDuration(elapsed)}</span>}
      <i className={`size-[7px] shrink-0 rounded-full ${tone.dot}`} />
    </span>
  );
}

/**
 * Cor da porta de saída: a do que o nó produz primeiro (a saída principal).
 * Na borda direita da janela, no meio (quadro Orbit, 2026-11-15), com o
 * aro da folha em volta.
 */
export const portStyle = (color: string) => ({
  width: 12,
  height: 12,
  right: -6,
  top: "50%",
  marginTop: -6,
  borderRadius: "50%",
  border: "2px solid var(--tyba-surface)",
  boxShadow: "0 0 0 1px var(--tyba-line)",
  background: color,
  transform: "none",
  zIndex: 2,
});

/**
 * A entrada não aparece: o nó inteiro é alvo, e ela só ancora a ligação —
 * na borda esquerda, no meio, de frente para a porta de quem liga.
 */
export const inStyle = {
  width: 12,
  height: 12,
  left: -6,
  top: "50%",
  marginTop: -6,
  opacity: 0,
  border: 0,
  transform: "none",
};

/** O anel do nó: o estado dele, ou o dono usando a página do navegador (quadro OrbitPlano). */
type FrameRing = RingState | "user";

/** Estado do anel → traço (quadro OrbitCardsD). */
// Quadro Orbit (2026-11-15): aro fino na cor primária (azul no Muriki,
// verde no escuro do TYBA), claro parado e cheio no ar; amarelo esperando.
const RING_STROKE: Record<FrameRing, { stroke: string; dash?: string }> = {
  idle: { stroke: "color-mix(in srgb, var(--tyba-primary) 18%, transparent)" },
  working: { stroke: "color-mix(in srgb, var(--tyba-primary) 18%, transparent)" },
  live: { stroke: "var(--tyba-primary)" },
  done: { stroke: "var(--tyba-primary)" },
  waiting: { stroke: "color-mix(in srgb, var(--tyba-text) 18%, transparent)", dash: "3 3" },
  owner: { stroke: "var(--tyba-text-inverse)", dash: "4 3" },
  you: { stroke: "var(--tyba-amber-fill)" },
  failed: { stroke: "var(--tyba-red)" },
  user: { stroke: "var(--tyba-cyan)" },
};

/**
 * O anel da marca em volta do ícone do nó: gira nas cores da marca enquanto
 * trabalha, tracejado esperando, vermelho se falhou, verde cheio no ar.
 */
export function NodeRing({
  state,
  tone,
  children,
}: {
  state: FrameRing;
  /** Classe de cor do ícone (o `currentColor` do miolo). */
  tone: string;
  children: ReactNode;
}) {
  const ring = RING_STROKE[state];
  const owner = state === "owner";
  return (
    <span
      className={`relative flex size-8 shrink-0 items-center justify-center ${
        owner ? "text-tyba-amber" : tone
      }`}
    >
      <svg width="32" height="32" viewBox="0 0 32 32" aria-hidden className="absolute inset-0">
        <circle
          cx="16"
          cy="16"
          r="15"
          style={{ fill: owner ? "var(--tyba-text-inverse)" : "transparent" }}
          stroke={ring.stroke}
          strokeWidth="2"
          strokeDasharray={ring.dash}
        />
      </svg>
      {state === "working" && (
        <svg
          width="32"
          height="32"
          viewBox="0 0 32 32"
          aria-hidden
          className="absolute inset-0 animate-[spin_1.6s_linear_infinite] motion-reduce:animate-none"
        >
          <path
            d="M16 1 A15 15 0 0 1 31 16"
            fill="none"
            stroke="var(--tyba-primary)"
            strokeWidth="2"
            strokeLinecap="round"
          />
        </svg>
      )}
      <span className="relative flex">{children}</span>
    </span>
  );
}

/** O tempo do nó (só ele lê o relógio). */
export function Elapsed({ nodeRun, className }: { nodeRun: NodeRun; className?: string }) {
  const now = useClock();
  const { run } = useOrbit();
  const elapsed = nodeElapsed(nodeRun, now, run);
  return elapsed === null ? null : <span className={className}>{formatDuration(elapsed)}</span>;
}

/**
 * O estado na cápsula: rodando, só o tempo (o anel já diz que trabalha);
 * nos outros estados, a palavra (aguardando contexto de X, falhou, pronto).
 */
function CapsuleStatus({ nodeId, nodeRun }: { nodeId: string; nodeRun: NodeRun }) {
  const { t } = useTranslation();
  const { graph, run } = useOrbit();
  if (nodeRun.status === "running" && !nodeRun.orchestrating) {
    // No ar, quem fala é a porta (a ação do nó) e o anel verde.
    if (nodeRun.url) return null;
    return (
      <LiveChip>
        <Elapsed nodeRun={nodeRun} />
      </LiveChip>
    );
  }
  const label = run ? nodeStatusLabel(graph, run, nodeId) : null;
  if (!label) return null;
  return (
    <span
      className={`min-w-0 shrink truncate text-[11.5px] ${STATUS_TONE[shownStatus(run, nodeRun)].text}`}
      title={nodeRun.reason ?? undefined}
    >
      {t(label.key, {
        ...label.params,
        ...(label.params?.kind ? { kind: t(`orbitEdge_${label.params.kind}`) } : {}),
      })}
    </span>
  );
}

/** Chip da cápsula (quadro Orbit): pílula de 24 com o ponto que pulsa. */
export const chipClass =
  "inline-flex h-6 shrink-0 items-center gap-1.5 rounded-full px-2.5 font-sans text-[11.5px] font-semibold whitespace-nowrap";
const chipDot = "size-[7px] shrink-0 rounded-full tyba-pulse";

/** "ao vivo" (ou o tempo rodando): o chip na cor primária. */
export function LiveChip({ children }: { children: ReactNode }) {
  return (
    <span
      className={`${chipClass} bg-[color-mix(in_srgb,var(--tyba-primary)_12%,transparent)] text-[var(--tyba-primary)]`}
    >
      <i className={`${chipDot} bg-[var(--tyba-primary)]`} />
      {children}
    </span>
  );
}

/**
 * "esperando você · há 40 s", em amarelo, no cabeçalho (quadro Orbit); o
 * motivo (permissão) fica no título. Sem botão: a resposta é no prompt do
 * agente.
 */
function WaitingYouChip({ waiting }: { waiting: WaitingYou }) {
  const { t } = useTranslation();
  const now = useClock();
  return (
    <span
      title={t("orbitWaitingYou", { reason: t(`orbitWaitReason_${waiting.reason}`) })}
      className={`${chipClass} bg-tyba-amber-tint text-tyba-amber`}
    >
      <i className={`${chipDot} bg-tyba-amber-fill`} />
      {t("orbitWaitingYouFor", { time: waitedFor(now - waiting.since) })}
    </span>
  );
}

/** Uma linha da grade de detalhes do ⋯. */
export interface NodeDetail {
  label: string;
  value: ReactNode;
}

const capsuleBtn = "nodrag shrink-0 rounded-full px-3 py-[3px] text-[11.5px] leading-[18px]";

/** Botão da grade do ⋯ (quadro: pílula clara). */
export const detailBtn =
  "inline-flex items-center gap-1.5 rounded-full bg-tyba-text/[.08] px-3 py-[3px] text-[11.5px]";

/**
 * Pedido do agente na cápsula âmbar: Permitir/Negar ali mesmo. Vermelho pede
 * dois cliques para permitir (a regra de `decideApproval`, a mesma do toast e
 * do painel da sessão); negar é sempre direto.
 */
function ApprovalButtons({ request }: { request: ApprovalRequest }) {
  const { t } = useTranslation();
  const { answerApproval } = useCanvasActions();
  const [armed, setArmed] = useState<number | null>(null);
  const decide = (decision: "approved" | "denied") => {
    const effect = decideApproval({ request, decision, confirmingId: armed });
    if (effect.type === "armRedConfirm") setArmed(request.id);
    else if (effect.type === "resolve") answerApproval(effect.requestId, effect.decision);
  };
  return (
    <>
      <button
        type="button"
        onClick={() => decide("approved")}
        className={`${capsuleBtn} bg-tyba-text-inverse text-tyba-amber`}
      >
        {armed === request.id ? t("orbitApproveConfirm") : t("orbitApprove")}
      </button>
      <button
        type="button"
        onClick={() => decide("denied")}
        className={`${capsuleBtn} bg-[color-mix(in_srgb,var(--tyba-text-inverse)_18%,transparent)] text-tyba-text-inverse`}
      >
        {t("orbitDeny")}
      </button>
    </>
  );
}

/**
 * O pedido embaixo da janela (quadro OrbitCardsD): o comando e "Codex ·
 * revisor · pede há 40s". Só esta linha lê o relógio.
 */
function ApprovalFooter({ node, request }: { node: OrbitNode; request: ApprovalRequest }) {
  const { t } = useTranslation();
  const now = useClock();
  const line = approvalLine(node.kind, request.requested_at_ms, now);
  return (
    <div className="shrink-0 px-3.5 pt-1 pb-2 text-[11.5px]">
      <div className="truncate text-tyba-text">{request.command}</div>
      <div className="truncate text-[11px] text-tyba-text-faint">
        {[line.who, t("orbitAsksAgo", { ago: line.ago })].filter(Boolean).join(" · ")}
      </div>
    </div>
  );
}

/** Botão de algo que o core ainda não faz: aparece no lugar do quadro, sem ação, com a dica. */
export const soonClass = "cursor-not-allowed text-tyba-text-ghost";

/** Os risquinhos do canto de baixo à direita (quadro OrbitManuseio 1 e 3). */
function Grip({ active }: { active: boolean }) {
  return (
    <svg width="14" height="14" viewBox="0 0 14 14" aria-hidden className="pointer-events-none">
      <path
        d="M13 5 L5 13 M13 9 L9 13"
        stroke={active ? "var(--tyba-violet)" : "var(--tyba-text-muted)"}
        strokeWidth={active ? 1.6 : 1.4}
        strokeLinecap="round"
      />
    </svg>
  );
}

const LINE_POSITIONS = ["top", "right", "bottom", "left"] as const;
const CORNER_POSITIONS = ["top-left", "top-right", "bottom-left", "bottom-right"] as const;

/**
 * As quatro bordas e os cantos redimensionam sempre, sem precisar selecionar
 * (alvo invisível de 8px nas bordas e 14px nos cantos); os risquinhos no
 * canto de baixo à direita aparecem no hover e no selecionado. Shift mantém a
 * proporção do começo do gesto. Mínimo 260 × 150.
 */
function FrameResize({ showGrip, resizing }: { showGrip: boolean; resizing: boolean }) {
  const [shift, setShift] = useState(false);
  const onResizeStart = useCallback((e: ResizeDragEvent) => {
    const source = e.sourceEvent as MouseEvent | undefined;
    setShift(source?.shiftKey === true);
  }, []);
  // Shift no meio do gesto também vale, enquanto ele dura.
  useEffect(() => {
    if (!resizing) return;
    const key = (e: KeyboardEvent) => e.key === "Shift" && setShift(e.type === "keydown");
    window.addEventListener("keydown", key);
    window.addEventListener("keyup", key);
    return () => {
      window.removeEventListener("keydown", key);
      window.removeEventListener("keyup", key);
    };
  }, [resizing]);
  const common = {
    minWidth: 260,
    minHeight: 150,
    keepAspectRatio: shift,
    onResizeStart,
  };
  return (
    <>
      {LINE_POSITIONS.map((p) => (
        <NodeResizeControl
          key={p}
          {...common}
          position={p}
          variant={ResizeControlVariant.Line}
          // A de cima fica sob a cápsula (que arrasta); as outras, sobre a janela.
          className={p === "top" ? "z-0 !h-2" : p === "bottom" ? "z-[2] !h-2" : "z-[2] !w-2"}
          style={{ borderColor: "transparent" }}
        />
      ))}
      {CORNER_POSITIONS.map((p) => (
        <NodeResizeControl
          key={p}
          {...common}
          position={p}
          className="z-[2]"
          style={{ width: 14, height: 14, border: "none", background: "transparent" }}
        />
      ))}
      <NodeResizeControl
        {...common}
        position="bottom-right"
        autoScale={false}
        className={`z-[2] ${showGrip ? "opacity-100" : "opacity-0 group-hover:opacity-100"}`}
        style={{
          left: "auto",
          top: "auto",
          right: 6,
          bottom: 6,
          translate: "none",
          width: 14,
          height: 14,
          border: "none",
          borderRadius: 0,
          background: "transparent",
        }}
      >
        <Grip active={resizing} />
      </NodeResizeControl>
    </>
  );
}

/**
 * O nome na cápsula é texto (arrastar por ele move o card); duplo clique
 * abre o campo (quadro OrbitManuseio 6): Enter e sair do campo salvam, Esc
 * volta o nome antigo.
 */
function CapsuleTitle({
  id,
  title,
  locked,
  editing,
  setEditing,
}: {
  id: string;
  title: string;
  locked: boolean;
  editing: boolean;
  setEditing: (on: boolean) => void;
}) {
  const { t } = useTranslation();
  const { updateNode } = useCanvasActions();
  const [draft, setDraft] = useState(title);
  // Esc fecha o campo sem salvar: o blur que vem depois não salva.
  const closed = useRef(false);
  const save = () => {
    if (closed.current) return;
    closed.current = true;
    setEditing(false);
    if (draft !== title) updateNode(id, (n) => ({ ...n, title: draft }));
  };
  if (!editing) {
    return (
      <span
        onDoubleClick={(e) => {
          if (locked) return;
          // Renomear é do nome: o duplo clique no resto do cabeçalho abre.
          e.stopPropagation();
          closed.current = false;
          setDraft(title);
          setEditing(true);
        }}
        // Com o cabeçalho cheio (esperando você, fila, botões), o nome encolhe
        // mas não some (quadro Orbit: "Revisor" sempre à vista).
        className="min-w-[5.5em] flex-1 truncate font-sans text-[14px] font-semibold text-tyba-text"
      >
        {title}
      </span>
    );
  }
  return (
    <input
      aria-label={t("orbitNodeTitle")}
      autoFocus
      spellCheck={false}
      autoCorrect="off"
      autoCapitalize="off"
      value={draft}
      onChange={(e) => setDraft(e.target.value)}
      onFocus={(e) => e.target.select()}
      onKeyDown={(e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          e.stopPropagation();
          save();
        } else if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          closed.current = true;
          setEditing(false);
        }
      }}
      onBlur={save}
      className="nodrag min-w-0 flex-1 rounded-[6px] bg-tyba-sunken px-2 py-[3px] font-sans text-[14px] font-semibold text-tyba-text caret-tyba-violet outline outline-1 outline-tyba-violet/60"
    />
  );
}

/** Cor do ponto de cada linha do log (quadro OrbitAcoesLog, B). */
const LOG_DOT: Record<LogTone, string> = {
  violet: "bg-tyba-violet",
  green: "bg-tyba-green",
  amber: "bg-tyba-amber",
  blue: "bg-tyba-blue",
  red: "bg-tyba-red",
  faint: "bg-tyba-text-faint",
};

const logClock = (at: number) =>
  new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/**
 * O ⋯ do nó (quadro OrbitAcoesLog, B): o log da sessão — o que aconteceu
 * com o nó nesta execução e quem fez, como o core registrou —, os detalhes
 * que antes ficavam no ⋯ e, no rodapé, as ações que não cabem no cabeçalho.
 * Esc fecha.
 */
function SessionLog({
  id,
  kind,
  rows,
  actions,
  onClose,
}: {
  id: string;
  kind: OrbitNode["kind"]["type"];
  rows: NodeDetail[];
  actions: ReactNode;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const { run, runs } = useOrbit();
  // O Terminal guarda o log na sessão ao vivo que o segura.
  const held = (kind === "terminal" && terminalRun(runs, id)) || run;
  const lines = sessionLog(held?.nodes[id]?.events, kind);
  useEffect(() => {
    const key = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [onClose]);
  return (
    <div
      role="dialog"
      aria-label={t("orbitSessionLog")}
      className="nodrag nowheel absolute top-[50px] right-[18px] z-[4] w-[380px] max-w-[calc(100%-36px)] overflow-hidden rounded-[14px] border border-tyba-text/[.12] bg-tyba-surface font-mono shadow-[0_18px_48px_rgba(0,0,0,0.6)]"
    >
      <div className="flex items-center justify-between border-b border-tyba-text/[.07] px-3.5 py-3">
        <span className="font-sans text-[13px] font-semibold text-tyba-text">{t("orbitSessionLog")}</span>
        {held?.number ? (
          <span className="text-[11px] text-tyba-text-faint">
            {t("orbitSessionLogRun", { number: held.number })}
          </span>
        ) : null}
      </div>
      <div className="max-h-[220px] overflow-y-auto py-1.5">
        {lines.length === 0 ? (
          <div className="px-3.5 py-1.5 text-[11.5px] text-tyba-text-faint">
            {t("orbitSessionLogEmpty")}
          </div>
        ) : (
          lines.map((l, i) => (
            <div
              key={i}
              className={`grid grid-cols-[44px_14px_1fr] gap-2 px-3.5 py-1.5 text-[11.5px] leading-[1.5] ${
                l.you ? "bg-tyba-text/[.04] text-tyba-text" : "text-tyba-text-muted"
              }`}
            >
              <span className="text-tyba-text-faint tabular-nums">{logClock(l.at)}</span>
              <span className={`mt-[5px] size-[7px] rounded-full ${LOG_DOT[l.tone]}`} />
              <span className="min-w-0 break-words">{t(l.key, l.params)}</span>
            </div>
          ))
        )}
      </div>
      {rows.length > 0 && (
        <div className="grid grid-cols-[auto_1fr_auto_1fr] gap-x-2.5 gap-y-1 border-t border-tyba-text/[.07] px-3.5 py-2.5 text-[11px]">
          {rows.map((d) => (
            <Fragment key={d.label}>
              <span className="text-tyba-text-faint">{d.label}</span>
              <span className="min-w-0 truncate text-tyba-text">{d.value || "—"}</span>
            </Fragment>
          ))}
        </div>
      )}
      {actions && (
        <div className="flex flex-wrap gap-2 border-t border-tyba-text/[.07] px-3.5 py-2.5">
          {actions}
        </div>
      )}
    </div>
  );
}

/**
 * Ícone do cabeçalho (quadro OrbitAcoesLog, A): redondo, sem fundo, com a
 * dica no hover. Apagado quando a ação não vale agora, com o motivo na dica.
 */
function HeaderButton({
  action,
  label,
  pressed,
  onClick,
  children,
}: {
  action: { enabled: boolean; hint: string };
  label: string;
  pressed?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      aria-label={label}
      aria-disabled={action.enabled ? undefined : true}
      aria-pressed={pressed}
      title={t(action.hint)}
      onClick={() => action.enabled && onClick()}
      className={`nodrag flex size-[26px] shrink-0 items-center justify-center rounded-full ${
        !action.enabled
          ? soonClass
          : pressed
            ? "bg-tyba-text/[.10] text-tyba-text"
            : "text-tyba-text-muted hover:bg-tyba-text/[.08] hover:text-tyba-text"
      }`}
    >
      {children}
    </button>
  );
}

/**
 * As ações do cabeçalho do nó (quadro OrbitAcoesLog, A) com as regras de
 * `headerActions`: o mesmo cálculo no cabeçalho do nó e na vista aberta.
 */
export function useNodeHeader(id: string, node: OrbitNode) {
  const { setFocusNode, stopNode, restartNode, closeTerminal, run, runs, live } = useOrbit();
  const session = shownSession(node.kind, run, runs, id, live);
  const controls = nodeControls(node.kind, run, id, live);
  const header = headerActions(node.kind.type, {
    session: session !== null,
    controls,
    terminalOpen: node.kind.type === "terminal" && terminalRun(runs, id) !== null,
  });
  return {
    controls,
    header,
    open: () => {
      if (header.open?.enabled) setFocusNode(id);
    },
    again: () => {
      if (header.again?.enabled) restartNode(id);
    },
    stop: () => {
      if (!header.stop?.enabled) return;
      if (node.kind.type === "terminal") closeTerminal(id);
      else stopNode(id);
    },
  };
}

/**
 * Os ícones do cabeçalho: ⤢ (só com `open`), ↻, ■, lixeira e ⋯ (o log).
 * Os mesmos no cabeçalho do nó e na vista aberta.
 */
export function NodeHeaderButtons({
  kind,
  header,
  open,
  again,
  stop,
  onDelete,
  logOpen,
  onLog,
}: {
  kind: OrbitNode["kind"]["type"];
  header: ReturnType<typeof useNodeHeader>["header"];
  /** Sem ele, sem ⤢ (a vista aberta já está aberta). */
  open?: () => void;
  again: () => void;
  stop: () => void;
  onDelete: () => void;
  logOpen: boolean;
  onLog: () => void;
}) {
  const { t } = useTranslation();
  return (
    <span className="flex shrink-0 items-center gap-0.5">
      {open && header.open && (
        <HeaderButton action={header.open} label={t("orbitOpen")} onClick={open}>
          <ArrowsOut size={14} />
        </HeaderButton>
      )}
      {header.again && (
        <HeaderButton
          action={header.again}
          label={t(header.again.rerun ? "orbitRerun" : "orbitRestart")}
          onClick={again}
        >
          <ArrowClockwise size={14} />
        </HeaderButton>
      )}
      {header.stop && (
        <HeaderButton
          action={header.stop}
          label={t(kind === "terminal" ? "orbitTerminalClose" : "orbitStopNode")}
          onClick={stop}
        >
          <Stop size={13} weight="fill" />
        </HeaderButton>
      )}
      <HeaderButton
        action={{ enabled: true, hint: "orbitDeleteNode" }}
        label={t("orbitDeleteNode")}
        onClick={onDelete}
      >
        <Trash size={14} />
      </HeaderButton>
      <HeaderButton
        action={{ enabled: true, hint: "orbitSessionLog" }}
        label={t("orbitSessionLog")}
        pressed={logOpen}
        onClick={onLog}
      >
        <DotsThree size={16} weight="bold" />
      </HeaderButton>
    </span>
  );
}

/**
 * O popover do ⋯ com as ações do rodapé (Trocar papel, Manter tudo, Apagar
 * dados do navegador): o mesmo no nó e na vista aberta.
 */
export function NodeSessionLog({
  id,
  node,
  rows,
  onClose,
  onClearData,
}: {
  id: string;
  node: OrbitNode;
  rows: NodeDetail[];
  onClose: () => void;
  /** Só no navegador nativo: pedir a confirmação de apagar os dados. */
  onClearData?: () => void;
}) {
  const { t } = useTranslation();
  const { keepCreated, run } = useOrbit();
  const agent = node.kind.type === "agent";
  // "Manter tudo" no ⋯ de quem criou: vale também depois do fim do run.
  const keepAll = runCreated(run).some((c) => !c.kept && c.createdBy === id);
  return (
    <SessionLog
      id={id}
      kind={node.kind.type}
      onClose={onClose}
      rows={rows}
      actions={
        (agent || keepAll || onClearData) && (
          <>
            {agent && (
              <button
                type="button"
                aria-disabled
                title={t("orbitSwapRoleSoon")}
                className={`${detailBtn} ${soonClass}`}
              >
                {t("orbitSwapRole")}
              </button>
            )}
            {keepAll && (
              <button
                type="button"
                title={t("orbitKeepAllHint")}
                onClick={() => keepCreated(null, id)}
                className={`${detailBtn} text-tyba-text hover:bg-tyba-text/[.12]`}
              >
                {t("orbitKeepAll")}
              </button>
            )}
            {onClearData && (
              <button
                type="button"
                onClick={onClearData}
                className={`${detailBtn} text-tyba-text hover:text-tyba-red`}
              >
                <Broom size={12} />
                {t("orbitBrowserClearData")}
              </button>
            )}
          </>
        )
      }
    />
  );
}

/**
 * Moldura comum dos nós (quadro OrbitCardsD, "ilha"): a cápsula do
 * cabeçalho flutua sobre a janela sem moldura. Na cápsula, o anel da marca
 * com o estado, o nome, o estado curto, a ação do nó e o ⋯ (a grade de
 * detalhes). Cápsula inteira âmbar quando o agente pede permissão, com
 * Permitir/Negar nela. Uma porta de saída na borda direita, na cor do que o
 * nó produz; o nó inteiro é alvo — ao arrastar uma ligação, o nó que aceita
 * acende e diz o tipo que ela vai ter.
 */
export function NodeFrame({
  id,
  node,
  selected,
  mark,
  markTone,
  extra,
  status,
  meta,
  details = [],
  stateRows = true,
  paper = false,
  inUse = false,
  designing = false,
  clearData,
  ring: ringOverride,
  children,
}: {
  id: string;
  node: OrbitNode;
  selected: boolean;
  mark: ReactNode;
  /** Cor do ícone (classe `text-*`). */
  markTone: string;
  /** Ação do nó na cápsula (▶ Rodar, a porta no ar). */
  extra?: ReactNode;
  /** Toma o lugar do estado do nó na cápsula (subagentes trabalhando). */
  status?: ReactNode;
  /** Rodapé discreto: pasta, porta, comando. */
  meta?: ReactNode;
  /** Grade do ⋯, além do estado e do tempo. */
  details?: NodeDetail[];
  /** A grade ganha o estado e o tempo no fim; o agente põe o tempo na ordem do quadro. */
  stateRows?: boolean;
  /** Nota: tom de papel. */
  paper?: boolean;
  /** O dono está usando a página do navegador: cápsula e janela em ciano. */
  inUse?: boolean;
  /** Design Mode (B7): o navegador marcando, contorno inteiro ciano. */
  designing?: boolean;
  /** Navegador nativo: "Apagar dados do navegador" no ⋯, confirmado na cápsula. */
  clearData?: () => void;
  /** Toma o lugar do anel do estado (o Terminal aberto: verde cheio, sem girar). */
  ring?: FrameRing;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const {
    integrations,
    keepCreated,
    restartNode,
    graph,
    run,
    createdIds,
    createdBy,
    approvals,
    drafts,
  } = useOrbit();
  const nodeRun = run?.nodes[id];
  // Criado por outro agente no run à vista: contorno tracejado violeta e
  // "criado pelo X". Enquanto efêmero, sem editar nem ligar, e "Manter";
  // a lixeira descarta (some da vista do run).
  const creator = createdBy.get(id);
  const created = creator !== undefined;
  // Mantido, o nó é do dono: o rodapé perde o selo (a origem fica no ⋯).
  const badge = creatorBadge(run, id);
  const locked = createdIds.has(id);
  // O mantido no run em que nasceu ainda não cria (o core recusa até a
  // próxima ▶): sem a porta de orquestrador.
  const orchestrates = !created && !createdInOpenRun(run, id) && isOrchestrator(node.kind);
  // Os ícones do cabeçalho (quadro OrbitAcoesLog, A).
  const actions = useNodeHeader(id, node);
  const { controls, header } = actions;
  const again = controls.restart || controls.rerun;
  const request = approvals.get(id) ?? null;
  // O agente espera o dono no prompt dele: contorno âmbar e o chip; o
  // pedido do gate (Permitir/Negar) tem a cápsula inteira e vem antes.
  const waiting = request === null ? waitingYouOf(nodeRun) : null;
  // O Terminal aberto tem anel próprio, menos quando o agente digitado nele
  // espera o dono.
  const ring =
    request === null && ringOverride && !waiting
      ? ringOverride
      : ringState(nodeRun, request !== null, run?.settled);
  const failed = ring === "failed";
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState(false);
  const del = useContext(NodeDeleteContext);
  const deleting = del.asking === id;
  // Confirmar "Apagar dados do navegador": o mesmo jeito do apagar nó.
  const [clearing, setClearing] = useState(false);
  const asking = deleting || clearing;
  // Arrastando e redimensionando (quadro OrbitManuseio 2 e 3): só mudam no
  // começo e no fim do gesto; o tamanho da cápsula "L × A", a cada passo.
  const dragging = useStore((s) => s.nodeLookup.get(id)?.dragging === true);
  const resizeSize = useStore((s) => {
    const n = s.nodeLookup.get(id);
    return n?.resizing ? sizeLabel(n.measured.width ?? 0, n.measured.height ?? 0) : null;
  });
  const resizing = resizeSize !== null;
  const updateInternals = useUpdateNodeInternals();

  const outputs = produces(node.kind, integrations);
  const takesInput = !locked && accepts(node.kind, integrations).length > 0;

  // Arrastando uma ligação: este nó aceita? Então acende com o tipo que ela
  // vai ter (o mesmo cálculo do soltar).
  const from = useConnection((c) => (c.inProgress ? c.fromNode.id : null));
  const dropKind = useMemo(() => {
    if (!from || from === id || !takesInput || createdIds.has(from)) return null;
    const pick = pickConnection(graph.nodes, graph.edges, integrations, from, id);
    return "kind" in pick ? pick.kind : null;
  }, [from, id, takesInput, createdIds, graph, integrations]);

  // Porta nova (o nó passou a produzir/aceitar, o agente deixou de ser criado)
  // só existe para o xyflow depois de medida de novo.
  const handleKey = `${outputs[0] ?? ""}|${takesInput}|${orchestrates}`;
  useEffect(() => {
    updateInternals(id);
  }, [id, handleKey, updateInternals]);

  const creatorTitle = badge ? graph.nodes.find((n) => n.id === badge)?.title : undefined;
  const fail = failureFooter(node.kind, nodeRun);
  const failure = fail
    ? [
        fail.exitCode !== null ? t("orbitExitCode", { code: fail.exitCode }) : "",
        fail.reason,
      ]
        .filter(Boolean)
        .join(" · ")
    : "";
  const capsule = request
    ? "border-tyba-amber bg-tyba-amber text-tyba-text-inverse"
    : `${
        asking
          ? "border-tyba-red/70"
          : dragging || editing
            ? "border-tyba-violet/60"
            : waiting
              ? "border-tyba-amber/55"
              : created
              ? "border-dashed border-tyba-violet/80"
              : failed
                ? "border-tyba-red/60"
                : inUse || designing
                  ? "border-tyba-cyan/60"
                  : "border-[var(--tyba-line)] group-hover:border-[color-mix(in_srgb,var(--tyba-text)_18%,transparent)]"
      } bg-[var(--tyba-glass-section)] backdrop-blur-[28px] backdrop-saturate-150`;
  const win = dropKind
    ? "border-tyba-violet shadow-[0_0_0_4px_color-mix(in_srgb,var(--tyba-violet)_22%,transparent)]"
    : asking
      ? "border-tyba-red/35"
      : designing
        ? // Design Mode (B7): contorno inteiro ciano, por cima da seleção.
          "border-tyba-cyan/75 shadow-[0_0_0_0.5px_color-mix(in_srgb,var(--tyba-cyan)_75%,transparent),var(--tyba-shadow-md)]"
        : dragging
        ? "border-tyba-border shadow-[0_30px_70px_rgba(0,0,0,0.75)]"
        : selected || resizing
          ? "border-[var(--tyba-primary)] shadow-[0_0_0_0.5px_var(--tyba-primary),var(--tyba-shadow-md)]"
          : request || waiting
            ? "border-tyba-amber-fill shadow-[0_0_0_0.5px_var(--tyba-amber-fill),var(--tyba-shadow-md)]"
              : created
              ? "border-dashed border-tyba-violet/50"
              : failed
                ? "border-tyba-red/35"
                : inUse
                  ? "border-tyba-cyan/50"
                  : "border-[var(--tyba-line)] shadow-[var(--tyba-shadow-sm)] group-hover:border-tyba-text/[.16]";

  return (
    <div
      className={`group relative flex h-full w-full flex-col pt-[22px] font-mono text-tyba-text ${
        dragging ? "rotate-[-0.6deg]" : ""
      }`}
    >
      <FrameResize showGrip={selected || resizing} resizing={resizing} />
      {/* A entrada existe sempre: as ligações dos criados (url, a tracejada
          do orquestrador) chegam nela mesmo onde o dono não liga nada. */}
      <Handle
        type="target"
        id={NEW_IN_HANDLE}
        position={Position.Left}
        isConnectable={takesInput}
        isConnectableStart={false}
        style={inStyle}
      />
      {outputs.length > 0 && (
        <Handle
          type="source"
          id={OUT_HANDLE}
          position={Position.Right}
          isConnectable={!locked}
          title={t("orbitOutPort", {
            kinds: outputs.map((k) => t(`orbitEdge_${k}`)).join(", "),
          })}
          style={portStyle(EDGE_COLOR[outputs[0]])}
        />
      )}
      {/* A cápsula inteira arrasta (menos os botões); o corpo é para usar. */}
      <div
        className={`absolute top-0 right-3 left-3 z-[1] flex h-11 items-center gap-2 rounded-full border px-1.5 ${
          dragging
            ? "cursor-grabbing shadow-[0_22px_50px_rgba(0,0,0,0.7)]"
            : "cursor-grab [box-shadow:var(--tyba-plate-shadow,var(--tyba-edge),var(--tyba-shadow-lg))]"
        } ${capsule}`}
        title={request ? request.command : undefined}
        onDoubleClick={(e) => {
          // Duplo clique no cabeçalho abre (o mesmo do ⤢); nos botões, não.
          if (request || asking || (e.target as Element).closest("button, input")) return;
          actions.open();
        }}
      >
        <NodeRing
          state={asking ? "failed" : inUse && !request ? "user" : ring}
          tone={asking ? "text-tyba-red" : markTone}
        >
          {mark}
        </NodeRing>
        {request ? (
          <span className="min-w-0 flex-1 truncate font-sans text-[14px] font-semibold">
            {t("orbitNeedsYou", { title: node.title })}
          </span>
        ) : asking ? (
          <span className="min-w-0 flex-1 truncate font-sans text-[14px] font-semibold">
            {deleting
              ? t("orbitStopAndDelete", { title: node.title })
              : t("orbitBrowserClearDataAsk", { title: node.title })}
          </span>
        ) : (
          <>
            <CapsuleTitle
              id={id}
              title={node.title}
              locked={locked}
              editing={editing}
              setEditing={setEditing}
            />
            {drafts.has(id) && <DraftPill />}
          </>
        )}
        {request ? (
          <ApprovalButtons request={request} />
        ) : asking ? (
          <>
            <button
              type="button"
              onClick={() => {
                if (deleting) {
                  del.confirm(id);
                } else {
                  setClearing(false);
                  clearData?.();
                }
              }}
              className={`${capsuleBtn} bg-tyba-red text-tyba-text-inverse`}
            >
              {t("orbitDeleteConfirm")}
            </button>
            <button
              type="button"
              onClick={deleting ? del.cancel : () => setClearing(false)}
              className={`${capsuleBtn} bg-tyba-text/[.08] text-tyba-text`}
            >
              {t("orbitDeleteCancel")}
            </button>
          </>
        ) : (
          <>
            {waiting ? (
              <WaitingYouChip waiting={waiting} />
            ) : (
              (status ?? (nodeRun && <CapsuleStatus nodeId={id} nodeRun={nodeRun} />))
            )}
            {nodeRun?.stale && again && (
              <button
                type="button"
                title={t(staleHintKey(nodeRun.staleReason))}
                onClick={() => restartNode(id)}
                className="nodrag shrink-0 truncate text-[11.5px] text-tyba-amber hover:underline"
              >
                {t("orbitStale")}
              </button>
            )}
            {extra}
            {!dragging && (
              <>
                <span aria-hidden className="h-4 w-px shrink-0 bg-tyba-text/10" />
                <NodeHeaderButtons
                  kind={node.kind.type}
                  header={header}
                  open={actions.open}
                  again={actions.again}
                  stop={actions.stop}
                  onDelete={() => {
                    setOpen(false);
                    setClearing(false);
                    del.request(id);
                  }}
                  logOpen={open}
                  onLog={() => setOpen((v) => !v)}
                />
              </>
            )}
          </>
        )}
      </div>
      <div
        className={`nodrag relative flex min-h-0 flex-1 flex-col overflow-hidden rounded-[14px] border pt-[26px] ${
          paper
            ? "bg-[color-mix(in_srgb,var(--tyba-violet)_4%,var(--tyba-surface))]"
            : "bg-tyba-surface"
        } ${win}`}
      >
        {children}
        {asking ? (
          <div className="shrink-0 truncate px-3.5 pt-1 pb-2 text-[11px] text-tyba-red">
            {deleting ? t("orbitStopsBeforeLeaving") : t("orbitBrowserClearDataHint")}
          </div>
        ) : request ? (
          <ApprovalFooter node={node} request={request} />
        ) : waiting?.reason === "permission" ? (
          <div className="shrink-0 truncate px-3.5 pt-1 pb-2 text-[11px] text-tyba-text-faint">
            {t("orbitWaitingYouHint")}
          </div>
        ) : (
          (fail || badge || meta) && (
            <div
              className={`shrink-0 truncate px-3.5 pt-1 pb-2 text-[11px] ${
                fail ? "text-tyba-red" : badge ? "text-tyba-violet" : "text-tyba-text-faint"
              }`}
            >
              {fail ? (
                <>
                  {failure}
                  {fail.log && (
                    <>
                      {failure && " · "}
                      <span
                        role="button"
                        aria-disabled="true"
                        title={t("orbitFullLogSoon")}
                        className="nodrag cursor-not-allowed text-tyba-text-muted"
                      >
                        {t("orbitFullLog")}
                      </span>
                    </>
                  )}
                </>
              ) : badge ? (
                <>
                  {t("orbitCreatedByNode", { node: creatorTitle ?? t("orbitAnotherAgent") })}
                  {locked && (
                    <>
                      {" · "}
                      <button
                        type="button"
                        title={t("orbitKeepHint")}
                        onClick={() => keepCreated(id)}
                        className="nodrag text-tyba-text hover:underline"
                      >
                        {t("orbitKeep")}
                      </button>
                    </>
                  )}
                </>
              ) : (
                meta
              )}
            </div>
          )
        )}
        {dropKind && (
          <div className="pointer-events-none absolute inset-0 flex items-center justify-center bg-[color-mix(in_srgb,var(--tyba-violet)_10%,transparent)]">
            <span className="rounded-full border border-tyba-violet/60 bg-tyba-surface px-3 py-1 text-[12px] text-tyba-text shadow-[var(--tyba-shadow-md)]">
              {t("orbitDropHere", { kind: t(`orbitEdge_${dropKind}`) })}
            </span>
          </div>
        )}
      </div>
      {open && (
        <NodeSessionLog
          id={id}
          node={node}
          onClose={() => setOpen(false)}
          rows={[
            ...details,
            ...(nodeRun && stateRows
              ? [
                  {
                    label: t("orbitDetailState"),
                    value: t(`orbitStatus_${nodeRun.status}`),
                  },
                  ...(nodeRun.startedAt !== null
                    ? [{ label: t("orbitDetailTime"), value: <Elapsed nodeRun={nodeRun} /> }]
                    : []),
                ]
              : []),
          ]}
          onClearData={
            clearData &&
            (() => {
              setOpen(false);
              setClearing(true);
            })
          }
        />
      )}
      {resizeSize && (
        <span className="pointer-events-none absolute right-[26px] -bottom-[26px] z-[2] rounded-full border border-tyba-violet/50 bg-tyba-surface px-[9px] py-0.5 text-[11px] whitespace-nowrap text-tyba-violet">
          {resizeSize}
        </span>
      )}
    </div>
  );
}

/** Área de texto no estilo do terminal do nó (o terminal real é o `NodeTerminal`). */
export const termClass =
  "nodrag nowheel min-h-0 w-full flex-1 resize-none bg-tyba-sunken px-3.5 py-2.5 font-mono text-[11.5px] leading-[17px] text-tyba-text-muted outline-none placeholder:text-tyba-text-ghost";

export const fieldClass =
  "nodrag h-6 min-w-0 rounded-[4px] border border-tyba-border bg-tyba-text/[.02] px-1.5 font-mono text-[11px] text-tyba-text outline-none focus:border-tyba-border-strong";

/**
 * A pasta onde o nó roda, encurtada. Clicar abre o seletor de pasta; a
 * escolhida vira a pasta do nó e a última usada (onde o próximo nó nasce).
 */
export function NodeDir({ id, kind }: { id: string; kind: OrbitNode["kind"] }) {
  const { t } = useTranslation();
  const { updateNode, graphDir } = useCanvasActions();
  const dir = nodeDir(kind, graphDir);
  if (dir === null) return null;
  const pick = async () => {
    const chosen = await openDialog({
      directory: true,
      multiple: false,
      defaultPath: dir || undefined,
      title: t("orbitNodeDirPick"),
    }).catch(() => null);
    if (typeof chosen !== "string") return;
    rememberDir(chosen);
    updateNode(id, (n) => ("dir" in n.kind ? { ...n, kind: { ...n.kind, dir: chosen } } : n));
  };
  return (
    <button
      type="button"
      onClick={() => void pick()}
      title={dir ? t("orbitNodeDirTitle", { dir }) : t("orbitNodeDirPick")}
      aria-label={t("orbitNodeDirPick")}
      className={`nodrag inline-flex max-w-[45%] shrink-0 items-center gap-1 rounded-[4px] px-1 text-[11px] leading-[20px] hover:bg-tyba-raised hover:text-tyba-text ${
        dir ? "text-tyba-text-faint" : "text-tyba-amber"
      }`}
    >
      <FolderSimple size={12} className="shrink-0" />
      <span className="truncate">{dir ? shortDir(dir) : t("orbitNodeDirNone")}</span>
    </button>
  );
}
