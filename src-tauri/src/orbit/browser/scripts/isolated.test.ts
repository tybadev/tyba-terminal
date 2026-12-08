// O `isolated.js` do Design Mode (B7) numa página sintética, com layout de
// verdade: um Chrome headless roda o script e devolve o resultado no DOM.
// Sem Chrome na máquina, o teste avisa e passa (o CI do Ubuntu tem).

import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const CHROMES = [
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/usr/bin/google-chrome",
  "/usr/bin/google-chrome-stable",
  "/usr/bin/chromium",
  "/usr/bin/chromium-browser",
];
const chrome = CHROMES.find((p) => existsSync(p));

const ISOLATED = readFileSync(join(import.meta.dir, "isolated.js"), "utf8");

// Página fictícia: um checkout com botão, senha, cartão, código e um campo
// com um token falso (formato `sk-…`, sintético).
const PAGE = `<!doctype html><html><head><style>
  body { margin: 0; font: 16px sans-serif; }
  main { position: absolute; left: 0; top: 0; width: 600px; }
  .row { height: 40px; }
  button.pay { position: absolute; left: 20px; top: 20px; width: 160px; height: 48px; }
  #pw { position: absolute; left: 20px; top: 100px; width: 200px; height: 30px; }
  #cc { position: absolute; left: 20px; top: 140px; width: 200px; height: 30px; }
  #otp { position: absolute; left: 20px; top: 180px; width: 200px; height: 30px; }
  #tok { position: absolute; left: 20px; top: 220px; width: 300px; height: 30px; }
  #name { position: absolute; left: 20px; top: 260px; width: 200px; height: 30px; }
  aside.card { position: absolute; left: 300px; top: 20px; width: 200px; }
  .total { height: 30px; }
  #far { position: absolute; left: 20px; top: 2000px; }
</style></head><body><main><form>
  <button class="pay" type="button"><span>Pagar agora</span></button>
  <input id="pw" type="password" value="hunter2">
  <input id="cc" autocomplete="billing cc-number" value="4000000000000000">
  <input id="otp" autocomplete="one-time-code" value="123456">
  <input id="tok" value="sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA">
  <input id="name" aria-label="Nome" value="Ana Exemplo">
  <input id="far" value="longe">
</form></main>
<aside class="card"><div class="total">Frete</div><div class="total">Total R$ 101,90</div></aside>
<pre id="out"></pre>
<script>
  // A página escuta tudo que uma leitura poderia disparar.
  window.__seen = [];
  for (const t of ["mouseover", "mousemove", "pointermove", "click", "focusin", "scroll", "pointerdown"])
    document.addEventListener(t, () => __seen.push(t), true);
</script>
<script>${ISOLATED}</script>
<script>
  (async () => {
    const mo = new MutationObserver(() => __seen.push("mutation"));
    mo.observe(document.documentElement, { attributes: true, childList: true, subtree: true });
    const r = {
      button: await __orbit.run("at", { x: 60, y: 40 }),
      total: await __orbit.run("at", { x: 320, y: 65 }),
      off: await __orbit.run("at", { x: -1, y: 5 }),
      sensitive: await __orbit.run("sensitive", {}),
    };
    await new Promise((ok) => setTimeout(ok, 50));
    mo.takeRecords().forEach(() => __seen.push("mutation"));
    mo.disconnect();
    r.seen = __seen.slice();
    document.getElementById("out").textContent = JSON.stringify(r);
  })();
</script></body></html>`;

// Os casos difíceis da cobertura: senha dentro de shadow root aberto, senha
// revelada (`type=text` com autocomplete de senha), iframe da mesma origem
// (percorrido) e de outra origem (coberto inteiro).
const HARD = `<!doctype html><html><head><style>
  body { margin: 0; font: 16px sans-serif; }
  input { box-sizing: border-box; }
  #host { position: absolute; left: 10px; top: 10px; width: 300px; height: 40px; }
  #shown { position: absolute; left: 10px; top: 60px; width: 200px; height: 30px; }
  iframe { position: absolute; border: 0; padding: 0; width: 300px; height: 100px; }
  #same { left: 10px; top: 120px; border: 3px solid black; padding: 5px; }
  #other { left: 10px; top: 260px; }
</style></head><body>
  <div id="host"></div>
  <input id="shown" type="text" autocomplete="current-password" value="hunter2">
  <iframe id="same" srcdoc="<body style='margin:0'><input style='box-sizing:border-box;position:absolute;left:5px;top:7px;width:200px;height:30px;border:0' value='sk-ant-api03-BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB'></body>"></iframe>
  <iframe id="other" src="data:text/html,<input value=segredo>"></iframe>
  <pre id="out"></pre>
  <script>
    const root = document.getElementById("host").attachShadow({ mode: "open" });
    root.innerHTML = '<input type="password" style="box-sizing:border-box;position:absolute;left:0;top:0;width:100px;height:20px" value="x">';
  </script>
  <script>${ISOLATED}</script>
  <script>
    window.addEventListener("load", async () => {
      const r = { sensitive: await __orbit.run("sensitive", {}) };
      document.getElementById("out").textContent = JSON.stringify(r);
    });
  </script>
</body></html>`;

// Campos demais: a leitura avisa `capped` (o core não congela).
const MANY = `<!doctype html><html><body>
  ${'<input value="a" style="position:absolute;left:0;top:0;width:4px;height:4px">'.repeat(1600)}
  <pre id="out"></pre>
  <script>${ISOLATED}</script>
  <script>
    (async () => {
      const r = { sensitive: await __orbit.run("sensitive", {}) };
      document.getElementById("out").textContent = JSON.stringify(r);
    })();
  </script>
</body></html>`;

type Rect = { x: number; y: number; w: number; h: number };

// Iframes que a página escala (no próprio iframe ou num ancestral) e
// conteúdo embutido (object, embed): cobertos inteiros.
const FRAMES = `<!doctype html><html><head><style>
  body { margin: 0; }
  .abs { position: absolute; }
  iframe { border: 0; padding: 0; width: 300px; height: 100px; }
</style></head><body>
  <iframe id="scaled" class="abs" style="left:10px;top:10px;transform:scale(0.5);transform-origin:0 0"
    srcdoc="<body style='margin:0'><input autocomplete='cc-number' value='4111111111111111'></body>"></iframe>
  <div class="abs" style="left:10px;top:100px;transform:scale(0.5);transform-origin:0 0">
    <iframe srcdoc="<body style='margin:0'><input autocomplete='cc-number' value='4111111111111111'></body>"></iframe>
  </div>
  <object class="abs" data="data:text/html,x" style="left:10px;top:200px;width:100px;height:50px"></object>
  <embed class="abs" src="data:text/html,x" style="left:10px;top:300px;width:100px;height:50px">
  <pre id="out"></pre>
  <script>${ISOLATED}</script>
  <script>
    window.addEventListener("load", async () => {
      const r = { sensitive: await __orbit.run("sensitive", {}) };
      document.getElementById("out").textContent = JSON.stringify(r);
    });
  </script>
</body></html>`;

// Página longa: o token dentro do shadow root fica além dos primeiros
// 20000 caracteres e ainda assim chega ao core (aviso do C6).
const LONG = `<!doctype html><html><body>
  <p>${"texto de enchimento ".repeat(2000)}</p>
  <div id="host"></div>
  <pre id="out"></pre>
  <script>
    document.getElementById("host").attachShadow({ mode: "open" }).innerHTML =
      "<p>chave sk-ant-api03-CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC</p>";
  </script>
  <script>${ISOLATED}</script>
  <script>
    (async () => {
      const r = { sensitive: await __orbit.run("sensitive", {}) };
      document.getElementById("out").textContent = JSON.stringify(r);
    })();
  </script>
</body></html>`;

// XHTML: o `tagName` vem em minúsculas; o script vem de arquivo (o XML não
// aceita o script inline cru).
const XHTML = `<?xml version="1.0"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head></head><body style="margin:0">
<input autocomplete="cc-number" style="box-sizing:border-box;position:absolute;left:0;top:0;width:200px;height:30px" value="4111111111111111"/>
<input type="password" style="box-sizing:border-box;position:absolute;left:0;top:40px;width:200px;height:30px" value="x"/>
<iframe src="data:text/html,x" style="position:absolute;left:0;top:100px;width:200px;height:100px;border:0"></iframe>
<pre id="out"></pre>
<script src="iso.js"></script>
<script><![CDATA[
  window.addEventListener("load", async () => {
    const r = { sensitive: await __orbit.run("sensitive", {}) };
    document.getElementById("out").textContent = JSON.stringify(r);
  });
]]></script>
</body></html>`;

const run = async (html: string = PAGE, name = "page.html") => {
  const dir = mkdtempSync(join(tmpdir(), "tyba-isolated-"));
  try {
    const page = join(dir, name);
    writeFileSync(page, html);
    writeFileSync(join(dir, "iso.js"), ISOLATED);
    const proc = Bun.spawn(
      [
        chrome!,
        "--headless=new",
        "--disable-gpu",
        "--no-first-run",
        "--no-default-browser-check",
        `--user-data-dir=${join(dir, "profile")}`,
        "--window-size=800,600",
        "--virtual-time-budget=3000",
        "--dump-dom",
        `file://${page}`,
      ],
      { stdout: "pipe", stderr: "ignore" },
    );
    const dom = await new Response(proc.stdout).text();
    await proc.exited;
    const m = dom.match(/<pre id="out">([^<]*)<\/pre>/);
    if (!m) throw new Error("a página não devolveu resultado");
    const raw = m[1].replace(/&quot;/g, '"').replace(/&gt;/g, ">").replace(/&lt;/g, "<").replace(/&amp;/g, "&");
    return JSON.parse(raw);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
};

describe.if(!!chrome)("isolated.js · Design Mode", () => {
  test("elemento no ponto e seletor curto, e o que o print cobre", async () => {
    const r = await run();

    // O span dentro do botão vira o botão; seletor sobe até ser único.
    expect(r.button.ok.role).toBe("button");
    expect(r.button.ok.name).toBe("Pagar agora");
    expect(r.button.ok.rect).toEqual({ x: 20, y: 20, w: 160, h: 48 });
    expect(r.button.ok.selector).toBe("button.pay");

    // Div sem papel: nome pelo texto; irmão igual ganha a posição, e o
    // seletor para no primeiro passo que já é único.
    expect(r.total.ok.role).toBe("div");
    expect(r.total.ok.name).toBe("Total R$ 101,90");
    expect(r.total.ok.selector).toBe("div.total:nth-of-type(2)");

    expect(r.off.error).toBe("offscreen");

    const s = r.sensitive.ok;
    expect(s.viewport.w).toBe(800);
    expect(s.viewport.h).toBeGreaterThan(300);
    const at = (rects: Rect[]) => rects.map((c) => c.y).sort((a, b) => a - b);
    // Senha, cartão e código: sempre cobertos, sem valor.
    expect(at(s.covers)).toEqual([100, 140, 180]);
    // Os outros campos à vista vão com o valor; o de longe (fora da janela), não.
    const values = s.fields.map((f: { value: string }) => f.value);
    expect(values).toContain("sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    expect(values).toContain("Ana Exemplo");
    expect(values).not.toContain("longe");
    expect(values).not.toContain("hunter2");
    expect(JSON.stringify(s)).not.toContain("4000000000000000");
    expect(s.text).toContain("Total R$ 101,90");

    // A página não percebeu a leitura.
    expect(r.seen).toEqual([]);
    expect(s.scroll).toEqual({ x: 0, y: 0 });
    expect(s.capped).toBe(false);
  }, 30_000);

  test("shadow root, senha revelada e iframes de mesma e de outra origem", async () => {
    const s = (await run(HARD)).sensitive.ok;
    const covers = [...s.covers].sort((a: Rect, b: Rect) => a.y - b.y);
    // Senha no shadow root, senha revelada e o iframe de outra origem inteiro.
    expect(covers).toEqual([
      { x: 10, y: 10, w: 100, h: 20 },
      { x: 10, y: 60, w: 200, h: 30 },
      { x: 10, y: 260, w: 300, h: 100 },
    ]);
    // O iframe da mesma origem é percorrido: o campo dele vem na posição da
    // janela de cima (canto + borda 3 + padding 5 + posição), com o valor
    // (o core cobre pela redação).
    const tok = s.fields.find((f: { value: string }) => f.value.startsWith("sk-ant-"));
    expect(tok.rect).toEqual({ x: 23, y: 135, w: 200, h: 30 });
    expect(JSON.stringify(s)).not.toContain("hunter2");
    expect(JSON.stringify(s)).not.toContain("segredo");
  }, 30_000);

  test("iframe escalado, num ancestral escalado, object e embed: cobertos inteiros", async () => {
    const s = (await run(FRAMES)).sensitive.ok;
    const covers = [...s.covers].sort((a: Rect, b: Rect) => a.y - b.y);
    expect(covers).toEqual([
      { x: 10, y: 10, w: 150, h: 50 },
      { x: 10, y: 100, w: 150, h: 50 },
      { x: 10, y: 200, w: 100, h: 50 },
      { x: 10, y: 300, w: 100, h: 50 },
    ]);
    expect(JSON.stringify(s)).not.toContain("4111111111111111");
  }, 30_000);

  test("página longa: o token do shadow root chega ao core", async () => {
    const s = (await run(LONG)).sensitive.ok;
    expect(s.text).toContain("sk-ant-api03-CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC");
    expect(s.textCapped).toBe(false);
  }, 30_000);

  test("XHTML: acha campo e iframe com tag minúscula", async () => {
    const s = (await run(XHTML, "page.xhtml")).sensitive.ok;
    const covers = [...s.covers].sort((a: Rect, b: Rect) => a.y - b.y);
    expect(covers).toEqual([
      { x: 0, y: 0, w: 200, h: 30 },
      { x: 0, y: 40, w: 200, h: 30 },
      { x: 0, y: 100, w: 200, h: 100 },
    ]);
  }, 30_000);

  test("campos demais: a leitura avisa que passou do teto", async () => {
    const s = (await run(MANY)).sensitive.ok;
    expect(s.capped).toBe(true);
    expect(s.fields.length).toBe(1500);
  }, 30_000);
});

if (!chrome) {
  test.skip("isolated.js · Design Mode (sem Chrome nesta máquina)", () => {});
}
