// Moldes (B4, quadro MoldesOrbit): espelho tipado dos commands
// `orbit_*_template` e a parte pura da tela — prévia, o que o molde leva,
// onde ele entra no canvas e o ⌘Z das variáveis que ele criou. Quem monta,
// guarda e aplica o molde é o core (`orbit/template.rs`).

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import type { Graph, NodeKind, OrbitEdge, OrbitGroup, OrbitNode } from "./orbit";

/** O molde guardado (espelha `template::Template`): pasta relativa, posição relativa ao canto. */
export interface Template {
  id: string;
  name: string;
  nodes: OrbitNode[];
  edges: OrbitEdge[];
  variables: Record<string, string>;
  /** Nomes de `variables` secretos: o valor fica vazio sempre. */
  secrets: string[];
}

/** O que o aplicar mudou nas variáveis do grafo (espelha `template::AppliedVariables`). */
export interface AppliedVariables {
  created: string[];
  /** Secretas que entraram só com o nome. */
  secretEmpty: string[];
  /** O grafo já tinha: ficaram como estavam. */
  existing: string[];
}

export interface TemplateApplied {
  /** O grafo gravado pelo core: a tela o adota. */
  graph: Graph;
  nodeIds: string[];
  variables: AppliedVariables;
}

export type Point = { x: number; y: number };

interface Canvas<N, E> {
  nodes: readonly N[];
  edges: readonly E[];
  groups: readonly OrbitGroup[];
}

/**
 * O dono mexeu no canvas enquanto o aplicar estava em voo: a tela fica com o
 * que ele fez e só põe por cima o que o molde trouxe (`fresh`: os nós novos;
 * as ligações e os grupos novos vêm junto). O salvar seguinte leva tudo.
 */
export function mergeApplied<N extends { id: string }, E extends { id: string; source: string; target: string }>(
  local: Canvas<N, E>,
  applied: Canvas<N, E>,
  fresh: ReadonlySet<string>,
): { nodes: N[]; edges: E[]; groups: OrbitGroup[] } {
  const groupIds = new Set(local.groups.map((g) => g.id));
  const groups = applied.groups.filter((g) => !groupIds.has(g.id) && g.members.some((m) => fresh.has(m)));
  // Só o que é do molde: uma ligação que o dono apagou no voo não volta.
  const ours = new Set([...fresh, ...groups.map((g) => g.id)]);
  const edgeIds = new Set(local.edges.map((e) => e.id));
  return {
    nodes: [...local.nodes.filter((n) => !fresh.has(n.id)), ...applied.nodes.filter((n) => fresh.has(n.id))],
    edges: [
      ...local.edges,
      ...applied.edges.filter((e) => !edgeIds.has(e.id) && ours.has(e.source) && ours.has(e.target)),
    ],
    groups: [...local.groups, ...groups],
  };
}

export const listTemplates = () => invoke<Template[]>("orbit_list_templates");

/** A biblioteca mudou em qualquer janela (`template::EVENT_TEMPLATES_CHANGED`). */
export const ORBIT_TEMPLATES_CHANGED = "orbit://templates-changed";
export const onTemplatesChanged = (handler: () => void) =>
  listen(ORBIT_TEMPLATES_CHANGED, () => handler());

/** O core lê o grafo do banco: quem chama grava o que está no debounce antes. */
export const saveTemplate = (graphId: string, nodeIds: readonly string[], name: string) =>
  invoke<Template>("orbit_save_template", { graphId, nodeIds, name });

export const renameTemplate = (id: string, name: string) =>
  invoke<void>("orbit_rename_template", { id, name });

export const deleteTemplate = (id: string) => invoke<void>("orbit_delete_template", { id });

/** `at` é o canto de cima à esquerda do molde no grafo. */
export const applyTemplate = (graphId: string, templateId: string, at: Point) =>
  invoke<TemplateApplied>("orbit_apply_template", { graphId, templateId, at });

/** O item da gaveta arrastado para o canvas. */
export const TEMPLATE_DRAG_TYPE = "application/x-tyba-orbit-template";

/** Nome do molde: uma linha, até 120 (a régua do título do nó, que o core aplica). */
export const MAX_TEMPLATE_NAME_CHARS = 120;

type Box = Pick<OrbitNode, "position" | "size">;

/** O retângulo que os nós ocupam; `null` sem nó. */
export function templateBounds(nodes: readonly Box[]): { x: number; y: number; w: number; h: number } | null {
  if (nodes.length === 0) return null;
  const x = Math.min(...nodes.map((n) => n.position.x));
  const y = Math.min(...nodes.map((n) => n.position.y));
  const right = Math.max(...nodes.map((n) => n.position.x + n.size.w));
  const bottom = Math.max(...nodes.map((n) => n.position.y + n.size.h));
  return { x, y, w: right - x, h: bottom - y };
}

/**
 * O canto onde aplicar para o molde ficar centrado em `point` (arrastar da
 * gaveta e "Aplicar no centro"): o core soma `at` à posição de cada nó.
 * Arredondado, como o nó que a paleta cria.
 */
export function centeredAt(point: Point, nodes: readonly Box[]): Point {
  const b = templateBounds(nodes) ?? { x: 0, y: 0, w: 0, h: 0 };
  return { x: Math.round(point.x - b.x - b.w / 2), y: Math.round(point.y - b.y - b.h / 2) };
}

/** Um nó na prévia: canto e centro em frações (0–1) do retângulo do molde. */
export interface PreviewNode {
  id: string;
  title: string;
  kind: NodeKind;
  x: number;
  y: number;
  cx: number;
  cy: number;
}

export interface PreviewEdge {
  id: string;
  kind: OrbitEdge["kind"];
  from: Point;
  to: Point;
}

/** A prévia mínima (quadro M1/M2): nós e ligações, em frações do retângulo. */
export function previewLayout(
  nodes: readonly OrbitNode[],
  edges: readonly OrbitEdge[],
): { nodes: PreviewNode[]; edges: PreviewEdge[] } {
  const b = templateBounds(nodes);
  if (!b) return { nodes: [], edges: [] };
  const fx = (v: number) => (b.w > 0 ? (v - b.x) / b.w : 0);
  const fy = (v: number) => (b.h > 0 ? (v - b.y) / b.h : 0);
  const shown = nodes.map((n) => ({
    id: n.id,
    title: n.title,
    kind: n.kind,
    x: fx(n.position.x),
    y: fy(n.position.y),
    cx: fx(n.position.x + n.size.w / 2),
    cy: fy(n.position.y + n.size.h / 2),
  }));
  const at = new Map(shown.map((n) => [n.id, { x: n.cx, y: n.cy }]));
  return {
    nodes: shown,
    edges: edges.flatMap((e) => {
      const from = at.get(e.from);
      const to = at.get(e.to);
      return from && to ? [{ id: e.id, kind: e.kind, from, to }] : [];
    }),
  };
}

/**
 * A seleção do canvas como o molde a veria: os nós, as ligações entre eles e
 * as que caem (uma ponta fora). Só para a prévia — quem monta é o core.
 */
export function selectionOf(
  nodes: readonly OrbitNode[],
  edges: readonly OrbitEdge[],
  ids: ReadonlySet<string>,
): { nodes: OrbitNode[]; edges: OrbitEdge[]; dropped: OrbitEdge[] } {
  const inside = (id: string) => ids.has(id);
  return {
    nodes: nodes.filter((n) => inside(n.id)),
    edges: edges.filter((e) => inside(e.from) && inside(e.to)),
    dropped: edges.filter((e) => inside(e.from) !== inside(e.to)),
  };
}

/** As variáveis que o molde leva, a secreta marcada. */
export function templateVariables(t: Pick<Template, "variables" | "secrets">): {
  name: string;
  secret: boolean;
}[] {
  return Object.keys(t.variables)
    .sort()
    .map((name) => ({ name, secret: t.secrets.includes(name) }));
}

const dirOf = (kind: NodeKind): string | null =>
  kind.type === "agent" ||
  kind.type === "process" ||
  kind.type === "integration" ||
  kind.type === "terminal"
    ? kind.dir
    : null;

/** As pastas (relativas) do molde e os nós de cada uma; `""` vira `.`. */
export function templateDirs(t: Pick<Template, "nodes">): { dir: string; titles: string[] }[] {
  const out = new Map<string, string[]>();
  for (const n of t.nodes) {
    const dir = dirOf(n.kind);
    if (dir === null) continue;
    const key = dir === "" ? "." : dir;
    out.set(key, [...(out.get(key) ?? []), n.title || n.id]);
  }
  return [...out].map(([dir, titles]) => ({ dir, titles }));
}

/** Os nós de Serviço do molde (o aviso de que os ids da execução ficaram). */
export const templateServices = (t: Pick<Template, "nodes">): string[] =>
  t.nodes.filter((n) => n.kind.type === "service").map((n) => n.title || n.id);

/** A última parte da pasta: "meu-projeto". */
export function baseName(dir: string): string {
  const parts = dir.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? dir;
}

/**
 * O nó que a recusa "pasta fora da pasta do grafo" do core nomeia, para a
 * segunda linha do erro (quadro M4). `null` para qualquer outra mensagem.
 */
export function dirOutsideNode(message: string): string | null {
  const m = /nó "(.+)": a pasta fica fora da pasta do grafo/.exec(message);
  return m ? m[1] : null;
}

// ------------------------------------------------------------ ⌘Z do aplicar

/**
 * Um aplicar na pilha do ⌘Z. O retrato da pilha é só de nós e ligações
 * (`graphShot`); as variáveis vão junto por esta marca, amarrada ao passo do
 * histórico pelo nome que ele recebeu no `record` (`graphHistory`). Só o ⌘Z e
 * o ⇧⌘Z desse passo mexem nas variáveis: o refazer de um ⌫ manual dos mesmos
 * nós não, e um passo cortado pelo limite da pilha nunca mais volta.
 */
export interface ApplyMark {
  /** O nome do passo do aplicar na pilha do ⌘Z. */
  step: string;
  /** As variáveis comuns que ele criou, com o valor que deixou. */
  variables: Record<string, string>;
  /**
   * As secretas que ele criou. Nunca saem no ⌘Z: a tela não sabe se o dono
   * já guardou valor no Keychain, e tirar a variável apagaria esse valor.
   */
  secrets: string[];
}

export function applyMark(
  step: string,
  applied: AppliedVariables,
  graph: Pick<Graph, "variables">,
): ApplyMark {
  return {
    step,
    variables: Object.fromEntries(applied.created.map((n) => [n, graph.variables[n] ?? ""])),
    secrets: [...applied.secretEmpty],
  };
}

type Vars = { variables: Record<string, string>; secrets: string[] };

export interface VarsStep {
  vars: Vars;
  /** Secretas do aplicar desfeito que ficaram nas variáveis (o aviso diz). */
  keptSecrets: string[];
}

/**
 * As variáveis depois do ⌘Z (`undo`) ou ⇧⌘Z (`redo`) do passo `step`.
 * Desfazer um aplicar tira só a variável comum que está como o molde a
 * deixou; editada, virada secreta ou secreta do molde, fica. Refazer põe de
 * volta a comum que falta, sem pisar em nenhuma que existe. `null` = o passo
 * não é de nenhum aplicar.
 */
export function varsOnStep(
  marks: readonly ApplyMark[],
  step: string | null,
  direction: "undo" | "redo",
  vars: Vars,
): VarsStep | null {
  const m = step === null ? undefined : marks.find((x) => x.step === step);
  if (!m) return null;
  if (direction === "undo") {
    const untouched = (name: string, value: string) =>
      name in m.variables && !vars.secrets.includes(name) && m.variables[name] === value;
    const variables = Object.fromEntries(Object.entries(vars.variables).filter(([k, v]) => !untouched(k, v)));
    return {
      vars: { variables, secrets: vars.secrets },
      keptSecrets: m.secrets.filter((s) => s in variables),
    };
  }
  const add = Object.keys(m.variables).filter((n) => !(n in vars.variables));
  return {
    vars: {
      variables: { ...vars.variables, ...Object.fromEntries(add.map((n) => [n, m.variables[n]])) },
      secrets: vars.secrets,
    },
    keptSecrets: [],
  };
}
