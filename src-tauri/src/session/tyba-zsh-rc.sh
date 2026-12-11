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
      __tyba_prompt_apply
    fi
    __tyba_esc "633;P;tyba-prompt=$__tyba_prompt_mode"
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
  if autoload -Uz add-zle-hook-widget 2>/dev/null; then
    add-zle-hook-widget line-init __tyba_keymap
    add-zle-hook-widget keymap-select __tyba_keymap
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
      *) PATH="$TYBA_WRAPPER_DIR:$PATH"; export PATH ;;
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
__tyba_profile_reapply() {
  local __tyba_n __tyba_ref
  for __tyba_n in ${=TYBA_PROFILE_SET:-}; do
    case "$__tyba_n" in ''|[0-9]*|*[!A-Za-z0-9_]*) continue ;; esac
    __tyba_ref="TYBA_PROFILE__$__tyba_n"
    typeset -gx "$__tyba_n=${(P)__tyba_ref}"
  done
  for __tyba_n in ${=TYBA_PROFILE_UNSET:-}; do
    case "$__tyba_n" in ''|[0-9]*|*[!A-Za-z0-9_]*) continue ;; esac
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
