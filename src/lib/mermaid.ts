// Diagrama Mermaid do preview de Markdown. O texto vem de arquivo do
// repositório aberto e pode ser hostil: a config é travada aqui, a lib só
// carrega quando existe um bloco `mermaid`, e o SVG passa por `inertSvg`
// antes de ir para o DOM.

import type { InitializeConfig } from "mermaid";

/** Teto do texto de um diagrama; acima disso fica o bloco de código. */
export const MERMAID_MAX_TEXT = 50_000;

/**
 * Config da lib, só do lado do app: nenhuma destas chaves pode ser trocada
 * pelo texto do diagrama (`%%{init}%%` ou front matter) — a lib as descarta
 * (`INTEGRATOR_ONLY_KEYS` em `@mermaid-js/core/config/secure`).
 */
export const MERMAID_CONFIG: InitializeConfig = {
  startOnLoad: false,
  // O nível mais fechado da v13: sem callback de clique e sem link absoluto.
  securityLevel: "stricter",
  // `<img>` em rótulo nunca vira `<image>` (seria um GET a cada render).
  imageLabels: false,
  suppressErrorRendering: true,
  // O tema é o do app: a diretiva do diagrama não o troca (e `theme: auto`
  // traria um `<style>` que segue o sistema, não o tema do TYBA).
  secure: ["theme"],
  maxTextSize: MERMAID_MAX_TEXT,
  maxEdges: 500,
  limits: { maxNodes: 1_000, maxOutputLength: 1_500_000 },
};

export function isMermaidFence(lang: string | undefined): boolean {
  return lang?.toLowerCase() === "mermaid";
}

/** Config de um render: a travada mais o tema, que segue o claro/escuro do app. */
export function mermaidRenderConfig(dark: boolean, fontFamily?: string): InitializeConfig {
  return {
    ...MERMAID_CONFIG,
    theme: dark ? "dark" : "default",
    ...(fontFamily ? { fontFamily } : {}),
  };
}

// Os elementos que a lib escreve (`ALLOWED_TAGS` em `@mermaid-js/core/svg/allowlist`),
// menos `image`. Elemento fora daqui recusa o diagrama inteiro.
const SVG_TAGS = new Set(
  "svg g path rect circle ellipse polygon polyline line text tspan a title desc animate animateMotion defs linearGradient stop".split(
    " ",
  ),
);
const TAG_RE = /<(\/?)([^\s/>]*)((?:"[^"]*"|'[^']*'|[^>"'])*)>/g;
const ATTR_RE = /\s+([^\s"'=<>/]+)="([^"]*)"/y;
const ENTITY_OK_RE = /&(?:amp|lt|gt|quot|apos|#39|#x27);/gi;
// Função de CSS que busca recurso, ou escape que esconderia o nome de uma.
const CSS_FETCH_RE = /\\|(?:url|image|image-set|src|cross-fade|element)\s*\(/i;

/**
 * Segunda barreira sobre o SVG da lib, antes de ele entrar no DOM: devolve o
 * SVG sem os `href` dos links (diagrama não navega o webview), ou `null` se
 * houver qualquer coisa que execute script ou busque recurso — elemento fora
 * da lista, atributo `on*`, `href` que não seja `#id`, `url()` externo.
 * Na dúvida, recusa: marcação que não reconhece também dá `null`.
 */
export function inertSvg(svg: string): string | null {
  let out = "";
  let last = 0;
  for (const m of svg.matchAll(TAG_RE)) {
    const [whole, closing, tag, rest] = m;
    const gap = svg.slice(last, m.index);
    if (gap.includes("<") || !SVG_TAGS.has(tag)) return null;
    out += gap;
    last = m.index + whole.length;
    if (closing) {
      if (rest.trim()) return null;
      out += whole;
      continue;
    }
    let attrs = "";
    let pos = 0;
    for (;;) {
      ATTR_RE.lastIndex = pos;
      const a = ATTR_RE.exec(rest);
      if (!a) break;
      pos = ATTR_RE.lastIndex;
      const name = a[1].toLowerCase();
      const value = a[2];
      if (name.startsWith("on")) return null;
      if (name === "href" || name.endsWith(":href")) {
        if (tag === "a") continue;
        if (!value.startsWith("#")) return null;
      }
      if (name === "attributename" && value.toLowerCase().includes("href")) return null;
      // Rótulo do autor (aria-*, data-*) é texto, não CSS.
      if (!name.startsWith("aria-") && !name.startsWith("data-")) {
        // Entidade é decodificada antes de o valor virar CSS ou URL: `&#117;rl(`
        // e `url&lpar;` passariam pelo teste abaixo. Só as de escape comum ficam.
        if (value.replace(ENTITY_OK_RE, "").includes("&")) return null;
        if (CSS_FETCH_RE.test(value.replace(ENTITY_OK_RE, " ").replace(/url\(#/gi, ""))) return null;
      }
      attrs += a[0];
    }
    const tail = rest.slice(pos).trim();
    if (tail !== "" && tail !== "/") return null;
    out += `<${tag}${attrs}${tail}>`;
  }
  const end = svg.slice(last);
  if (last === 0 || end.includes("<")) return null;
  return out + end;
}

export type MermaidResult =
  | { ok: true; svg: string; width: number }
  | { ok: false; reason: "invalid" | "too-large" };

let lib: Promise<typeof import("mermaid").default> | null = null;

function loadMermaid() {
  if (!lib) {
    lib = import("mermaid").then(({ default: mermaid }) => {
      mermaid.initialize(MERMAID_CONFIG);
      return mermaid;
    });
    // Falha de carga não fica presa: o próximo bloco tenta de novo.
    lib.catch(() => {
      lib = null;
    });
  }
  return lib;
}

/**
 * Desenha um diagrama. Nunca rejeita: erro de sintaxe, diagrama grande demais
 * ou SVG recusado por `inertSvg` voltam como `ok: false`. `id` vira o `id` do
 * `<svg>` e precisa ser único na página.
 */
export async function renderMermaid(
  id: string,
  code: string,
  dark: boolean,
  fontFamily?: string,
): Promise<MermaidResult> {
  if (code.length > MERMAID_MAX_TEXT) return { ok: false, reason: "too-large" };
  try {
    const mermaid = await loadMermaid();
    const r = await mermaid.render(id, code, { config: mermaidRenderConfig(dark, fontFamily) });
    const svg = inertSvg(r.svg);
    return svg ? { ok: true, svg, width: r.width } : { ok: false, reason: "invalid" };
  } catch (e) {
    const limit = (e as { code?: unknown } | null)?.code === "LIMIT";
    return { ok: false, reason: limit ? "too-large" : "invalid" };
  }
}
