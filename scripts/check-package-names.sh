#!/usr/bin/env bash
# Confere que o .deb e o .rpm que o bundler gerou têm o nome EXATO que o
# verificador do auto-update exige para a versão.
#
#   scripts/check-package-names.sh <pasta bundle/ do tauri> <versão X.Y.Z>
#
# O `scripts/sign-release.sh` (Mac do dono, depois da tag) recusa assinar
# pacote com outro nome, e tag `v*` não se apaga: um bump do bundler que mude
# o nome do .rpm tem de falhar aqui, no build e no ensaio `dry-v*`, não na
# assinatura. A regra do nome mora num lugar só, o subcomando `package-name`
# de `scripts/update-manifest.mjs`; aqui não há segunda cópia do padrão.
#
# A versão é a dos manifestos (`tauri.conf.json`), que é a que o bundler usa:
# no ensaio a tag é `dry-vX.Y.Z[-N]`, e o job `version` já conferiu que ela
# bate com os manifestos.
set -euo pipefail

fail() {
  echo "::error::$*"
  exit 1
}

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# check <pasta bundle/> <versão> <extensão> <chave de pacote>
check() {
  local dir=$1/$3 version=$2 ext=$3 platform=$4 want found got
  want=$(bun "$here/update-manifest.mjs" package-name --tag "v$version" --platform "$platform") \
    || fail "o verificador não soube dizer o nome do .$ext da versão $version ($platform)"
  [ -n "$want" ] || fail "o verificador devolveu nome vazio para $platform"
  [ -d "$dir" ] || fail "não há a pasta $dir"
  found=$(find "$dir" -maxdepth 1 -type f -name "*.$ext" | sort)
  [ -n "$found" ] || fail "nenhum .$ext em $dir (esperado $want)"
  if [ "$(printf '%s\n' "$found" | wc -l)" -ne 1 ]; then
    fail "mais de um .$ext em $dir (esperado só $want): $(printf '%s' "$found" | tr '\n' ' ')"
  fi
  got=$(basename "$found")
  [ "$got" = "$want" ] \
    || fail "o .$ext saiu como $got, e o auto-update só assina $want: o bundler mudou o nome do pacote (scripts/update-manifest.mjs, PACKAGE_NAMES)"
  echo "ok: $got"
}

main() {
  local bundle=${1:?uso: scripts/check-package-names.sh <pasta bundle/> <versão>}
  local version=${2:?uso: scripts/check-package-names.sh <pasta bundle/> <versão>}
  check "$bundle" "$version" deb linux-x86_64-deb
  check "$bundle" "$version" rpm linux-x86_64-rpm
}

main "$@"
