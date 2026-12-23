import { describe, expect, test } from "bun:test";
import mermaid from "mermaid";

import {
  MERMAID_CONFIG,
  MERMAID_MAX_TEXT,
  inertSvg,
  isMermaidFence,
  mermaidRenderConfig,
  renderMermaid,
} from "./mermaid";

// Nada que execute ou busque recurso pode sobrar na marcação (o texto do
// rótulo, escapado, pode dizer o que quiser).
function expectInert(svg: string) {
  const tags = [...svg.matchAll(/<([A-Za-z][^\s/>]*)/g)].map((m) => m[1].toLowerCase());
  for (const bad of ["script", "foreignobject", "iframe", "image", "img", "style", "use"]) {
    expect(tags).not.toContain(bad);
  }
  const markup = [...svg.matchAll(/<[^>]*>/g)].map((m) => m[0]).join("");
  expect(markup).not.toMatch(/\son\w+\s*=/i);
  expect(markup).not.toMatch(/href/i);
  expect(markup).not.toMatch(/javascript:|https?:\/\/evil/i);
  expect(markup.replace(/url\(#/g, "")).not.toMatch(/url\(|@import/i);
}

async function drawn(code: string): Promise<string> {
  const r = await renderMermaid("t", code, false);
  if (!r.ok) throw new Error(`not drawn: ${r.reason}`);
  return r.svg;
}

describe("bloco mermaid", () => {
  test("só a cerca `mermaid` vira diagrama", () => {
    expect(isMermaidFence("mermaid")).toBe(true);
    expect(isMermaidFence("Mermaid")).toBe(true);
    expect(isMermaidFence("ts")).toBe(false);
    expect(isMermaidFence("mermaid-js")).toBe(false);
    expect(isMermaidFence(undefined)).toBe(false);
  });

  test("config travada: sem auto-início, nível mais fechado, limites", () => {
    expect(MERMAID_CONFIG.startOnLoad).toBe(false);
    expect(MERMAID_CONFIG.securityLevel).toBe("stricter");
    expect(MERMAID_CONFIG.imageLabels).toBe(false);
    expect(MERMAID_CONFIG.suppressErrorRendering).toBe(true);
    expect(MERMAID_CONFIG.maxTextSize).toBe(MERMAID_MAX_TEXT);
    expect(MERMAID_CONFIG.maxEdges).toBe(500);
    expect(MERMAID_CONFIG.secure).toEqual(["theme"]);
  });

  test("o tema segue o claro/escuro e não solta a trava", () => {
    expect(mermaidRenderConfig(false).theme).toBe("default");
    const dark = mermaidRenderConfig(true, "Inter, sans-serif");
    expect(dark.theme).toBe("dark");
    expect(dark.fontFamily).toBe("Inter, sans-serif");
    expect(dark.securityLevel).toBe("stricter");
    expect(dark.maxEdges).toBe(500);
  });
});

describe("renderMermaid", () => {
  test("flowchart e sequenceDiagram viram SVG", async () => {
    const flow = await renderMermaid("a", "flowchart TD\n  A[Start] --> B{Ready?}\n  B -- yes --> C[Done]", false);
    expect(flow.ok).toBe(true);
    if (flow.ok) {
      expect(flow.svg).toStartWith('<svg xmlns="http://www.w3.org/2000/svg" id="a"');
      expect(flow.svg).toContain("Start");
      expect(flow.width).toBeGreaterThan(0);
    }
    const seq = await renderMermaid("b", "sequenceDiagram\n  Client->>Server: request\n  Server-->>Client: response", true);
    expect(seq.ok).toBe(true);
  });

  test("erro de sintaxe volta como inválido, sem exceção", async () => {
    expect(await renderMermaid("t", "flowchart TD\n  A --> --> B ((", false)).toEqual({
      ok: false,
      reason: "invalid",
    });
    expect(await renderMermaid("t", "this is not a diagram", false)).toEqual({ ok: false, reason: "invalid" });
    expect(await renderMermaid("t", "", false)).toEqual({ ok: false, reason: "invalid" });
  });

  test("diagrama grande demais não é desenhado", async () => {
    const edges = (n: number) =>
      "flowchart TD\n" + Array.from({ length: n }, (_, i) => `  n${i} --> n${i + 1}`).join("\n");
    // Mais arestas que o teto, ainda dentro do teto de texto.
    expect(edges(600).length).toBeLessThan(MERMAID_MAX_TEXT);
    expect(await renderMermaid("t", edges(600), false)).toEqual({ ok: false, reason: "too-large" });
    // Uma linha só que se multiplica: 30 x 30 = 900 arestas.
    const ids = (p: string) => Array.from({ length: 30 }, (_, i) => `${p}${i}`).join(" & ");
    expect(await renderMermaid("t", `flowchart LR\n  ${ids("a")} --> ${ids("b")}`, false)).toEqual({
      ok: false,
      reason: "too-large",
    });
    // Texto acima do teto nem chega à lib.
    const long = `flowchart TD\n  A["${"x".repeat(MERMAID_MAX_TEXT)}"]`;
    expect(await renderMermaid("t", long, false)).toEqual({ ok: false, reason: "too-large" });
    const deep = "flowchart TD\n" + "subgraph s\n".repeat(200) + "A --> B\n" + "end\n".repeat(200);
    expect(await renderMermaid("t", deep, false)).toEqual({ ok: false, reason: "too-large" });
  });
});

describe("entrada hostil", () => {
  test("HTML no rótulo vira texto, nunca marcação", async () => {
    const svg = await drawn(`flowchart TD
  A["<script>alert(1)</script>"] --> B["<img src='https://evil.example/t.png' onerror=alert(1)>"]
  B --> C["<a href='javascript:alert(1)'>x</a> <iframe src=x></iframe> <b onclick=alert(1)>b</b>"]`);
    expectInert(svg);
    expect(svg).toContain("&lt;script&gt;");
    expect(svg).not.toContain("<script");
    expect(svg).not.toContain("<img");
  });

  test("sequenceDiagram: rótulo e link de participante", async () => {
    const svg = await drawn(`sequenceDiagram
  participant A as <img src=x onerror=alert(1)>
  link A: Dash @ javascript:alert(1)
  links A: {"Repo": "https://evil.example/"}
  A->>A: <script>alert(1)</script>`);
    expectInert(svg);
  });

  test("`click`: nenhum link sobra, nem o relativo, e callback não roda", async () => {
    const svg = await drawn(`flowchart TD
  A --> B --> C --> D --> E --> F
  click A href "javascript:alert(1)" "tip"
  click B call alert(1)
  click C href "https://evil.example/" _blank
  click D href "/index.html"
  click E href "data:text/html,<script>alert(1)</script>"
  click F href "JaVaScRiPt&#58;alert(1)"`);
    expectInert(svg);
  });

  test("%%{init}%% e front matter não rebaixam a configuração", async () => {
    const init = `%%{init: {"securityLevel":"loose","startOnLoad":true,"imageLabels":true,"maxTextSize":999999999,"maxEdges":999999,"secure":[],"limits":{"maxEdges":999999},"themeCSS":"@import url(https://evil.example/x.css); .node{background:url(https://evil.example/p.png)}","fontFamily":"x;background:url(https://evil.example/f)","themeVariables":{"primaryColor":"url(https://evil.example/c)","fontFamily":"a\\";}</style><script>alert(1)</script>"},"flowchart":{"htmlLabels":true}}}%%`;
    const hostile = `${init}
flowchart TD
  A["<img src='https://evil.example/t.png'>"] --> B
  click A call alert(1)
  click B href "https://evil.example/"`;
    expectInert(await drawn(hostile));

    // O que a lib diz ter feito com as chaves travadas (antes do `inertSvg`).
    mermaid.initialize(MERMAID_CONFIG);
    const raw = await mermaid.render("t", hostile, { config: mermaidRenderConfig(false) });
    const refused = raw.warnings.filter((w) => w.code === "CONFIG_SECURE_KEY").map((w) => w.path);
    for (const key of ["securityLevel", "startOnLoad", "imageLabels", "maxTextSize", "maxEdges", "secure", "limits"]) {
      expect(refused).toContain(key);
    }
    // Com `loose` valendo, o link absoluto teria ficado no SVG.
    expect(raw.svg).not.toContain("evil.example/\"");
    expect(raw.svg).not.toContain("<image");

    // A diretiva também não levanta o teto de arestas.
    const many = Array.from({ length: 600 }, (_, i) => `  n${i} --> n${i + 1}`).join("\n");
    expect(await renderMermaid("t", `${init}\nflowchart TD\n${many}`, false)).toEqual({
      ok: false,
      reason: "too-large",
    });

    const front = `---
config:
  securityLevel: loose
  themeCSS: "svg{background:url(https://evil.example/x)}"
---
flowchart TD
  A --> B
  click A call alert(1)
  click B href "https://evil.example/"`;
    expectInert(await drawn(front));
  });

  test("a diretiva não troca o tema do app", async () => {
    const plain = await drawn("flowchart TD\n  A --> B");
    for (const theme of ["auto", "forest", "dark"]) {
      expect(await drawn(`%%{init: {"theme":"${theme}"}}%%\nflowchart TD\n  A --> B`)).toBe(plain);
    }
  });

  test("estilo com url() não passa", async () => {
    const r = await renderMermaid(
      "t",
      "flowchart TD\n  A:::x --> B\n  classDef x fill:#f00,background-image:url(//evil.example/a.png)",
      false,
    );
    if (r.ok) expectInert(r.svg);
  });
});

describe("inertSvg", () => {
  const wrap = (inner: string) => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1">${inner}</svg>`;

  test("SVG da lib passa igual, só sem o href dos links", () => {
    const plain = wrap('<g class="n"><rect x="0" y="0" width="1" height="1" fill="var(--_mb)"/><text>a &lt;b&gt;</text></g>');
    expect(inertSvg(plain)).toBe(plain);
    // Entidade que esconderia `url(` de quem lê o texto cru recusa; as de
    // escape comum (aspas num nome de fonte) passam.
    for (const hidden of ["&#117;rl(https://example.com/x)", "url&lpar;https://example.com/x)", "&#x75;rl(//example.com)"]) {
      expect(inertSvg(wrap(`<rect style="fill:${hidden}"/>`))).toBeNull();
    }
    const quoted = wrap('<text font-family="&quot;Space Grotesk&quot;, sans-serif">a &amp; b</text>');
    expect(inertSvg(quoted)).toBe(quoted);
    expect(inertSvg(wrap('<a href="https://example.com/" target="_blank" rel="noopener noreferrer"><text>x</text></a>'))).toBe(
      wrap('<a target="_blank" rel="noopener noreferrer"><text>x</text></a>'),
    );
    expect(inertSvg(wrap('<a xlink:href="/index.html"><text>x</text></a>'))).toBe(wrap("<a><text>x</text></a>"));
    const grad = wrap('<defs><linearGradient id="m-gradient"><stop offset="0"/></linearGradient></defs><path d="M0 0" stroke="url(#m-gradient)"/>');
    expect(inertSvg(grad)).toBe(grad);
    // Rótulo do autor em aria-label é texto: pode ter barra e parênteses.
    const label = wrap('<g aria-label="C:\\dir url(x)"><text>C:\\dir url(x)</text></g>');
    expect(inertSvg(label)).toBe(label);
  });

  test.each([
    ["script", "<script>alert(1)</script>"],
    ["foreignObject", '<foreignObject><div xmlns="http://www.w3.org/1999/xhtml">x</div></foreignObject>'],
    ["image", '<image href="https://evil.example/t.png"/>'],
    ["style", "<style>@import url(https://evil.example/x.css);</style>"],
    ["use externo", '<use href="https://evil.example/x.svg#a"/>'],
    ["html que sai do svg", "<img src=x>"],
    ["on*", '<g onclick="alert(1)"></g>'],
    ["on* em maiúsculas", '<g ONLOAD="alert(1)"></g>'],
    ["href fora de link", '<linearGradient href="https://evil.example/g.svg#a"></linearGradient>'],
    ["animação de href", '<a><animate attributeName="href" values="javascript:alert(1)"/></a>'],
    ["url() externo", '<rect fill="url(https://evil.example/p.svg#a)"/>'],
    ["url() no style", '<g style="background:url(&quot;https://evil.example/p.png&quot;)"></g>'],
    ["url() escapado", '<g style="background:u\\72l(https://evil.example/p.png)"></g>'],
    ["image-set", '<g style="background:image-set(&quot;https://evil.example/p.png&quot; 1x)"></g>'],
    ["atributo sem aspas", "<g class=a></g>"],
    ["atributo com aspas simples", "<g class='a'></g>"],
    ["comentário", "<!-- x -->"],
    ["tag aberta sem fim", "<g"],
  ])("recusa %s", (_name, inner) => {
    expect(inertSvg(wrap(inner))).toBeNull();
  });

  test("recusa o que não é marcação", () => {
    expect(inertSvg("")).toBeNull();
    expect(inertSvg("flowchart TD")).toBeNull();
  });
});
