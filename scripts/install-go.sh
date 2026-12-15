#!/usr/bin/env bash
# Instala o Go do `go` do src-tauri/tailnet/go.mod, do tarball oficial
# (go.dev/dl), conferido contra o sha256 FIXADO em
# src-tauri/tailnet/go-toolchain.sha256 (copiado de go.dev/dl/?mode=json).
# Subir o Go = mudar o go.mod e este arquivo no mesmo PR; sem a linha do
# tarball, o script falha em vez de instalar sem conferir.
#
#   scripts/install-go.sh <pasta>    # instala em <pasta>/go; o bin é <pasta>/go/bin
set -euo pipefail

dest=${1:?uso: scripts/install-go.sh <pasta>}
root="$(cd "$(dirname "$0")/.." && pwd)"
pins="$root/src-tauri/tailnet/go-toolchain.sha256"
ver=$(awk '$1 == "go" { print $2; exit }' "$root/src-tauri/tailnet/go.mod")

case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=darwin ;;
  *) echo "install-go: SO sem tailnet: $(uname -s)" >&2; exit 1 ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=amd64 ;;
  arm64 | aarch64) arch=arm64 ;;
  *) echo "install-go: arquitetura desconhecida: $(uname -m)" >&2; exit 1 ;;
esac

file="go$ver.$os-$arch.tar.gz"
want=$(awk -v f="$file" '$2 == f { print $1 }' "$pins")
if ! [[ "$want" =~ ^[0-9a-f]{64}$ ]]; then
  echo "install-go: sem sha256 fixado para $file em $pins" >&2
  exit 1
fi

mkdir -p "$dest"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$tmp/$file" "https://go.dev/dl/$file"
got=$(shasum -a 256 "$tmp/$file" | cut -d' ' -f1)
if [ "$got" != "$want" ]; then
  echo "install-go: $file com sha256 $got, fixado $want" >&2
  exit 1
fi
rm -rf "$dest/go"
tar -xzf "$tmp/$file" -C "$dest"
"$dest/go/bin/go" version
