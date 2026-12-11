import { writeClipboardText } from "./clipboard";
import type { WorktreeSetupResult } from "./ipc";
import type { ToastInput } from "./toast";

export type Translate = (key: string, options?: Record<string, unknown>) => string;

/** Toast do resultado do `.tyba/setup.sh`: sucesso discreto (some sozinho);
 * falha com o código de saída, o fim da saída (já redigida no core) e a
 * ação de copiá-la. `copy` é injetável só para teste. */
export function worktreeSetupToastInput(
  result: WorktreeSetupResult,
  t: Translate,
  copy: (text: string) => void = (text) => {
    void writeClipboardText(text);
  },
): ToastInput {
  if (result.ok) {
    return { tone: "success", title: t("worktreeSetupOk", { branch: result.branch }) };
  }
  const log = result.log.trim();
  return {
    tone: "error",
    title:
      result.code === null
        ? t("worktreeSetupFailedNoCode", { branch: result.branch })
        : t("worktreeSetupFailed", { branch: result.branch, code: result.code }),
    detail: log || undefined,
    sticky: true,
    action: log ? { label: t("worktreeSetupCopyOutput"), run: () => copy(log) } : undefined,
  };
}
