# TYBA bash shell integration (OSC 133/633/7).
# Launched via: bash --rcfile <this> -i   (sem -l; login shell ignora --rcfile).
# Reproduz a cadeia de init do usuario e instala hooks. Falha do usuario nunca
# derruba a sessao; hooks terminam com `return 0` (nao morrem sob `set -e`).

# --- 1. Reproduz a cadeia de init do usuario (uma unica vez) ---
# Roda a cadeia de login (paridade com o `-l` antigo) e depois ~/.bashrc, que e
# onde a maioria poe alias/prompt. Se o profile ja sourceia o bashrc (padrao das
# distros), nao sourceia de novo: PATH duplicado e nvm/rbenv reinicializados.
if [ -z "${TYBA_BASH_INTEGRATION:-}" ]; then
  export TYBA_BASH_INTEGRATION=1

  __tyba_sources_bashrc() {
    local f="$1" line trimmed
    [ -n "$f" ] && [ -r "$f" ] || return 1
    while IFS= read -r line || [ -n "$line" ]; do
      trimmed="${line#"${line%%[![:space:]]*}"}"
      case "$trimmed" in \#*|'') continue ;; esac
      if [[ "$trimmed" =~ (^|[[:space:]])(\.|source)[[:space:]]+[^[:space:]]*bashrc ]]; then
        return 0
      fi
    done < "$f"
    return 1
  }

  __tyba_profile=""
  if [ -n "${TYBA_LOGIN_SHELL:-}" ]; then
    [ -r /etc/profile ] && . /etc/profile
    for __tyba_rc in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do
      if [ -r "$__tyba_rc" ]; then __tyba_profile="$__tyba_rc"; . "$__tyba_rc"; break; fi
    done
    unset __tyba_rc
  fi

  if [ -r "$HOME/.bashrc" ] && ! __tyba_sources_bashrc "$__tyba_profile"; then
    . "$HOME/.bashrc"
  fi
  unset __tyba_profile
  unset -f __tyba_sources_bashrc
fi

# --- 2. Hooks (instala uma unica vez, depois da config do usuario) ---
if [ -z "${TYBA_BASH_HOOKS:-}" ] && case "$-" in *i*) true ;; *) false ;; esac; then
  TYBA_BASH_HOOKS=1
  # Tecla de controle apertada com comando rodando (^C, ^V...) nao volta como
  # texto: o tty ecoaria `^C` na saida, e o bloco ja diz "^C interrompido".
  stty -echoctl 2>/dev/null
  __tyba_osc133b=$'\033]133;B\007'
  __tyba_at_prompt=0

  __tyba_esc() { printf '\033]%s\007' "$1"; }

  __tyba_urlencode() {
    local s="$1" out="" i c LC_ALL=C
    for (( i=0; i<${#s}; i++ )); do
      c="${s:i:1}"
      case "$c" in
        [A-Za-z0-9/._~-]) out="$out$c" ;;
        *) printf -v c '%d' "'$c"; printf -v c '%%%02X' "$(( c & 0xFF ))"; out="$out$c" ;;
      esac
    done
    printf '%s' "$out"
  }

  __tyba_osc7() {
    __tyba_esc "7;file://${HOSTNAME}$(__tyba_urlencode "$PWD")"
    return 0
  }

  # DEBUG trap: dispara UMA vez por comando digitado.
  __tyba_preexec() {
    [ -n "${COMP_LINE:-}" ] && return 0
    [ "${BASH_SUBSHELL:-0}" = 0 ] || return 0
    [ "${__tyba_at_prompt:-0}" = 1 ] || return 0
    case "$BASH_COMMAND" in
      __tyba_precmd|__tyba_prompt_ready) return 0 ;;
    esac
    __tyba_at_prompt=0
    local __raw __n __h
    __raw="$(HISTTIMEFORMAT='' builtin history 1)"
    __raw="${__raw#"${__raw%%[![:space:]]*}"}"
    # O NÚMERO do histórico, guardado para comparar com o do comando anterior.
    __n="${__raw%%[![:digit:]]*}"
    __h="${__raw#"$__n"}"
    __h="${__h#"${__h%%[![:space:]]*}"}"
    # Histórico que não avançou = o bash NÃO guardou este comando.
    #
    # É o que `HISTCONTROL=ignorespace` faz com linha iniciada por espaço — e
    # aí `history 1` devolve o comando ANTERIOR. Sem esta guarda o hook reporta
    # o comando errado, registrando de novo o que já tinha rodado.
    #
    # O zsh não precisa disso: lá o `preexec` recebe a linha CRUA em `$1`, com
    # o espaço inicial. No bash não há equivalente — o `DEBUG` trap só tem
    # `BASH_COMMAND`, já expandido e disparado uma vez por elo do pipeline.
    #
    # Devolver o comando com um espaço à frente reusa a regra que o core já
    # aplica (`history::should_record`): não entra no histórico, mas ainda vira
    # bloco. `ignoredups` cai aqui também, e o efeito é o mesmo — o comando
    # repetido não é regravado, o que é justamente o que se pediu ao repetir.
    if [ -n "${__tyba_hist_n:-}" ] && [ "$__n" = "$__tyba_hist_n" ]; then
      __h=" $BASH_COMMAND"
    fi
    __tyba_hist_n="$__n"
    __tyba_esc "633;E;$(printf '%s' "$__h" | base64 | tr -d '\n')"
    __tyba_esc "133;C"
    return 0
  }

  # --- Modo prompt do TYBA ---------------------------------------------------
  # A linha de comando passa a ser um editor do app e o PS1 sai da tela. O
  # original e guardado na PRIMEIRA aplicacao — depois disso o que esta em PS1
  # ja e o nosso.
  __tyba_prompt_mode="${TYBA_PROMPT_MODE:-0}"
  __tyba_prompt_saved=0

  __tyba_prompt_apply() {
    if [ "$__tyba_prompt_saved" = 0 ]; then
      __tyba_saved_ps1="$PS1"
      __tyba_prompt_saved=1
    fi
    PS1="\[$__tyba_osc133b\]"
    return 0
  }

  __tyba_prompt_restore() {
    [ "$__tyba_prompt_saved" = 1 ] || return 0
    PS1="$__tyba_saved_ps1"
    return 0
  }

  # Valvula de escape: toda heuristica falha, e o caminho de volta nao pode ser
  # fechar o app.
  __tyba_prompt_toggle() {
    if [ "$__tyba_prompt_mode" = 1 ]; then
      __tyba_prompt_mode=0
      __tyba_prompt_restore
    else
      __tyba_prompt_mode=1
      __tyba_prompt_apply
    fi
    __tyba_esc "633;P;tyba-prompt=$__tyba_prompt_mode"
    return 0
  }

  # PRIMEIRO no PROMPT_COMMAND: captura $? antes de qualquer outro hook.
  __tyba_precmd() {
    local __c=$?
    __tyba_at_prompt=0
    __tyba_esc "133;D;$__c"
    __tyba_esc "133;A"
    if [ "$__tyba_prompt_mode" = 1 ]; then
      __tyba_prompt_apply
    else
      case "$PS1" in
        *"$__tyba_osc133b"*) ;;
        *) PS1="$PS1\[$__tyba_osc133b\]" ;;
      esac
    fi
    __tyba_osc7
    __tyba_esc "633;P;tyba-prompt=$__tyba_prompt_mode"
    # Perfil que segue o cd (bloco 4, so em sessao Automatica).
    [ -n "${__tyba_pfollow_on:-}" ] && __tyba_pfollow_tick
    return 0
  }

  # ULTIMO no PROMPT_COMMAND: arma o disparo do preexec.
  __tyba_prompt_ready() {
    __tyba_at_prompt=1
    # O keymap vai para o core: em modo vi o readline nao conta o submodo, e
    # o core nao digita nada no shell (retomar conversa recusa).
    case ":${SHELLOPTS}:" in
      *:vi:*) __tyba_esc "633;P;tyba-keymap=vi" ;;
      *) __tyba_esc "633;P;tyba-keymap=emacs" ;;
    esac
    return 0
  }

  # PROMPT_COMMAND: array em bash >= 5.1, string abaixo disso.
  if [ "${BASH_VERSINFO[0]}" -gt 5 ] || { [ "${BASH_VERSINFO[0]}" -eq 5 ] && [ "${BASH_VERSINFO[1]}" -ge 1 ]; }; then
    case "${PROMPT_COMMAND[*]:-}" in
      *__tyba_precmd*) ;;
      *) PROMPT_COMMAND=(__tyba_precmd "${PROMPT_COMMAND[@]}" __tyba_prompt_ready) ;;
    esac
  else
    case ";${PROMPT_COMMAND:-};" in
      *";__tyba_precmd;"*) ;;
      *) if [ -z "${PROMPT_COMMAND:-}" ]; then
           PROMPT_COMMAND="__tyba_precmd;__tyba_prompt_ready"
         else
           PROMPT_COMMAND="__tyba_precmd;${PROMPT_COMMAND};__tyba_prompt_ready"
         fi ;;
    esac
  fi

  # Alt+~ alterna o modo; Alt+= limpa a linha antes de o app enviar texto.
  # O Warp usa ^P para o kill-buffer e com isso ROUBA o history-up do usuario —
  # nao copiar essa escolha. Ponto unico a mudar se conflitar com algum plugin.
  bind -x '"\e~": __tyba_prompt_toggle' 2>/dev/null
  # Em todo keymap: no modo de comando do vi o texto do app viraria comando.
  # La o `S` apaga a linha e entra em insercao.
  bind -m emacs '"\e=": kill-whole-line' 2>/dev/null
  bind -m vi-insert '"\e=": kill-whole-line' 2>/dev/null
  bind -m vi-command '"\e=": "S"' 2>/dev/null

  trap '__tyba_preexec' DEBUG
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

# --- 3. Perfil de conta (por ultimo) ---
# O rc do usuario rodou depois do env do spawn e pode ter reexportado um token
# (`export GH_TOKEN=...` no .bashrc) ou outra CLAUDE_CONFIG_DIR. O core deixou
# a lista do perfil e uma copia de cada valor em TYBA_PROFILE__<NOME>, que o rc
# do usuario nao conhece: aqui o perfil volta a valer, e as copias somem (so
# TYBA_PROFILE fica).
if [ -n "${TYBA_PROFILE_SET+x}${TYBA_PROFILE_UNSET+x}" ]; then
  for __tyba_n in ${TYBA_PROFILE_SET:-}; do
    case "$__tyba_n" in ''|[0-9]*|*[!A-Za-z0-9_]*) continue ;; esac
    __tyba_ref="TYBA_PROFILE__$__tyba_n"
    export "$__tyba_n=${!__tyba_ref}"
    unset "$__tyba_ref"
  done
  for __tyba_n in ${TYBA_PROFILE_UNSET:-}; do
    case "$__tyba_n" in ''|[0-9]*|*[!A-Za-z0-9_]*) continue ;; esac
    unset "$__tyba_n"
  done
  unset TYBA_PROFILE_SET TYBA_PROFILE_UNSET __tyba_n __tyba_ref
fi

# --- 4. Perfil que segue o cd (sessao Automatica) ---
# So instala com TYBA_PROFILE_FOLLOW=1 (o core so liga em sessao Auto com
# integracao), com os hooks do bloco 2 e com TYBA_BIN absoluto e executavel. O
# caminho fica travado (readonly) aqui: o gancho nunca procura o binario no
# PATH.
#
# Roda no PROMPT_COMMAND (pelo __tyba_precmd), so quando o PWD ou a geracao
# mudaram desde o ultimo prompt. O caminho rapido decide com builtins (o
# caminho fisico sai de `builtin pwd -P` num subshell, sem exec): dentro do
# escopo estavel da ultima resposta, nada; fora de toda ancora e sem perfil
# aplicado, nada; fora de toda ancora com snapshot, o snapshot volta. So no
# resto roda `tyba _profile-env`, que responde em registros NUL lidos com
# `read -r -d ''` (bash 3.2 tambem).
#
# SEM eval: o valor vai inteiro como argumento do `export --`, entao `$(...)`,
# crase e `;` num token sao texto. O nome passa pelo `case` abaixo (o core ja
# filtrou; esta e a segunda linha). Resposta incompleta, sem `end`, com op
# desconhecida ou nome recusado: jogada fora inteira. xtrace, errexit e
# nounset ficam desligados dentro do gancho, para `set -x` nao imprimir um
# token e `set -eu` do dono nao derrubar o shell.
#
# `stop`: o dono fixou o pane num perfil. O gancho desliga e o shell fica com
# o env que tem; o snapshot e apagado, nunca restaurado. A geracao e conferida
# antes de qualquer decisao local (inclusive o restore).
#
# Ordem: o __tyba_precmd e o primeiro do PROMPT_COMMAND (bloco 2, depois do rc
# do usuario), entao o gancho roda antes do `_direnv_hook` e afins.
#
# `set -a` do dono: desligado dentro do gancho, e o snapshot leva `export -n`.
#
# Limite conhecido: `cd x && git push` na mesma linha sai com o perfil
# anterior; o gancho so roda no prompt seguinte.
if [ -n "${TYBA_BASH_HOOKS:-}" ] && [ "${TYBA_PROFILE_FOLLOW:-}" = 1 ] \
  && [ -z "${__tyba_pbin+x}" ] \
  && case "${TYBA_BIN:-}" in /*) true ;; *) false ;; esac \
  && [ -f "$TYBA_BIN" ] && [ -x "$TYBA_BIN" ]; then
  __tyba_pbin=$TYBA_BIN
  __tyba_pgenf=${TYBA_PROFILE_GEN_FILE:-}
  readonly __tyba_pbin __tyba_pgenf
  __tyba_pgen=
  __tyba_pscope=
  __tyba_pcur=${TYBA_PROFILE:-}
  __tyba_pborn=
  __tyba_pknown=0
  __tyba_plast=
  __tyba_pgseen=
  __tyba_psnap=
  __tyba_panch=()
  __tyba_rgen=
  __tyba_rprof=
  __tyba_rscope=
  __tyba_rstop=
  __tyba_ranch=()
  __tyba_rsetn=()
  __tyba_rsetv=()
  __tyba_runset=()
  [ -n "${TYBA_PROFILE:-}" ] && __tyba_pborn=1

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
    return 0
  }

  # Le a resposta inteira antes de aplicar qualquer coisa.
  __tyba_pread() {
    local LC_ALL=C __tyba_r __tyba_rest __tyba_nm __tyba_cnt=0 __tyba_len=0
    local __tyba_i=1 __tyba_hasprof=0
    local -a __tyba_recs
    __tyba_rgen=
    __tyba_rprof=
    __tyba_rscope=
    __tyba_rstop=
    __tyba_ranch=()
    __tyba_rsetn=()
    __tyba_rsetv=()
    __tyba_runset=()
    while IFS= read -r -d '' __tyba_r; do
      __tyba_cnt=$((__tyba_cnt + 1))
      [ "$__tyba_cnt" -gt 256 ] && return 1
      __tyba_len=$((__tyba_len + ${#__tyba_r} + 1))
      [ "$__tyba_len" -gt 65536 ] && return 1
      __tyba_recs[${#__tyba_recs[@]}]=$__tyba_r
    done < <("$__tyba_pbin" _profile-env "$__tyba_pgen" 2>/dev/null)
    [ "$__tyba_cnt" -ge 2 ] || return 1
    [ "${__tyba_recs[0]}" = 'TYBA-PENV 1' ] || return 1
    [ "${__tyba_recs[$((__tyba_cnt - 1))]}" = end ] || return 1
    while [ "$__tyba_i" -lt $((__tyba_cnt - 1)) ]; do
      __tyba_r=${__tyba_recs[$__tyba_i]}
      __tyba_i=$((__tyba_i + 1))
      case $__tyba_r in
        'gen '*)
          __tyba_rgen=${__tyba_r#gen }
          case $__tyba_rgen in ''|*[!0-9]*) return 1 ;; esac ;;
        'profile '*) __tyba_rprof=${__tyba_r#profile }; __tyba_hasprof=1 ;;
        'stop 1') __tyba_rstop=1 ;;
        'scope '*) __tyba_rscope=${__tyba_r#scope } ;;
        'anchor '*) __tyba_ranch[${#__tyba_ranch[@]}]=${__tyba_r#anchor } ;;
        'set '*)
          __tyba_rest=${__tyba_r#set }
          case $__tyba_rest in *' '*) ;; *) return 1 ;; esac
          __tyba_nm=${__tyba_rest%% *}
          __tyba_pname_ok "$__tyba_nm" || return 1
          __tyba_rsetn[${#__tyba_rsetn[@]}]=$__tyba_nm
          __tyba_rsetv[${#__tyba_rsetv[@]}]=${__tyba_rest#* } ;;
        'unset '*)
          __tyba_nm=${__tyba_r#unset }
          __tyba_pname_ok "$__tyba_nm" || return 1
          __tyba_runset[${#__tyba_runset[@]}]=$__tyba_nm ;;
        *) return 1 ;;
      esac
    done
    [ -n "$__tyba_rgen" ] || return 1
    # O `stop` vem sozinho: TYBA-PENV, gen, stop, end.
    if [ "$__tyba_rstop" = 1 ]; then
      [ "$__tyba_cnt" = 4 ]
      return
    fi
    [ "$__tyba_hasprof" = 1 ]
  }

  __tyba_psnap_take() {
    [ -n "$__tyba_pborn" ] && return 0
    case " $__tyba_psnap " in *" $1 "*) return 0 ;; esac
    if [ -n "${!1+x}" ]; then
      printf -v "__tyba_o_$1" '%s' "${!1}"
      printf -v "__tyba_ou_$1" '%s' 0
      export -n -- "__tyba_o_$1" 2>/dev/null
    else
      printf -v "__tyba_ou_$1" '%s' 1
    fi
    export -n -- "__tyba_ou_$1" 2>/dev/null
    __tyba_psnap="$__tyba_psnap $1"
  }

  __tyba_prestore() {
    local __tyba_n __tyba_ref IFS=' '
    for __tyba_n in $__tyba_psnap; do
      __tyba_ref=__tyba_ou_$__tyba_n
      unset -v -- "$__tyba_n" 2>/dev/null
      if [ "${!__tyba_ref}" != 1 ]; then
        __tyba_ref=__tyba_o_$__tyba_n
        export -- "$__tyba_n=${!__tyba_ref}" 2>/dev/null
      fi
      unset -v -- "__tyba_o_$__tyba_n" "__tyba_ou_$__tyba_n"
    done
    __tyba_psnap=
  }

  __tyba_papply() {
    local __tyba_i=0 __tyba_n
    [ -z "$__tyba_pborn" ] && __tyba_prestore
    while [ "$__tyba_i" -lt "${#__tyba_rsetn[@]}" ]; do
      __tyba_n=${__tyba_rsetn[$__tyba_i]}
      __tyba_psnap_take "$__tyba_n"
      # Sem o unset, um `declare -i` do dono faria conta com o valor, e a
      # conta do bash roda `$(...)` dentro de um indice.
      unset -v -- "$__tyba_n" 2>/dev/null
      export -- "$__tyba_n=${__tyba_rsetv[$__tyba_i]}" 2>/dev/null
      __tyba_i=$((__tyba_i + 1))
    done
    __tyba_i=0
    while [ "$__tyba_i" -lt "${#__tyba_runset[@]}" ]; do
      __tyba_n=${__tyba_runset[$__tyba_i]}
      __tyba_psnap_take "$__tyba_n"
      unset -v -- "$__tyba_n" 2>/dev/null
      __tyba_i=$((__tyba_i + 1))
    done
  }

  # Fixado: o gancho desliga e o env fica como esta; o snapshot some sem voltar.
  __tyba_pstop() {
    local __tyba_n IFS=' '
    for __tyba_n in $__tyba_psnap; do
      unset -v -- "__tyba_o_$__tyba_n" "__tyba_ou_$__tyba_n"
    done
    __tyba_psnap=
    __tyba_pfollow_on=
  }

  __tyba_pask() {
    local __tyba_old=$__tyba_pgen
    __tyba_pread || return 0
    if [ "$__tyba_rstop" = 1 ]; then
      __tyba_pstop
      return 0
    fi
    __tyba_papply
    if [ "$__tyba_rgen" != "$__tyba_old" ]; then
      __tyba_panch=()
      local __tyba_i=0
      while [ "$__tyba_i" -lt "${#__tyba_ranch[@]}" ]; do
        __tyba_panch[$__tyba_i]=${__tyba_ranch[$__tyba_i]}
        __tyba_i=$((__tyba_i + 1))
      done
    fi
    __tyba_pgen=$__tyba_rgen
    __tyba_pscope=$__tyba_rscope
    __tyba_pcur=$__tyba_rprof
    __tyba_pknown=1
  }

  __tyba_pfollow_run() {
    local __tyba_g= __tyba_p __tyba_a __tyba_in=0 __tyba_i=0
    if [ -n "$__tyba_pgenf" ]; then
      { read -r __tyba_g < "$__tyba_pgenf"; } 2>/dev/null
    fi
    __tyba_g=${__tyba_g:-0}
    [ "$PWD" = "$__tyba_plast" ] && [ "$__tyba_g" = "$__tyba_pgseen" ] && return 0
    __tyba_plast=$PWD
    __tyba_pgseen=$__tyba_g
    [ "$__tyba_g" = "$__tyba_pgen" ] || __tyba_pknown=0
    __tyba_p=$(builtin pwd -P 2>/dev/null) || __tyba_p=$PWD
    if [ "$__tyba_pknown" = 1 ]; then
      if [ -n "$__tyba_pscope" ]; then
        case $__tyba_p in "$__tyba_pscope"|"${__tyba_pscope%/}"/*) return 0 ;; esac
      fi
      while [ "$__tyba_i" -lt "${#__tyba_panch[@]}" ]; do
        __tyba_a=${__tyba_panch[$__tyba_i]%/}
        __tyba_i=$((__tyba_i + 1))
        case $__tyba_p in "$__tyba_a"|"$__tyba_a"/*) __tyba_in=1; break ;; esac
      done
      if [ "$__tyba_in" = 0 ]; then
        [ -z "$__tyba_pcur" ] && return 0
        if [ -z "$__tyba_pborn" ]; then
          __tyba_prestore
          __tyba_pcur=
          __tyba_pscope=
          return 0
        fi
      fi
    fi
    __tyba_pask
  }

  __tyba_pfollow_tick() {
    local __tyba_fl=$-
    { set +xeua; } 2>/dev/null
    __tyba_pfollow_run
    case $__tyba_fl in *a*) set -a ;; esac
    case $__tyba_fl in *u*) set -u ;; esac
    case $__tyba_fl in *e*) set -e ;; esac
    case $__tyba_fl in *x*) set -x ;; esac
    return 0
  }

  __tyba_pfollow_on=1
fi
