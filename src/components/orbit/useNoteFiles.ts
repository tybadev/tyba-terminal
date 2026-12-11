import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type Dispatch,
  type SetStateAction,
} from "react";
import { listen } from "@tauri-apps/api/event";
import { useTranslation } from "react-i18next";
import { open as openDialog } from "@tauri-apps/plugin-dialog";

import { writeClipboardText } from "@/lib/clipboard";
import { translateError } from "@/lib/errors";
import {
  getGraph,
  NOTE_CHANGED_EVENT,
  NOTE_CONFLICT_EVENT,
  NOTE_ERROR_EVENT,
  NOTE_MISSING_EVENT,
  NOTE_SENSITIVE_EVENT,
  noteStates,
  openNoteInEditor,
  resolveNote,
  revealNote,
  rewriteNote,
  saveGraph,
  type Graph,
  type NoteEvent,
  type OrbitNode,
} from "@/lib/orbit";
import {
  NOTE_FLASH_MS,
  adoptChanged,
  applyNoteEvent,
  changedLines,
  clearFlash,
  markCopied,
  notePath,
  reconcileNote,
  restoreBases,
  takeBases,
  unsavedOnReadOnly,
  viewsFromStates,
  type NoteView,
  type NoteViews,
} from "@/lib/orbitNoteFile";
import type { OrbitFlowNode } from "./nodes/NodeFrame";

/** O que o nó Nota usa do arquivo dele (B5, quadro NotaNoDisco). */
export interface NoteFiles {
  views: NoteViews;
  /** N3: Recarregar (`false`) ou Manter a minha (`true`). */
  resolve: (nodeId: string, keepMine: boolean) => void;
  /** N4: Gravar de novo. */
  rewrite: (nodeId: string) => void;
  openInEditor: (nodeId: string) => void;
  reveal: (nodeId: string) => void;
  copyPath: (nodeId: string) => void;
  /** N5: Escolher pasta (do grafo). */
  chooseDir: () => void;
  /** Texto que o core já tem (escrita de agente, plano): não é edição do dono. */
  seen: (nodeId: string, markdown: string) => void;
}

const noop = () => {};
export const NoteFilesContext = createContext<NoteFiles>({
  views: new Map(),
  resolve: noop,
  rewrite: noop,
  openInEditor: noop,
  reveal: noop,
  copyPath: noop,
  chooseDir: noop,
  seen: noop,
});
export const useNoteFiles = () => useContext(NoteFilesContext);

const NOTE_EVENTS = [
  NOTE_CHANGED_EVENT,
  NOTE_CONFLICT_EVENT,
  NOTE_MISSING_EVENT,
  NOTE_ERROR_EVENT,
  NOTE_SENSITIVE_EVENT,
];

const noteText = (n: OrbitNode | undefined) => (n?.kind.type === "note" ? n.kind.markdown : undefined);

/** Põe o sinal de N2 numa nota que a tela acabou de reler do disco. */
const withFlash = (views: NoteViews, nodeId: string, lines: number[], at: number): NoteViews => {
  const v = views.get(nodeId);
  if (v?.status !== "disk") return views;
  const next = new Map<string, NoteView>(views);
  next.set(nodeId, { ...v, flash: { at, lines } });
  return next;
};

/**
 * O espelho, na tela, das notas no disco: o estado de cada uma (lido do core
 * e atualizado pelos eventos dele), a base que volta em cada `saveGraph` e as
 * ações do nó. Quem decide é o core; aqui nada vira conflito sozinho.
 */
export function useNoteFileState({
  graphId,
  graphDir,
  nodesRef,
  setNodes,
  setGraphDir,
  flush,
  onError,
}: {
  graphId: string | null;
  graphDir: string;
  nodesRef: { readonly current: readonly OrbitFlowNode[] };
  setNodes: Dispatch<SetStateAction<OrbitFlowNode[]>>;
  setGraphDir: (dir: string) => void;
  /** Grava já o que está no debounce (antes de escolher no conflito). */
  flush: () => Promise<void>;
  onError: (message: string) => void;
}) {
  const [views, setViews] = useState<NoteViews>(new Map());
  // As bases recebidas do core (estado ao abrir, note-changed) ainda não mandadas.
  const bases = useRef(new Map<string, string>());
  // O último texto de cada nota que o core respondeu ter (salvar, evento, releitura).
  const known = useRef(new Map<string, string>());
  // Salvares em voo, por grafo, e as notas cujo note-changed chegou no meio.
  const saving = useRef(new Map<string, number>());
  const deferred = useRef(new Set<string>());
  const gid = useRef(graphId);
  gid.current = graphId;
  const errorRef = useRef(onError);
  errorRef.current = onError;
  // Erro de nota do core vem com código (`orbit_note.*`): traduzido aqui.
  const { t } = useTranslation();
  const fail = useCallback((e: unknown) => errorRef.current(translateError(e, t)), [t]);
  const dirSetter = useRef(setGraphDir);
  dirSetter.current = setGraphDir;
  const flushRef = useRef(flush);
  flushRef.current = flush;
  const updateNode = useCallback(
    (id: string, update: (node: OrbitNode) => OrbitNode) =>
      setNodes((ns) =>
        ns.map((n) => (n.id === id ? { ...n, data: { node: update(n.data.node) } } : n)),
      ),
    [setNodes],
  );

  const nodeOf = (id: string) => nodesRef.current.find((n) => n.id === id)?.data.node;
  const setText = useCallback(
    (nodeId: string, markdown: string) => {
      known.current.set(nodeId, markdown);
      updateNode(nodeId, (n) =>
        n.kind.type === "note" && n.kind.markdown !== markdown
          ? { ...n, kind: { ...n.kind, markdown } }
          : n,
      );
    },
    [updateNode],
  );
  const flashLater = useCallback((nodeId: string, at: number) => {
    setTimeout(() => setViews((v) => clearFlash(v, nodeId, at)), NOTE_FLASH_MS);
  }, []);

  /** Só o estado de cada nota (depois de um salvar). */
  const refresh = useCallback(() => {
    const id = gid.current;
    if (!id) return;
    noteStates(id)
      .then((states) => gid.current === id && setViews((prev) => viewsFromStates(states, prev)))
      // Grafo novo ainda não gravado: o core não o conhece, e não há o que mostrar.
      .catch(noop);
  }, []);

  /**
   * Relê estado e texto do core e acerta o editor (ver `reconcileNote`). O
   * estado vem antes do texto: se o disco mudar no meio, a base fica a mais
   * velha e o salvar seguinte vira conflito, nunca gravação por cima.
   */
  const reread = useCallback(
    async (opts: { only?: ReadonlySet<string>; force?: ReadonlySet<string>; flash?: boolean }) => {
      const id = gid.current;
      if (!id) return;
      const states = await noteStates(id);
      if (gid.current !== id) return;
      const graph = await getGraph(id);
      if (gid.current !== id || !graph) return;
      setViews((prev) => viewsFromStates(states, prev));
      const at = Date.now();
      for (const s of states) {
        if (opts.only && !opts.only.has(s.nodeId)) continue;
        const current = noteText(nodeOf(s.nodeId));
        const stored = noteText(graph.nodes.find((n) => n.id === s.nodeId));
        if (current === undefined || stored === undefined) continue;
        const r = reconcileNote(
          s,
          current,
          known.current.get(s.nodeId),
          stored,
          opts.force?.has(s.nodeId) ?? false,
        );
        if (!r) continue;
        // Virou só leitura (sensível ou arquivo sumido) com texto do dono
        // ainda no debounce: ele vai para a área de transferência (nunca
        // para o arquivo) e o aviso diz isso.
        const lost =
          (s.status === "sensitive" || s.status === "missing") && opts.force?.has(s.nodeId)
            ? unsavedOnReadOnly(current, known.current.get(s.nodeId), r.markdown)
            : null;
        if (lost !== null) {
          const nodeId = s.nodeId;
          writeClipboardText(lost)
            .then(() => setViews((v) => markCopied(v, nodeId)))
            .catch(noop);
        }
        if (r.base === null) bases.current.delete(s.nodeId);
        else bases.current.set(s.nodeId, r.base);
        setText(s.nodeId, r.markdown);
        if (opts.flash && r.markdown !== current) {
          const lines = changedLines(current, r.markdown);
          setViews((v) => withFlash(v, s.nodeId, lines, at));
          flashLater(s.nodeId, at);
        }
      }
    },
    // `nodeOf` lê só refs.
    [setText, flashLater],
  );

  // Abrir o grafo no editor: o `getGraph` (Open no core) dá `.md` à nota que
  // ainda não tem e traz o que mudou no disco; depois a tela relê estado e
  // texto (cobre também o note-changed que chegou antes de o grafo estar à vista).
  useEffect(() => {
    setViews(new Map());
    bases.current = new Map();
    known.current = new Map();
    deferred.current = new Set();
    if (!graphId) return;
    for (const n of nodesRef.current) {
      const text = noteText(n.data.node);
      if (text !== undefined) known.current.set(n.id, text);
    }
    if (known.current.size === 0) return;
    getGraph(graphId)
      .then(() => reread({}))
      .catch(noop);
  }, [graphId, reread, nodesRef]);

  useEffect(() => {
    let alive = true;
    const unlisten: (() => void)[] = [];
    const onEvent = (ev: NoteEvent) => {
      if (ev.graphId !== gid.current) return;
      let before: string | null = null;
      if (ev.type === "changed") {
        const current = noteText(nodeOf(ev.nodeId));
        if (current === undefined) return;
        const inFlight = (saving.current.get(ev.graphId) ?? 0) > 0;
        const d = adoptChanged(current, known.current.get(ev.nodeId), ev, inFlight);
        updateNode(ev.nodeId, (n) =>
          n.kind.type === "note"
            ? {
                ...n,
                title: d.title,
                kind: d.markdown === null ? n.kind : { ...n.kind, markdown: d.markdown },
              }
            : n,
        );
        if (d.markdown !== null) {
          before = current;
          known.current.set(ev.nodeId, d.markdown);
        }
        if (d.base !== null) bases.current.set(ev.nodeId, d.base);
        if (d.defer) deferred.current.add(ev.nodeId);
      } else if (ev.type === "missing" || ev.type === "sensitive") {
        // Só leitura daqui em diante: o editor mostra o que o core guarda (a
        // versão do dono, com conflito pendente; senão o último texto visto
        // ou o redigido), não uma edição que não foi gravada.
        const one = new Set([ev.nodeId]);
        void reread({ only: one, force: one }).catch(noop);
      }
      const at = Date.now();
      setViews((v) => applyNoteEvent(v, ev, { before, at }));
      if (before !== null) flashLater(ev.nodeId, at);
    };
    for (const name of NOTE_EVENTS) {
      void listen<NoteEvent>(name, (e) => onEvent(e.payload))
        .then((un) => (alive ? unlisten.push(un) : un()))
        .catch(noop);
    }
    return () => {
      alive = false;
      unlisten.forEach((un) => un());
    };
    // `nodeOf` lê só refs; o resto é estável.
  }, [updateNode, reread, flashLater]);

  /** O `saveGraph` da tela: leva as bases e relê o estado depois. */
  const save = useCallback(
    async (graph: Graph) => {
      const sent = takeBases(bases.current);
      bases.current = new Map();
      saving.current.set(graph.id, (saving.current.get(graph.id) ?? 0) + 1);
      const done = () => {
        const left = (saving.current.get(graph.id) ?? 1) - 1;
        saving.current.set(graph.id, left);
        if (left > 0 || graph.id !== gid.current) return;
        if (deferred.current.size > 0) {
          const only = deferred.current;
          deferred.current = new Set();
          void reread({ only, flash: true }).catch(noop);
        } else if (graph.nodes.some((n) => n.kind.type === "note")) {
          refresh();
        }
      };
      try {
        await saveGraph(graph, sent);
      } catch (e) {
        // Outro grafo à vista: as bases e os textos dele não são destes.
        if (graph.id === gid.current) bases.current = restoreBases(bases.current, sent);
        done();
        throw e;
      }
      // Só agora o texto conta como visto pelo core.
      if (graph.id === gid.current) {
        for (const n of graph.nodes) {
          if (n.kind.type === "note") known.current.set(n.id, n.kind.markdown);
        }
      }
      done();
    },
    [refresh, reread],
  );

  const viewsRef = useRef(views);
  viewsRef.current = views;
  const pathOf = (nodeId: string) => notePath(viewsRef.current.get(nodeId));
  const dirRef = useRef(graphDir);
  dirRef.current = graphDir;

  const files = useMemo<NoteFiles>(
    () => ({
      views,
      resolve: (nodeId, keepMine) => {
        const id = gid.current;
        if (!id) return;
        // O que o dono digitou no último meio segundo vai antes (o flush
        // cancela o debounce): escolhe-se sobre a versão dele inteira, e
        // nenhum salvar atrasado chega depois da escolha.
        flushRef.current()
          .then(() => resolveNote(id, nodeId, keepMine))
          .then((text) => {
            bases.current.delete(nodeId);
            setText(nodeId, text);
            refresh();
          })
          .catch((e) => {
            fail(e);
            refresh();
          });
      },
      rewrite: (nodeId) => {
        const id = gid.current;
        if (!id) return;
        rewriteNote(id, nodeId)
          .then(() => {
            bases.current.delete(nodeId);
            refresh();
          })
          .catch(fail);
      },
      openInEditor: (nodeId) => {
        const id = gid.current;
        if (id) openNoteInEditor(id, nodeId).catch(fail);
      },
      reveal: (nodeId) => {
        const id = gid.current;
        if (id) revealNote(id, nodeId).catch(fail);
      },
      copyPath: (nodeId) => {
        const rel = pathOf(nodeId);
        if (rel) writeClipboardText(rel).catch(fail);
      },
      chooseDir: () => {
        // N5 é só do grafo sem pasta: nunca troca a pasta de um grafo que tem.
        if (dirRef.current) return;
        void openDialog({ directory: true, multiple: false })
          .then((dir) => {
            if (typeof dir === "string") dirSetter.current(dir);
          })
          .catch(fail);
      },
      seen: (nodeId, markdown) => {
        known.current.set(nodeId, markdown);
      },
    }),
    // `pathOf` lê só refs.
    [views, setText, refresh, fail],
  );

  // `refresh`: o core gravou notas sem passar por aqui (aplicar molde, B4).
  return { files, save, seen: files.seen, refresh };
}
