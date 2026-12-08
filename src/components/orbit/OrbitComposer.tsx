import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  CaretDown,
  Check,
  FileText,
  Image as ImageIcon,
  NotePencil,
  PaperPlaneRight,
  Paperclip,
  PencilSimple,
  Play,
  Terminal,
  UsersThree,
  Warning,
  X,
} from "@phosphor-icons/react";

import { AgentIcon } from "@/components/icons/AgentIcon";
import { ClaudeIcon } from "@/components/icons/ClaudeIcon";
import { OpenAIIcon } from "@/components/icons/OpenAIIcon";
import { PLATE, PLATE_ACRYLIC, PLATE_LINE } from "@/components/plate";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Kbd, Shortcut } from "@/components/ui/kbd";
import { getPref, onSessionBracketedPaste, sessionBracketedPaste } from "@/lib/ipc";
import {
  BINDINGS_PREF_KEY,
  DEFAULT_BINDINGS,
  formatCombo,
  parseBindings,
  SEND_PROMPT_COMBO,
} from "@/lib/keys";
import {
  nodeControls,
  noteStates,
  shownStatus,
  type Graph,
  type Label,
  type NodeStatus,
  type NoteState,
  type OrbitNode,
  type Run,
} from "@/lib/orbit";
import { groupReach, memberIds, memberState } from "@/lib/orbitGroups";
import {
  composeFiles,
  composeGoes,
  composeSend,
  composeSendGroup,
  composeState,
  composeTarget,
  composeWaiting,
  draftFits,
  clipNotice,
  draftOf,
  eraseChip,
  getDraft,
  goesEmpty,
  insertMention,
  liveMentions,
  liveRunOf,
  MAX_DRAFT_CHARS,
  MAX_MENTIONS,
  mentionItems,
  mentionSpans,
  mentionTone,
  NO_GOES,
  notePath,
  ORBIT_COMPOSE_EVENT,
  relToGraph,
  segments,
  sendBlocked,
  setDraft,
  type ComposeFiles,
  type ClipGoes,
  type Goes,
  type Mention,
  type MentionItem,
  type MentionTone,
} from "@/lib/orbitCompose";
import {
  clipInfo,
  composeSensitive,
  dropClip,
  splitNote,
  type ClipInfo,
} from "@/lib/orbitDesign";
import {
  atQuery,
  DEFAULT_RICH_INPUT,
  enterAction,
  parseRichInputPref,
  RICH_INPUT_PREF_KEY,
  type RichInputPref,
} from "@/lib/richInput";
import { DraftPill, STATUS_TONE, useOrbit, type OrbitFlowNode } from "./nodes/NodeFrame";
import { MemberDots } from "./nodes/GroupNode";

const SAVE_DEBOUNCE_MS = 200;
const QUERY_DEBOUNCE_MS = 80;
const FILE_LIMIT = 20;
const MAX_HEIGHT_PX = 168;
// Embaixo no meio, por cima dos nós e acima da barra de ferramentas do canvas
// (que o quadro não desenha): a mesma altura do aviso do canvas.
const DOCK = "absolute inset-x-0 bottom-[84px] z-[8] flex justify-center font-sans";

const TONE: Record<MentionTone, string> = {
  agent: "text-tyba-amber",
  terminal: "text-tyba-green",
  note: "text-tyba-violet",
  file: "text-tyba-blue",
};

/** O ícone de cada nó, o mesmo do canvas (o do runner no Agente). */
function KindIcon({
  tone,
  node,
  size = 12,
}: {
  tone: MentionTone;
  node?: OrbitNode;
  size?: number;
}) {
  if (tone === "file") return <FileText size={size} />;
  if (tone === "note") return <NotePencil size={size} weight="bold" />;
  if (tone === "terminal") return <Terminal size={size} weight="bold" />;
  const runner = node?.kind.type === "agent" ? node.kind.runner : "claude";
  if (runner === "codex") return <OpenAIIcon size={size} />;
  if (runner === "opencode") return <AgentIcon size={size} />;
  return <ClaudeIcon size={size} />;
}

/** O estado do nó em tinta: o tom do canvas, ou "salvo" apagado. */
function Tint({ label, tone }: { label: Label; tone: NodeStatus | null }) {
  const { t } = useTranslation();
  const status = tone ? STATUS_TONE[tone] : null;
  return (
    <span
      className={`inline-flex shrink-0 items-center gap-[5px] rounded-full bg-[color-mix(in_srgb,currentColor_var(--tyba-tint-alpha),transparent)] px-2 py-0.5 text-[10.5px] whitespace-nowrap ${
        status?.text ?? "text-tyba-text-muted"
      }`}
    >
      {status && <i className={`size-[6px] shrink-0 rounded-full ${status.dot}`} />}
      {t(label.key, {
        ...label.params,
        ...(label.params?.kind ? { kind: t(`orbitEdge_${label.params.kind}`) } : {}),
      })}
    </span>
  );
}

function Highlight({ text, match }: { text: string; match: [number, number] | null }) {
  if (!match) return <>{text}</>;
  return (
    <>
      {text.slice(0, match[0])}
      <span className="text-tyba-green">{text.slice(match[0], match[1])}</span>
      {text.slice(match[1])}
    </>
  );
}

interface Props {
  graphId: string;
  graphDir: string;
  graph: Pick<Graph, "nodes" | "edges" | "groups">;
  /** Os nós do canvas: o destino é o único selecionado, se for Agente. */
  nodes: readonly OrbitFlowNode[];
  /** As execuções do grafo: o agente vivo pode estar em qualquer uma. */
  runs: readonly Run[];
  /** Nós com rascunho no core (a pílula no cabeçalho e no menu Para). */
  drafts: ReadonlySet<string>;
  onDrafts: (nodes: string[]) => void;
  /** Troca o destino: seleciona o nó no canvas (C4). */
  onSelect: (nodeId: string) => void;
  /** O nó que a caixa aberta escreve agora (a pílula dele some enquanto isso). */
  onEditing: (nodeId: string | null) => void;
  /** B3 (G5): o grupo selecionado sozinho é o destino. */
  selectedGroups: ReadonlySet<string>;
  /** Troca o destino para o grupo (a seção Grupos do Para). */
  onSelectGroup: (groupId: string) => void;
  /**
   * B7, "Mandar ao agente": o recorte que chega para o rascunho de `to` (o
   * destino de `orbit_design_target`, membro de grupo inclusive). `to` nulo:
   * a caixa abre com o Para aberto para escolher. `browser`: o navegador de
   * onde veio.
   */
  incomingClip: IncomingClip | null;
  /** O recorte entrou no rascunho de `nodeId` (`null`: a caixa fechou sem destino). */
  onIncomingDone: (nodeId: string | null) => void;
}

export interface IncomingClip {
  clip: string;
  to: string | null;
  browser: string;
}

/**
 * O compositor flutuante (quadro CompositorOrbit, C1–C6): escreve no nó
 * Agente selecionado, com @menção de nó, nota e arquivo e um rascunho por nó
 * guardado no core. A tela só desenha e pede: guardar, listar e enviar são
 * do core (`orbit_draft_*`, `orbit_compose_*`).
 */
export function OrbitComposer({
  graphId,
  graphDir,
  graph,
  nodes,
  runs,
  drafts,
  onDrafts,
  onSelect,
  onEditing,
  selectedGroups,
  onSelectGroup,
  incomingClip,
  onIncomingDone,
}: Props) {
  const { t } = useTranslation();
  const { run: openRun, live, restartNode, approvals, setFocusNode } = useOrbit();
  // B3 (G5): o grupo selecionado sozinho é o destino. O rascunho dele mora no
  // core com o id do grupo; o envio vai a cada membro (`composeSendGroup`).
  const graphGroups = graph.groups ?? [];
  const onlyGroup =
    selectedGroups.size === 1 && !nodes.some((n) => n.selected)
      ? (graphGroups.find((g) => selectedGroups.has(g.id)) ?? null)
      : null;
  // Um membro escolhido no Para: o canvas seleciona o card do grupo (nó
  // escondido nunca fica selecionado) e o destino é o membro, guardado aqui
  // enquanto o card dele for a seleção.
  const [memberPick, setMemberPick] = useState<string | null>(null);
  const picked =
    memberPick && onlyGroup?.members.includes(memberPick)
      ? (graph.nodes.find((n) => n.id === memberPick) ?? null)
      : null;
  useEffect(() => {
    if (memberPick && !picked) setMemberPick(null);
  }, [memberPick, picked]);
  /** Seleciona o destino; membro de grupo fica no `memberPick` (o card é a seleção). */
  const selectTarget = (nodeId: string) => {
    if (graphGroups.some((x) => x.id === nodeId)) {
      setMemberPick(null);
      onSelectGroup(nodeId);
      return;
    }
    const g = graphGroups.find((x) => x.members.includes(nodeId));
    setMemberPick(g ? nodeId : null);
    if (g) onSelectGroup(g.id);
    else onSelect(nodeId);
  };
  // O Para trocou de destino: com recorte no rascunho, ele (e o texto) vão
  // junto (decisão do dono, D1). `carryRef` é lido quando o rascunho do novo
  // destino volta do core.
  const carryRef = useRef<{ text: string; caret: number; mentions: Mention[]; clip: string } | null>(
    null,
  );
  const choose = (nodeId: string) => {
    carryClip(nodeId);
    selectTarget(nodeId);
  };
  const group = picked ? null : onlyGroup;
  const members = group
    ? group.members.flatMap((id) => {
        const n = graph.nodes.find((x) => x.id === id);
        return n ? [n] : [];
      })
    : [];
  const reach = group ? groupReach(members, runs) : null;
  // O destino do grupo é o primeiro membro com o id e o nome do grupo.
  const target: OrbitNode | null =
    picked ??
    (group && members.length > 0
      ? { ...members[0], id: group.id, title: group.name }
      : composeTarget(nodes));
  const targetRun = target && !group ? liveRunOf(runs, target) : null;
  const alive = reach ? reach.now.length + reach.waiting.length > 0 : targetRun !== null;
  const session = target && targetRun ? (targetRun.nodes[target.id]?.sessionId ?? null) : null;
  // Esperando o dono no terminal (permissão, pergunta): o Enter responderia (D1).
  const waiting = !group && target !== null && composeWaiting(targetRun, target.id);
  // C5 "Rodar nó": o ↻ do nó, só no run aberto e com o nó terminado, falho ou parado.
  const rerun =
    !group &&
    target !== null &&
    !alive &&
    nodeControls(target.kind, openRun, target.id, live).rerun;
  const inGroup = memberIds(graphGroups);
  // O resultado do último envio ao grupo: quem ficou, por quê e se o texto ficou.
  const [groupSent, setGroupSent] = useState<{
    sent: number;
    total: number;
    left: { title: string; reason: string; kept: boolean }[];
  } | null>(null);
  const stateOf = useCallback(
    (node: OrbitNode) => {
      const r = liveRunOf(runs, node);
      const label = composeState(graph, r, node.id);
      const n = r?.nodes[node.id];
      // Esperando o dono: âmbar, como a cápsula do canvas.
      const tone: NodeStatus | null =
        !r || !n ? null : n.waitingYou ? "waiting" : shownStatus(r, n);
      return { label, tone };
    },
    [runs, graph],
  );

  const [open, setOpen] = useState(false);
  const [text, setText] = useState("");
  const [caret, setCaret] = useState(0);
  const [mentions, setMentions] = useState<Mention[]>([]);
  // B7: o recorte anexado ao rascunho (id em memória no core). Vai em todo
  // guardar, prévia e envio — senão qualquer edição soltaria o anexo.
  const [clip, setClip] = useState<string | null>(null);
  const [clipShown, setClipShown] = useState<ClipInfo | null>(null);
  // O recorte que chegou e ainda espera o destino (o Para aberto).
  const [pending, setPending] = useState<IncomingClip | null>(null);
  const pendingRef = useRef<IncomingClip | null>(null);
  pendingRef.current = pending;
  const onIncomingDoneRef = useRef(onIncomingDone);
  onIncomingDoneRef.current = onIncomingDone;
  const [pref, setPref] = useState<RichInputPref>(DEFAULT_RICH_INPUT);
  // O atalho do Rich Input (⌘⇧G), que no Orbit abre o compositor.
  const [combo, setCombo] = useState(DEFAULT_BINDINGS.richInput);
  useEffect(() => {
    void getPref(BINDINGS_PREF_KEY)
      .then((raw) => setCombo(parseBindings(raw).richInput))
      .catch(() => {});
  }, []);
  const [multiline, setMultiline] = useState(true);
  const [warnArmed, setWarnArmed] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notes, setNotes] = useState<NoteState[]>([]);
  const [found, setFound] = useState<ComposeFiles>({ orphans: [], files: [] });
  const [selected, setSelected] = useState(0);
  // O `@` cujo menu o esc fechou: o texto fica, o menu não volta para ele.
  const [dismissedAt, setDismissedAt] = useState<number | null>(null);

  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const mirrorRef = useRef<HTMLDivElement>(null);

  // O rascunho em edição é de `owner`; o core o recebe com folga de digitação
  // e na hora de trocar de destino, fechar ou sair.
  const owner = useRef<string | null>(null);
  const latest = useRef({ text, caret, mentions, clip });
  latest.current = { text, caret, mentions, clip };
  const timer = useRef<number | null>(null);
  const dirty = useRef(false);
  const sending = useRef(false);
  const onDraftsRef = useRef(onDrafts);
  onDraftsRef.current = onDrafts;
  const flush = useCallback(() => {
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = null;
    const node = owner.current;
    if (!dirty.current || !node) return;
    dirty.current = false;
    const { text: tx, caret: c, mentions: ms, clip: cl } = latest.current;
    void setDraft(graphId, node, draftOf(tx, c, ms, cl))
      .then((ids) => onDraftsRef.current(ids))
      .catch((e) => {
        // Não guardou: o texto segue na caixa, e a próxima pausa tenta de novo.
        if (owner.current !== node) return;
        dirty.current = true;
        setError(String(e));
      });
  }, [graphId]);
  const schedule = useCallback(() => {
    dirty.current = true;
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = window.setTimeout(flush, SAVE_DEBOUNCE_MS);
  }, [flush]);
  useEffect(() => flush, [flush]);

  /**
   * D1: o recorte (e o texto) saem do rascunho de agora e vão para `to`. O
   * de agora fica sem o anexo e sem o texto (guardado já, pelo `flush` da
   * troca); o novo recebe os dois quando o rascunho dele voltar do core.
   */
  /** O recorte que ninguém adotou: sai do core e a espera acaba. */
  const dropPending = (p: IncomingClip) => {
    pendingRef.current = null;
    setPending(null);
    onIncomingDoneRef.current(null);
    void dropClip(graphId, p.browser, p.clip).catch(() => {});
  };

  const carryClip = (to: string) => {
    const now = latest.current;
    if (!now.clip || owner.current === null || owner.current === to) return;
    carryRef.current = { text: now.text, caret: now.caret, mentions: now.mentions, clip: now.clip };
    latest.current = { text: "", caret: 0, mentions: [], clip: null };
    dirty.current = true;
  };

  const resize = useCallback(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, MAX_HEIGHT_PX)}px`;
  }, []);

  const focusAt = useCallback(
    (at: number) =>
      requestAnimationFrame(() => {
        const el = textareaRef.current;
        if (!el) return;
        el.focus();
        el.setSelectionRange(at, at);
        resize();
      }),
    [resize],
  );

  // Abriu, ou trocou de destino: o rascunho de antes vai para o core e o do
  // nó novo volta com o cursor onde estava (C4).
  const targetId = open ? (target?.id ?? null) : null;
  // O destino cujo rascunho já voltou do core.
  const loaded = useRef<string | null>(null);
  useEffect(() => {
    if (owner.current === targetId) return;
    flush();
    owner.current = targetId;
    loaded.current = null;
    setWarnArmed(false);
    setError(null);
    setGroupSent(null);
    setDismissedAt(null);
    setClip(null);
    if (!targetId) return;
    let alive = true;
    void getDraft(graphId, targetId)
      .then((d) => {
        if (!alive || owner.current !== targetId) return;
        loaded.current = targetId;
        setText(d.text);
        setMentions(d.mentions);
        const at = Math.min(d.caret, d.text.length);
        setCaret(at);
        focusAt(at);
        // O recorte que chegou entra no rascunho do destino (no lugar de um
        // anterior) e vai ao core já; senão fica o que o rascunho tinha.
        // Só o destino escolhido adota o recorte: o de `orbit_design_target`
        // ou, sem ele, o que o dono escolheu no Para.
        const arrived = pendingRef.current;
        const carried = carryRef.current;
        carryRef.current = null;
        if (arrived && (arrived.to === null || arrived.to === targetId)) {
          pendingRef.current = null;
          setPending(null);
          setClip(arrived.clip);
          latest.current = { text: d.text, caret: at, mentions: d.mentions, clip: arrived.clip };
          dirty.current = true;
          flush();
          onIncomingDoneRef.current(targetId);
        } else if (carried) {
          // D1: o texto vem junto só se o rascunho daqui estava vazio (o do
          // dono não é apagado); o recorte vem sempre, no lugar de outro.
          const keep = d.text.trim().length > 0;
          const next = keep
            ? { text: d.text, caret: at, mentions: d.mentions, clip: carried.clip }
            : carried;
          setText(next.text);
          setMentions(next.mentions);
          setCaret(next.caret);
          focusAt(next.caret);
          setClip(carried.clip);
          latest.current = next;
          dirty.current = true;
          flush();
        } else {
          setClip(d.clip ?? null);
        }
      })
      .catch(() => {});
    void noteStates(graphId)
      .then((s) => alive && setNotes(s))
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [targetId, graphId, flush, focusAt]);

  useEffect(() => onEditing(targetId), [onEditing, targetId]);

  // B7: chegou um recorte. Com o rascunho do destino já à vista, entra
  // agora; senão quando ele carregar. Sem destino, a caixa abre com o Para.
  useEffect(() => {
    if (!incomingClip) return;
    // Um recorte anterior que ninguém escolheu sai do core (não fica pendurado).
    const before = pendingRef.current;
    if (before && before.clip !== incomingClip.clip) dropPending(before);
    pendingRef.current = incomingClip;
    setPending(incomingClip);
    setOpen(true);
    const node = owner.current;
    if (incomingClip.to !== null && node !== incomingClip.to) {
      // O destino padrão: seleciona (membro de grupo fica escolhido no card).
      selectTarget(incomingClip.to);
      return;
    }
    if (!node || loaded.current !== node) return;
    setPending(null);
    pendingRef.current = null;
    setClip(incomingClip.clip);
    latest.current = { ...latest.current, clip: incomingClip.clip };
    dirty.current = true;
    flush();
    onIncomingDoneRef.current(node);
    // Só quando chega um recorte novo.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [incomingClip, flush]);

  // O destino deixou de ser um Agente selecionado: fecha, guardando (o
  // recorte esperando destino segura a caixa aberta, com o Para). O ref: o
  // recorte pode ter chegado neste mesmo commit.
  useEffect(() => {
    if (open && !target && !pendingRef.current) setOpen(false);
  }, [open, target, pending]);

  // O anexo: a miniatura com as marcas, o tamanho, a url e as notas (do core).
  useEffect(() => {
    const id = clip ?? pending?.clip ?? null;
    if (!id) {
      setClipShown(null);
      return;
    }
    let alive = true;
    void clipInfo(id)
      .then((info) => alive && setClipShown(info))
      .catch((e) => {
        if (!alive) return;
        setClipShown(null);
        setError(String(e));
      });
    return () => {
      alive = false;
    };
  }, [clip, pending]);

  useEffect(() => {
    if (!open) return;
    void getPref(RICH_INPUT_PREF_KEY)
      .then((raw) => setPref(parseRichInputPref(raw)))
      .catch(() => {});
  }, [open]);

  // Sem bracketed paste na sessão do agente: uma linha só (a régua do Rich Input).
  useEffect(() => {
    if (!open || !session) {
      setMultiline(true);
      return;
    }
    void sessionBracketedPaste(session)
      .then(setMultiline)
      .catch(() => setMultiline(false));
    let unlisten: (() => void) | null = null;
    let disposed = false;
    void onSessionBracketedPaste(session, setMultiline).then((un) => {
      if (disposed) un();
      else unlisten = un;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [open, session]);

  // ⌘⇧G no Orbit: abre (ou foca) o compositor do Agente selecionado.
  const canOpen = target !== null;
  useEffect(() => {
    const onCompose = () => {
      if (!canOpen) return;
      setOpen(true);
      requestAnimationFrame(() => textareaRef.current?.focus());
    };
    window.addEventListener(ORBIT_COMPOSE_EVENT, onCompose);
    return () => window.removeEventListener(ORBIT_COMPOSE_EVENT, onCompose);
  }, [canOpen]);

  const rawQuery = useMemo(() => atQuery(text, caret), [text, caret]);
  const query = rawQuery && rawQuery.start !== dismissedAt ? rawQuery : null;
  // O `@` de um chip (o cursor logo depois dele) não é consulta nova.
  const inChip = useMemo(
    () =>
      query !== null &&
      mentionSpans(text, mentions).some((s) => query.start >= s.start && query.start < s.end),
    [query, text, mentions],
  );
  const active = inChip ? null : query;

  useEffect(() => {
    if (!active) {
      setFound({ orphans: [], files: [] });
      return;
    }
    // Resposta de uma consulta velha que chega depois da nova não vale.
    let current = true;
    const timer = window.setTimeout(() => {
      void composeFiles(graphId, active.query, FILE_LIMIT)
        .then((f) => current && setFound(f))
        .catch(() => current && setFound({ orphans: [], files: [] }));
    }, QUERY_DEBOUNCE_MS);
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
  }, [graphId, active?.query, active !== null]);

  const items: MentionItem[] = useMemo(
    () =>
      active && target
        ? mentionItems({
            nodes: graph.nodes,
            edges: graph.edges,
            target: target.id,
            notes,
            orphans: found.orphans,
            files: found.files,
            query: active.query,
            nodeState: (n) => {
              const s = stateOf(n).label;
              return t(s.key, s.params);
            },
          })
        : [],
    [active, target, graph, notes, found, stateOf, t],
  );
  const menuOpen = items.length > 0;
  useEffect(() => setSelected(0), [active?.query, active !== null]);
  // A lista muda por baixo (resposta nova): o item marcado nunca sai dela.
  const current = Math.min(selected, Math.max(items.length - 1, 0));

  // O que chega ao agente, perguntado ao core (a mesma resolução do envio).
  const [goes, setGoes] = useState<Goes>(NO_GOES);
  // O recorte em cada membro do grupo (B7): quem não lê imagem é avisado pelo nome.
  const [memberClips, setMemberClips] = useState<{ name: string; clip: ClipGoes | null }[]>([]);
  const liveNow = liveMentions(text, mentions);
  const goesKey = JSON.stringify([liveNow, clip]);
  useEffect(() => {
    if (!open || !target || (liveNow.length === 0 && !clip)) {
      setGoes(NO_GOES);
      setMemberClips([]);
      return;
    }
    let current = true;
    const draft = draftOf(text, 0, liveNow, clip);
    const timer = window.setTimeout(() => {
      // O grupo manda o mesmo texto a cada um: o primeiro membro mostra o que chega.
      void composeGoes(graphId, group ? (group.members[0] ?? target.id) : target.id, draft)
        .then((g) => current && setGoes(g))
        .catch(() => current && setGoes(NO_GOES));
      // O recorte vai a cada membro pelo runner dele: pergunta a cada um.
      if (group && clip) {
        void Promise.all(
          members.map((m) =>
            composeGoes(graphId, m.id, draft)
              .then((g) => ({ name: m.title, clip: g.clip ?? null }))
              .catch(() => ({ name: m.title, clip: null })),
          ),
        ).then((list) => current && setMemberClips(list));
      } else {
        setMemberClips([]);
      }
    }, QUERY_DEBOUNCE_MS);
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
    // O texto só importa pelas menções vivas (a chave); o resto não refaz.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, target?.id, graphId, goesKey, runs]);

  const edit = (next: string, at: number, ms: Mention[] = mentions) => {
    if (!draftFits(next)) {
      setError(t("orbitComposeTooLong", { max: MAX_DRAFT_CHARS }));
      return;
    }
    setText(next);
    setCaret(at);
    setMentions(liveMentions(next, ms));
    setWarnArmed(false);
    setError(null);
    schedule();
  };

  const pick = (item: MentionItem | undefined) => {
    if (!active || !item) return;
    const d = insertMention(text, caret, active, item.mention, mentions);
    if (d.mentions.length > MAX_MENTIONS) {
      setError(t("orbitComposeTooManyMentions", { max: MAX_MENTIONS }));
      return;
    }
    edit(d.text, d.caret, d.mentions);
    focusAt(d.caret);
  };

  const close = () => {
    flush();
    // Fechou sem o recorte entrar em rascunho: ele sai do core.
    if (pendingRef.current) dropPending(pendingRef.current);
    setOpen(false);
  };

  /** O × do anexo: sai deste rascunho (o core guarda o resto dele). */
  const removeClip = () => {
    const id = clip;
    if (!id || !target) return;
    setClip(null);
    latest.current = { ...latest.current, clip: null };
    void dropClip(graphId, target.id, id)
      .then((ids) => onDrafts(ids))
      .catch((e) => setError(String(e)));
  };

  const attach = async () => {
    const picked = await openDialog({ multiple: false }).catch(() => null);
    if (typeof picked !== "string") return;
    const rel = relToGraph(graphDir, picked);
    const at = { start: caret, query: "" };
    const d = rel
      ? insertMention(text, caret, at, { kind: "file", label: rel, path: rel }, mentions)
      : {
          text: `${text.slice(0, caret)}@${picked} ${text.slice(caret)}`,
          caret: caret + picked.length + 2,
          mentions,
        };
    edit(d.text, d.caret, d.mentions);
    focusAt(d.caret);
  };

  const sendCombo = pref.submitWithCtrlEnter ? formatCombo(SEND_PROMPT_COMBO) : "↵";
  // Só o recorte, sem texto, também vai (o core aceita).
  const canSend =
    (reach ? reach.now.length > 0 : alive && !waiting) && (text.trim().length > 0 || clip !== null);

  const submit = async () => {
    if (!target || !canSend || sending.current) return;
    sending.current = true;
    try {
      await send(target.id);
    } finally {
      sending.current = false;
    }
  };

  const send = async (nodeId: string) => {
    setError(null);
    const draft = draftOf(text, caret, mentions, clip);
    if (pref.warnOnSensitivePrompt && !warnArmed) {
      // C6 com o recorte: o texto do dono ou o recorte (página, notas) (B7).
      const sensitive = await composeSensitive(graphId, draft).catch(() => false);
      if (sensitive) {
        setWarnArmed(true);
        return;
      }
    }
    setWarnArmed(false);
    // O envio leva o rascunho de agora (o core o guarda antes de escrever, e
    // ele fica se a escrita falhar); nada de guardar por cima depois.
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = null;
    dirty.current = false;
    if (group) {
      let everyone = false;
      try {
        const res = await composeSendGroup(graphId, group.id, draft);
        everyone = res.left.length === 0;
        onDrafts(res.drafts);
        setGroupSent({ sent: res.sent.length, total: res.total, left: res.left });
        // O core só limpa o rascunho do grupo quando todos os que ficaram
        // guardaram o texto: senão ele segue na caixa.
        if (res.sent.length === 0 || !res.left.every((l) => l.kept)) return;
      } catch (e) {
        setError(String(e));
        return;
      }
      setText("");
      setCaret(0);
      setMentions([]);
      setClip(null);
      if (pref.autoDismiss && everyone) setOpen(false);
      else focusAt(0);
      return;
    }
    try {
      const left = await composeSend(graphId, nodeId, draft);
      onDrafts(left);
    } catch (e) {
      setError(String(e));
      return;
    }
    setText("");
    setCaret(0);
    setMentions([]);
    setClip(null);
    if (pref.autoDismiss) setOpen(false);
    else focusAt(0);
  };

  const onKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (menuOpen) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        const delta = e.key === "ArrowDown" ? 1 : -1;
        setSelected((current + delta + items.length) % items.length);
        return;
      }
      if (e.key === "Tab" || e.key === "Enter") {
        e.preventDefault();
        pick(items[current]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        if (active) setDismissedAt(active.start);
        return;
      }
    }
    if (e.key === "Backspace") {
      const el = e.currentTarget;
      const erased = eraseChip(text, el.selectionStart, el.selectionEnd, mentions);
      if (erased) {
        e.preventDefault();
        edit(erased.text, erased.caret);
        focusAt(erased.caret);
        return;
      }
    }
    if (e.key === "Enter") {
      const action = enterAction(
        { shift: e.shiftKey, ctrlOrMeta: e.ctrlKey || e.metaKey },
        pref.submitWithCtrlEnter,
      );
      if (action === "submit") {
        e.preventDefault();
        if (!sendBlocked({ repeat: e.repeat, sending: sending.current })) void submit();
        return;
      }
      if (action === "none" || !multiline) {
        e.preventDefault();
        if (!multiline && action === "newline") setError(t("richInputSingleLine"));
        return;
      }
      if (e.ctrlKey || e.metaKey) {
        e.preventDefault();
        edit(`${text.slice(0, caret)}\n${text.slice(caret)}`, caret + 1);
        focusAt(caret + 1);
      }
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      close();
    }
  };

  const syncCaret = () => {
    const el = textareaRef.current;
    if (el) setCaret(el.selectionStart ?? 0);
  };

  const agents = graph.nodes.filter((n) => n.kind.type === "agent");
  /** O menu Para (C4): grupos e agentes do grafo; `current` ganha o ✓. */
  const paraMenu = (current: string | null) => (
    <DropdownMenuContent side="top" align="start" sideOffset={8} className="min-w-[300px]">
      {graphGroups.length > 0 && (
        <>
          <DropdownMenuLabel>{t("orbitComposeGroups")}</DropdownMenuLabel>
          {graphGroups.map((g) => (
            <DropdownMenuItem
              key={g.id}
              onSelect={() => {
                carryClip(g.id);
                setMemberPick(null);
                onSelectGroup(g.id);
              }}
              className="gap-2 text-[12px]"
            >
              <span className="flex text-tyba-amber">
                <UsersThree size={13} />
              </span>
              <span className="min-w-0 truncate">{g.name}</span>
              <span className="ml-auto inline-flex items-center gap-1.5">
                {drafts.has(g.id) && g.id !== current && <DraftPill />}
                <span className="text-[11px] text-tyba-text-faint">{g.members.length}</span>
                {g.id === current && <Check size={13} className="text-tyba-text-faint" />}
              </span>
            </DropdownMenuItem>
          ))}
        </>
      )}
      <DropdownMenuLabel>{t("orbitComposeAgents")}</DropdownMenuLabel>
      {agents.map((n) => {
        const s = stateOf(n);
        return (
          <DropdownMenuItem
            key={n.id}
            onSelect={() => choose(n.id)}
            className={`gap-2 text-[12px] ${s.tone ? "" : "text-tyba-text-faint"}`}
          >
            <span className={`flex ${TONE.agent}`}>
              <KindIcon tone="agent" node={n} size={13} />
            </span>
            <span className="min-w-0 truncate">{n.title}</span>
            {inGroup.has(n.id) && (
              <span className="text-[11px] text-tyba-text-faint">{t("orbitComposeInGroup")}</span>
            )}
            <span className="ml-auto inline-flex items-center gap-1.5">
              {drafts.has(n.id) && n.id !== current && <DraftPill />}
              <Tint label={s.label} tone={s.tone} />
              {n.id === current && <Check size={13} className="text-tyba-text-faint" />}
            </span>
          </DropdownMenuItem>
        );
      })}
      <DropdownMenuSeparator />
      <div className="px-3 pt-0.5 pb-1 text-[10.5px] text-tyba-text-faint">
        {graphGroups.length > 0 ? t("orbitComposeMemberOnly") : t("orbitComposeTerminalOut")}
      </div>
    </DropdownMenuContent>
  );

  if (!target) {
    // B7, decisão 7: o recorte sem destino padrão abre com o Para aberto.
    if (!open || !pending) return null;
    return (
      <div className={`pointer-events-none ${DOCK}`}>
        <div
          role="dialog"
          aria-label={t("orbitComposePickTarget")}
          className={`pointer-events-auto relative flex w-[700px] max-w-[calc(100%-24px)] flex-col pb-2.5 ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`}
        >
          <div className="flex h-[42px] items-center gap-2 pr-2 pl-3.5 text-[12px] shadow-[inset_0_-1px_0_var(--tyba-line)]">
            <span className="text-[11.5px] text-tyba-text-faint">{t("orbitComposeTo")}</span>
            <DropdownMenu defaultOpen>
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  className="relative inline-flex h-[26px] min-w-0 items-center gap-1.5 rounded-[6px] pr-1.5 pl-2 whitespace-nowrap text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border-field)] data-[state=open]:bg-tyba-raised data-[state=open]:shadow-[inset_0_0_0_1px_var(--tyba-border-strong)]"
                >
                  {t("orbitComposePickTarget")}
                  <CaretDown size={12} className="text-tyba-text-faint" />
                </button>
              </DropdownMenuTrigger>
              {paraMenu(null)}
            </DropdownMenu>
            <span className="flex-1" />
            <button
              type="button"
              aria-label={t("close")}
              title={t("close")}
              onClick={close}
              className="flex rounded-[5px] p-1.5 text-tyba-text-faint hover:bg-tyba-text/[.06] hover:text-tyba-text"
            >
              <X size={14} />
            </button>
          </div>
          {clipShown && <ClipPiece info={clipShown} notice={null} onDrop={close} />}
        </div>
      </div>
    );
  }

  const { label: targetLabel, tone: targetTone } = stateOf(target);
  if (!open) {
    if (!alive) return null;
    return (
      <div className={`pointer-events-none ${DOCK}`}>
        <button
          type="button"
          onClick={() => {
            setOpen(true);
            requestAnimationFrame(() => textareaRef.current?.focus());
          }}
          className={`pointer-events-auto flex h-[38px] items-center gap-2.5 pr-2 pl-3.5 text-[12px] whitespace-nowrap text-tyba-text-muted ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`}
        >
          <PencilSimple size={14} />
          {group && <UsersThree size={13} className="text-tyba-amber" />}
          <span>
            {t("orbitComposeWriteTo")} <b className="font-medium text-tyba-text">{target.title}</b>
          </span>
          <Shortcut combo={combo} joined />
        </button>
      </div>
    );
  }

  // O recorte (B7) vem primeiro, como o core monta: o `@caminho` da imagem
  // (só para quem lê imagem) e as notas.
  const clipGoes = goes.clip ?? null;
  const notice = clipNotice(group ? memberClips : [{ name: target.title, clip: clipGoes }]);
  const goesParts: ReactNode[] = [
    ...(clipGoes?.path
      ? [
          <span key="clip" className="font-mono text-tyba-text-muted">
            @{clipGoes.path}
          </span>,
        ]
      : []),
    ...goes.paths.map((p) => (
      <span key={`p:${p}`} className="font-mono text-tyba-text-muted">
        @{p}
      </span>
    )),
  ];
  const phrases = [
    ...(clipGoes ? [t("orbitComposeGoesClip", { count: clipGoes.marks })] : []),
    ...goes.turns.map((name) => t("orbitComposeGoesTurn", { name })),
    ...goes.screens.map((name) => t("orbitComposeGoesScreen", { name })),
    ...goes.texts.map((name) => t("orbitComposeGoesText", { name })),
  ];
  phrases.forEach((what, i) =>
    goesParts.push(
      <span key={`w:${i}`}>
        {goesParts.length > 0 ? t("orbitComposeGoesAnd", { what }) : what}
      </span>,
    ),
  );

  // A pasta das notas, como o core a mostra (quadro: ".tyba/notas").
  const anyNote = notes.map(notePath).find((p) => p !== null) ?? found.orphans[0] ?? null;
  const notesDir = anyNote ? anyNote.slice(0, anyNote.lastIndexOf("/")) : null;
  const groups: { id: MentionItem["group"]; title: string; hint: string | null }[] = [
    { id: "nodes", title: t("orbitComposeNodes"), hint: t("orbitComposeNodesHint") },
    { id: "notes", title: t("orbitComposeNotes"), hint: notesDir },
    { id: "files", title: t("orbitComposeFiles"), hint: t("orbitComposeFilesHint") },
  ];

  return (
    <div className={`pointer-events-none ${DOCK}`}>
      {/* O menu do @ fica fora da placa: dentro dela o desfoque não passa. */}
      <div className="pointer-events-auto relative w-[700px] max-w-[calc(100%-24px)]">
        {menuOpen && (
          <div
            role="listbox"
            aria-label={t("orbitComposeNodes")}
            className="absolute bottom-[calc(100%+8px)] left-[96px] z-20 flex max-h-[360px] w-[440px] max-w-[calc(100%-110px)] flex-col overflow-y-auto tyba-mk-glass is-float rounded-[14px] border border-[var(--tyba-mk-glass-edge,var(--tyba-border))] bg-tyba-overlay/[.97] p-1.5 backdrop-blur-xl [box-shadow:var(--tyba-edge),var(--tyba-shadow-lg)]"
          >
            {groups.map((g) => {
              const list = items.filter((i) => i.group === g.id);
              if (list.length === 0) return null;
              return (
                <div key={g.id} className="flex flex-col">
                  <div className="flex items-center justify-between px-2 pt-2 pb-[3px] text-[10px] tracking-[.08em] text-tyba-text-faint uppercase first:pt-1">
                    <span>{g.title}</span>
                    {g.hint && <span className="normal-case tracking-normal">{g.hint}</span>}
                  </div>
                  {list.map((item) => {
                    const index = items.indexOf(item);
                    const node =
                      item.mention.kind === "node"
                        ? graph.nodes.find(
                            (n) => n.id === (item.mention as { nodeId: string }).nodeId,
                          )
                        : undefined;
                    return (
                      <button
                        key={item.key}
                        type="button"
                        role="option"
                        aria-selected={index === current}
                        onMouseDown={(e) => {
                          e.preventDefault();
                          pick(item);
                        }}
                        onMouseEnter={() => setSelected(index)}
                        className={`flex min-w-0 items-center gap-2 rounded-[8px] px-2 py-1.5 text-left text-[12px] whitespace-nowrap text-tyba-text ${
                          index === current
                            ?"bg-[var(--tyba-glass-active)] [box-shadow:var(--tyba-pill-on)]"
                            : ""
                        }`}
                      >
                        <span className={`flex shrink-0 ${TONE[item.tone]}`}>
                          <KindIcon tone={item.tone} node={node} size={13} />
                        </span>
                        <span
                          className={`min-w-0 truncate ${item.group === "files" ? "font-mono" : ""}`}
                        >
                          <Highlight text={item.label} match={item.match} />
                        </span>
                        {item.sub && (
                          <span className="ml-auto min-w-0 truncate pl-3 text-[11px] text-tyba-text-faint">
                            {t(item.sub.key, {
                              ...item.sub.params,
                              ...(item.sub.params?.kind
                                ? { kind: t(`orbitEdge_${item.sub.params.kind}`) }
                                : {}),
                            })}
                          </span>
                        )}
                      </button>
                    );
                  })}
                </div>
              );
            })}
            <div className="mt-1 flex gap-3.5 px-2 pt-[7px] pb-[3px] text-[10.5px] whitespace-nowrap text-tyba-text-faint shadow-[inset_0_1px_0_var(--tyba-line)]">
              <span className="inline-flex items-center gap-[5px]">
                <Kbd>↑</Kbd>
                <Kbd>↓</Kbd>
                {t("orbitComposeNavigate")}
              </span>
              <span className="inline-flex items-center gap-[5px]">
                <Kbd>↵</Kbd>
                {t("orbitComposeOr")}
                <Kbd>⇥</Kbd>
                {t("orbitComposeInsert")}
              </span>
              <span className="inline-flex items-center gap-[5px]">
                <Kbd>esc</Kbd>
                {t("orbitComposeCloseMenu")}
              </span>
            </div>
          </div>
        )}

        <div
          role="dialog"
          aria-label={t("orbitComposePlaceholder", { name: target.title })}
          className={`relative flex w-full flex-col ${PLATE} ${PLATE_LINE} ${PLATE_ACRYLIC}`}
        >
          <div className="flex h-[42px] items-center gap-2 pr-2 pl-3.5 text-[12px] shadow-[inset_0_-1px_0_var(--tyba-line)]">
            <span className="text-[11.5px] text-tyba-text-faint">{t("orbitComposeTo")}</span>
            <DropdownMenu
              onOpenChange={(o) => {
                if (o) flush();
              }}
            >
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  className="relative inline-flex h-[26px] min-w-0 items-center gap-1.5 rounded-[6px] pr-1.5 pl-2 whitespace-nowrap text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-field)] data-[state=open]:bg-tyba-raised data-[state=open]:shadow-[inset_0_0_0_1px_var(--tyba-border-strong)]"
                >
                  {group ? (
                    <>
                      <span className="flex text-tyba-amber">
                        <UsersThree size={13} />
                      </span>
                      <span className="min-w-0 truncate">{target.title}</span>
                      <span className="inline-flex h-[18px] shrink-0 items-center rounded-[5px] px-1.5 text-[10.5px] text-tyba-text-muted shadow-[inset_0_0_0_1px_var(--tyba-border-field)]">
                        {members.length}
                      </span>
                      <MemberDots
                        states={members.map((m) => memberState(openRun, m.id, approvals.has(m.id)))}
                      />
                    </>
                  ) : (
                    <>
                      <span className={`flex ${TONE.agent}`}>
                        <KindIcon tone="agent" node={target} size={13} />
                      </span>
                      <span className="min-w-0 truncate">{target.title}</span>
                      <Tint label={targetLabel} tone={targetTone} />
                    </>
                  )}
                  <CaretDown size={12} className="text-tyba-text-faint" />
                </button>
              </DropdownMenuTrigger>
              {paraMenu(target.id)}
            </DropdownMenu>
            <span className="flex-1" />
            <span className="text-[11.5px] text-tyba-text-faint">{t("orbitComposeEscKeeps")}</span>
            <button
              type="button"
              aria-label={t("close")}
              title={t("close")}
              onClick={close}
              className="flex rounded-[5px] p-1.5 text-tyba-text-faint hover:bg-tyba-text/[.06] hover:text-tyba-text"
            >
              <X size={14} />
            </button>
          </div>

          {reach && (reach.waiting.length > 0 || reach.off.length > 0) && (
            // G5: quem fica no rascunho e por quê; os outros recebem agora.
            <div className="mx-3.5 mt-2.5 grid grid-cols-[auto_1fr_auto] items-center gap-2.5 rounded-[8px] border border-[var(--tyba-border-field)] bg-tyba-text/[.02] px-2.5 py-[9px] text-[11.5px] leading-[17px] text-tyba-text-muted">
              <span className="flex size-[22px] items-center justify-center rounded-[6px] bg-[color-mix(in_srgb,currentColor_var(--tyba-tint-alpha),transparent)] text-tyba-amber">
                <Warning size={13} />
              </span>
              <span>
                <b className="font-medium text-tyba-text">
                  {t("orbitComposeGroupLeft", {
                    count: reach.waiting.length + reach.off.length,
                  })}
                </b>{" "}
                {joinAnd(
                  [
                    ...reach.waiting.map((n) => t("orbitComposeGroupWaitingWho", { name: n.title })),
                    ...reach.off.map((n) => t("orbitComposeGroupOffWho", { name: n.title })),
                  ],
                  (a, b) => t("orbitComposeGroupAnd", { a, b }),
                )}
                .{" "}
                {reach.now.length === 0
                  ? t("orbitComposeGroupNone")
                  : t("orbitComposeGroupOthers", { count: reach.now.length })}
              </span>
              {reach.waiting.length > 0 ? (
                <button
                  type="button"
                  onClick={() => setFocusNode(reach.waiting[0].id)}
                  className="inline-flex h-[26px] items-center gap-1.5 rounded-[6px] px-2.5 text-[11.5px] font-medium whitespace-nowrap text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-field)] hover:bg-tyba-text/[.06]"
                >
                  <Terminal size={11} />
                  {t("orbitComposeOpenMember", { name: reach.waiting[0].title })}
                </button>
              ) : (
                <span />
              )}
            </div>
          )}

          {!group && (!alive || waiting) && (
            <div className="mx-3.5 mt-2.5 grid grid-cols-[auto_1fr_auto] items-center gap-2.5 rounded-[8px] border border-[var(--tyba-border-field)] bg-tyba-text/[.02] px-2.5 py-[9px] text-[11.5px] leading-[17px] text-tyba-text-muted">
              <span className="flex size-[22px] items-center justify-center rounded-[6px] bg-[color-mix(in_srgb,currentColor_var(--tyba-tint-alpha),transparent)] text-tyba-amber">
                <Warning size={13} />
              </span>
              <span>
                <b className="font-medium text-tyba-text">
                  {alive
                    ? t("orbitComposeWaiting", { name: target.title })
                    : t("orbitComposeNotRunning", { name: target.title })}
                </b>{" "}
                {alive
                  ? t(clip ? "orbitComposeWaitingBodyClip" : "orbitComposeWaitingBody")
                  : t("orbitComposeNotRunningBody")}
              </span>
              {rerun ? (
                <button
                  type="button"
                  onClick={() => restartNode(target.id)}
                  className="inline-flex h-[26px] items-center gap-1.5 rounded-[6px] px-2.5 text-[11.5px] font-medium whitespace-nowrap text-tyba-text shadow-[inset_0_0_0_1px_var(--tyba-border-field)] hover:bg-tyba-text/[.06]"
                >
                  <Play size={11} weight="fill" />
                  {t("orbitComposeRunNode")}
                </button>
              ) : (
                <span />
              )}
            </div>
          )}

          {clip && clipShown && (
            <ClipPiece
              info={clipShown}
              notice={notice}
              onDrop={removeClip}
            />
          )}

          <div className="px-3.5 pt-2.5">
            <div className="relative rounded-[6px] border border-tyba-border-strong bg-tyba-sunken focus-within:border-tyba-green/50">
              <div
                ref={mirrorRef}
                aria-hidden
                className="pointer-events-none absolute inset-0 overflow-hidden px-2.5 py-1.5 font-mono text-[13px] leading-6 break-words whitespace-pre-wrap text-tyba-text"
              >
                {segments(text, mentions, active, caret).map((s, i) =>
                  s.kind === "text" ? (
                    <span key={i}>{s.text}</span>
                  ) : s.kind === "query" ? (
                    <span key={i} className="text-tyba-green">
                      {s.text}
                    </span>
                  ) : (
                    <Chip key={i} text={s.text} mention={s.mention} nodes={graph.nodes} />
                  ),
                )}
                {text.endsWith("\n") && "​"}
              </div>
              <textarea
                ref={textareaRef}
                value={text}
                rows={1}
                // Campo técnico nasce sem correção (regra 29, como o Rich Input).
                spellCheck={false}
                autoCapitalize="off"
                autoCorrect="off"
                placeholder={t("orbitComposePlaceholder", { name: target.title })}
                onChange={(e) => {
                  edit(e.target.value, e.target.selectionStart ?? 0);
                  setDismissedAt((d) => (d !== null && e.target.value[d] === "@" ? d : null));
                  resize();
                }}
                onKeyDown={onKeyDown}
                onKeyUp={syncCaret}
                onClick={syncCaret}
                onScroll={(e) => {
                  if (mirrorRef.current) mirrorRef.current.scrollTop = e.currentTarget.scrollTop;
                }}
                className={`relative block max-h-[168px] ${clip ? "min-h-[52px]" : "min-h-[72px]"} w-full resize-none bg-transparent px-2.5 py-1.5 font-mono text-[13px] leading-6 break-words whitespace-pre-wrap text-transparent caret-tyba-text outline-none placeholder:text-tyba-text-faint`}
              />
            </div>
          </div>

          {group && reach ? (
            // G5: "chega a cada um: o mesmo texto e @path · agora: a, c".
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3.5 pt-[7px] text-[11px] text-tyba-text-faint">
              <span>{t("orbitComposeGoesEach")}</span>
              <span>{t("orbitComposeGoesSame")}</span>
              {goesParts}
              {reach.now.length > 0 && (
                <span>{t("orbitComposeGoesNow", { names: reach.now.map((n) => n.title).join(", ") })}</span>
              )}
            </div>
          ) : (
            !goesEmpty(goes) && (
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3.5 pt-[7px] text-[11px] text-tyba-text-faint">
                <span>{t("orbitComposeGoes", { name: target.title })}</span>
                {goesParts}
              </div>
            )
          )}
          {groupSent && (
            // O resultado do envio ao grupo: quem ficou, o motivo do core e o rascunho.
            <div className="flex flex-col gap-0.5 px-3.5 pt-[7px] text-[11.5px]">
              <span className={groupSent.left.length ? "text-tyba-amber" : "text-tyba-green"}>
                {t("orbitComposeGroupSent", { sent: groupSent.sent, total: groupSent.total })}
              </span>
              {groupSent.left.map((l, i) => (
                <span key={i} className="text-tyba-text-muted">
                  {t(l.kept ? "orbitComposeGroupKept" : "orbitComposeGroupOwn", {
                    name: l.title,
                    reason: l.reason,
                  })}
                </span>
              ))}
            </div>
          )}
          {warnArmed && (
            <div className="flex items-center gap-2 px-3.5 pt-[7px] text-[11.5px] text-tyba-amber">
              <Warning size={13} />
              {t("orbitComposeSensitive", { combo: sendCombo })}
            </div>
          )}
          {(error || (!multiline && alive)) && (
            <div className="flex items-center gap-2 px-3.5 pt-[7px] text-[11.5px]">
              {!multiline && (
                <span className="text-tyba-text-faint">{t("richInputSingleLine")}</span>
              )}
              {error && <span className="text-tyba-red">{error}</span>}
            </div>
          )}

          <div className="flex items-center gap-2 pt-2 pr-2.5 pb-2.5 pl-2 text-[11px] text-tyba-text-faint">
            <button
              type="button"
              onClick={() => void attach()}
              title={t("orbitComposeAttach")}
              className="flex rounded-[5px] p-1.5 text-tyba-text-muted hover:bg-tyba-text/[.06] hover:text-tyba-text"
            >
              <Paperclip size={15} />
            </button>
            <span className="truncate">
              {t("orbitComposeHint", {
                newline: pref.submitWithCtrlEnter ? "↵" : formatCombo(SEND_PROMPT_COMBO),
              })}
            </span>
            <span className="flex-1" />
            <button
              type="button"
              disabled={!canSend}
              onClick={() => void submit()}
              className={`inline-flex h-[30px] items-center gap-[7px] rounded-[6px] px-3 text-[12px] font-medium whitespace-nowrap [&_kbd]:border-black/20! [&_kbd]:bg-black/[.08]! [&_kbd]:text-inherit! [&_kbd]:shadow-none! ${
                warnArmed
                  ? "bg-[color-mix(in_srgb,var(--tyba-amber-fill)_20%,transparent)] text-tyba-amber"
                  : canSend
                    ? "bg-[var(--tyba-primary)] text-tyba-text-inverse"
                    : "bg-tyba-text/[.12] text-tyba-text-faint"
              }`}
            >
              {warnArmed ? <Warning size={13} /> : <PaperPlaneRight size={13} />}
              {warnArmed
                ? t("orbitComposeSendAnyway")
                : reach
                  ? t("orbitComposeSendTo", { n: reach.now.length, total: members.length })
                  : t("orbitComposeSend")}
              <Kbd>{sendCombo}</Kbd>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

/**
 * O anexo do recorte (B7, D3): contorno inteiro na cor do Navegador,
 * miniatura com as marcas, tamanho, url e as notas numeradas; o × tira.
 * `notice`: o destino (ou membros do grupo) não lê imagem (decisão 9) e vão
 * só as notas; ou o motivo do core para não haver caminho.
 */
function ClipPiece({
  info,
  notice,
  onDrop,
}: {
  info: ClipInfo;
  notice: ReturnType<typeof clipNotice>;
  onDrop: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="mx-3.5 mt-2.5 flex items-center gap-3 rounded-[8px] border border-[color-mix(in_srgb,var(--tyba-cyan)_38%,transparent)] bg-[color-mix(in_srgb,var(--tyba-cyan)_5%,transparent)] p-2">
      <span className="relative h-20 w-[132px] shrink-0 overflow-hidden rounded-[5px] shadow-[0_0_0_1px_var(--tyba-border-field)]">
        <img
          src={`data:image/png;base64,${info.pngB64}`}
          alt=""
          draggable={false}
          className="absolute inset-0 h-full w-full object-cover object-left-top"
        />
      </span>
      <div className="flex min-w-0 flex-1 flex-col gap-[3px] text-[11.5px] text-tyba-text-muted">
        <b className="flex items-center gap-1.5 font-medium text-tyba-text">
          <ImageIcon size={13} />
          {t("orbitComposeClip", { count: info.marks })}
          <span className="font-normal text-tyba-text-faint">
            · {info.width} × {info.height} px
          </span>
        </b>
        <span className="truncate font-mono text-[11px] text-tyba-text-faint">{info.url}</span>
        <ol className="m-0 flex list-none flex-col gap-px p-0">
          {info.notes.map((line) => {
            const { n, note } = splitNote(line);
            return (
              <li key={n} className="truncate">
                <i className="mr-1.5 text-tyba-cyan not-italic">{n}</i>
                {note}
              </li>
            );
          })}
        </ol>
        {notice && (
          <span className="text-tyba-amber">
            {notice.kind === "noImage"
              ? t("orbitComposeClipNoImage", {
                  count: notice.names.length,
                  name: notice.names.join(", "),
                })
              : notice.why}
          </span>
        )}
      </div>
      <button
        type="button"
        aria-label={t("orbitComposeClipDrop")}
        title={t("orbitComposeClipDrop")}
        onClick={onDrop}
        className="flex self-start rounded-[5px] p-1.5 text-tyba-text-faint hover:bg-tyba-text/[.06] hover:text-tyba-text"
      >
        <X size={14} />
      </button>
    </div>
  );
}

/** "a, b, e c": a lista do aviso do grupo, com o "e" no fim. */
function joinAnd(items: readonly string[], and: (a: string, b: string) => string): string {
  if (items.length <= 1) return items[0] ?? "";
  return and(items.slice(0, -1).join(", "), items[items.length - 1]);
}

/**
 * O chip por trás da caixa (C3): cor do tipo, contorno inteiro, e o ícone no
 * lugar do `@` — com a largura de um caractere, para o texto da caixa por
 * cima não sair do lugar.
 */
function Chip({
  text,
  mention,
  nodes,
}: {
  text: string;
  mention: Mention;
  nodes: readonly OrbitNode[];
}) {
  const tone = mentionTone(mention, nodes);
  const node = mention.kind === "node" ? nodes.find((n) => n.id === mention.nodeId) : undefined;
  return (
    <span
      className={`rounded-[3px] bg-[color-mix(in_srgb,currentColor_12%,transparent)] [box-decoration-break:clone] shadow-[0_0_0_2px_color-mix(in_srgb,currentColor_12%,transparent),0_0_0_3px_color-mix(in_srgb,currentColor_32%,transparent)] ${TONE[tone]}`}
    >
      <span className="inline-flex w-[1ch] justify-center align-[-1px]">
        <KindIcon tone={tone} node={node} size={11} />
      </span>
      <span className="text-tyba-text">{text.slice(1)}</span>
    </span>
  );
}
