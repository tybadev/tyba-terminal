#!/usr/bin/env bash
# Portão local: o equivalente dos jobs `gates / frontend`, `gates / rust` e
# `gates / clippy` de .github/workflows/gates.yml, para rodar antes do PR.
#
# Uso: .claude/gate.sh [--all] [BASE]
#
#   BASE               ref de comparação (padrão: $GATE_BASE ou
#                      origin/v2.2/integracao). Só roda a parte (JS, Rust) que
#                      o diff contra ela toca; sem base ou com erro no git,
#                      roda tudo.
#   --all              roda tudo, sem olhar o diff.
#   GATE_TEST_THREADS  threads do `cargo test` (padrão 4; o CI usa 12).
#   CARGO_TARGET_DIR   respeitado se já estiver definido.
#
# Roda todos os passos mesmo que um falhe; sai com 1 se algum falhou.
# O log completo de cada passo fica num diretório temporário, mostrado no fim.

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BASE="${GATE_BASE:-origin/v2.2/integracao}"
THREADS="${GATE_TEST_THREADS:-4}"
RUN_ALL=false

for arg in "$@"; do
  case "$arg" in
    --all) RUN_ALL=true ;;
    -h | --help)
      sed -n '2,16p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    -*)
      echo "opção desconhecida: $arg (veja --help)" >&2
      exit 2
      ;;
    *) BASE="$arg" ;;
  esac
done

case "$THREADS" in
  '' | *[!0-9]*)
    echo "GATE_TEST_THREADS inválido: $THREADS" >&2
    exit 2
    ;;
esac

# Arquivos que mudaram em relação à base: commits do branch, working tree e
# não rastreados. Falha (retorno != 0) quando não dá para saber.
changed_files() {
  local merge_base
  merge_base=$(git -C "$ROOT" merge-base "$BASE" HEAD 2>/dev/null) || return 1
  git -C "$ROOT" -c core.quotePath=false diff --no-color --name-only -z "$merge_base" | tr '\0' '\n' || return 1
  git -C "$ROOT" -c core.quotePath=false ls-files -z --others --exclude-standard | tr '\0' '\n' || return 1
}

RUST_RE='^(src-tauri|crates)/'
# `bun test` também pega os testes de scripts/ e os .test.ts dentro de src-tauri/.
JS_RE='^(src|scripts)/|^(package\.json|bun\.lock|bunfig\.toml|tsconfig[^/]*\.json|vite\.config\.[^/]*)$|\.(ts|tsx|mts|mjs)$'

run_js=true
run_rust=true
skip_js=""
skip_rust=""
if $RUN_ALL; then
  scope="tudo (--all)"
elif files=$(changed_files); then
  scope="diff contra $BASE"
  if ! grep -qE "$JS_RE" <<<"$files"; then
    run_js=false
    skip_js="o diff não toca a parte JS"
  fi
  if ! grep -qE "$RUST_RE" <<<"$files"; then
    run_rust=false
    skip_rust="o diff não toca a parte Rust"
  fi
else
  scope="tudo (não deu para calcular o diff contra $BASE)"
fi

TMP_ROOT="${TMPDIR:-/tmp}"
LOG_DIR=$(mktemp -d "${TMP_ROOT%/}/tyba-gate.XXXXXX")
summary=()
failed=()

record() { # status, nome, detalhe
  summary+=("$(printf '%-7s  %-34s  %s' "$1" "$2" "$3")")
}

# step <roda?> <motivo do pulo> <nome> <diretório> <comando...>
step() {
  local enabled=$1 reason=$2 name=$3 dir=$4
  shift 4
  if ! $enabled; then
    record "pulado" "$name" "$reason"
    return 0
  fi
  local log
  log="$LOG_DIR/$(tr -c 'a-zA-Z0-9\n' '-' <<<"$name").log"
  printf '… %s\n' "$name"
  local start=$SECONDS status=0
  (cd "$dir" && "$@") >"$log" 2>&1 || status=$?
  local elapsed=$((SECONDS - start))
  if [ "$status" -eq 0 ]; then
    record "passou" "$name" "${elapsed}s"
  else
    record "FALHOU" "$name" "${elapsed}s (código $status)"
    failed+=("$name|$log")
  fi
}

echo "Portão local — $scope"
echo "Raiz: $ROOT"

# --- gates / frontend ---
# Worktree novo vem sem node_modules; sem ele typecheck e teste não sobem.
if [ ! -d "$ROOT/node_modules" ]; then
  step "$run_js" "$skip_js" "bun install --frozen-lockfile" "$ROOT" bun install --frozen-lockfile
fi
step "$run_js" "$skip_js" "bun run typecheck" "$ROOT" bun run typecheck
step "$run_js" "$skip_js" "bun test" "$ROOT" bun test

# --- gates / rust e gates / clippy ---
TAURI="$ROOT/src-tauri"
step "$run_rust" "$skip_rust" "cargo fmt --check" "$TAURI" cargo fmt --check
step "$run_rust" "$skip_rust" "cargo clippy --all-targets" "$TAURI" cargo clippy --all-targets -- -D warnings
# GOTOOLCHAIN=local como no CI: o teste do tailnet não baixa outro Go.
step "$run_rust" "$skip_rust" "cargo test -p tyba --lib" "$TAURI" \
  env GOTOOLCHAIN=local cargo test -p tyba --lib -- "--test-threads=$THREADS"
step "$run_rust" "$skip_rust" "cargo test -p tyba-ptyd" "$TAURI" cargo test -p tyba-ptyd

echo
echo "Resumo:"
printf '  %s\n' "${summary[@]}"

cat <<'EOF'

Fora do portão local (só no CI):
  gitleaks                   docker e download da imagem
  bun audit, cargo audit     consultam a base de advisories na rede (cargo-audit ainda é instalado no CI)
  LSP pins (live_managed_)   baixa os artefatos dos pins
  tailnet                    instala o Go fixado (download) e roda em runner Linux
  ptyd-musl                  alvo musl, runner Linux
  rust/clippy Linux, Windows deps com sudo/apt; aqui só roda o SO desta máquina
EOF

echo
echo "Logs: $LOG_DIR"

if [ "${#failed[@]}" -gt 0 ]; then
  for entry in "${failed[@]}"; do
    echo
    echo "── FALHOU: ${entry%%|*} — últimas linhas de ${entry#*|}"
    tail -n 30 "${entry#*|}"
  done
  echo
  echo "Portão FALHOU: ${#failed[@]} passo(s)."
  exit 1
fi

echo "Portão passou."
