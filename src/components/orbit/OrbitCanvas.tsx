import {
  Fragment,
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type Dispatch,
  type MouseEvent as ReactMouseEvent,
  type SetStateAction,
} from "react";
import { useTranslation } from "react-i18next";
import { CaretDown, Check, Copy, Stack, Trash, UsersThree, Warning } from "@phosphor-icons/react";
import {
  Background,
  BackgroundVariant,
  BaseEdge,
  EdgeLabelRenderer,
  MiniMap,
  Panel,
  ReactFlow,
  ViewportPortal,
  applyEdgeChanges,
  applyNodeChanges,
  getBezierPath,
  useNodesInitialized,
  useReactFlow,
  useStore,
  type FinalConnectionState,
  type Connection,
  type Edge,
  type EdgeChange,
  type EdgeProps,
  type NodeChange,
} from "@xyflow/react";
import "@xyflow/react/dist/base.css";
import { toastError } from "@/lib/toast";
import { guardDesignExit } from "@/lib/orbitDesign";
import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";
import { clipBounds, copyNodes, pasteClip, type Clip } from "@/lib/graphClipboard";
import { bundleEdges, unbundleEdgeChanges, type BundledEdgeData } from "@/lib/edgeBundle";
import { canvasKey, enterTerminal, keyOwnedElsewhere } from "@/lib/graphKeys";
import {
  freeSpot,
  minimapTone,
  nodeRect,
  outsideView,
  rightOf,
} from "@/lib/graphLayout";
import { paletteEntries, recentDirs, type PaletteEntry, type PaletteItem } from "@/lib/graphPalette";
import type { Template } from "@/lib/orbitTemplate";
import { listSnippets, type Snippet } from "@/lib/ipc";
import { ringState, visibleCardApprovalIds, waitingYouOf } from "@/lib/orbitCard";
import { SNAP_PX, deletePlan, snapToGuides, type Guide } from "@/lib/orbitHandling";
import { canvasOrder, followWire, jumpKey, type JumpKey } from "@/lib/orbitJump";
import { IS_MAC } from "@/lib/platform";
import { getTerm } from "@/lib/termRegistry";
import {
  SUBAGENT_HANDLE,
  SUB_H,
  SUB_COLS,
  SUB_GAP,
  SUB_ROUNDS_H,
  SUB_W,
  blockOrigins,
  blockSize,
  groupRounds,
  isSubagentNodeId,
  pillPosition,
  roundsAt,
  subagentKey,
  subagentNodeId,
  subagentRoundsNodeId,
  type BlockOffsets,
} from "@/lib/orbitSubagents";

import { Kbd, Shortcut } from "@/components/ui/kbd";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  NEW_IN_HANDLE,
  OUT_HANDLE,
  edgeDetail,
  edgeHasValue,
  edgeKindChoices,
  createdFlow,
  ephemeralCreated,
  lastDir,
  newNode,
  pickConnection,
  shownSession,
  nodeUnderPointer,
  produces,
  rememberDir,
  routeNodeChanges,
  runStopNode,
  runDiscardNode,
  type EdgeKind,
  type FlowEdgeData,
  type Integration,
  type OrbitEdge,
  type OrbitGroup,
  type OrbitNode,
} from "@/lib/orbit";
import {
  GROUP_W,
  MAX_GROUP_MEMBERS,
  dropTargetAt,
  groupAnchor,
  groupConnection,
  groupEdgeChoices,
  groupHeight,
  groupRect,
  groupSelection,
  memberIds,
  moveMembers,
  nextWaitingTarget,
  shownEdgeEnds,
} from "@/lib/orbitGroups";
import { talkQueued } from "@/lib/orbitTalk";
import { keepIfSame } from "@/lib/stableItems";
import { AgentNode } from "./nodes/AgentNode";
import {
  GroupActionsContext,
  GroupNode,
  type GroupActions,
  type GroupFlowNode,
} from "./nodes/GroupNode";
import { BrowserNode } from "./nodes/BrowserNode";
import { IntegrationNode } from "./nodes/IntegrationNode";
import {
  EDGE_COLOR,
  NodeDeleteContext,
  useOrbit,
  type NodeDelete,
  type OrbitFlowNode,
} from "./nodes/NodeFrame";
import { NodeFocus } from "./nodes/NodeFocus";
import { NodePalette, PALETTE_H, PALETTE_W } from "./NodePalette";
import { OrbitToolbar } from "./OrbitToolbar";
import { NODE_TOOL_ENTRY, linkPair, talkTarget, toolKey, type OrbitTool, type PointerTool } from "./toolbar";
import { NoteNode } from "./nodes/NoteNode";
import { ProcessNode } from "./nodes/ProcessNode";
import { ServiceNode } from "./nodes/ServiceNode";
import { useTerminalPane } from "@/components/TerminalPaneHost";
import { TerminalNode } from "./nodes/TerminalNode";
import {
  SubagentNode,
  SubagentRoundsNode,
  type SubagentFlowNode,
  type SubagentRoundsFlowNode,
} from "./nodes/SubagentNode";

export type OrbitFlowEdge = Edge<FlowEdgeData>;

/** O que o canvas desenha: os nós do grafo, os grupos e os filhos efêmeros dos subagentes. */
type CanvasNode = OrbitFlowNode | GroupFlowNode | SubagentFlowNode | SubagentRoundsFlowNode;

const nodeTypes = {
  agent: AgentNode,
  process: ProcessNode,
  note: NoteNode,
  integration: IntegrationNode,
  browser: BrowserNode,
  service: ServiceNode,
  terminal: TerminalNode,
  subagent: SubagentNode,
  subagentRounds: SubagentRoundsNode,
  orbitGroup: GroupNode,
};

/**
 * B3: o que a ligação precisa saber dos grupos — os membros de cada um (o
 * tracejado espera todos; a etiqueta diz "contexto · 4") e quais ligações
 * são mesmo do grupo (a própria do membro também sai do card, sem o número).
 */
const GroupEdgesContext = createContext<{
  members: ReadonlyMap<string, readonly string[]>;
  groupEdges: ReadonlySet<string>;
}>({ members: new Map(), groupEdges: new Set() });

const SUB_EDGE_STYLE = {
  stroke: "var(--tyba-violet)",
  strokeWidth: 1.4,
  strokeDasharray: "4 4",
};

const EPHEMERAL = {
  draggable: false,
  selectable: false,
  connectable: false,
  deletable: false,
  focusable: false,
} as const;

/**
 * Pílula de subagente: arrasta (nos-8), com a posição na vista dela; não se
 * seleciona, liga nem apaga — é do claude, não do grafo.
 */
const SUBAGENT = { ...EPHEMERAL, draggable: true } as const;

/**
 * Nó criado pelo orquestrador: responde como qualquer nó (clicar, digitar no
 * terminal, arrastar, redimensionar, selecionar) — com o EPHEMERAL o xyflow
 * punha `pointer-events: none` nele e nada funcionava. Só não se liga: ele é
 * do run, não do grafo, até "Manter no grafo". Apagar (lixeira ou Delete)
 * descarta: some da vista do run (`onBeforeDelete`).
 */
const CREATED = { connectable: false } as const;

/** Onde o dono deixou cada criado no canvas (fora do grafo salvo). */
export type CreatedView = Record<
  string,
  {
    position: { x: number; y: number };
    width?: number;
    height?: number;
    selected?: boolean;
    /** No meio do gesto (a sombra do arrasto, a cápsula "L × A"). */
    dragging?: boolean;
    resizing?: boolean;
  }
>;

/** O que a etiqueta da ligação faz: trocar o tipo e remover (só ligação do grafo). */
interface EdgeActions {
  /** Tipos para os quais a ligação pode ir; vazio = não é do grafo (sem menu). */
  choices: (edgeId: string) => EdgeKind[];
  retype: (edgeId: string, kind: EdgeKind) => void;
  remove: (edgeId: string) => void;
}

const EdgeActionsContext = createContext<EdgeActions>({
  choices: () => [],
  retype: () => {},
  remove: () => {},
});

/**
 * Ligação com a etiqueta do tipo no meio (quadro OrbitCanvasLiso:
 * "contexto ▾"). A etiqueta é menu: troca o tipo entre os que o par aceita e
 * remove a ligação — o tipo calculado ao ligar nunca fica preso. Várias
 * ligações do mesmo par (grafo de antes da porta única) chegam juntas
 * (`bundleEdges`): uma curva só, "contexto + diff", cada tipo com o seu menu.
 */
function OrbitEdgeView({
  id,
  source,
  target,
  sourceX,
  sourceY,
  targetX,
  targetY,
  sourcePosition,
  targetPosition,
  data,
  selected,
}: EdgeProps<Edge<BundledEdgeData>>) {
  const { t } = useTranslation();
  const [path, labelX, labelY] = getBezierPath({
    sourceX,
    sourceY,
    targetX,
    targetY,
    sourcePosition,
    targetPosition,
  });
  const { run } = useOrbit();
  const grouped = useContext(GroupEdgesContext);
  const members = data ? (data.bundle ?? [{ id, kind: data.kind }]) : [];
  // Juntas, a curva leva a cor neutra; cada tipo tem a sua na etiqueta.
  const kind = members.length === 1 ? members[0].kind : undefined;
  const sourceRun = run?.nodes[source];
  // B3: a saída do grupo tem valor quando todos os membros têm.
  const ofGroup = grouped.members.get(source);
  // Quadro: tracejado enquanto o valor não saiu nesta execução.
  const pending = ofGroup
    ? ofGroup.some((m) => run?.nodes[m] !== undefined) &&
      members.some((e) => ofGroup.some((m) => !(run && edgeHasValue({ from: m, kind: e.kind }, run))))
    : sourceRun !== undefined &&
      members.some((m) => !(run && edgeHasValue({ from: source, kind: m.kind }, run)));
  return (
    <>
      <BaseEdge
        id={id}
        path={path}
        style={{
          stroke: selected
            ? "var(--tyba-primary)"
            : kind === "context"
              ? "color-mix(in srgb, var(--tyba-violet) 70%, transparent)"
              : kind === "url" ||
                  kind === "plan" ||
                  kind === "control" ||
                  kind === "talk" ||
                  kind === "memory"
                ? EDGE_COLOR[kind]
                : "color-mix(in srgb, var(--tyba-text) 30%, transparent)",
          strokeWidth: selected ? 2 : 1.5,
          strokeDasharray: pending ? "3 6" : undefined,
        }}
      />
      {members.length > 0 && (
        <EdgeLabelRenderer>
          <div
            className="nodrag nopan pointer-events-auto absolute flex flex-col items-start gap-0.5 font-mono whitespace-nowrap"
            style={{ transform: `translate(-50%, -50%) translate(${labelX}px, ${labelY}px)` }}
          >
            <span className="flex items-center gap-1">
              {members.map((m, i) => (
                <Fragment key={m.id}>
                  {i > 0 && <span className="text-[11px] text-tyba-text-faint">+</span>}
                  <EdgeLabel
                    id={m.id}
                    kind={m.kind}
                    color={EDGE_COLOR[m.kind]}
                    count={grouped.groupEdges.has(m.id) ? ofGroup?.length : undefined}
                  />
                </Fragment>
              ))}
            </span>
            {members.map((m) => {
              // Conversa: a fila do par (quadro: "1 mensagem na fila").
              const queued = m.kind === "talk" ? talkQueued({ from: source, to: target }, run) : 0;
              const detail =
                queued > 0
                  ? { key: "orbitTalkQueued", params: { count: queued } }
                  : edgeDetail(m.kind, sourceRun);
              return (
                detail && (
                  <span
                    key={m.id}
                    className="rounded-[4px] bg-tyba-bg/80 px-1 text-[10.5px] text-tyba-text-faint"
                  >
                    {t(detail.key, detail.params)}
                  </span>
                )
              );
            })}
          </div>
        </EdgeLabelRenderer>
      )}
    </>
  );
}

/** "contexto ▾": o tipo da ligação e o menu para trocar ou remover. */
function EdgeLabel({
  id,
  kind,
  color,
  count,
}: {
  id: string;
  kind: EdgeKind;
  color: string;
  /** B3 (G3): a saída do grupo diz quantos o destino espera ("contexto · 4"). */
  count?: number;
}) {
  const { t } = useTranslation();
  const { choices, retype, remove } = useContext(EdgeActionsContext);
  const options = choices(id);
  const pill = (
    <>
      <i className="size-1.5 rounded-full" style={{ background: color }} />
      {t(`orbitEdge_${kind}`)}
      {count !== undefined && <span className="text-tyba-text-faint">· {count}</span>}
      {kind === "context" && (
        <span className="rounded-[4px] border border-tyba-cyan/35 px-1 text-[10px] leading-[14px] text-tyba-cyan">
          {t("orbitRedacted")}
        </span>
      )}
    </>
  );
  // Quadro Orbit: pílula branca de fio fino; a cor do tipo fica no ponto.
  const pillClass =
    "flex items-center gap-1.5 rounded-full border border-[var(--tyba-line)] bg-tyba-surface px-2 font-sans text-[11px] leading-[18px] font-semibold text-tyba-text-muted";
  if (options.length === 0) {
    return (
      <span className={pillClass}>{pill}</span>
    );
  }
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          aria-label={t("orbitEdgeMenu", { kind: t(`orbitEdge_${kind}`) })}
          className={`${pillClass} hover:bg-tyba-overlay`}
        >
          {pill}
          <CaretDown size={9} weight="bold" className="text-tyba-text-faint" />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="center" className="w-48">
        <DropdownMenuLabel className="text-[11px] font-normal text-tyba-text-faint">
          {t("orbitEdgeKind")}
        </DropdownMenuLabel>
        {options.map((k) => (
          <DropdownMenuItem
            key={k}
            className="text-xs"
            onSelect={() => k !== kind && retype(id, k)}
          >
            <i className="size-1.5 rounded-full" style={{ background: EDGE_COLOR[k] }} />
            <span className="flex-1">{t(`orbitEdge_${k}`)}</span>
            {k === kind && <Check size={12} />}
          </DropdownMenuItem>
        ))}
        <DropdownMenuSeparator />
        <DropdownMenuItem className="text-xs text-tyba-red" onSelect={() => remove(id)}>
          <Trash size={12} />
          {t("orbitEdgeRemove")}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

const edgeTypes = { orbit: OrbitEdgeView };

/** Onde a paleta abriu: o canto dela no canvas, o ponto no grafo e de onde veio. */
interface PaletteAt {
  /** Canto da paleta, em px dentro do canvas. */
  screen: { x: number; y: number };
  /** O ponto no grafo onde o nó nasce. */
  flow: { x: number; y: number };
  /** Ligação solta no vazio: o nó de origem (o novo nasce ligado nele). */
  from: string | null;
  /** ⌘K ou "/": o nó novo nasce perto do selecionado, se houver. */
  near: boolean;
}

/** O nó do canvas para um nó do modelo. */
const flowNodeOf = (node: OrbitNode, selected: boolean): OrbitFlowNode => ({
  id: node.id,
  type: node.kind.type,
  position: node.position,
  width: node.size.w,
  height: node.size.h,
  selected,
  data: { node },
});

const modKey = IS_MAC ? "⌘" : "Ctrl+";

/**
 * O canvas do grafo. Nós e ligações vêm da tela (estado controlado); aqui
 * mora o que é do xyflow: arrastar, redimensionar, ligar e apagar. O front só
 * OFERECE ligação válida — quem decide é o `orbit_save_graph` no core.
 * Nó novo nasce pela paleta (duplo clique, ⌘K, "/" ou ligação solta no
 * vazio), sempre num espaço livre.
 */

/** Enquadrar o grafo (ao abrir e no "Ajustar"): o quadro Orbit mostra o grafo
 *  a 116%, então o enquadramento pode passar de 100% até aí. Em cima, o
 *  respiro da barra do grafo, que flutua sobre o canvas. */
const FIT_VIEW = {
  padding: { top: "76px", bottom: "24px", x: "5%" },
  maxZoom: 1.16,
} as const;

export function OrbitCanvas({
  nodes,
  edges,
  setNodes,
  setEdges,
  integrations,
  minimap,
  onOverflow,
  createdView,
  setCreatedView,
  onUndo,
  onRedo,
  onRemoved,
  error,
  newDir,
  foreground,
  onCardApprovals,
  onAddTerminal,
  templates,
  onApplyTemplate,
  onSaveTemplate,
  groups,
  selectedGroups,
  setSelectedGroups,
  groupActions,
  onGroup,
  onAddToGroup,
}: {
  nodes: OrbitFlowNode[];
  edges: OrbitFlowEdge[];
  setNodes: Dispatch<SetStateAction<OrbitFlowNode[]>>;
  setEdges: Dispatch<SetStateAction<OrbitFlowEdge[]>>;
  integrations: readonly Integration[];
  /** Minimapa: ligado/desligado pelo dono, ou `null` = sozinho (liga quando o grafo passa da tela). */
  minimap: boolean | null;
  /** Algum nó saiu da área visível (o minimapa automático segue isto). */
  onOverflow: (overflow: boolean) => void;
  /** Onde o dono deixou cada criado (vale enquanto o run está à vista). */
  createdView: CreatedView;
  setCreatedView: Dispatch<SetStateAction<CreatedView>>;
  onUndo: () => void;
  onRedo: () => void;
  /** Nós do grafo apagados agora (o aviso "Nota “X” apagada · Desfazer"). */
  onRemoved: (removed: readonly OrbitNode[]) => void;
  error: string | null;
  /** Pasta onde o nó novo nasce (a última usada, ou a home). */
  newDir: string;
  /** Nada da tela cobre o canvas (Serviços, Integrações, importar). */
  foreground: boolean;
  /** Os pedidos que uma cápsula mostra na tela agora: saem do toast. */
  onCardApprovals: (ids: ReadonlySet<number>) => void;
  /** Terminal da paleta: a tela pergunta a pasta e cria o nó ali, já aberto. */
  onAddTerminal: (position: { x: number; y: number }) => void;
  /** B4: os moldes desta máquina (grupo Moldes da paleta). */
  templates: readonly Template[];
  /** Aplica o molde com o canto de cima à esquerda em `at` (no grafo). */
  onApplyTemplate: (templateId: string, at: { x: number; y: number }) => void;
  /** Salvar como molde (o clique direito): os nós selecionados. */
  onSaveTemplate: () => void;
  /** B3: os grupos do grafo (um card por grupo; os membros não aparecem soltos). */
  groups: readonly OrbitGroup[];
  /** Os grupos selecionados no canvas (estado de tela; o grupo não é nó do modelo). */
  selectedGroups: ReadonlySet<string>;
  setSelectedGroups: Dispatch<SetStateAction<ReadonlySet<string>>>;
  groupActions: GroupActions;
  /** Agrupar (⌘G, a placa, soltar um Agente em outro): o primeiro dá o lugar. */
  onGroup: (nodeIds: string[]) => void;
  /** Soltar um Agente em cima de um grupo que já existe. */
  onAddToGroup: (groupId: string, nodeId: string) => void;
}) {
  const paneHost = useTerminalPane();
  const { t } = useTranslation();
  const { screenToFlowPosition, zoomTo, fitView, setCenter, deleteElements } = useReactFlow();
  const wrapper = useRef<HTMLDivElement>(null);
  const byId = useMemo(() => new Map(integrations.map((i) => [i.id, i])), [integrations]);
  const { subagents, focusNode, setFocusNode, run, runs, live, approvals, createdIds } = useOrbit();

  // B3: os membros saem do canvas e cada grupo vira um card no canto deles.
  const members = useMemo(() => memberIds(groups), [groups]);
  const visible = useMemo(
    () => (members.size > 0 ? nodes.filter((n) => !members.has(n.id)) : nodes),
    [nodes, members],
  );
  const groupNodes = useMemo<GroupFlowNode[]>(
    () =>
      groups.flatMap((g) => {
        const at = groupAnchor(g, nodes);
        if (!at) return [];
        const flows = g.members.flatMap((m) => {
          const n = nodes.find((x) => x.id === m);
          return n ? [n] : [];
        });
        const h = groupHeight(flows.length);
        return [
          {
            id: g.id,
            type: "orbitGroup" as const,
            position: at,
            width: GROUP_W,
            height: h,
            measured: { width: GROUP_W, height: h },
            selected: selectedGroups.has(g.id),
            dragging: flows.some((n) => n.dragging),
            deletable: false,
            data: { group: g, members: flows.map((n) => n.data.node) },
          },
        ];
      }),
    [groups, nodes, selectedGroups],
  );
  const groupsRef = useRef(groups);
  groupsRef.current = groups;
  const membersRef = useRef(members);
  membersRef.current = members;

  // Nó no modo foco: só enquanto tem sessão viva. Sem ela (o processo acabou,
  // o nó sumiu, trocou o grafo) o foco fecha, para não reabrir sozinho depois.
  const focused = useMemo(() => {
    const flow = focusNode
      ? (nodes.find((n) => n.id === focusNode) ??
        ephemeralCreated(run)
          .map((c) => ({ id: c.node.id, data: { node: c.node } }))
          .find((n) => n.id === focusNode))
      : undefined;
    if (!flow) return null;
    const session = shownSession(flow.data.node.kind, run, runs, flow.id, live);
    return session ? { node: flow.data.node, session } : null;
  }, [focusNode, nodes, run, runs, live]);
  useEffect(() => {
    if (focusNode && !focused) setFocusNode(null);
  }, [focusNode, focused, setFocusNode]);

  // Nós que o orquestrador criou no run rodando: fora do state (nunca
  // salvos), com o terminal/página de verdade, a ligação tracejada do criador
  // e as ligações url deles. Os mantidos já estão em `nodes`; daqui só sai a
  // tracejada até eles. Onde o dono os arrastou/redimensionou fica em
  // `createdView` (da tela, que leva a posição ao "Manter no grafo").
  // Os modelos dos nós ficam os mesmos durante o arrasto (canvas-7): os
  // criados não são refeitos a cada quadro.
  const modelsRef = useRef<readonly OrbitNode[] | null>(null);
  const models = keepIfSame(
    modelsRef.current,
    nodes.map((n) => n.data.node),
  );
  modelsRef.current = models;
  // Criados que o dono descartou (lixeira): somem da vista deste run.
  const [discarded, setDiscarded] = useState<ReadonlySet<string>>(new Set());
  const runId = run?.id ?? null;
  useEffect(() => setDiscarded(new Set()), [runId]);
  const created = useMemo(() => {
    const flow = createdFlow(run, models);
    const gone = new Set(run?.created?.filter((c) => c.discarded).map((c) => c.node.id));
    const shown = (id: string) => !discarded.has(id) && !gone.has(id);
    const ns: OrbitFlowNode[] = flow.nodes.filter((n) => shown(n.id)).map((n) => {
      const view = createdView[n.id];
      const width = view?.width ?? n.width;
      const height = view?.height ?? n.height;
      return {
        ...n,
        position: view?.position ?? n.position,
        width,
        height,
        selected: view?.selected ?? false,
        dragging: view?.dragging,
        resizing: view?.resizing,
        // Com `measured`, o xyflow acha as portas já medidas quando o nó é
        // recriado a cada render.
        measured: { width, height },
        ...CREATED,
      };
    });
    const es: Edge[] = [
      ...flow.byEdges.map((e) => ({ ...e, style: SUB_EDGE_STYLE, ...EPHEMERAL })),
      ...flow.edges.map((e) => ({ ...e, ...EPHEMERAL })),
    ].filter((e) => shown(e.source) && shown(e.target));
    return {
      nodes: ns,
      edges: es,
      nodeIds: new Set(ns.map((n) => n.id)),
      edgeIds: new Set(es.map((e) => e.id)),
    };
  }, [run, models, createdView, discarded]);

  // Filhos efêmeros: montados a cada render a partir do nó do agente (do
  // grafo ou criado pelo orquestrador), fora do state `nodes`/`edges` — por
  // isso nunca chegam ao modelo salvo. O bloco de pílulas cai embaixo do pai
  // num espaço livre (nos-8); a pílula que o dono arrastou fica onde ele a pôs.
  const [subView, setSubView] = useState<Record<string, { x: number; y: number }>>({});
  // Deslocamento de cada bloco ao pai: durante o arrasto o bloco segue o pai
  // sem refazer o desvio de todos a cada quadro (ver `blockOrigins`).
  const blockOffsets = useRef<BlockOffsets | null>(null);
  const ephemeral = useMemo(() => {
    const ns: (SubagentFlowNode | SubagentRoundsFlowNode)[] = [];
    const es: Edge[] = [];
    const parents = [...visible, ...created.nodes].map((parent) => {
      const rounds = groupRounds(subagents.get(parent.id) ?? []);
      return {
        id: parent.id,
        rounds,
        box: {
          position: parent.position,
          width: parent.width ?? parent.data.node.size.w,
          height: parent.height ?? parent.data.node.size.h,
        },
        size: rounds ? blockSize(rounds.current.length, rounds.previous > 0) : null,
      };
    });
    const dragging =
      nodes.some((n) => n.dragging) || created.nodes.some((n) => n.dragging);
    const { origins, offsets } = blockOrigins(parents, blockOffsets.current, dragging);
    blockOffsets.current = offsets;
    for (const parent of parents) {
      const rounds = parent.rounds;
      const origin = origins.get(parent.id);
      if (!rounds || !origin) continue;
      rounds.current.forEach((run, i) => {
        const id = subagentNodeId(parent.id, subagentKey(run));
        ns.push({
          id,
          type: "subagent",
          position: subView[id] ?? pillPosition(origin, i),
          width: SUB_W,
          height: SUB_H,
          // Com `measured`, o xyflow guarda as portas já medidas quando o nó
          // é recriado; sem ele, a aresta sumiria (as mudanças de medida dos
          // efêmeros não voltam para o state).
          measured: { width: SUB_W, height: SUB_H },
          data: { run },
          ...SUBAGENT,
        });
        es.push({
          id: `${id}:edge`,
          source: parent.id,
          sourceHandle: SUBAGENT_HANDLE,
          target: id,
          style: SUB_EDGE_STYLE,
          ...EPHEMERAL,
        });
      });
      if (rounds.previous > 0) {
        ns.push({
          id: subagentRoundsNodeId(parent.id),
          type: "subagentRounds",
          position: roundsAt(origin, rounds.current.length),
          width: SUB_COLS * SUB_W + (SUB_COLS - 1) * SUB_GAP,
          height: SUB_ROUNDS_H,
          measured: { width: SUB_COLS * SUB_W + (SUB_COLS - 1) * SUB_GAP, height: SUB_ROUNDS_H },
          data: { count: rounds.previous },
          ...EPHEMERAL,
        });
      }
    }
    return { nodes: ns, edges: es };
  }, [visible, created.nodes, subagents, subView]);

  const shownNodes = useMemo<CanvasNode[]>(
    () =>
      ephemeral.nodes.length || created.nodes.length || groupNodes.length
        ? [...visible, ...groupNodes, ...created.nodes, ...ephemeral.nodes]
        : nodes,
    [nodes, visible, groupNodes, ephemeral.nodes, created.nodes],
  );
  // A mesma ligação do par desenhada uma vez (`bundleEdges`); o state segue com todas.
  // B3: a ponta num membro sai do card do grupo.
  const bundled = useMemo(() => bundleEdges(shownEdgeEnds(edges, groups)), [edges, groups]);
  // A que o orquestrador cria ao vivo também: ponta num membro sai do card.
  const createdEdges = useMemo(() => shownEdgeEnds(created.edges, groups), [created.edges, groups]);
  const shownEdges = useMemo<Edge[]>(
    () =>
      ephemeral.edges.length || createdEdges.length
        ? [...bundled.edges, ...createdEdges, ...ephemeral.edges]
        : (bundled.edges as Edge[]),
    [bundled.edges, ephemeral.edges, createdEdges],
  );

  // O arrasto lê os nós por ref: o `onNodesChange` não muda a cada quadro.
  const shownRef = useRef(shownNodes);
  shownRef.current = shownNodes;
  const nodesRef = useRef(nodes);
  nodesRef.current = nodes;

  // Guias violeta do arrasto (quadro OrbitManuseio 2): estado de tela.
  const [guides, setGuides] = useState<Guide[]>([]);
  const zoom = useStore((s) => s.transform[2]);
  /**
   * Um card arrastado sozinho gruda de leve (6px na tela) na borda ou no
   * centro dos outros. O xyflow refaz a posição a partir do ponteiro a cada
   * passo, então ajustar a mudança basta — inclusive a do soltar.
   */
  const snapDrag = useCallback(
    (changes: NodeChange<CanvasNode>[]): NodeChange<CanvasNode>[] => {
      const drags = changes.filter(
        (c) => c.type === "position" && typeof c.dragging === "boolean" && c.position,
      );
      const one = drags.length === 1 ? drags[0] : null;
      if (!one || one.type !== "position" || !one.position || isSubagentNodeId(one.id)) {
        if (drags.length) setGuides((g) => (g.length ? [] : g));
        return changes;
      }
      const all = shownRef.current;
      const me = all.find((n) => n.id === one.id);
      if (!me) return changes;
      const others = all
        .filter((n) => n.id !== one.id && n.type !== "subagent" && n.type !== "subagentRounds")
        .map(nodeRect);
      const snap = snapToGuides({ ...nodeRect(me), ...one.position }, others, SNAP_PX / zoom);
      const next = one.dragging ? snap.guides : [];
      setGuides((g) => (JSON.stringify(g) === JSON.stringify(next) ? g : next));
      return changes.map((c) => (c === one ? { ...one, position: { x: snap.x, y: snap.y } } : c));
    },
    [zoom],
  );

  // B3 (G1): soltar um Agente em cima de outro (ou de um grupo) agrupa.
  const [dropOn, setDropOn] = useState<string | null>(null);
  const dropRef = useRef<string | null>(null);
  const onGroupRef = useRef({ onGroup, onAddToGroup });
  onGroupRef.current = { onGroup, onAddToGroup };
  const trackDrop = useCallback((changes: NodeChange<CanvasNode>[]) => {
    const clear = () => {
      if (dropRef.current === null) return;
      dropRef.current = null;
      setDropOn(null);
    };
    const drags = changes.filter(
      (c) => c.type === "position" && typeof c.dragging === "boolean" && c.position,
    );
    const c = drags.length === 1 ? drags[0] : null;
    if (!c || c.type !== "position" || !c.position) return clear();
    const all = nodesRef.current;
    const me = all.find((n) => n.id === c.id);
    if (!me || me.data.node.kind.type !== "agent" || membersRef.current.has(me.id)) return clear();
    if (c.dragging) {
      const free = (n: OrbitFlowNode) =>
        n.id !== me.id && n.data.node.kind.type === "agent" && !membersRef.current.has(n.id);
      const candidates = [
        ...all.filter(free).map((n) => ({ id: n.id, rect: nodeRect(n) })),
        ...groupsRef.current.flatMap((g) => {
          const r = g.members.length < MAX_GROUP_MEMBERS ? groupRect(g, all) : null;
          return r ? [{ id: g.id, rect: r }] : [];
        }),
      ];
      const hit = dropTargetAt({ ...nodeRect(me), ...c.position }, candidates);
      if (hit !== dropRef.current) {
        dropRef.current = hit;
        setDropOn(hit);
      }
      return;
    }
    const hit = dropRef.current;
    clear();
    if (!hit) return;
    // Depois de o soltar assentar no state: o core lê o grafo gravado.
    const isGroup = groupsRef.current.some((g) => g.id === hit);
    setTimeout(() => {
      if (isGroup) onGroupRef.current.onAddToGroup(hit, me.id);
      else onGroupRef.current.onGroup([hit, me.id]);
    }, 0);
  }, []);

  const onNodesChange = useCallback(
    (raw: NodeChange<CanvasNode>[]) => {
      const snapped = snapDrag(raw);
      // B3: o card do grupo não é nó do modelo. Selecionar é estado de tela;
      // arrastar move os membros juntos; apagar não vale (Desagrupar na gaveta).
      const groupIds = new Set(groupsRef.current.map((g) => g.id));
      const isGroup = (c: NodeChange<CanvasNode>) => "id" in c && groupIds.has(c.id);
      const mine = groupIds.size ? snapped.filter(isGroup) : [];
      const changes = mine.length ? snapped.filter((c) => !isGroup(c)) : snapped;
      for (const c of mine) {
        if (c.type === "select") {
          setSelectedGroups((sel) => {
            if (sel.has(c.id) === c.selected) return sel;
            const next = new Set(sel);
            if (c.selected) next.add(c.id);
            else next.delete(c.id);
            return next;
          });
        } else if (c.type === "position" && c.position) {
          const group = groupsRef.current.find((g) => g.id === c.id);
          const to = c.position;
          if (group) setNodes((ns) => moveMembers(ns, group, to, c.dragging));
        }
      }
      trackDrop(changes);
      const routed = routeNodeChanges(changes, created.nodeIds, isSubagentNodeId);
      const graph = routed.graph as NodeChange<OrbitFlowNode>[];
      if (graph.length) setNodes((ns) => applyNodeChanges(graph, ns));
      const removedIds = new Set(graph.flatMap((c) => (c.type === "remove" ? [c.id] : [])));
      if (removedIds.size > 0) {
        onRemoved(
          nodesRef.current.filter((n) => removedIds.has(n.id)).map((n) => n.data.node),
        );
      }
      if (routed.created.length) {
        const moved = applyNodeChanges(
          routed.created as NodeChange<OrbitFlowNode>[],
          created.nodes,
        );
        setCreatedView((view) => {
          const next = { ...view };
          for (const n of moved) {
            next[n.id] = {
              position: n.position,
              width: n.width,
              height: n.height,
              selected: n.selected,
              dragging: n.dragging,
              resizing: n.resizing,
            };
          }
          return next;
        });
      }
      if (routed.ephemeral.length) {
        setSubView((view) => {
          const next = { ...view };
          for (const c of routed.ephemeral) {
            if (c.type === "position" && c.position) next[c.id] = c.position;
          }
          return next;
        });
      }
    },
    [
      snapDrag,
      setNodes,
      created.nodeIds,
      created.nodes,
      setCreatedView,
      onRemoved,
      setSelectedGroups,
      trackDrop,
    ],
  );
  const onEdgesChange = useCallback(
    (changes: EdgeChange<Edge>[]) => {
      const mine = unbundleEdgeChanges(
        changes.filter(
          (c) => !("id" in c) || (!isSubagentNodeId(c.id) && !created.edgeIds.has(c.id)),
        ),
        bundled.members,
      ) as EdgeChange<OrbitFlowEdge>[];
      if (mine.length) setEdges((es) => applyEdgeChanges(mine, es));
    },
    [setEdges, created.edgeIds, bundled.members],
  );

  // ---------------------------------------------------------- apagar

  // Quadro OrbitManuseio 4 e 5: nó parado some na hora (com as ligações e o
  // aviso de desfazer); rodando, a cápsula pergunta e o core para o nó antes
  // de ele sair. Criado pelo orquestrador: o core o descarta (para se vive,
  // registra "você apagou" e avisa o agente) e ele some da vista do run.
  const [asking, setAsking] = useState<string | null>(null);
  const removeNow = useCallback(
    (ids: ReadonlySet<string>) => {
      const fromCreated = [...ids].filter((id) => created.nodeIds.has(id));
      if (fromCreated.length) setDiscarded((d) => new Set([...d, ...fromCreated]));
      const removed = nodesRef.current.filter((n) => ids.has(n.id)).map((n) => n.data.node);
      if (removed.length === 0) return;
      const gone = new Set(removed.map((n) => n.id));
      setNodes((ns) => ns.filter((n) => !gone.has(n.id)));
      setEdges((es) => es.filter((e) => !gone.has(e.source) && !gone.has(e.target)));
      onRemoved(removed);
    },
    [created.nodeIds, setNodes, setEdges, onRemoved],
  );
  const planOf = useCallback(
    (id: string) => {
      const node = (shownRef.current.find((n) => n.id === id)?.data as { node?: OrbitNode })
        ?.node;
      return node ? deletePlan(node.kind, run, id, live) : null;
    },
    [run, live],
  );
  const stopNode = useCallback(
    (id: string) => (run ? runStopNode(run.id, id) : Promise.resolve()),
    [run],
  );
  const discardNode = useCallback(
    (id: string) => (run ? runDiscardNode(run.id, id) : Promise.resolve()),
    [run],
  );
  // Apagar: o criado é descartado no core (mesmo parado); o resto só para
  // quando o plano pede.
  const endNode = useCallback(
    (id: string, stop: boolean) =>
      created.nodeIds.has(id) ? discardNode(id) : stop ? stopNode(id) : Promise.resolve(),
    [created.nodeIds, discardNode, stopNode],
  );
  const nodeDelete = useMemo<NodeDelete>(
    () => ({
      asking,
      request: (id) => {
        // B7 (D2): o navegador marcando com marcas pergunta antes.
        if (guardDesignExit(() => nodeDeleteRef.current.request(id), id)) return;
        const plan = planOf(id);
        if (!plan) return;
        if (plan.ask) return setAsking(id);
        void endNode(id, plan.stop).catch(() => {});
        removeNow(new Set([id]));
      },
      confirm: (id) => {
        setAsking(null);
        endNode(id, true)
          .then(() => removeNow(new Set([id])))
          .catch((e) => toastError(String(e)));
      },
      cancel: () => setAsking(null),
    }),
    [asking, planOf, endNode, removeNow],
  );
  // O nó que perguntava saiu da vista (desfazer, outro run): sem pergunta.
  useEffect(() => {
    if (asking && !shownNodes.some((n) => n.id === asking)) setAsking(null);
  }, [asking, shownNodes]);
  // Enter confirma, Esc cancela — antes do terminal e dos atalhos do canvas.
  const nodeDeleteRef = useRef(nodeDelete);
  nodeDeleteRef.current = nodeDelete;
  useEffect(() => {
    if (!asking) return;
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Enter" && e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Enter") nodeDeleteRef.current.confirm(asking);
      else nodeDeleteRef.current.cancel();
    };
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, [asking]);
  // Delete/Backspace seguem o mesmo caminho: quem roda pergunta (o primeiro
  // deles) e fica; criado sai da vista; o resto o xyflow apaga.
  const onBeforeDelete = useCallback(
    async ({ nodes: ns, edges: es }: { nodes: CanvasNode[]; edges: Edge[] }) => {
      const held = new Set<string>();
      for (const n of ns) {
        // B7 (D2): o navegador marcando com marcas fica até a resposta.
        if (guardDesignExit(() => void deleteElements({ nodes: [{ id: n.id }] }).catch(() => {}), n.id)) {
          held.add(n.id);
          continue;
        }
        const plan = planOf(n.id);
        if (!plan) continue;
        if (plan.ask) {
          held.add(n.id);
          setAsking((a) => a ?? n.id);
        } else if (created.nodeIds.has(n.id)) {
          held.add(n.id);
          void discardNode(n.id).catch(() => {});
          setDiscarded((d) => new Set([...d, n.id]));
        } else if (plan.stop) {
          void stopNode(n.id).catch(() => {});
        }
      }
      return {
        nodes: ns.filter((n) => !held.has(n.id)),
        edges: es.filter((e) => !held.has(e.source) && !held.has(e.target)),
      };
    },
    [planOf, stopNode, discardNode, created.nodeIds, deleteElements],
  );

  const model = useMemo(
    () => ({
      nodes: nodes.map((n) => n.data.node),
      edges: edges.flatMap((e) =>
        e.data ? [{ id: e.id, from: e.source, to: e.target, kind: e.data.kind }] : [],
      ),
    }),
    [nodes, edges],
  );

  // Uma porta de saída por nó e o nó inteiro como alvo (canvas-3): o tipo da
  // ligação sai do par (`pickConnection`), não de qual bolinha se agarrou.
  // B3: com o grupo numa ponta valem as regras do core (`group::check`).
  const connect = useCallback(
    (from: string, to: string) => groupConnection(model.nodes, model.edges, groups, byId, from, to),
    [model, groups, byId],
  );
  const isValidConnection = useCallback(
    (c: Connection | Edge) => {
      if (c.sourceHandle !== OUT_HANDLE || c.targetHandle !== NEW_IN_HANDLE) return false;
      return "kind" in connect(c.source, c.target);
    },
    [connect],
  );

  const link = useCallback(
    (source: string, target: string, kind: EdgeKind) =>
      setEdges((es) => [
        ...es,
        {
          id: crypto.randomUUID(),
          type: "orbit",
          source,
          target,
          sourceHandle: OUT_HANDLE,
          targetHandle: NEW_IN_HANDLE,
          data: { kind },
        },
      ]),
    [setEdges],
  );

  const onConnect = useCallback(
    (c: Connection) => {
      const pick = connect(c.source, c.target);
      if ("kind" in pick) link(c.source, c.target, pick.kind);
    },
    [connect, link],
  );

  // ---------------------------------------------------------- paleta

  const [palette, setPalette] = useState<PaletteAt | null>(null);
  const [snippets, setSnippets] = useState<Snippet[]>([]);
  // Onde o ponteiro está no canvas (⌘K e "/" abrem a paleta ali).
  const pointer = useRef<{ x: number; y: number } | null>(null);

  const openPalette = useCallback(
    (client: { x: number; y: number } | null, from: string | null, near: boolean) => {
      const rect = wrapper.current?.getBoundingClientRect();
      if (!rect) return;
      const at = client ?? { x: rect.left + rect.width / 2, y: rect.top + rect.height / 3 };
      const clamp = (v: number, max: number) => Math.max(8, Math.min(v, max - 8));
      setPalette({
        screen: {
          x: clamp(at.x - rect.left, rect.width - PALETTE_W),
          y: clamp(at.y - rect.top, rect.height - PALETTE_H),
        },
        flow: screenToFlowPosition(at),
        from,
        near,
      });
      void listSnippets(null)
        .then(setSnippets)
        .catch(() => {});
    },
    [screenToFlowPosition],
  );

  const entries = useMemo(
    () =>
      paletteEntries({
        labels: {
          claude: t("graphAgentClaude"),
          codex: t("graphAgentCodex"),
          opencode: t("graphAgentOpencode"),
          process: t("orbitKindProcess"),
          terminal: t("orbitKindTerminal"),
          service: t("orbitKindService"),
          browser: t("orbitKindBrowser"),
          note: t("orbitKindNote"),
        },
        dir: newDir,
        integrations,
        snippets,
        dirs: recentDirs(
          lastDir(),
          models.map((m) => m.kind),
        ),
        templates,
        templateDetail: (count) =>
          t("orbitMoldPalette", { nodes: t("orbitMoldNodes", { count }) }),
      }),
    [t, newDir, integrations, snippets, models, templates],
  );

  const paletteSource = palette?.from ? model.nodes.find((n) => n.id === palette.from) : undefined;
  const paletteLink = useMemo(
    () => (paletteSource ? { source: paletteSource.kind, integrations: byId } : null),
    [paletteSource, byId],
  );

  /** Todo retângulo à vista: o nó novo não cai em cima de nenhum. */
  const occupied = useCallback(() => shownNodes.map(nodeRect), [shownNodes]);

  const pick = (entry: PaletteItem) => {
    if (!palette) return;
    if (entry.group === "template") {
      // B4: o molde entra com o canto no ponto do clique.
      setPalette(null);
      onApplyTemplate(entry.templateId, palette.flow);
      return;
    }
    place(entry, palette);
  };

  /** Cria o nó da entrada onde `at` diz (paleta ou ferramenta da barra). */
  const place = (entry: PaletteEntry, at: PaletteAt) => {
    const node = newNode(crypto.randomUUID(), entry.title, structuredClone(entry.kind), {
      x: 0,
      y: 0,
    });
    const selected = at.near ? nodes.find((n) => n.selected) : undefined;
    const want = selected
      ? rightOf(nodeRect(selected), 80)
      : at.from
        ? { x: at.flow.x, y: at.flow.y - 40 }
        : { x: at.flow.x - node.size.w / 2, y: at.flow.y - 20 };
    node.position = freeSpot(want, node.size, occupied());
    if (node.kind.type === "terminal") {
      setPalette(null);
      onAddTerminal(node.position);
      return;
    }
    if (entry.group === "folder" && "dir" in entry.kind) rememberDir(entry.kind.dir);
    setNodes((ns) => [...ns.map((n) => ({ ...n, selected: false })), flowNodeOf(node, true)]);
    if (at.from) {
      const made = pickConnection([...model.nodes, node], model.edges, byId, at.from, node.id);
      if ("kind" in made) link(at.from, node.id, made.kind);
    }
    setPalette(null);
  };

  // ---------------------------------------------------------- ferramentas

  // Quadro Orbit: Selecionar (o de sempre) ou Mover (arrastar só move o canvas).
  const [pointerTool, setPointerTool] = useState<PointerTool>("cursor");
  const pair = linkPair(nodes.filter((n) => n.selected));
  // "Falar com o Orquestrador": abre no foco o agente/Terminal vivo.
  const talk = talkTarget(
    nodes.map((n) => n.data.node),
    (n) => shownSession(n.kind, run, runs, n.id, live) !== null,
    (id) => waitingYouOf(run?.nodes[id]) !== null,
  );

  const applyTool = (tool: OrbitTool) => {
    if (tool === "cursor" || tool === "hand") {
      setPointerTool(tool);
      return;
    }
    if (tool === "link") {
      if (!pair) return;
      const made = pickConnection(model.nodes, model.edges, byId, pair.from, pair.to);
      if ("problem" in made) {
        if (made.problem !== "self") toastError(t(`orbitConnection_${made.problem}`));
        return;
      }
      link(pair.from, pair.to, made.kind);
      return;
    }
    const entry = entries.find((e) => e.id === NODE_TOOL_ENTRY[tool]);
    const rect = wrapper.current?.getBoundingClientRect();
    if (!entry || entry.group === "template" || !rect) return;
    // O nó nasce no centro da vista, num espaço livre.
    place(entry, {
      screen: { x: 0, y: 0 },
      flow: screenToFlowPosition({ x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 }),
      from: null,
      near: false,
    });
  };

  // Soltar a ligação em qualquer ponto do nó liga nele: o xyflow só informa
  // o nó de destino com o ponteiro a até `connectionRadius` da entrada; no
  // corpo do nó o `toNode` vem nulo, e o nó sai do que está sob o ponteiro.
  // Ligação recusada diz por quê, em vez de sumir calada. Soltar no vazio
  // abre a paleta ali, só com quem aceita a origem (canvas-8).
  const onConnectEnd = useCallback(
    (event: MouseEvent | TouchEvent, state: FinalConnectionState) => {
      if (state.isValid || !state.fromNode || state.fromHandle?.id !== OUT_HANDLE) return;
      const point = "changedTouches" in event ? event.changedTouches[0] : event;
      const to =
        state.toNode?.id ??
        (point ? nodeUnderPointer(document.elementFromPoint(point.clientX, point.clientY)) : null);
      const from = state.fromNode.id;
      if (!to) {
        if (point && model.nodes.some((n) => n.id === from)) {
          openPalette({ x: point.clientX, y: point.clientY }, from, false);
        }
        return;
      }
      // Nó que não é do grafo (criado pelo orquestrador, subagente): não liga.
      if (!model.nodes.some((n) => n.id === to) && !groups.some((g) => g.id === to)) return;
      const pick = connect(from, to);
      if ("problem" in pick) {
        if (pick.problem !== "self") toastError(t(`orbitConnection_${pick.problem}`));
        return;
      }
      link(from, to, pick.kind);
    },
    [model, groups, connect, link, t, openPalette],
  );

  const edgeActions = useMemo<EdgeActions>(
    () => ({
      choices: (edgeId) => {
        const e = model.edges.find((x) => x.id === edgeId);
        const ofGroup = e && groups.some((g) => g.id === e.from || g.id === e.to);
        return ofGroup
          ? groupEdgeChoices(model.nodes, model.edges, groups, byId, edgeId)
          : edgeKindChoices(model.nodes, model.edges, byId, edgeId);
      },
      retype: (edgeId, kind) =>
        setEdges((es) => es.map((e) => (e.id === edgeId ? { ...e, data: { kind } } : e))),
      remove: (edgeId) => setEdges((es) => es.filter((e) => e.id !== edgeId)),
    }),
    [model, groups, byId, setEdges],
  );

  // ---------------------------------------------------------- grupos (B3)

  // G1: a placa da seleção com dois ou mais Agentes; ⌘G faz o mesmo.
  const selectedFree = visible.filter((n) => n.selected);
  const grouping = groupSelection(
    selectedFree.map((n) => n.data.node),
    groups,
  );
  const canGroup = grouping.agents >= 2 && grouping.block === null;
  const groupSelected = () => {
    if (!canGroup) return;
    // A ordem do canvas: o de cima (e depois o da esquerda) dá o lugar do grupo.
    const ids = [...selectedFree]
      .sort((a, b) => a.position.y - b.position.y || a.position.x - b.position.x)
      .map((n) => n.id);
    onGroup(ids);
  };
  // Ao lado da seleção, no meio da altura (quadro G1); some durante o arrasto.
  const plateAt = (() => {
    if (grouping.agents < 2 || selectedFree.some((n) => n.dragging)) return null;
    const rs = selectedFree.map(nodeRect);
    const top = Math.min(...rs.map((r) => r.y));
    const bottom = Math.max(...rs.map((r) => r.y + r.h));
    return { x: Math.max(...rs.map((r) => r.x + r.w)) + 18, y: (top + bottom) / 2 };
  })();
  const dropRect = (() => {
    if (!dropOn) return null;
    const g = groups.find((x) => x.id === dropOn);
    if (g) return groupRect(g, nodes);
    const n = nodes.find((x) => x.id === dropOn);
    return n ? nodeRect(n) : null;
  })();
  const groupEdgesValue = useMemo(
    () => ({
      members: new Map(groups.map((g) => [g.id, g.members] as const)),
      groupEdges: new Set(
        model.edges
          .filter((e) => groups.some((g) => g.id === e.from || g.id === e.to))
          .map((e) => e.id),
      ),
    }),
    [groups, model.edges],
  );

  // ---------------------------------------------------------- atalhos

  // ⌘C guarda aqui (só no canvas: não é texto para a área de transferência).
  const clipboard = useRef<Clip | null>(null);

  /** A cópia ao lado do original, num espaço livre, já selecionada. */
  const paste = (clip: Clip) => {
    const box = clipBounds(clip);
    if (!box) return;
    const at = freeSpot(rightOf(box, 40), { w: box.w, h: box.h }, occupied());
    const pasted = pasteClip(clip, at, () => crypto.randomUUID());
    setNodes((ns) => [
      ...ns.map((n) => ({ ...n, selected: false })),
      ...pasted.nodes.map((n) => flowNodeOf(n, true)),
    ]);
    setEdges((es) => [...es, ...pasted.edges.map(flowEdgeOf)]);
  };

  const selection = () => {
    const ids = new Set(nodes.filter((n) => n.selected).map((n) => n.id));
    return ids.size > 0 ? copyNodes(model.nodes, model.edges, ids) : null;
  };
  const selectedIds = () => nodes.filter((n) => n.selected).map((n) => n.id);

  // B1: ⌘1–9, ⌃⇧A e ⌃⇧L levam a um nó — selecionado e enquadrado, como o
  // "ir à sessão". Os alvos são os nós do grafo e os criados, não as pílulas.
  const wireStep = useRef<{ from: string; to: string } | null>(null);
  const runJump = (jump: JumpKey) => {
    const targets = shownNodes.filter((n) => !isSubagentNodeId(n.id));
    const order = canvasOrder(targets);
    const selected = targets.filter((n) => n.selected);
    const current = selected.length === 1 ? selected[0].id : null;
    let to: string | null = null;
    if (jump.kind === "node") {
      to = order[jump.index] ?? null;
    } else if (jump.kind === "nextWaiting") {
      // B3 (G2): o ⌃⇧A vai ao card do grupo do membro que espera, sem abrir o
      // terminal dele (o Enter seguinte não pode aprovar nada).
      const waits = (id: string) => waitingYouOf(run?.nodes[id]) !== null;
      to = nextWaitingTarget(order, groups, waits, current);
    } else if (current) {
      const step = wireStep.current;
      to = followWire(shownEdges, order, current, step?.to === current ? step.from : null);
      if (to) wireStep.current = { from: current, to };
    }
    if (!to) return;
    onNodesChange(
      targets
        .filter((n) => Boolean(n.selected) !== (n.id === to))
        .map((n) => ({ type: "select" as const, id: n.id, selected: n.id === to })),
    );
    void fitView({ nodes: [{ id: to }], padding: 0.2, maxZoom: 1, duration: 200 });
  };

  const onKey = (e: KeyboardEvent) => {
    if (e.defaultPrevented || palette || focusNode || asking) return;
    const action = canvasKey(e, IS_MAC);
    const tool = action ? null : toolKey(e);
    const jump = action || tool ? null : jumpKey(e, IS_MAC);
    if (!action && !tool && !jump) return;
    if (keyOwnedElsewhere(document.activeElement) || keyOwnedElsewhere(e.target as Element)) {
      return;
    }
    // Foco fora da tela do grafo (outra tela aberta por cima): não é do canvas.
    const active = document.activeElement;
    const screen = wrapper.current?.closest("[data-graph-screen]");
    if (active && active !== document.body && !screen?.contains(active)) return;
    if (jump) {
      e.preventDefault();
      e.stopPropagation();
      if (!e.repeat) runJump(jump);
      return;
    }
    // Texto destacado na página (uma nota, um painel): ⌘C é dele.
    if (tool) {
      e.preventDefault();
      e.stopPropagation();
      if (!e.repeat) applyTool(tool);
      return;
    }
    const text = window.getSelection();
    if (action === "copy" && text && !text.isCollapsed) return;
    // Enter num botão ou link é dele; sem um nó com terminal, também não é do canvas.
    let enterSession: string | null = null;
    if (action === "focusTerminal") {
      if (active?.closest('button, a, [role="button"]')) return;
      enterSession = enterTerminal(
        shownNodes.filter((n) => n.selected),
        (id) => {
          const node = (shownNodes.find((n) => n.id === id)?.data as { node?: OrbitNode })
            ?.node;
          return node ? shownSession(node.kind, run, runs, id, live) : null;
        },
      );
      if (!enterSession) return;
    }
    e.preventDefault();
    e.stopPropagation();
    if (e.repeat && action !== "undo" && action !== "redo") return;
    switch (action) {
      case "undo":
        return onUndo();
      case "redo":
        return onRedo();
      case "duplicate": {
        const clip = selection();
        if (clip) paste(clip);
        return;
      }
      case "copy":
        clipboard.current = selection() ?? clipboard.current;
        return;
      case "paste":
        if (clipboard.current) paste(clipboard.current);
        return;
      case "selectAll":
        // Os membros ficam de fora: o card do grupo responde por eles.
        setNodes((ns) => ns.map((n) => ({ ...n, selected: !members.has(n.id) })));
        setSelectedGroups(new Set(groups.map((g) => g.id)));
        return;
      case "group":
        groupSelected();
        return;
      case "zoomActual":
        void zoomTo(1, { duration: 150 });
        return;
      case "fit":
        void fitView({ ...FIT_VIEW, duration: 200 });
        return;
      case "palette":
        openPalette(pointer.current, null, true);
        return;
      case "focusTerminal":
        // A linha do TYBA quando ela é dona do teclado (nó Terminal), senão o xterm.
        if (enterSession) {
          if (paneHost) paneHost.focusInput(enterSession);
          else getTerm(enterSession)?.term.focus();
        }
        return;
    }
  };
  const onKeyRef = useRef(onKey);
  onKeyRef.current = onKey;
  useEffect(() => {
    const handler = (e: KeyboardEvent) => onKeyRef.current(e);
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, []);

  // ---------------------------------------------------------- clique direito

  // B4 (quadro M1): o clique direito na seleção abre o menu dela. Num nó fora
  // da seleção, ele passa a ser a seleção. Fora de nó do grafo (vazio, criado
  // pelo orquestrador, pílula), num campo ou num terminal, o menu não é daqui.
  const [ctx, setCtx] = useState<{ x: number; y: number; count: number } | null>(null);
  const onContextMenu = (e: ReactMouseEvent) => {
    const el = e.target as Element;
    // O menu de quem está dentro (terminal, campo) vem antes.
    if (e.defaultPrevented || el.closest("input, textarea, [contenteditable=true], .nokey")) return;
    const onRect = el.closest(".react-flow__nodesselection-rect");
    const nodeId = el.closest(".react-flow__node")?.getAttribute("data-id") ?? null;
    const hit = nodeId ? nodes.find((n) => n.id === nodeId) : undefined;
    let count = nodes.filter((n) => n.selected).length;
    if (hit && !hit.selected) {
      setNodes((ns) => ns.map((n) => ({ ...n, selected: n.id === hit.id })));
      count = 1;
    }
    const rect = wrapper.current?.getBoundingClientRect();
    if ((!hit && !onRect) || count === 0 || !rect) return;
    e.preventDefault();
    setCtx({ x: e.clientX - rect.left, y: e.clientY - rect.top, count });
  };
  // O mesmo que o ⌫: nós e ligações selecionados.
  const removeSelected = () =>
    void deleteElements({
      nodes: selectedIds().map((id) => ({ id })),
      edges: edges.filter((e) => e.selected).map((e) => ({ id: e.id })),
    }).catch(() => {});

  // ---------------------------------------------------------- minimapa

  // Liga sozinho quando algum nó sai da área visível (canvas-10).
  const transform = useStore((s) => s.transform);
  const paneW = useStore((s) => s.width);
  const paneH = useStore((s) => s.height);
  const overflow = useMemo(
    () =>
      outsideView(
        shownNodes.map(nodeRect),
        { x: transform[0], y: transform[1], zoom: transform[2] },
        { w: paneW, h: paneH },
      ),
    [shownNodes, transform, paneW, paneH],
  );
  useEffect(() => onOverflow(overflow), [overflow, onOverflow]);
  // O toast do pedido só sai quando a cápsula do nó está à vista e o canvas
  // em primeiro plano (o modo foco cobre o canvas inteiro).
  const cardIdsKey = useMemo(
    () =>
      [
        ...visibleCardApprovalIds({
          cards: shownNodes.map((n) => ({ id: n.id, rect: nodeRect(n) })),
          approvals,
          view: { x: transform[0], y: transform[1], zoom: transform[2] },
          pane: { w: paneW, h: paneH },
          foreground: foreground && !focusNode,
        }),
      ]
        .sort((a, b) => a - b)
        .join(","),
    [shownNodes, approvals, transform, paneW, paneH, foreground, focusNode],
  );
  useEffect(() => {
    onCardApprovals(new Set(cardIdsKey ? cardIdsKey.split(",").map(Number) : []));
  }, [cardIdsKey, onCardApprovals]);
  useEffect(() => () => onCardApprovals(new Set()), [onCardApprovals]);
  const showMinimap = minimap ?? overflow;

  // Enquadrar ao abrir só com TODOS os nós medidos: o `fitView` de montagem
  // do xyflow enquadrava o primeiro nó medido (o Terminal) e deixava os
  // outros cortados fora da vista.
  const nodesReady = useNodesInitialized();
  const framed = useRef(false);
  useEffect(() => {
    if (!nodesReady || framed.current) return;
    framed.current = true;
    void fitView(FIT_VIEW);
  }, [nodesReady, fitView]);
  const nodeColor = useCallback(
    (n: CanvasNode) =>
      isSubagentNodeId(n.id)
        ? "color-mix(in srgb, var(--tyba-violet) 50%, transparent)"
        : minimapTone(
            ringState(run?.nodes[n.id], approvals.has(n.id), run?.settled),
            createdIds.has(n.id),
          ),
    [run, approvals, createdIds],
  );

  return (
    <div
      ref={wrapper}
      onContextMenu={onContextMenu}
      // Fundo do canvas num preto mais claro que o do app, para o card (preto
      // puro) se destacar; segue o tema por mistura com o texto.
      className="relative min-h-0 flex-1 bg-[var(--orbit-canvas)] [--orbit-canvas:color-mix(in_srgb,var(--tyba-text)_5%,var(--tyba-bg))]"
      onMouseMove={(e) => {
        pointer.current = { x: e.clientX, y: e.clientY };
      }}
      onMouseLeave={() => {
        pointer.current = null;
      }}
      onDoubleClick={(e) => {
        // Só no vazio do canvas: duplo clique no nó, na ligação ou num painel é deles.
        if (!(e.target as Element).classList?.contains("react-flow__pane")) return;
        openPalette({ x: e.clientX, y: e.clientY }, null, false);
      }}
    >
      <NodeDeleteContext.Provider value={nodeDelete}>
        <GroupActionsContext.Provider value={groupActions}>
        <GroupEdgesContext.Provider value={groupEdgesValue}>
        <EdgeActionsContext.Provider value={edgeActions}>
          <ReactFlow<CanvasNode, Edge>
            nodes={shownNodes}
            edges={shownEdges}
            nodeTypes={nodeTypes}
            edgeTypes={edgeTypes}
            onNodesChange={onNodesChange}
            onEdgesChange={onEdgesChange}
            onConnect={onConnect}
            onConnectEnd={onConnectEnd}
            onBeforeDelete={onBeforeDelete}
            isValidConnection={isValidConnection}
            connectionRadius={36}
            deleteKeyCode={["Backspace", "Delete"]}
            // Dois dedos movem o canvas; ⌘ + roda (ou pinça) dá zoom (canvas-9).
            panOnScroll
            // Mover: arrastar em qualquer lugar move o canvas, sem pegar nó.
            nodesDraggable={pointerTool === "cursor"}
            elementsSelectable={pointerTool === "cursor"}
            className={pointerTool === "hand" ? "[&_.react-flow__pane]:cursor-grab" : undefined}
            zoomOnPinch
            zoomActivationKeyCode={IS_MAC ? "Meta" : "Control"}
            zoomOnDoubleClick={false}
            minZoom={0.2}
            maxZoom={2}
            proOptions={{ hideAttribution: true }}
            connectionLineStyle={{ stroke: "var(--tyba-violet)", strokeWidth: 1.6 }}
            aria-label={t("orbitCanvas")}
          >
            {dropRect && (
              // G1: o alvo ganha o contorno tracejado inteiro e a etiqueta.
              <ViewportPortal>
                <div
                  aria-hidden
                  className="pointer-events-none absolute rounded-[18px] outline-[1.5px] outline-offset-[5px] outline-dashed outline-[color-mix(in_srgb,var(--tyba-green)_70%,transparent)]"
                  style={{ zIndex: 1000, left: dropRect.x, top: dropRect.y, width: dropRect.w, height: dropRect.h }}
                />
                <span
                  className="pointer-events-none absolute inline-flex items-center gap-1 rounded-full bg-[var(--tyba-glass-float)] px-2 py-px font-mono text-[10.5px] whitespace-nowrap text-tyba-green shadow-[var(--tyba-lens)]"
                  style={{
                    zIndex: 1001,
                    left: dropRect.x + dropRect.w / 2,
                    top: dropRect.y - 24 / zoom,
                    transform: `translate(-50%, -50%) scale(${1 / zoom})`,
                  }}
                >
                  <UsersThree size={11} />
                  {t("orbitGroupDrop")}
                </span>
              </ViewportPortal>
            )}
            {plateAt && (
              // G1: a placa ao lado da seleção; ⌘G faz o mesmo sem ela.
              <ViewportPortal>
                <div
                  className={`nodrag nopan absolute flex h-10 items-center gap-2 pr-1.5 pl-3 font-mono text-[12px] whitespace-nowrap text-tyba-text-muted ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`}
                  style={{
                    zIndex: 1002,
                    left: plateAt.x,
                    top: plateAt.y,
                    transform: `translateY(-50%) scale(${1 / zoom})`,
                    transformOrigin: "left center",
                  }}
                >
                  <span>
                    <b className="font-medium text-tyba-text">
                      {t("orbitGroupSelected", { count: grouping.agents })}
                    </b>{" "}
                    {t("orbitGroupSelectedWord")}
                  </span>
                  <span aria-hidden className="mx-0.5 h-4 w-px bg-tyba-text/10" />
                  <button
                    type="button"
                    aria-disabled={canGroup ? undefined : true}
                    title={
                      grouping.block
                        ? t(`orbitGroupBlock_${grouping.block}`, { max: MAX_GROUP_MEMBERS })
                        : undefined
                    }
                    onClick={groupSelected}
                    className={`inline-flex h-6 items-center gap-[5px] rounded-[6px] px-2 text-[11px] text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-strong)] ${
                      canGroup ? "hover:bg-tyba-text/[.06]" : "cursor-not-allowed opacity-45"
                    }`}
                  >
                    <UsersThree size={13} />
                    {t("orbitGroupAction")}
                    <Shortcut combo={IS_MAC ? "meta+g" : "ctrl+g"} />
                  </button>
                </div>
              </ViewportPortal>
            )}
            {guides.length > 0 && (
              <ViewportPortal>
                {guides.map((g) => (
                  <div
                    key={`${g.axis}:${g.at}:${g.from}`}
                    aria-hidden
                    className="pointer-events-none absolute bg-tyba-violet/70"
                    style={{
                      zIndex: 1000,
                      ...(g.axis === "x"
                        ? { left: g.at, top: g.from, width: 1 / zoom, height: g.to - g.from }
                        : { top: g.at, left: g.from, height: 1 / zoom, width: g.to - g.from }),
                    }}
                  />
                ))}
              </ViewportPortal>
            )}
            <Background
              variant={BackgroundVariant.Dots}
              gap={24}
              size={1.3}
              color="var(--tyba-border-strong)"
            />
            {showMinimap && (
              <MiniMap<CanvasNode>
                // Acima do zoom, que flutua no canto de baixo (quadro Orbit).
                className="!mb-[72px]"
                pannable
                zoomable
                bgColor="var(--tyba-surface)"
                maskColor="color-mix(in srgb, var(--tyba-bg) 70%, transparent)"
                nodeColor={nodeColor}
                onNodeClick={(_, n) => {
                  const r = nodeRect(n);
                  void setCenter(r.x + r.w / 2, r.y + r.h / 2, { duration: 200, zoom: 1 });
                }}
              />
            )}
            {error && (
              // Abaixo da paleta, que flutua no topo do canvas (OrbitScreen).
              <Panel position="top-center" className="!mt-[68px]">
                <div
                  role="alert"
                  className="flex max-w-[560px] items-start gap-2 rounded-[6px] border border-tyba-red/50 bg-tyba-red-tint px-3 py-2 font-mono text-[12px] text-tyba-red"
                >
                  <Warning size={14} className="mt-px shrink-0" />
                  <span>{error}</span>
                </div>
              </Panel>
            )}
            {nodes.length === 0 && (
              <Panel position="top-center" className="!top-1/3">
                <p className="font-mono text-[12.5px] text-tyba-text-faint">
                  {t("orbitEmpty", { mod: modKey })}
                </p>
              </Panel>
            )}
          </ReactFlow>
        </EdgeActionsContext.Provider>
        </GroupEdgesContext.Provider>
        </GroupActionsContext.Provider>
      </NodeDeleteContext.Provider>
      <OrbitToolbar
        pointer={pointerTool}
        canLink={pair !== null}
        onTool={applyTool}
        talk={talk}
        onTalk={() => talk && setFocusNode(talk.id)}
      />
      {palette && (
        <NodePalette
          at={palette.screen}
          entries={entries}
          link={paletteLink}
          linkLine={
            paletteSource
              ? t("graphPaletteAccepts", {
                  kinds: produces(paletteSource.kind, byId)
                    .map((k) => t(`orbitEdge_${k}`))
                    .join(", "),
                  node: paletteSource.title,
                })
              : null
          }
          onPick={pick}
          onClose={() => setPalette(null)}
        />
      )}
      {/* B4: o menu da seleção, o dropdown do TYBA no ponto do clique direito. */}
      <DropdownMenu open={ctx !== null} onOpenChange={(open) => !open && setCtx(null)}>
        <DropdownMenuTrigger asChild>
          <span
            aria-hidden
            className="pointer-events-none absolute size-px"
            style={{ left: ctx?.x ?? 0, top: ctx?.y ?? 0 }}
          />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="min-w-[248px]">
          <DropdownMenuLabel className="text-[10px] font-normal tracking-[0.08em] text-tyba-text-faint uppercase">
            {t("orbitCtxSelected", { count: ctx?.count ?? 0 })}
          </DropdownMenuLabel>
          <DropdownMenuItem className="gap-2 text-xs" onSelect={onSaveTemplate}>
            <Stack size={13} />
            {t("orbitCtxSaveMold")}
          </DropdownMenuItem>
          <DropdownMenuItem
            className="gap-2 text-xs"
            onSelect={() => {
              const clip = selection();
              if (clip) paste(clip);
            }}
          >
            <Copy size={13} />
            {t("orbitCtxDuplicate")}
            <Shortcut combo={IS_MAC ? "meta+d" : "ctrl+d"} className="ml-auto" />
          </DropdownMenuItem>
          <DropdownMenuItem
            className="gap-2 text-xs"
            onSelect={() => {
              clipboard.current = selection() ?? clipboard.current;
            }}
          >
            <Copy size={13} />
            {t("orbitCtxCopy")}
            <Shortcut combo={IS_MAC ? "meta+c" : "ctrl+c"} className="ml-auto" />
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem
            className="gap-2 text-xs text-tyba-red focus:text-tyba-red"
            onSelect={removeSelected}
          >
            <Trash size={13} />
            {t("orbitCtxDelete")}
            <Kbd className="ml-auto">⌫</Kbd>
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      {focused && (
        <NodeDeleteContext.Provider value={nodeDelete}>
          <NodeFocus node={focused.node} sessionId={focused.session} />
        </NodeDeleteContext.Provider>
      )}
    </div>
  );
}

/** A ligação do canvas para uma ligação do modelo. */
const flowEdgeOf = (e: OrbitEdge): OrbitFlowEdge => ({
  id: e.id,
  type: "orbit",
  source: e.from,
  target: e.to,
  sourceHandle: OUT_HANDLE,
  targetHandle: NEW_IN_HANDLE,
  data: { kind: e.kind },
});
