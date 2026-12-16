#!/usr/bin/env bash
# Assina o auto-update de um release em RASCUNHO, no Mac do dono.
#
#   scripts/sign-release.sh v2.2.0
#
# A chave privada de update nunca entra no CI (ADR 2026-07-13): o CI builda e
# cria o rascunho; este script baixa o rascunho, confere SHA256SUMS e a
# procedência de cada instalador, assina com a chave offline o AppImage e o
# setup NSIS (os instaladores que se atualizam sozinhos), monta o latest.json,
# confere tudo contra a chave pública versionada e sobe para o rascunho.
# NÃO publica: imprime o comando para o dono publicar. Depois de publicado, o
# workflow update-gate.yml confere de novo e devolve o release a rascunho se
# o latest.json não validar.
#
# Chave: TAURI_SIGNING_PRIVATE_KEY_PATH ou ~/.tauri/tyba-update.key.
# Senha: TAURI_SIGNING_PRIVATE_KEY_PASSWORD, ou perguntada aqui (sem eco).
set -euo pipefail

REPO="tybadev/tyba-terminal"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PUB="$ROOT/src-tauri/update-key.pub"
MANIFEST="$ROOT/scripts/update-manifest.mjs"

die() { echo "sign-release: $*" >&2; exit 1; }

tag="${1:-}"
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] \
  || die "uso: scripts/sign-release.sh vX.Y.Z"

[ -s "$PUB" ] || die "chave pública de update ausente: o dono gera o par com \`bunx tauri signer generate -w ~/.tauri/tyba-update.key\` e versiona só o .pub"

key="${TAURI_SIGNING_PRIVATE_KEY_PATH:-$HOME/.tauri/tyba-update.key}"
[ -f "$key" ] || die "chave privada de update não encontrada em $key (defina TAURI_SIGNING_PRIVATE_KEY_PATH)"
# Só o arquivo vale: uma chave em string no env não é a chave offline.
unset TAURI_SIGNING_PRIVATE_KEY

for bin in gh bun shasum; do
  command -v "$bin" >/dev/null || die "falta o comando $bin"
done

draft=$(gh release view "$tag" -R "$REPO" --json isDraft --jq .isDraft) \
  || die "release $tag não encontrado em $REPO"
[ "$draft" = "true" ] || die "$tag já está publicado — assinar é antes de publicar"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
rel="$tmp/rel"
mkdir "$rel"

# Baixa os instaladores e o SHA256SUMS. latest.json e .sig de uma rodada
# anterior ficam de fora: vão ser refeitos e sobem com --clobber.
names=()
while IFS= read -r n; do
  [[ "$n" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ ]] || die "nome de asset inesperado: $n"
  case "$n" in latest.json|*.sig) continue ;; esac
  names+=("$n")
done < <(gh release view "$tag" -R "$REPO" --json assets --jq '.assets[].name')
[ "${#names[@]}" -gt 0 ] || die "rascunho $tag sem assets"
patterns=()
for n in "${names[@]}"; do patterns+=(-p "$n"); done
gh release download "$tag" -R "$REPO" -D "$rel" "${patterns[@]}"

cd "$rel"
[ -f SHA256SUMS.txt ] || die "rascunho sem SHA256SUMS.txt"

# Todo arquivo baixado tem de ter exatamente uma linha no SHA256SUMS, e bater.
# O SHA256SUMS traz o caminho do bundler (./appimage/X.AppImage); o asset é
# só o nome. As linhas de sidecars/ não são asset e ficam de fora.
for n in "${names[@]}"; do
  [ "$n" = SHA256SUMS.txt ] && continue
  expected=$(awk -v n="$n" '{ p = $2; sub(/^\*/, "", p); k = split(p, a, "/"); if (a[k] == n) print $1 }' SHA256SUMS.txt)
  [ "$(printf '%s' "$expected" | grep -c .)" -eq 1 ] || die "$n não tem exatamente uma linha no SHA256SUMS.txt"
  actual=$(shasum -a 256 "$n" | awk '{ print $1 }')
  [ "$actual" = "$expected" ] || die "$n não bate com o SHA256SUMS.txt"
  echo "sha256 ok: $n"
done

only_one() {
  local found=()
  for n in "${names[@]}"; do
    # shellcheck disable=SC2254 # o padrão é glob de propósito
    case "$n" in $1) found+=("$n") ;; esac
  done
  [ "${#found[@]}" -eq 1 ] || die "esperado exatamente um asset $1, achei ${#found[@]}"
  printf '%s' "${found[0]}"
}
app=$(only_one '*.AppImage')
exe=$(only_one '*-setup.exe')

# Procedência: saiu do release.yml deste repo, rodado nesta tag.
for f in "$app" "$exe"; do
  gh attestation verify "$f" -R "$REPO" \
    --signer-workflow "$REPO/.github/workflows/release.yml" \
    --source-ref "refs/tags/$tag" >/dev/null \
    || die "procedência de $f não confere"
  echo "procedência ok: $f"
done

if [ -z "${TAURI_SIGNING_PRIVATE_KEY_PASSWORD+x}" ]; then
  read -rsp "Senha da chave de update: " TAURI_SIGNING_PRIVATE_KEY_PASSWORD </dev/tty
  echo
fi
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD

for f in "$app" "$exe"; do
  (cd "$ROOT" && bunx tauri signer sign -f "$key" "$rel/$f" >/dev/null) \
    || die "falha ao assinar $f"
  [ -s "$f.sig" ] || die "o tauri signer não gerou $f.sig"
done
unset TAURI_SIGNING_PRIVATE_KEY_PASSWORD

# Monta o latest.json e confere cada assinatura contra a chave pública
# versionada — o mesmo código que a trava roda depois de publicar.
bun "$MANIFEST" build --tag "$tag" --dir "$rel" --pubkey "$PUB" \
  --asset "linux-x86_64=$app" --asset "windows-x86_64=$exe"

gh release upload "$tag" -R "$REPO" --clobber latest.json "$app.sig" "$exe.sig"

echo
echo "Assinado e enviado ao rascunho $tag: latest.json, $app.sig, $exe.sig."
echo "Para publicar:"
echo "  gh release edit $tag -R $REPO --draft=false --latest"
echo "Depois de publicar, o workflow update-gate.yml confere o latest.json e"
echo "devolve o release a rascunho se não validar."
