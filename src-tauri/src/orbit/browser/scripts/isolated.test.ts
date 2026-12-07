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

type Rect = { x: number; y: number; w: number; h: number };

const run = async () => {
  const dir = mkdtempSync(join(tmpdir(), "tyba-isolated-"));
  try {
    const page = join(dir, "page.html");
    writeFileSync(page, PAGE);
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
  }, 30_000);
});

if (!chrome) {
  test.skip("isolated.js · Design Mode (sem Chrome nesta máquina)", () => {});
}
