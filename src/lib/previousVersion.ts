/**
 * Qual faixa a aba morta mostra (D6). A da sessão que segue rodando numa
 * versão anterior do TYBA vence a de sempre: com o processo vivo lá, o
 * "Retomar conversa" da faixa de sempre subiria um segundo agente na mesma
 * conversa. Sem nenhuma das duas, a aba de shell que acabou sem fechar (o
 * "Encerrar todas as sessões" a deixa mostrando o fim) oferece abrir um
 * shell novo.
 */
export type ExitedBar<T> =
  | { kind: "previous" }
  | { kind: "exited"; notice: T }
  | { kind: "reopen" }
  | null;

export function exitedBar<T>(
  previousVersion: boolean,
  notice: T | null,
  reopenable = false,
): ExitedBar<T> {
  if (previousVersion) return { kind: "previous" };
  if (notice) return { kind: "exited", notice };
  return reopenable ? { kind: "reopen" } : null;
}
