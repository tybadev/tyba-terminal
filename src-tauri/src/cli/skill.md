---
name: tyba
description: Use o comando `tyba` quando estiver rodando dentro de um pane do TYBA (env `TYBA_PANE` definido) para rodar comandos numa aba visível e ler o resultado, ler o que apareceu em outro pane, acompanhar outros agentes ou mandar mensagem a um agente parado.
---
<!-- Gerado por `tyba skill`. Rode `tyba skill install` de novo depois de atualizar o TYBA. -->

# CLI do TYBA

Só funciona dentro do TYBA aberto (`TYBA_PANE` no env). Fora dele, a CLI sai
com o código 4. Todo comando aceita `--json`.

```bash
tyba whoami    # o seu pane: id, sessão, workspace, pasta; sai com 3 se ele sumiu
```

## Rodar um comando que a pessoa deve ver

```bash
tyba run --wait -- 'cargo test 2>&1 | tail -40'
```

Abre uma aba nova, roda o comando, imprime a saída (redigida) e sai com o
código do comando. Prefira isto a rodar escondido quando a pessoa quer ver o
progresso (testes longos, build, servidor). `--cwd <pasta>` escolhe a pasta.
`--split` divide o seu pane (lado a lado) em vez de abrir aba, e o foco fica
com você. Sem `--wait`, imprime o id do pane e volta na hora.

```bash
tyba wait <pane> --for 10m   # espera o comando que roda no pane terminar
```

Sai com o código do comando que estava rodando. Com o shell já no prompt, sai
na hora com o código do último comando (0 se nenhum rodou). `--for` limita a
espera (`30s`, `5m`, `1h`); passou do prazo, sai com 124 e o comando segue
rodando. Só em pane de shell bash ou zsh: o fim vem da integração do shell.

## Ver o que existe e o que apareceu

```bash
tyba ls --json                 # workspaces, panes, agente e estado de cada um
tyba capture <pane> --lines 80 --trim --unwrap # as últimas linhas, já sem segredos
```

`capture` devolve as linhas como na tela. `--trim` tira as linhas em branco do
fim (a tela abaixo do cursor); `--unwrap` junta as linhas que o terminal quebrou
por largura. Para ler saída, use os dois.

`<pane>`: id, rótulo, posição no `tyba ls` ou fim do id.

## Acompanhar mudanças

```bash
tyba events --json
```

Uma linha JSON por mudança (`pane_opened`, `pane_closed`, `pane_moved`, `agent`), na hora
em que acontece, até o app fechar; cada uma com `seq` e `revision`. Nunca
termina sozinho: leia com um limite (`| head -n 1`) ou num processo em segundo
plano.

## Mandar mensagem a outro agente

```bash
tyba send <pane> 'rode os testes e me diga se passou'
```

Só entrega a um Claude Code ou Codex **parado esperando**. Sai com 1 se o agente
estiver trabalhando, num prompt de permissão, ou se o pane for um shell.

Vai repetir um `run` ou `send` (timeout, conexão caiu)? Passe
`--idempotency-key <chave>` nos dois: com a mesma chave e o mesmo pedido, a
segunda vez devolve a resposta da primeira em vez de rodar de novo.

## Arrumar os panes

```bash
tyba focus <pane>        # leva a pessoa ao pane
tyba resize <pane> 30    # o pane passa a ocupar 30% do split (10–90)
tyba close <pane>        # fecha, como o × do app
tyba swap <pane> <pane>  # troca os dois de lugar, o foco fica na mesma aba
tyba move <pane> right <outro> 40   # leva o pane para a direita do outro (40%)
tyba focus --left        # foca o vizinho à esquerda (--right, --up, --down)
tyba focus --back        # volta ao pane que tinha o foco antes
```

`move` mantém o processo do pane; de onde ele saiu fecha como o × (a aba que
fica vazia fecha), mas recusa tirar o último pane de um workspace. `tyba zoom
<pane>` só marca o pane como maximizado no estado do app (de novo desfaz): a
tela ainda não desenha o zoom, então não conte com ele para a pessoa ver.

`close` recusa pane com agente rodando ou esperando a pessoa: peça a ela.

## Limites (não tente contornar)

- `run` e `send` recusam merge e aprovação de PR, `--no-verify`, mexer em
  `core.hooksPath`/`GIT_CONFIG_*`. O shell do `run` tem o hook que barra push
  para main. A recusa é definitiva: avise a pessoa em vez de procurar outro
  caminho.
- `send` não aceita texto que começa com `!` ou `/`, nem `exit`/`quit`, e
  nunca responde prompt de permissão.
- Uma linha só, sem TAB nem caractere de controle.

Códigos de saída: 0 ok, 1 falha ou recusa, 2 uso inválido, 3 pane não achado ou
ambíguo, 4 TYBA fechado, 124 prazo do `wait --for` acabou, 130 interrompido.
`run --wait` e `wait` saem com o código do comando.
