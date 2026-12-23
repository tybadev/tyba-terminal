#!/usr/bin/env bash
# Assina o auto-update de um release em RASCUNHO, no Mac do dono.
#
#   scripts/sign-release.sh v2.2.0 [--rotate-key]
#
# Rode num terminal FORA do TYBA (Terminal.app), a partir de uma cópia limpa
# da main: os agentes rodam em panes do TYBA, e a autorização do CLI do
# 1Password vale por app de terminal. O script imprime o commit de onde roda.
#
# A chave privada de update nunca entra no CI (ADR 2026-07-13) nem fica em
# disco: mora só no 1Password e é lida com `op read` na hora de assinar. O CI
# builda e cria o rascunho; este script confere que a tag aponta para um
# commit da main, baixa o rascunho, confere SHA256SUMS e a procedência de
# cada instalador presa a esse commit, e assina o AppImage, o setup NSIS, o
# .deb e o .rpm (os instaladores que se atualizam sozinhos; os dois pacotes só
# com a flag experimental, e neles a assinatura vale root) com o `tauri` e o
# verificador de um checkout LIMPO desse commit — nada do worktree local roda
# na assinatura: todo `bun` e o `tauri` rodam com a pasta corrente nesse
# checkout, recebendo caminhos absolutos, e do rascunho só são baixados os
# quatro instaladores e o SHA256SUMS. O .deb e o .rpm têm de ter o nome exato
# da versão, conferido antes de a senha ser pedida; tag cujo commit é anterior
# à assinatura de pacotes é recusada.
# Monta o latest.json, confere tudo contra a chave pública da tag e sobe para
# o rascunho. NÃO publica: imprime o comando para o dono publicar. Depois de
# publicado, o workflow update-gate.yml confere de novo.
#
# Chave: item do 1Password em TYBA_UPDATE_KEY_REF
#   (padrão: op://Private/TYBA update key/private key).
# Senha: sempre perguntada aqui, sem eco, no /dev/tty.
# --rotate-key: aceita chave pública diferente da do release anterior; exige
#   também o marcador src-tauri/update-key.rotated-from com a chave antiga.
set -euo pipefail

REPO="tybadev/tyba-terminal"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
KEY_REF="${TYBA_UPDATE_KEY_REF:-op://Private/TYBA update key/private key}"

die() { echo "sign-release: $*" >&2; exit 1; }

# Nunca dentro de agente ou pane do TYBA. CODEX_HOME é config do usuário,
# não sinal de agente.
agent=""
for v in CLAUDECODE CLAUDE_CODE_ENTRYPOINT TYBA_PANE; do
  if [ -n "${!v:-}" ]; then agent="$v"; fi
done
while IFS= read -r v; do
  if [ "$v" != CODEX_HOME ]; then agent="$v"; fi
done < <(compgen -e | grep '^CODEX_' || true)
[ -z "$agent" ] || die "rodando dentro de um agente ou pane do TYBA ($agent definido). Rode num terminal fora do TYBA (ex.: Terminal.app): a assinatura é só do dono."

tag="${1:-}"
rotate=0
case "${2:-}" in
  "") ;;
  --rotate-key) rotate=1 ;;
  *) die "uso: scripts/sign-release.sh vX.Y.Z [--rotate-key]" ;;
esac
[ "$#" -le 2 ] || die "uso: scripts/sign-release.sh vX.Y.Z [--rotate-key]"
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] \
  || die "uso: scripts/sign-release.sh vX.Y.Z [--rotate-key]"

for bin in gh bun git op shasum tar; do
  command -v "$bin" >/dev/null || die "falta o comando $bin"
done

# Nada de chave nem senha herdada do env: a chave vem do 1Password, a senha
# do teclado.
if [ -n "${TAURI_SIGNING_PRIVATE_KEY_PASSWORD+x}" ]; then
  echo "sign-release: aviso: TAURI_SIGNING_PRIVATE_KEY_PASSWORD no env foi ignorada; a senha é perguntada aqui" >&2
fi
unset TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PATH TAURI_SIGNING_PRIVATE_KEY_PASSWORD

# O script em si pode ter sido editado: o dono confere de onde ele roda.
here=$(git -C "$ROOT" rev-parse HEAD)
echo "sign-release: rodando de $ROOT @ $here"

# A tag e a main vêm frescas do remoto, não do que estiver no repo local.
git -C "$ROOT" fetch -q origin "+refs/heads/main:refs/remotes/origin/main"
git -C "$ROOT" fetch -q --no-tags origin "refs/tags/$tag" || die "tag $tag não existe em origin"
sha=$(git -C "$ROOT" rev-parse "FETCH_HEAD^{commit}")
git -C "$ROOT" merge-base --is-ancestor "$sha" refs/remotes/origin/main \
  || die "a tag $tag aponta para $sha, que não está na origin/main — tag fora da main não se assina"
echo "tag $tag → $sha (na origin/main)"
if [ -n "$(git -C "$ROOT" status --porcelain)" ] \
  || ! git -C "$ROOT" merge-base --is-ancestor "$here" refs/remotes/origin/main; then
  echo "sign-release: aviso: este checkout tem mudanças ou commits fora da origin/main — rode o script da cópia limpa da main" >&2
fi

draft=$(gh release view "$tag" -R "$REPO" --json isDraft --jq .isDraft) \
  || die "release $tag não encontrado em $REPO"
[ "$draft" = "true" ] || die "$tag já está publicado — assinar é antes de publicar"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
rel="$tmp/rel"
src="$tmp/src"
mkdir "$rel" "$src"

# Checkout limpo do commit da tag: o verificador, a chave pública e o `tauri`
# que assinam vêm dele, nunca do worktree (que agente pode ter tocado). Todo
# `bun` e o `tauri` rodam em subshell com a pasta corrente nele — nunca na
# pasta de onde o script foi chamado nem na dos assets baixados.
git -C "$ROOT" archive "$sha" | tar -x -C "$src"
(cd "$src" && bun install --frozen-lockfile --ignore-scripts >/dev/null) \
  || die "bun install falhou no checkout limpo de $sha"
TAURI="$src/node_modules/.bin/tauri"
MANIFEST="$src/scripts/update-manifest.mjs"
PUB="$src/src-tauri/update-key.pub"
[ -x "$TAURI" ] || die "o checkout limpo de $sha não tem node_modules/.bin/tauri"
[ -f "$MANIFEST" ] || die "o commit $sha não tem scripts/update-manifest.mjs"
[ -s "$PUB" ] || die "chave pública de update ausente em $sha: o dono gera o par fora do TYBA (docs/SECURITY.md) e versiona só o .pub"

# O nome exato do .deb e do .rpm desta versão, perguntado ao verificador da
# tag (uma regra só). Verificador que não sabe responder é de um commit
# anterior à assinatura de pacotes: o release assinado a partir dele seria
# devolvido a rascunho pela trava, e reassinar não resolveria.
package_name() {
  (cd "$src" && bun "$MANIFEST" package-name --tag "$tag" --platform "$1") \
    || die "o commit $sha da tag $tag é anterior à assinatura de pacotes (o verificador dele não conhece $1) — corte outra tag a partir da main atual"
}
want_deb=$(package_name linux-x86_64-deb)
want_rpm=$(package_name linux-x86_64-rpm)
[ -n "$want_deb" ] && [ -n "$want_rpm" ] \
  || die "o verificador de $sha não devolveu o nome dos pacotes de $tag"

# Continuidade da chave: a do tauri.conf.json (quando existir) e a do
# release publicado anterior têm de ser esta, salvo rotação explícita.
keyargs=(--pubkey "$PUB" --conf "$src/src-tauri/tauri.conf.json" --allow-rotation "$rotate")
if [ -f "$src/src-tauri/update-key.rotated-from" ]; then
  keyargs+=(--rotated-from "$src/src-tauri/update-key.rotated-from")
fi
gh release list -R "$REPO" --exclude-drafts -L 1000 --json tagName --jq '.[].tagName' > "$tmp/tags.txt"
prev=$(cd "$src" && bun "$MANIFEST" previous --tag "$tag" --tags "$tmp/tags.txt")
if [ -n "$prev" ]; then
  git -C "$ROOT" fetch -q --no-tags origin "refs/tags/$prev" || die "tag anterior $prev não existe em origin"
  prev_sha=$(git -C "$ROOT" rev-parse "FETCH_HEAD^{commit}")
  if git -C "$ROOT" cat-file -e "$prev_sha:src-tauri/update-key.pub" 2>/dev/null; then
    git -C "$ROOT" show "$prev_sha:src-tauri/update-key.pub" > "$tmp/prev.pub"
    keyargs+=(--prev "$tmp/prev.pub")
  else
    echo "release anterior $prev sem update-key.pub: primeira chave, nada a comparar"
  fi
fi
(cd "$src" && bun "$MANIFEST" keycheck "${keyargs[@]}")

# Baixa só o que a assinatura usa: os quatro instaladores e o SHA256SUMS.
# Qualquer outro asset do rascunho fica de fora (latest.json e .sig de uma
# rodada anterior também: vão ser refeitos e sobem com --clobber).
names=()
while IFS= read -r n; do
  [[ "$n" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ ]] || die "nome de asset inesperado: $n"
  case "$n" in
    *.AppImage|*-setup.exe|*.deb|*.rpm|SHA256SUMS.txt) names+=("$n") ;;
  esac
done < <(gh release view "$tag" -R "$REPO" --json assets --jq '.assets[].name')
[ "${#names[@]}" -gt 0 ] || die "rascunho $tag sem instaladores"
patterns=()
for n in "${names[@]}"; do patterns+=(-p "$n"); done
gh release download "$tag" -R "$REPO" -D "$rel" "${patterns[@]}"

[ -f "$rel/SHA256SUMS.txt" ] || die "rascunho sem SHA256SUMS.txt"

# Todo arquivo baixado tem de ter exatamente uma linha no SHA256SUMS, e bater.
# O SHA256SUMS traz o caminho do bundler (./appimage/X.AppImage); o asset é
# só o nome. As linhas de sidecars/ não são asset e ficam de fora.
for n in "${names[@]}"; do
  [ "$n" = SHA256SUMS.txt ] && continue
  expected=$(awk -v n="$n" '{ p = $2; sub(/^\*/, "", p); k = split(p, a, "/"); if (a[k] == n) print $1 }' "$rel/SHA256SUMS.txt")
  [ "$(printf '%s' "$expected" | grep -c .)" -eq 1 ] || die "$n não tem exatamente uma linha no SHA256SUMS.txt"
  actual=$(shasum -a 256 "$rel/$n" | awk '{ print $1 }')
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
deb=$(only_one '*.deb')
rpm=$(only_one '*.rpm')

# Antes da senha e da chave: pacote com outro nome não chega a ser assinado.
[ "$deb" = "$want_deb" ] || die "o .deb do rascunho é $deb, esperado $want_deb"
[ "$rpm" = "$want_rpm" ] || die "o .rpm do rascunho é $rpm, esperado $want_rpm"

# Procedência: saiu do release.yml deste repo, rodado na tag, a partir
# EXATAMENTE do commit conferido acima, em runner do GitHub.
for f in "$app" "$exe" "$deb" "$rpm"; do
  gh attestation verify "$rel/$f" -R "$REPO" \
    --cert-identity "https://github.com/$REPO/.github/workflows/release.yml@refs/tags/$tag" \
    --source-ref "refs/tags/$tag" \
    --source-digest "$sha" \
    --signer-digest "$sha" \
    --deny-self-hosted-runners >/dev/null \
    || die "procedência de $f não confere com release.yml em $tag ($sha)"
  echo "procedência ok: $f"
done

read -rsp "Senha da chave de update: " pw </dev/tty
echo
# O 1Password pede a digital aqui. A chave só existe nesta variável e no env
# do `tauri signer` filho; nunca em arquivo.
key=$(op read "$KEY_REF") || die "não consegui ler a chave do 1Password ($KEY_REF)"
for f in "$app" "$exe" "$deb" "$rpm"; do
  (cd "$src" && TAURI_SIGNING_PRIVATE_KEY="$key" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$pw" \
    "$TAURI" signer sign "$rel/$f" >/dev/null) \
    || { unset key pw; die "falha ao assinar $f"; }
  [ -s "$rel/$f.sig" ] || { unset key pw; die "o tauri signer não gerou $f.sig"; }
done
unset key pw

# Monta o latest.json e confere cada assinatura contra a chave pública da
# tag — o mesmo código que a trava roda depois de publicar. Nas chaves de
# pacote ele exige o nome exato do .deb e do .rpm desta versão.
(cd "$src" && bun "$MANIFEST" build --tag "$tag" --dir "$rel" --pubkey "$PUB" \
  --asset "linux-x86_64=$app" --asset "windows-x86_64=$exe" \
  --asset "linux-x86_64-deb=$deb" --asset "linux-x86_64-rpm=$rpm")

gh release upload "$tag" -R "$REPO" --clobber "$rel/latest.json" \
  "$rel/$app.sig" "$rel/$exe.sig" "$rel/$deb.sig" "$rel/$rpm.sig"

echo
echo "Assinado e enviado ao rascunho $tag: latest.json, $app.sig, $exe.sig,"
echo "$deb.sig, $rpm.sig."
echo "Para publicar:"
echo "  gh release edit $tag -R $REPO --draft=false --latest"
echo "Depois de publicar, o workflow update-gate.yml confere o latest.json e"
echo "devolve o release a rascunho se não validar."
