import { expect, mock, test } from "bun:test";

// O menu do macOS é do app inteiro: o core manda a ação só à janela em foco
// (`emit_to`). Com o `listen` global (alvo `Any`) toda janela recebe o que é
// de outra — o ⌘W no Orbit de uma fechava os panes da outra.
const globalListens: string[] = [];
const windowListens: string[] = [];

mock.module("@tauri-apps/api/event", () => ({
  listen: (event: string) => {
    globalListens.push(event);
    return Promise.resolve(() => {});
  },
  emit: () => Promise.resolve(),
}));
mock.module("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({
    label: "main",
    listen: (event: string) => {
      windowListens.push(event);
      return Promise.resolve(() => {});
    },
  }),
}));

const { onMenuAction, onParked } = await import("./ipc");

test("a ação do menu nativo é ouvida só por esta janela", async () => {
  await onMenuAction(() => {});
  expect(windowListens).toContain("tyba:menu");
  expect(globalListens).not.toContain("tyba:menu");
});

// Desfazer fechamento com a janela separada: o toast é da janela dona do
// pane; o "Desfazer" de outra janela o recolocava na sessão dela.
test("o toast de pane fechado é ouvido só por esta janela", async () => {
  await onParked(() => {});
  expect(windowListens).toContain("layout://parked");
  expect(globalListens).not.toContain("layout://parked");
});
