#!/usr/bin/env bash
# Os binários que o app executa ao lado do próprio executável (bloco T8 do
# tailnet): o auxiliar `tyba-tailnet` (Go) e o `tyba-ptyd` local (o `TYBA_BIN`
# das sessões que o portão abre). Só macOS e Linux: o Windows não tem tailnet.
#
#   scripts/sidecars.sh <triplo Rust>      ex.: aarch64-apple-darwin
#
# No Linux o `tyba-ptyd` local é o MUSL ESTÁTICO, o mesmo binário (e o mesmo
# hash) do daemon remoto do job `ptyd-musl`: o linuxdeploy do AppImage grava
# `RUNPATH $ORIGIN/../lib` em todo ELF com seção DYNAMIC de `usr/bin` (build
# gnu e também o static-pie, padrão do Rust para musl), e ele mudaria de bytes
# depois do hash. Por isso o musl sai estático não-PIE (ET_EXEC sem DYNAMIC,
# src-tauri/.cargo/config.toml), como o Go, e passa intacto. O release
# passa o arquivo já conferido em SIDECAR_LOCAL_PTYD; sem a variável, o
# script compila o musl aqui (precisa do alvo `*-unknown-linux-musl` no
# rustup). A conta (passwd) da sessão não depende dele: quem a resolve é o
# app (gnu, com NSS/sssd/LDAP), em `tailnet::commands::account`; o
# `tyba-ptyd` local só roda `_jail`/`_codex`/`_hook`, que leem o env.
#
# Saída (src-tauri/, nada versionado):
#   sidecars/tyba-tailnet-<triplo>, sidecars/tyba-ptyd-local-<triplo>
#
# O nome `tyba-ptyd-local` (e não `tyba-ptyd`) é de propósito: no Linux o
# `tauri-build` copia cada `externalBin` para `<pasta deduzida do OUT_DIR>/
# <nome sem o triplo>`, e no layout novo do Cargo (`build/<pacote>/<hash>/
# out`) essa pasta é `target/<triplo>/release/build/`, onde `tyba-ptyd/` é a
# pasta do build script do pacote `tyba-ptyd` do workspace: o `remove_file`
# dele morre com `IsADirectory`. Nenhum sidecar pode ter nome de pacote do
# workspace (teste em `tailnet::commands`).
#   sidecars/sidecars.sha256     formato sha256sum; conferência de build, o app
#                                NÃO lê (a raiz de confiança é o hash compilado)
#   sidecars/sidecars.env        TYBA_TAILNET_SHA256=… e TYBA_LOCAL_PTYD_SHA256=…
#                                para o build do app (build.rs: option_env!)
#   tauri.sidecars.conf.json     o --config do bundle: `externalBin` no Linux,
#                                `bundle.macOS.files` no macOS (ver abaixo)
#
# Com SIDECAR_SIGN_IDENTITY (macOS), assina cada binário com hardened runtime
# e carimbo de tempo ANTES do hash: o hash é dos bytes que vão no bundle.
# É por isso que o macOS usa `macOS.files` e não `externalBin`: o bundler do
# Tauri reassina (`codesign --force`) todo `externalBin` com a identidade do
# app, e a assinatura nova (carimbo de tempo) muda os bytes depois de o hash
# já estar compilado no app. `macOS.files` só copia.
# SIDECAR_SIGN_KEYCHAIN (opcional) restringe a busca da identidade a um
# keychain (o temporário do release).
set -euo pipefail

target=${1:?uso: scripts/sidecars.sh <triplo Rust>}
root="$(cd "$(dirname "$0")/.." && pwd)"
tauri="$root/src-tauri"
out="$tauri/sidecars"

case "$target" in
  x86_64-unknown-linux-gnu)  goos=linux  goarch=amd64 ;;
  aarch64-unknown-linux-gnu) goos=linux  goarch=arm64 ;;
  x86_64-apple-darwin)       goos=darwin goarch=amd64 ;;
  aarch64-apple-darwin)      goos=darwin goarch=arm64 ;;
  *) echo "sidecars: alvo sem tailnet: $target" >&2; exit 1 ;;
esac

rm -rf "$out"
mkdir -p "$out"
tailnet="$out/tyba-tailnet-$target"
ptyd="$out/tyba-ptyd-local-$target"

GOOS=$goos GOARCH=$goarch "$root/scripts/build-tailnet.sh" "$tailnet"

if [ "$goos" = linux ]; then
  musl="${target%%-*}-unknown-linux-musl"
  if [ -n "${SIDECAR_LOCAL_PTYD:-}" ]; then
    install -m 0755 "$SIDECAR_LOCAL_PTYD" "$ptyd"
  else
    (cd "$tauri" && cargo build -p tyba-ptyd --bin tyba-ptyd --release --locked --target "$musl")
    install -m 0755 "$tauri/target/$musl/release/tyba-ptyd" "$ptyd"
    strip "$ptyd"
  fi
else
  (cd "$tauri" && cargo build -p tyba-ptyd --bin tyba-ptyd --release --locked --target "$target")
  install -m 0755 "$tauri/target/$target/release/tyba-ptyd" "$ptyd"
fi
chmod 0755 "$tailnet"

if [ -n "${SIDECAR_SIGN_IDENTITY:-}" ]; then
  [ "$goos" = darwin ] || { echo "sidecars: assinatura só no macOS" >&2; exit 1; }
  for f in "$tailnet" "$ptyd"; do
    codesign --force --options runtime --timestamp \
      ${SIDECAR_SIGN_KEYCHAIN:+--keychain "$SIDECAR_SIGN_KEYCHAIN"} \
      --sign "$SIDECAR_SIGN_IDENTITY" "$f"
    codesign --verify --strict --verbose=2 "$f"
  done
fi

sha() { shasum -a 256 "$1" | cut -d' ' -f1; }
tailnet_sha=$(sha "$tailnet")
ptyd_sha=$(sha "$ptyd")
(cd "$out" && printf '%s  %s\n' "$tailnet_sha" "$(basename "$tailnet")" "$ptyd_sha" "$(basename "$ptyd")") \
  > "$out/sidecars.sha256"
printf 'TYBA_TAILNET_SHA256=%s\nTYBA_LOCAL_PTYD_SHA256=%s\n' "$tailnet_sha" "$ptyd_sha" \
  > "$out/sidecars.env"

# Caminhos relativos a src-tauri/. Os dois vão para a pasta do executável,
# sem o triplo no nome (é onde `tailnet::helper` os procura).
if [ "$goos" = darwin ]; then
  cat > "$tauri/tauri.sidecars.conf.json" <<EOF
{
  "bundle": {
    "macOS": {
      "files": {
        "MacOS/tyba-tailnet": "sidecars/tyba-tailnet-$target",
        "MacOS/tyba-ptyd-local": "sidecars/tyba-ptyd-local-$target"
      }
    }
  }
}
EOF
else
  cat > "$tauri/tauri.sidecars.conf.json" <<'EOF'
{
  "bundle": {
    "externalBin": ["sidecars/tyba-tailnet", "sidecars/tyba-ptyd-local"]
  }
}
EOF
fi

cat "$out/sidecars.sha256" >&2
