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
import { open as openDialog } from "@tauri-apps/plugin-dialog";

import { writeClipboardText } from "@/lib/clipboard";
import { openEditorTab } from "@/lib/contentTabs";
import {
  getGraph,
  NOTE_CHANGED_EVENT,
  NOTE_CONFLICT_EVENT,
  NOTE_ERROR_EVENT,
  NOTE_MISSING_EVENT,
  NOTE_SENSITIVE_EVENT,
  noteStates,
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
  basesFromStates,
  clearFlash,
  notePath,
  pendingMine,
  restoreBases,
  takeBases,
  viewsFromStates,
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
  // O último texto de cada nota em que tela e core concordam.
  const known = useRef(new Map<string, string>());
  const gid = useRef(graphId);
  gid.current = graphId;
  const errorRef = useRef(onError);
  errorRef.current = onError;
  const fail = useCallback((e: unknown) => errorRef.current(String(e)), []);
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

  /** Relê o estado de cada nota; `first`: também as bases e os textos. */
  const refresh = useCallback(
    (first = false) => {
      const id = gid.current;
      if (!id) return;
      noteStates(id)
        .then((states) => {
          if (gid.current !== id) return;
          setViews((prev) => viewsFromStates(states, prev));
          if (!first) return;
          bases.current = basesFromStates(states);
          for (const s of states) {
            const text = noteText(nodeOf(s.nodeId));
            if (text !== undefined) known.current.set(s.nodeId, text);
          }
          // Conflito pendente de antes de fechar o app: no editor vai a
          // versão do dono, que é a que ele segue editando.
          for (const [nodeId, mine] of pendingMine(states)) {
            updateNode(nodeId, (n) =>
              n.kind.type === "note" ? { ...n, kind: { ...n.kind, markdown: mine } } : n,
            );
          }
        })
        // Grafo novo ainda não gravado: o core não o conhece, e não há o que mostrar.
        .catch(noop);
    },
    // `nodeOf` lê só refs.
    [],
  );

  useEffect(() => {
    setViews(new Map());
    bases.current = new Map();
    known.current = new Map();
    if (graphId) refresh(true);
  }, [graphId, refresh]);

  useEffect(() => {
    let alive = true;
    const unlisten: (() => void)[] = [];
    const onEvent = (ev: NoteEvent) => {
      if (ev.graphId !== gid.current) return;
      let before: string | null = null;
      if (ev.type === "changed") {
        const current = noteText(nodeOf(ev.nodeId));
        if (current === undefined) return;
        const d = adoptChanged(current, known.current.get(ev.nodeId), ev);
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
      } else if (ev.type === "missing" || ev.type === "sensitive") {
        // Só leitura daqui em diante: a nota mostra o texto que o core
        // guardou (o último visto, ou o redigido), não uma edição que não
        // foi gravada.
        const gidNow = ev.graphId;
        const nodeId = ev.nodeId;
        getGraph(gidNow)
          .then((g) => {
            const text = noteText(g?.nodes.find((n) => n.id === nodeId));
            if (gid.current === gidNow && text !== undefined) setText(nodeId, text);
          })
          .catch(noop);
      }
      const at = Date.now();
      setViews((v) => applyNoteEvent(v, ev, { before, at }));
      if (before !== null) {
        const nodeId = ev.nodeId;
        setTimeout(() => setViews((v) => clearFlash(v, nodeId, at)), NOTE_FLASH_MS);
      }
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
    // `nodeOf` lê só refs; `updateNode` e `setText` são estáveis.
  }, [updateNode, setText]);

  /** O `saveGraph` da tela: leva as bases e relê o estado depois. */
  const save = useCallback(
    async (graph: Graph) => {
      const sent = takeBases(bases.current);
      bases.current = new Map();
      const prevKnown = new Map(known.current);
      for (const n of graph.nodes) {
        if (n.kind.type === "note") known.current.set(n.id, n.kind.markdown);
      }
      try {
        await saveGraph(graph, sent);
      } catch (e) {
        bases.current = restoreBases(bases.current, sent);
        known.current = prevKnown;
        throw e;
      }
      if (graph.id === gid.current && graph.nodes.some((n) => n.kind.type === "note")) refresh();
    },
    [refresh],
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
        // O que o dono digitou no último meio segundo vai antes: escolhe-se
        // sobre a versão dele inteira, e nenhum salvar atrasado a desfaz.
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
        const rel = pathOf(nodeId);
        if (!rel || !dirRef.current) return;
        void openEditorTab(`${dirRef.current.replace(/[\\/]+$/, "")}/${rel}`).catch(fail);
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
        void openDialog({ directory: true, multiple: false })
          .then((dir) => {
            if (typeof dir === "string") dirSetter.current(dir);
          })
          .catch(fail);
      },
    }),
    // `pathOf` lê só refs.
    [views, setText, refresh, fail],
  );

  return { files, save };
}
