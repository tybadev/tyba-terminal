/**
 * Qual faixa a aba morta mostra (D6). A da sessão que segue rodando numa
 * versão anterior do TYBA vence a de sempre: com o processo vivo lá, o
 * "Retomar conversa" da faixa de sempre subiria um segundo agente na mesma
 * conversa.
 */
export type ExitedBar<T> =
  | { kind: "previous" }
  | { kind: "exited"; notice: T }
  | null;

export function exitedBar<T>(
  previousVersion: boolean,
  notice: T | null,
): ExitedBar<T> {
  if (previousVersion) return { kind: "previous" };
  return notice ? { kind: "exited", notice } : null;
}
