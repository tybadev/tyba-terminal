#!/usr/bin/env bash
# Compila o auxiliar `tyba-tailnet` (src-tauri/tailnet) num arquivo, com as
# flags do release. Definição ÚNICA do build: o release (scripts/sidecars.sh),
# a prova de build reprodutível do gates.yml e o README usam este script.
#
#   GOOS=darwin GOARCH=arm64 scripts/build-tailnet.sh <saída>
#
# Reprodutível: mesmo Go, mesmo go.sum e mesmas flags dão os mesmos bytes, em
# qualquer pasta e máquina (`-trimpath`, sem VCS, sem build id, sem cgo).
# O Go tem de ser EXATAMENTE o do `go` do go.mod: o script recusa outro.
set -euo pipefail

out=${1:?uso: GOOS=… GOARCH=… scripts/build-tailnet.sh <saída>}
case "$out" in /*) ;; *) out="$PWD/$out" ;; esac
src="$(cd "$(dirname "$0")/../src-tauri/tailnet" && pwd)"
cd "$src"

# Servidores e uploads que o tsnet sobe sozinho, fora do build. O binário
# recusa subir sem cada um (código 5). Lista e motivo: README do tailnet.
TAILNET_TAGS=ts_omit_logtail,ts_omit_peerapiserver,ts_omit_debug,ts_omit_c2n,ts_omit_netlog,ts_omit_serve,ts_omit_webclient,ts_omit_ssh,ts_omit_taildrop,ts_omit_drive,ts_omit_relayserver,ts_omit_portlist,ts_omit_capture

want="go$(awk '$1 == "go" { print $2; exit }' go.mod)"
got=$(go env GOVERSION)
if [ "$got" != "$want" ]; then
  echo "build-tailnet: Go $got, o go.mod pede exatamente $want" >&2
  exit 1
fi

# Os módulos baixados batem com o go.sum (e o go.sum não muda no build).
go mod verify >&2

CGO_ENABLED=0 GOFLAGS=-mod=readonly go build \
  -trimpath -buildvcs=false \
  -tags "$TAILNET_TAGS" \
  -ldflags="-s -w -buildid=" \
  -o "$out" .
