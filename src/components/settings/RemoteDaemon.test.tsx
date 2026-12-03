import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";

import type { RemoteDaemon, RemoteHostDaemon } from "../../lib/ipc";
import { DaemonReason } from "./RemoteDaemon";

const host = (daemon: RemoteDaemon): RemoteHostDaemon => ({
  consent: { kind: "always" },
  quiet_installed: false,
  checked: { at_ms: 0, daemon },
});

const noop = () => {};

const reason = (daemon: RemoteDaemon) =>
  renderToStaticMarkup(<DaemonReason daemon={host(daemon)} busy={false} onCheck={noop} onRemove={noop} />);

/** Os botões da linha, pelo texto (a chave, ou o texto em pt-BR). */
const buttons = (html: string) => [...html.matchAll(/<button[^>]*>(.*?)<\/button>/g)].map((m) => m[1]);

describe("DaemonReason (gate do #516)", () => {
  test("falha só dos hooks com o binário conferido: Conferir de novo e Remover do servidor", () => {
    const html = reason({
      state: "failed",
      detail: "a pasta de hooks do TYBA no host foi mexida",
      remove: [{ id: "a", cols: 80, rows: 24, alive: true, exit_code: null, attached: false }],
    });
    const labels = buttons(html);
    expect(labels).toHaveLength(2);
    expect(labels[0]).toMatch(/remoteDaemonRecheck|Conferir de novo/);
    expect(labels[1]).toMatch(/remoteDaemonRemove|Remover do servidor/);
    // O mesmo botão de perigo pequeno do detalhe (quadro 4).
    expect(html).toContain('data-variant="destructive"');
  });

  test("falha comum: só Conferir de novo", () => {
    const labels = buttons(reason({ state: "failed", detail: "ssh caiu" }));
    expect(labels).toHaveLength(1);
    expect(labels[0]).toMatch(/remoteDaemonRecheck|Conferir de novo/);
  });
});
