// A ordem das camadas absolutas que dividem o mesmo painel do terminal. São
// irmãs no mesmo pai, então empate no `z-index` é decidido pela ordem no DOM —
// e a lista de blocos vem DEPOIS do terminal e das faixas.
//
// Classes literais inteiras: o scanner do Tailwind v4 só gera o CSS da classe
// que aparece escrita assim no código.

/** A lista de blocos do modo prompt (`BlockList`): acima das camadas do xterm,
 * cobrindo o painel inteiro com fundo transparente. */
export const BLOCK_LIST_LAYER = "z-10";

/** A faixa de aviso no topo do painel (`SessionNoticeBar`): acima da lista.
 * Com o mesmo `z-10` ela aparecia através da lista, mas o clique caía na
 * lista — o "Retomar" do shell restaurado não fazia nada. */
export const PANE_NOTICE_LAYER = "z-20";
