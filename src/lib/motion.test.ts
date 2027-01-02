import { readFileSync } from "node:fs";
import { join } from "node:path";

import { describe, expect, it } from "bun:test";

import { ENTER_MS, EXIT_MS } from "./motion";

const read = (...path: string[]) => readFileSync(join(import.meta.dir, "..", ...path), "utf8");
const STYLES = read("styles.css");
const GIT = read("components", "gitScreen.css");

/** O corpo da primeira regra com exatamente este seletor. */
function rule(css: string, selector: string): string {
  const at = css.indexOf(`\n${selector} {`);
  if (at < 0) throw new Error(`sem a regra ${selector}`);
  return css.slice(at, css.indexOf("}", at));
}

describe("durações dos painéis: JS e CSS no mesmo número", () => {
  it("os tokens têm o valor das constantes", () => {
    expect(STYLES).toContain(`--tyba-duration-fast: ${ENTER_MS}ms;`);
    expect(STYLES).toContain(`--tyba-duration-exit: ${EXIT_MS}ms;`);
  });

  it("toda saída que o JS espera usa o token de saída", () => {
    for (const [css, selector] of [
      [GIT, '.tyba-git-screen[data-exiting="true"]'],
      [STYLES, ".tyba-panel-exit"],
      [STYLES, ".tyba-pane[data-pane-leaving]"],
    ]) {
      expect(rule(css, selector)).toContain("var(--tyba-duration-exit)");
    }
  });

  it("as entradas que andam junto do FLIP usam o token de entrada", () => {
    for (const [css, selector] of [
      [GIT, ".tyba-git-screen"],
      [STYLES, ".tyba-pane"],
      [STYLES, ".tyba-pane-divider"],
      [STYLES, ".tyba-sidebar-in"],
    ]) {
      expect(rule(css, selector)).toContain("var(--tyba-duration-fast)");
    }
  });
});
