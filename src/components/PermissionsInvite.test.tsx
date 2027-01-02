import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { Dialog as DialogPrimitive } from "radix-ui";

import type { PermissionsReport } from "../lib/ipc";
import { PermissionsInviteBody } from "./PermissionsInvite";

// O estado do quadro M3: disco e dados de outros apps faltando, notificações prontas.
const M3: PermissionsReport = {
  items: [
    { id: "full_disk_access", state: "denied" },
    { id: "notifications", state: "granted" },
    { id: "app_data", state: "unknown" },
    { id: "microphone", state: "not_asked" },
  ],
  local_signature: false,
  onepassword: false,
  stale_panes: [],
  confirmable: ["local_network"],
};

const render = (report: PermissionsReport) =>
  renderToStaticMarkup(
    <DialogPrimitive.Root>
      <PermissionsInviteBody report={report} version="2.1" onEnable={() => {}} onClose={() => {}} />
    </DialogPrimitive.Root>,
  );

describe("convite da primeira abertura", () => {
  test("as três recomendadas na ordem do quadro, sem as de quando precisar", () => {
    const rows = [...render(M3).matchAll(/data-invite-row="([a-z_]+)"/g)].map((m) => m[1]);
    expect(rows).toEqual(["full_disk_access", "app_data", "notifications"]);
  });

  test("Ligar em cada que falta, só a primeira com o botão de marca; a pronta mostra Pronta", () => {
    const html = render(M3);
    expect(html.match(/permInviteEnable/g)?.length).toBe(2);
    expect(html.match(/data-variant="default"/g)?.length).toBe(1);
    expect(html.indexOf('data-variant="default"')).toBeLessThan(html.indexOf('data-invite-row="app_data"'));
    expect(html).toContain("permInviteReady");
  });

  test("progresso: 1 de 3", () => {
    expect(render(M3)).toContain("width:33.33");
  });
});
