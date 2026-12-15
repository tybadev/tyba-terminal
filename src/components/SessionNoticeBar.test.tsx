import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";

import { BLOCK_LIST_LAYER, PANE_NOTICE_LAYER } from "../lib/paneLayers";
import { SessionNoticeBar } from "./SessionNoticeBar";

const rect = { left: 0, top: 0, width: 100 };
const z = (cls: string) => Number(/^z-(\d+)$/.exec(cls)?.[1]);

describe("faixa de aviso do painel", () => {
  test("fica acima da lista de blocos, que cobre o painel em modo prompt", () => {
    // A lista vem depois no DOM e é transparente: com o mesmo z-index a faixa
    // aparecia, mas o clique em "Retomar" caía na lista e nada acontecia.
    expect(z(PANE_NOTICE_LAYER)).toBeGreaterThan(z(BLOCK_LIST_LAYER));
    const html = renderToStaticMarkup(
      <SessionNoticeBar rect={rect} tone="cyan" message="m" />,
    );
    expect(html).toMatch(
      new RegExp(`^<div[^>]*class="${PANE_NOTICE_LAYER}\\b`),
    );
  });

  test("monta o Banner e o Button do design system, com o tom mapeado", () => {
    const html = renderToStaticMarkup(
      <SessionNoticeBar
        rect={rect}
        tone="amber"
        message="aviso"
        actionLabel="Retomar"
        onAction={() => {}}
        dismissLabel="Agora não"
        onDismiss={() => {}}
      />,
    );
    expect(html).toContain('data-slot="banner"');
    expect(html).toContain('role="alert"');
    expect(html).toContain('data-variant="outline"');
    expect(html).toContain('data-variant="ghost"');
    expect(html).toContain(">Retomar</button>");
    expect(html).toContain(">Agora não</button>");
  });

  test("sem rótulo, sem botão", () => {
    const html = renderToStaticMarkup(
      <SessionNoticeBar rect={rect} tone="cyan" message="só texto" />,
    );
    expect(html).toContain('role="status"');
    expect(html).not.toContain("<button");
  });
});
