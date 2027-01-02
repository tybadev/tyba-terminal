# TYBA shell integration (OSC 133/633/7) + modo prompt do TYBA.
# Sourceado no fim do .zshrc gerado em ZDOTDIR, DEPOIS da config do usuario.

if [[ -o interactive ]] && autoload -Uz add-zsh-hook 2>/dev/null; then
  # Tecla de controle apertada com comando rodando (^C, ^V...) nao volta como
  # texto: o tty ecoaria `^C` na saida, e o bloco ja diz "^C interrompido".
  stty -echoctl 2>/dev/null

  __tyba_esc() { printf '\033]%s\007' "$1"; }

  __tyba_urlencode() {
    emulate -L zsh
    local s=$1 out= i c
    for (( i=1; i<=${#s}; i++ )); do
      c=$s[i]
      if [[ $c == [A-Za-z0-9/._~-] ]]; then
        out+=$c
      else
        out+=$(printf '%%%02X' ${(s: :)$(printf '%s' $c | od -An -tu1)})
      fi
    done
    printf '%s' $out
  }

  __tyba_osc7() { __tyba_esc "7;file://${HOST}$(__tyba_urlencode "$PWD")"; }

  __tyba_ps1b() { [[ "$PS1" == *$'\033]133;B'* ]] || PS1="$PS1%{$(__tyba_esc '133;B')%}"; }

  # --- Modo prompt do TYBA ---------------------------------------------------
  # A linha de comando passa a ser um editor do app; o PS1 sai da tela. Sem
  # isso nao ha onde desenhar sugestao: o zle e dono da linha, do cursor e do
  # redraw.
  #
  # p10k/starship reconstroem o PS1 a cada precmd, entao o prompt e reaplicado
  # ali, nao uma vez so. O original e guardado na PRIMEIRA vez, que e o unico
  # momento em que ele ainda e o do usuario.
  __tyba_prompt_mode=${TYBA_PROMPT_MODE:-0}
  __tyba_prompt_saved=0

  # Framework que repinta ASSINCRONO desfaz o PS1 vazio meio segundo depois: ele
  # recalcula em background e chama `zle reset-prompt` com o prompt dele de
  # volta. Verificado em pty real com Spaceship (2026-07-31).
  #
  # No spawn isso ja vem por env, mas o toggle em sessao viva (Alt+~) nao tem
  # esse caminho — dai a mesma troca aqui, e reversivel.
  __tyba_prompt_sync_on() {
    if [[ -z ${__tyba_saved_async+x} ]]; then
      __tyba_saved_async=${SPACESHIP_PROMPT_ASYNC-__tyba_none}
    fi
    SPACESHIP_PROMPT_ASYNC=false
  }

  __tyba_prompt_sync_off() {
    [[ -n ${__tyba_saved_async+x} ]] || return 0
    if [[ $__tyba_saved_async == __tyba_none ]]; then
      unset SPACESHIP_PROMPT_ASYNC
    else
      SPACESHIP_PROMPT_ASYNC=$__tyba_saved_async
    fi
    unset __tyba_saved_async
  }

  # Spaceship sincrono roda TODAS as secoes (git, node...) no precmd dele, e no
  # modo prompt o PS1 que sai dali e jogado fora: ~0,7 s por prompt a toa. Quem
  # as roda e o `spaceship::core::start`: no modo, a versao daqui nao faz nada.
  # As variaveis e os hooks do usuario ficam como estao.
  #
  # O prompt do usuario nunca pode pagar por isso. `reached` diz se a ultima fila
  # de precmd chegou ao `__tyba_precmd`, que troca o PS1. Um precmd que falha no
  # meio deixa na tela o PS1 do Spaceship: as secoes puladas sao calculadas no
  # line-init, e a fila seguinte ja as roda.
  #
  # `functions -c` (zsh 5.8+), e nao o texto da funcao: reler o texto expandiria
  # os aliases do usuario. Sem ele, o Spaceship fica como e.
  if [[ -n ${functions[spaceship::core::start]-} \
    && ${functions[spaceship::core::start]} != *__tyba_spaceship_start* ]] \
    && builtin functions -c spaceship::core::start __tyba_spaceship_start 2>/dev/null; then
    typeset -g __tyba_spaceship_reached=1 __tyba_spaceship_stale=0
    function spaceship::core::start {
      if [[ $__tyba_prompt_mode == 1 && $__tyba_spaceship_reached == 1 ]]; then
        typeset -g __tyba_spaceship_reached=0 __tyba_spaceship_stale=1
        return 0
      fi
      typeset -g __tyba_spaceship_reached=0 __tyba_spaceship_stale=0
      __tyba_spaceship_start "$@"
    }
  fi

  # Calcula as secoes puladas: o PS1 do Spaceship so le o cache delas. Erro de la
  # nao sai daqui nem vai para a tela; o Enter seguinte roda tudo de novo.
  __tyba_spaceship_refresh() {
    [[ ${__tyba_spaceship_stale:-0} == 1 ]] || return 0
    typeset -g __tyba_spaceship_stale=0
    {
      () {
        emulate -L zsh
        if [[ $__tyba_prompt_mode == 0 && -n ${functions[spaceship::worker::init]-} ]] \
          && spaceship::is_prompt_async; then
          # Saiu do modo com o async ligado: as secoes lentas vao para o worker
          # dele, como no precmd do Spaceship, e a linha nao espera.
          spaceship::worker::init
        else
          # Sincrono: o cache sai daqui completo.
          local SPACESHIP_PROMPT_ASYNC=false
        fi
        __tyba_spaceship_start
      } >/dev/null 2>&1
    } always {
      TRY_BLOCK_ERROR=0
    }
    return 0
  }

  __tyba_spaceship_repair() {
    [[ $__tyba_prompt_mode == 1 && $__tyba_spaceship_reached == 0 \
      && $__tyba_spaceship_stale == 1 ]] || return 0
    __tyba_spaceship_refresh
    zle reset-prompt
  }

  __tyba_prompt_apply() {
    if [[ $__tyba_prompt_saved == 0 ]]; then
      __tyba_saved_ps1=$PS1
      __tyba_saved_rprompt=$RPROMPT
      __tyba_prompt_saved=1
    fi
    __tyba_prompt_sync_on
    PS1="%{$(__tyba_esc '133;B')%}"
    RPROMPT=""
  }

  __tyba_prompt_restore() {
    __tyba_prompt_sync_off
    [[ $__tyba_prompt_saved == 1 ]] || return 0
    PS1=$__tyba_saved_ps1
    RPROMPT=$__tyba_saved_rprompt
  }

  # Valvula de escape: toda heuristica falha, e o caminho de volta nao pode ser
  # fechar o app. O core dispara esta sequencia; o usuario tambem alcanca pelo
  # teclado.
  __tyba_prompt_toggle() {
    if [[ $__tyba_prompt_mode == 1 ]]; then
      __tyba_prompt_mode=0
      __tyba_prompt_restore
    else
      __tyba_prompt_mode=1
      # Job ainda correndo no worker devolveria o PS1 do Spaceship ao terminar.
      if (( ${+__tyba_spaceship_reached} && ${+functions[spaceship::worker::flush]} )); then
        spaceship::worker::flush >/dev/null 2>&1 || :
      fi
      __tyba_prompt_apply
    fi
    __tyba_esc "633;P;tyba-prompt=$__tyba_prompt_mode"
    # So depois do PS1 devolvido e da marca: a saida do modo nao depende disto.
    [[ $__tyba_prompt_mode == 1 ]] || __tyba_spaceship_refresh
    zle && zle reset-prompt
  }
  zle -N __tyba_prompt_toggle

  __tyba_preexec() {
    __tyba_esc "633;E;$(print -rn -- "$1" | base64 | tr -d '\n')"
    __tyba_esc "133;C"
  }

  # Quantos bytes um lote pode ter.
  #
  # O parser corta a sequencia em 8192, e um lote perdido custa aqueles nomes
  # para sempre — ninguem reenvia. A folga existe porque o que se mede aqui e o
  # payload, e o que estoura la e o payload MAIS a moldura do OSC.
  __tyba_batch_max=1500
  __tyba_commands_sent=0

  # Os comandos que so o shell conhece.
  #
  # SOMENTE NOMES. `${(k)...}` devolve as CHAVES do array associativo — nunca os
  # valores. Isso nao e detalhe de estilo: o corpo de um alias e onde mora o
  # token de deploy (`alias deploy='TOKEN=sk-... ./deploy.sh'`), ele nao serve
  # para completar um nome, e transporta-lo poria secret numa sequencia OSC que
  # passa pela captura do PTY e pelo scrollback persistido.
  #
  # O `$PATH` NAO entra: o core le o disco sozinho. Manda-lo aqui seria 30-50 KB
  # por sessao para transportar o que ele ja sabe.
  # O `$PATH` EFETIVO, que so o shell sabe.
  #
  # O core sabe o PATH que passou no spawn, e nao e esse que vale: nvm, asdf e
  # direnv reescrevem o PATH dentro do rc, DEPOIS do spawn — e sao justamente os
  # shims que importam. Vai o valor (~500 B), nao os nomes: quem varre os
  # diretorios continua sendo o core.
  __tyba_path() {
    __tyba_esc "633;P;tyba-path=$PATH"
  }

  __tyba_commands() {
    local -a __names
    local __n __batch=""
    for __n in ${(k)aliases}; do __names+=("alias:$__n"); done
    # Funcao com `_` e widget de completacao do zsh (`_git`, `_docker`): 1025 de
    # 1302 numa maquina real. Ninguem as digita, e sem este corte o payload
    # triplica.
    for __n in ${(k)functions}; do
      [[ $__n == _* ]] || __names+=("function:$__n")
    done
    for __n in ${(k)builtins}; do __names+=("builtin:$__n"); done
    for __n in $__names; do
      if (( ${#__batch} + ${#__n} + 1 > __tyba_batch_max )); then
        __tyba_esc "633;P;tyba-commands=$__batch"
        __batch=""
      fi
      [[ -n $__batch ]] && __batch+=","
      __batch+="$__n"
    done
    [[ -n $__batch ]] && __tyba_esc "633;P;tyba-commands=$__batch"
  }

  __tyba_precmd() {
    local __c=$?
    __tyba_esc "133;D;$__c"
    __tyba_esc "133;A"
    if [[ $__tyba_prompt_mode == 1 ]]; then
      __tyba_prompt_apply
    else
      __tyba_ps1b
    fi
    (( ${+__tyba_spaceship_reached} )) && typeset -g __tyba_spaceship_reached=1
    __tyba_osc7
    __tyba_esc "633;P;tyba-prompt=$__tyba_prompt_mode"
    # Nos DOIS primeiros prompts, nao no primeiro. Framework de prompt que
    # repinta assincrono ja engoliu saida do precmd antes (achado de 31/07 com
    # o Spaceship), e nao ha canal de volta para o core confirmar. Repetir e de
    # graca: o core faz uniao com dedup, entao o segundo envio nao duplica nada.
    if (( __tyba_commands_sent < 2 )); then
      (( __tyba_commands_sent++ ))
      __tyba_path
      __tyba_commands
    fi
  }

  add-zsh-hook preexec __tyba_preexec
  add-zsh-hook precmd __tyba_precmd
  add-zsh-hook chpwd __tyba_osc7

  # Alt+~ alterna o modo; Alt+= limpa a linha antes de o app enviar texto.
  # O Warp usa ^P para o kill-buffer e com isso ROUBA o history-up do usuario —
  # nao copiar essa escolha. Se estas sequencias conflitarem com algum plugin,
  # sao o ponto unico a mudar.
  bindkey '\e~' __tyba_prompt_toggle
  # Alt+= vale em TODO keymap, inclusive no modo de comando do vi: la o texto
  # que o app envia viraria comando vi (`c`, `d`...). O widget limpa a linha e
  # volta ao keymap principal, para o resto chegar como digitacao.
  __tyba_kill_line() { zle kill-buffer; zle -K main; }
  # O keymap do editor vai para o core a cada linha e a cada troca: no modo de
  # comando do vi o core nao digita nada no shell (retomar conversa recusa).
  __tyba_keymap() { __tyba_esc "633;P;tyba-keymap=$KEYMAP"; }
  # O `autoload` aceita funcao que nao existe; quem diz se ha o arquivo e a
  # primeira chamada.
  if autoload -Uz add-zle-hook-widget 2>/dev/null \
    && add-zle-hook-widget line-init __tyba_keymap 2>/dev/null; then
    add-zle-hook-widget keymap-select __tyba_keymap
    if (( ${+__tyba_spaceship_reached} )); then
      add-zle-hook-widget line-init __tyba_spaceship_repair
    fi
  fi
  zle -N __tyba_kill_line
  bindkey -M emacs '\e=' __tyba_kill_line
  bindkey -M viins '\e=' __tyba_kill_line
  bindkey -M vicmd '\e=' __tyba_kill_line

  __tyba_osc7
fi

# --- Shim de agente v2 (passo 2: canal shim<->core) -------------------------
#
# POR QUE FUNCAO DE SHELL, e nao OSC. O TYBA observa o claude pelos hooks
# que entram por `--settings` no spawn: monitor, conversa, subagentes, aviso
# de pedido e o guarda-corpo fixo (push para main/master e merge de PR). Nada
# disso da para pendurar num processo ja nascido, entao o `claude` digitado
# precisa passar pelo TYBA antes do exec.
#
# Interceptar exige um ponto de BLOQUEIO antes do exec. OSC 133/633 dispara no
# preexec, sim, mas OSC e saida, mao unica: quando o core le o byte o exec ja
# aconteceu. Funcao de shell bloqueia, e e o idioma que direnv, nvm e pyenv
# usam ha anos — inspecionavel com `type claude`, com escotilha conhecida.
#
# TODA FORMA DE CHAMAR `claude` PASSA PELO `_jail` (M6-A do claude-monitor):
# `claude`, `claude -c`, `claude --resume <id>`, `claude -p "..."`. Os args vao
# como "$@" depois de `--` (argv, um por argumento — nunca string de shell), e
# quem decide o caminho e o `_jail` e, de novo, o core: sessao de agente sobe
# hospedada (sem jaula, com o env deste shell; a permissao e do prompt do
# proprio Claude); versao, ajuda e subcomandos de configuracao passam crus;
# flag que desligaria os hooks e o guarda-corpo e recusada.
#
# WRAPPER NO PATH. A funcao so pega o que a shell interativa digita. `command
# claude`, scripts e Makefiles procuram `claude` no PATH — por isso o
# diretorio do wrapper do TYBA (`$TYBA_WRAPPER_DIR`, 0700, do usuario) entra
# na FRENTE do PATH aqui, depois de toda a config do usuario ter rodado. O
# wrapper faz o mesmo `_jail -- "$@"`, e o `_jail` sempre executa o claude de
# verdade pelo caminho resolvido (`$TYBA_REAL_CLAUDE`), nunca o wrapper.
#
# SEM exec: `"$TYBA_BIN" _jail` roda como FILHO desta funcao, no MESMO pane. O
# `exec` substituiria o PROPRIO shell — sair do agente mataria a aba. O
# `_jail` troca a si mesmo pelo claude (exec no filho); a shell em si nunca e
# tocada.
#
# FALHA ABERTA e a regra permanente: sem TYBA_BIN, o shim inteiro nem se
# instala (bloco abaixo). Com TYBA_BIN setado mas inalcancavel (arquivo sumiu,
# sem permissao de execucao), o `else` cai pro binario de verdade e sai do
# caminho. Sem o core respondendo, quem cai pro binario de verdade e o
# PROPRIO `tyba _jail`, avisando que o claude roda sem os hooks do TYBA. Um
# terminal que se recusa a rodar o que foi digitado esta quebrado, e ligado
# por padrao o raio disso e todo mundo.
#
# NUNCA `"$TYBA_BIN" _jail || command claude`: o `_jail` da `exec` na cadeia
# hospedada, entao o status que volta pra shell e o do claude HOSPEDADO. Um
# agente que saiu com codigo diferente de zero (erro, Ctrl-C, crash) faria o
# `||` relancar um claude CRU, sem os hooks do TYBA, sem ninguem ter digitado
# nada. A decisao de cair pro binario de verdade e tomada ANTES de lancar,
# nunca pelo status de saida.
if [ -n "${TYBA_BIN:-}" ] && [ "${TYBA_AGENT_SHIM:-1}" = "1" ]; then
  __tyba_shim_record() {
    # Rastro so quando alguem pede (o teste pede). Em uso normal a variavel nao
    # existe e isto e um `[ -n "" ]` — nenhum processo, nenhum arquivo.
    [ -n "${TYBA_SHIM_LOG:-}" ] && printf "%s\n" "$1" >> "$TYBA_SHIM_LOG"
    return 0
  }

  # `function nome {` e nao `nome() {`: com um `alias claude=...` do dono o
  # shell expandiria o nome na definicao, daria erro de sintaxe e abortaria o
  # resto do rc. Depois de `function` o alias nao expande; e o alias do dono
  # que termina em `claude` ainda cai nesta funcao.
  function claude {
    __tyba_shim_record "claude"
    if [ -x "$TYBA_BIN" ]; then
      "$TYBA_BIN" _jail -- "$@"
    else
      command claude "$@"
    fi
  }

  # `codex` digitado: sobe o codex de verdade com o hook pre-push do TYBA
  # (push para main/master), sem gate e sem jaula. Mesmas escotilhas do
  # claude: caminho absoluto pula, TYBA_AGENT_SHIM=0 desliga. No shell de um
  # no Terminal do Orbit (fatia 4) passa pelo core (`_jail-codex`), que da a
  # ele tambem as ferramentas do Orbit; recusado ou sem core, cai no mesmo
  # codex livre de `_codex`.
  function codex {
    __tyba_shim_record "codex"
    if [ -x "$TYBA_BIN" ]; then
      if [ "${TYBA_ORBIT_TERMINAL:-}" = "1" ]; then
        "$TYBA_BIN" _jail-codex -- "$@"
      else
        "$TYBA_BIN" _codex -- "$@"
      fi
    else
      command codex "$@"
    fi
  }

  if [ -n "${TYBA_WRAPPER_DIR:-}" ] && [ -x "$TYBA_WRAPPER_DIR/claude" ]; then
    case ":$PATH:" in
      *":$TYBA_WRAPPER_DIR:"*) ;;
      *)
        PATH="$TYBA_WRAPPER_DIR:$PATH"; export PATH
        # No shell de login o .zlogin do dono roda DEPOIS deste rc: um PATH
        # que ele ponha na frente (`~/.local/bin`, com outro `tyba` ou
        # `claude`) esconderia o wrapper. No primeiro prompt a pasta volta
        # para a frente, uma vez (`path` e o PATH como array; o `(b)` escapa
        # a pasta, que segue literal mesmo com GLOB_SUBST). Shell aninhado
        # que ja herdou a pasta no PATH fica como esta.
        __tyba_wrapper_first() {
          path=("$TYBA_WRAPPER_DIR" "${(@)path:#${(b)TYBA_WRAPPER_DIR}}")
          add-zsh-hook -d precmd __tyba_wrapper_first
          unfunction __tyba_wrapper_first 2>/dev/null
          return 0
        }
        if [[ -o interactive ]] && autoload -Uz add-zsh-hook 2>/dev/null; then
          add-zsh-hook precmd __tyba_wrapper_first
        else
          unfunction __tyba_wrapper_first 2>/dev/null
        fi
        ;;
    esac
  fi
fi

# --- Perfil de conta (por ultimo) ---------------------------------------------
# O rc do usuario rodou depois do env do spawn e pode ter reexportado um token
# (`export GH_TOKEN=...` no .zshrc) ou outra CLAUDE_CONFIG_DIR. O core deixou a
# lista do perfil e uma copia de cada valor em TYBA_PROFILE__<NOME>, que o rc
# do usuario nao conhece: aqui o perfil volta a valer.
#
# No shell de login o .zlogin do usuario roda DEPOIS deste rc (e direto do
# ZDOTDIR dele, que o .zshrc do TYBA ja devolveu). Por isso, com hook, a
# reaplicacao roda de novo no primeiro precmd — depois de todo rc de inicio —
# e so entao as copias somem (so TYBA_PROFILE fica). Sem hook, limpa aqui.
#
# `$parameters` (zsh/parameter) diz quais nomes o zsh trata como especiais.
zmodload zsh/parameter 2>/dev/null
__tyba_profile_reapply() {
  local __tyba_n __tyba_ref
  for __tyba_n in ${=TYBA_PROFILE_SET:-}; do
    case "$__tyba_n" in ''|[0-9]*|*[!A-Za-z0-9_]*) continue ;; esac
    # Parametro especial do zsh (SECONDS, UID, ...): atribuir mudaria o shell.
    [[ ${parameters[$__tyba_n]-} == *special* ]] && continue
    __tyba_ref="TYBA_PROFILE__$__tyba_n"
    typeset -gx "$__tyba_n=${(P)__tyba_ref}"
  done
  for __tyba_n in ${=TYBA_PROFILE_UNSET:-}; do
    case "$__tyba_n" in ''|[0-9]*|*[!A-Za-z0-9_]*) continue ;; esac
    [[ ${parameters[$__tyba_n]-} == *special* ]] && continue
    unset "$__tyba_n"
  done
}

__tyba_profile_done() {
  local __tyba_n
  __tyba_profile_reapply
  for __tyba_n in ${=TYBA_PROFILE_SET:-}; do
    case "$__tyba_n" in ''|[0-9]*|*[!A-Za-z0-9_]*) continue ;; esac
    unset "TYBA_PROFILE__$__tyba_n"
  done
  unset TYBA_PROFILE_SET TYBA_PROFILE_UNSET
  if (( ${+functions[add-zsh-hook]} )); then
    add-zsh-hook -d precmd __tyba_profile_done
  fi
  unfunction __tyba_profile_reapply __tyba_profile_done 2>/dev/null
  return 0
}

if [ -n "${TYBA_PROFILE_SET+x}${TYBA_PROFILE_UNSET+x}" ]; then
  __tyba_profile_reapply
  if [[ -o interactive ]] && autoload -Uz add-zsh-hook 2>/dev/null; then
    add-zsh-hook precmd __tyba_profile_done
  else
    __tyba_profile_done
  fi
else
  unfunction __tyba_profile_reapply __tyba_profile_done 2>/dev/null
fi

# --- Perfil que segue o cd (sessao Automatica) ---------------------------------
# So instala com TYBA_PROFILE_FOLLOW=1 (o core so liga em sessao Auto com
# integracao) e com TYBA_BIN absoluto e executavel. O caminho fica travado
# (readonly) aqui: o gancho nunca procura o binario no PATH.
#
# A cada `cd` (chpwd) e no primeiro prompt, o caminho rapido decide so com
# builtins: dentro do escopo estavel da ultima resposta, nada; fora de toda
# ancora e sem perfil aplicado, nada; fora de toda ancora com snapshot, o
# snapshot volta. So no resto roda `tyba _profile-env`, que responde em
# registros NUL lidos com `read -r -d ''`.
#
# SEM eval: o valor vai inteiro como argumento do `typeset -gx --`, entao
# `$(...)`, crase e `;` num token sao texto. O nome passa pelo `case` abaixo
# (o core ja filtrou; esta e a segunda linha). Resposta incompleta, sem `end`,
# com op desconhecida ou nome recusado: jogada fora inteira. O xtrace fica
# desligado dentro do gancho, para `set -x` nao imprimir um token.
#
# Snapshot: o que o perfil troca fica em __tyba_o_<NOME> (valor) e
# __tyba_ou_<NOME> (estava sem valor), sem export. Shell que nasceu num perfil
# nao tem snapshot: o core manda os valores do env de login.
#
# `stop`: o dono fixou o pane num perfil. O gancho sai do chpwd/precmd e o
# shell fica com o env que tem; o snapshot e apagado, nunca restaurado. A
# geracao e conferida antes de qualquer decisao local (inclusive o restore):
# fixar sobe a geracao, e o proximo `cd` pergunta ao core.
#
# Ordem: o gancho fica no COMECO de chpwd_functions (direnv e afins rodam
# depois e ganham dentro do projeto). Ele volta ao comeco no primeiro prompt,
# depois do .zlogin; um plugin que se reordene mais tarde (carga adiada) pode
# tira-lo da frente, e ai o .envrc perde para o perfil.
#
# `cd` num subshell `( cd x )` nao pergunta nada: o env do subshell morre com ele.
if [[ -o interactive ]] && [[ ${TYBA_PROFILE_FOLLOW:-} == 1 ]] \
  && [[ ${TYBA_BIN:-} == /* && -f ${TYBA_BIN} && -x ${TYBA_BIN} ]] \
  && (( ! ${+__tyba_pbin} )) && autoload -Uz add-zsh-hook 2>/dev/null; then
  typeset -gr __tyba_pbin=$TYBA_BIN
  typeset -gr __tyba_pgenf=${TYBA_PROFILE_GEN_FILE:-}
  typeset -g __tyba_pgen= __tyba_pscope= __tyba_pcur=${TYBA_PROFILE:-} __tyba_pborn=
  typeset -g __tyba_pknown=0
  typeset -g __tyba_rgen= __tyba_rprof= __tyba_rscope= __tyba_rstop=
  typeset -ga __tyba_panch __tyba_psnap __tyba_ranch __tyba_rset __tyba_runset
  [[ -n ${TYBA_PROFILE:-} ]] && __tyba_pborn=1

  __tyba_pname_ok() {
    case $1 in
      ''|[0-9]*|*[!A-Za-z0-9_]*) return 1 ;;
      TYBA_PROFILE|GIT_CONFIG_GLOBAL) return 0 ;;
      PATH|HOME|IFS|PS[0-4]|PROMPT|PROMPT[234]|RPROMPT|RPROMPT2|RPS[12]) return 1 ;;
      PROMPT_COMMAND|BASH_ENV|ENV|SHELLOPTS|BASHOPTS|CDPATH|FPATH|ZDOTDIR) return 1 ;;
      NULLCMD|READNULLCMD|MODULE_PATH|MAILPATH|_) return 1 ;;
      path|fpath|cdpath|module_path|mailpath|prompt|psvar) return 1 ;;
      LD_*|DYLD_*|GIT_CONFIG*|TYBA*|__tyba*|__TYBA*) return 1 ;;
      # Especiais do shell (a lista do core, `SHELL_SPECIAL`).
      PROMPT_EOL_MARK|SPROMPT|POSTEDIT|SECONDS|COLUMNS|LINES|HISTSIZE) return 1 ;;
      SAVEHIST|HISTFILE|HISTCMD|HISTCHARS|HISTCONTROL|HISTIGNORE|HISTFILESIZE) return 1 ;;
      HISTTIMEFORMAT|RANDOM|SRANDOM|SHLVL|LINENO|EPOCHREALTIME|EPOCHSECONDS) return 1 ;;
      TMOUT|KEYTIMEOUT|OPTIND|OPTARG|REPLY|UID|EUID|GID|EGID|USERNAME) return 1 ;;
      PPID|PWD|OLDPWD|TTYIDLE|ERRNO|WORDCHARS|ZSH_SUBSHELL|ZBEEP|TMPPREFIX) return 1 ;;
      BASH_XTRACEFD|BASH_COMPAT|BASH_LOADABLES_PATH|BASH_COMMAND|BASH_SUBSHELL) return 1 ;;
      BASHPID|GLOBIGNORE|EXECIGNORE|INPUTRC|IGNOREEOF|TIMEFORMAT|FUNCNEST) return 1 ;;
      PROMPT_DIRTRIM|COMP_WORDBREAKS|MAILCHECK|LANG|LC_ALL|LC_CTYPE) return 1 ;;
      LC_COLLATE|LC_MESSAGES|LC_NUMERIC|LC_TIME|TERM|TERMINFO|TERMCAP) return 1 ;;
      MANPATH|FIGNORE|ARGC|ARGV|KEYBOARD_HACK|TRY_BLOCK_ERROR|TRY_BLOCK_INTERRUPT) return 1 ;;
      WATCH|LOGCHECK|LISTMAX|ZSH_EVAL_CONTEXT|ZSH_SCHEDULED_EVENTS|ALIASES) return 1 ;;
      BUILTINS|COMMANDS|DIRSTACK|FUNCTIONS|FUNCSTACK|HISTORY|HISTORYWORDS) return 1 ;;
      JOBDIRS|JOBSTATES|JOBTEXTS|KEYMAPS|MODULES|NAMEDDIRS|OPTIONS|PARAMETERS) return 1 ;;
      PATCHARS|PIPESTATUS|RESWORDS|STATUS|USERDIRS|USERGROUPS|WIDGETS) return 1 ;;
    esac
    # E todo parametro que o zsh marca especial, mesmo fora da lista.
    [[ ${parameters[$1]-} == *special* ]] && return 1
    return 0
  }

  # Le a resposta inteira antes de aplicar qualquer coisa.
  __tyba_pread() {
    local LC_ALL=C __tyba_r __tyba_rest __tyba_nm
    local -i __tyba_cnt=0 __tyba_len=0
    local -a __tyba_recs
    __tyba_rgen= __tyba_rprof= __tyba_rscope= __tyba_rstop=
    __tyba_ranch=() __tyba_rset=() __tyba_runset=()
    local __tyba_hasprof=0
    while IFS= read -r -d '' __tyba_r; do
      (( ++__tyba_cnt > 256 )) && return 1
      (( __tyba_len += ${#__tyba_r} + 1 ))
      (( __tyba_len > 65536 )) && return 1
      __tyba_recs+=("$__tyba_r")
    done < <("$__tyba_pbin" _profile-env "$__tyba_pgen" 2>/dev/null)
    (( __tyba_cnt >= 2 )) || return 1
    [[ ${__tyba_recs[1]} == 'TYBA-PENV 1' && ${__tyba_recs[-1]} == end ]] || return 1
    for __tyba_r in "${(@)__tyba_recs[2,-2]}"; do
      case $__tyba_r in
        'gen '*)
          __tyba_rgen=${__tyba_r#gen }
          [[ $__tyba_rgen == <-> ]] || return 1 ;;
        'profile '*) __tyba_rprof=${__tyba_r#profile }; __tyba_hasprof=1 ;;
        'stop 1') __tyba_rstop=1 ;;
        'scope '*) __tyba_rscope=${__tyba_r#scope } ;;
        'anchor '*) __tyba_ranch+=("${__tyba_r#anchor }") ;;
        'set '*)
          __tyba_rest=${__tyba_r#set }
          [[ $__tyba_rest == *' '* ]] || return 1
          __tyba_nm=${__tyba_rest%% *}
          __tyba_pname_ok "$__tyba_nm" || return 1
          __tyba_rset+=("$__tyba_nm" "${__tyba_rest#* }") ;;
        'unset '*)
          __tyba_nm=${__tyba_r#unset }
          __tyba_pname_ok "$__tyba_nm" || return 1
          __tyba_runset+=("$__tyba_nm") ;;
        *) return 1 ;;
      esac
    done
    [[ -n $__tyba_rgen ]] || return 1
    # O `stop` vem sozinho: TYBA-PENV, gen, stop, end.
    if [[ $__tyba_rstop == 1 ]]; then
      (( __tyba_cnt == 4 ))
      return
    fi
    [[ $__tyba_hasprof == 1 ]]
  }

  __tyba_psnap_take() {
    [[ -n $__tyba_pborn ]] && return 0
    (( ${__tyba_psnap[(Ie)$1]} )) && return 0
    if [[ -n ${(P)1+x} ]]; then
      typeset -g -- "__tyba_o_$1=${(P)1}" "__tyba_ou_$1=0"
    else
      typeset -g -- "__tyba_ou_$1=1"
    fi
    __tyba_psnap+=("$1")
  }

  __tyba_prestore() {
    local __tyba_n __tyba_ref
    for __tyba_n in "${__tyba_psnap[@]}"; do
      __tyba_ref=__tyba_ou_$__tyba_n
      unset -- "$__tyba_n" 2>/dev/null
      if [[ ${(P)__tyba_ref} != 1 ]]; then
        __tyba_ref=__tyba_o_$__tyba_n
        typeset -gx -- "$__tyba_n=${(P)__tyba_ref}" 2>/dev/null
      fi
      unset -- "__tyba_o_$__tyba_n" "__tyba_ou_$__tyba_n"
    done
    __tyba_psnap=()
  }

  __tyba_papply() {
    local -i __tyba_i
    local __tyba_n
    [[ -z $__tyba_pborn ]] && __tyba_prestore
    for (( __tyba_i = 1; __tyba_i < ${#__tyba_rset}; __tyba_i += 2 )); do
      __tyba_n=${__tyba_rset[__tyba_i]}
      __tyba_psnap_take "$__tyba_n"
      # Sem o unset, um `typeset -i` do dono faria conta com o valor.
      unset -- "$__tyba_n" 2>/dev/null
      typeset -gx -- "$__tyba_n=${__tyba_rset[__tyba_i+1]}" 2>/dev/null
    done
    for __tyba_n in "${__tyba_runset[@]}"; do
      __tyba_psnap_take "$__tyba_n"
      unset -- "$__tyba_n" 2>/dev/null
    done
  }

  # Fixado: o gancho sai e o env fica como esta; o snapshot some sem voltar.
  __tyba_pstop() {
    local __tyba_n
    chpwd_functions=(${chpwd_functions:#__tyba_pfollow})
    add-zsh-hook -d precmd __tyba_pfollow_first
    for __tyba_n in "${__tyba_psnap[@]}"; do
      unset -- "__tyba_o_$__tyba_n" "__tyba_ou_$__tyba_n"
    done
    __tyba_psnap=()
    __tyba_pstopped=1
  }

  __tyba_pask() {
    local __tyba_old=$__tyba_pgen
    __tyba_pread || return 0
    if [[ $__tyba_rstop == 1 ]]; then
      __tyba_pstop
      return 0
    fi
    __tyba_papply
    [[ $__tyba_rgen != "$__tyba_old" ]] && __tyba_panch=("${__tyba_ranch[@]}")
    __tyba_pgen=$__tyba_rgen
    __tyba_pscope=$__tyba_rscope
    __tyba_pcur=$__tyba_rprof
    __tyba_pknown=1
  }

  __tyba_pfollow() {
    emulate -L zsh
    setopt no_xtrace
    # `( cd x )`: o env do subshell morre com ele; nada a perguntar.
    (( ZSH_SUBSHELL )) && return 0
    (( __tyba_pstopped )) && return 0
    local __tyba_p=${PWD:A} __tyba_g= __tyba_a
    local -i __tyba_in=0
    if [[ -n $__tyba_pgenf ]]; then
      { read -r __tyba_g < "$__tyba_pgenf" } 2>/dev/null
    fi
    [[ ${__tyba_g:-0} == "$__tyba_pgen" ]] || __tyba_pknown=0
    if (( __tyba_pknown )); then
      if [[ -n $__tyba_pscope ]] \
        && [[ $__tyba_p == "$__tyba_pscope" || $__tyba_p == "${__tyba_pscope%/}"/* ]]; then
        return 0
      fi
      for __tyba_a in "${__tyba_panch[@]}"; do
        __tyba_a=${__tyba_a%/}
        if [[ $__tyba_p == "$__tyba_a" || $__tyba_p == "$__tyba_a"/* ]]; then
          __tyba_in=1
          break
        fi
      done
      if (( ! __tyba_in )); then
        [[ -z $__tyba_pcur ]] && return 0
        if [[ -z $__tyba_pborn ]]; then
          __tyba_prestore
          __tyba_pcur= __tyba_pscope=
          return 0
        fi
      fi
    fi
    __tyba_pask
    return 0
  }

  # No comeco da lista: antes do direnv e de todo outro chpwd.
  __tyba_pfront() {
    typeset -ga chpwd_functions
    chpwd_functions=(__tyba_pfollow ${chpwd_functions:#__tyba_pfollow})
  }

  __tyba_pfollow_first() {
    add-zsh-hook -d precmd __tyba_pfollow_first
    # O .zlogin (e o que mais rodou depois deste rc) pode ter posto um chpwd
    # na frente.
    (( __tyba_pstopped )) || __tyba_pfront
    __tyba_pfollow
  }

  typeset -gi __tyba_pstopped=0
  __tyba_pfront
  add-zsh-hook precmd __tyba_pfollow_first
fi
