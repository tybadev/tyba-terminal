
# --- Shell reserva (ver session/warm.rs) ---------------------------------------
# Ultima coisa do .zshrc gerado: o shell reserva para aqui, com o rc do usuario
# ja lido, e so segue para o primeiro prompt quando o core escreve no FIFO a
# pasta da sessao, terminada em NUL. O .zshenv gerado ja tirou TYBA_WARM_FIFO do
# env, entao nada que o rc do usuario abriu o viu.
#
# O rc do usuario ja rodou: opcoes, aliases e funcoes dele estao valendo. Por
# isso tudo aqui roda em `emulate zsh -c` (que devolve as opcoes ao sair) e sem
# aliases, e cada comando vai com `builtin`. O texto entre aspas simples e fixo:
# a pasta que chega e dado, um unico argumento do `cd`, nunca codigo.
#
# Sem mensagem inteira (o core morreu ou descartou a reserva) o shell se mata.
# SIGKILL, e nao `exit`: o zsh recusa o `exit` com job em segundo plano, e ele
# rodaria o zshexit, o trap EXIT e o .zlogout do usuario num shell que nunca foi
# sessao.
#
# Limite: alguns rcs pulam esta espera sem criar `ready`, e o shell segue para o
# prompt na home, escondido: funcao chamada `builtin`, `disable kill` (o kill
# abaixo falha), `ignore_braces`, `ignore_close_braces`, `csh_junkie_quotes` e
# `emulate sh`. Falha fechado: sem `ready` o core nunca entrega essa reserva e a
# mata no prazo. Ver docs/SECURITY.md.
if [[ -n ${__tyba_warm_fifo:-} ]]; then
  \builtin emulate zsh -o no_aliases -o interactive_comments -o clobber -c '() {
    builtin local __tyba_a __tyba_b __tyba_dir= __tyba_ok=
    if [[ ! . -ef $__tyba_warm_born ]]; then
      # O rc mudou de pasta sozinho. Num pane comum esse `cd` venceria a pasta
      # pedida: esta reserva nao equivale a ele. Avisa o core e sai.
      { builtin : >| "${__tyba_warm_fifo:h}/moved"; } 2>/dev/null
    # Abrir so para leitura esperaria por um escritor para sempre se o core ja
    # morreu. Com a ponta de leitura e escrita aberta antes, nenhum `open`
    # espera; fechada ela, sem escritor o `read` ve EOF na hora.
    elif [[ -p $__tyba_warm_fifo ]] \
      && builtin exec {__tyba_a}<>"$__tyba_warm_fifo" \
      && builtin exec {__tyba_b}<"$__tyba_warm_fifo"; then
      builtin exec {__tyba_a}>&-
      # So agora a reserva esta pronta: o core espera este arquivo. Se a pasta
      # ja sumiu (descartada), nao ha o que avisar.
      { builtin : >| "${__tyba_warm_fifo:h}/ready"; } 2>/dev/null
      IFS= builtin read -r -d "" -u $__tyba_b __tyba_dir && __tyba_ok=1
      [[ -n $__tyba_ok ]] && { builtin : >| "${__tyba_warm_fifo:h}/taken"; } 2>/dev/null
      # O recibo e o `taken`, acima. Fechar nao prova nada (quem morre tambem
      # larga o FIFO): sem leitor e sem recibo, o core ve o shell que nao leu.
      builtin exec {__tyba_b}<&-
    fi
    [[ -n $__tyba_ok ]] || builtin kill -KILL $$
    # Conferida antes, e nao com `2>/dev/null` no `cd`: o redirecionamento
    # calaria os ganchos de chpwd do usuario (o direnv escreve no stderr).
    [[ $__tyba_dir == /* && -d $__tyba_dir && -x $__tyba_dir ]] || __tyba_dir=$HOME
    # Ja esta nela: um shell que nasce na pasta nao dispara o chpwd.
    [[ . -ef $__tyba_dir ]] && return
    builtin typeset -g __tyba_warm_dir=$__tyba_dir
    builtin typeset -ga __tyba_warm_stack
    __tyba_warm_stack=("${(@)dirstack}")
  }'
  if [[ -n ${__tyba_warm_dir:-} ]]; then
    # Fora do `emulate`: os ganchos de chpwd rodam com as opcoes do usuario.
    # `-P`: o shell que nasce na pasta ve o caminho fisico. Os aliases do usuario
    # tambem valem aqui: `alias -g cd=...` troca o comando e o pane abre na home
    # (limite aceito, ver docs/SECURITY.md).
    \builtin cd -P -- "$__tyba_warm_dir"
    # Com AUTO_PUSHD a pasta da reserva entrou na pilha: ela volta ao que era. E
    # num shell novo o `cd -` fica na propria pasta. Sem ganchos (-q).
    \builtin emulate zsh -o no_aliases -o interactive_comments -c '
      dirstack=("${(@)__tyba_warm_stack}")
      builtin cd -q -P -- "$PWD"
      dirstack=("${(@)__tyba_warm_stack}")
      builtin unset __tyba_warm_dir __tyba_warm_stack'
  fi
  \builtin unset __tyba_warm_fifo __tyba_warm_born
fi
