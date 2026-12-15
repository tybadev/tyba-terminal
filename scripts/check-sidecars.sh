#!/usr/bin/env bash
# Confere, em CADA instalador que o bundler gerou, que os sidecars do tailnet
# (`tyba-tailnet`, `tyba-ptyd-local`) estão na pasta do executável com o hash
# que o app compilou, e que os dois hashes estão mesmo dentro do `tyba`.
#
#   TYBA_TAILNET_SHA256=… TYBA_LOCAL_PTYD_SHA256=… \
#     scripts/check-sidecars.sh <pasta bundle/ do tauri>
#
# Cada etapa falha alto com `::error::` e o motivo (lição do ensaio
# dry-v2.0.0-6: o `rpm2cpio` 4.17 do Ubuntu 22.04 sai com 1 sem dizer nada no
# .rpm do Tauri, e o passo morria mudo). O .rpm sai com `bsdtar`
# (libarchive-tools), que lê o rpm direto, sem `rpm2cpio | cpio`; o AppImage,
# com `unsquashfs` (squashfs-tools), sem executar o artefato.
#
# Dá para `source` sem rodar (`main` só roda executado): as funções
# `extract_*` se testam sozinhas.
set -euo pipefail

fail() {
  echo "::error::$*"
  exit 1
}

# one <variável> <pasta> <padrão>: exatamente um arquivo com o padrão.
one() {
  local var=$1 dir=$2 pattern=$3 found
  [ -d "$dir" ] || fail "não há a pasta $dir"
  found=$(find "$dir" -maxdepth 1 -type f -name "$pattern")
  if [ -z "$found" ]; then
    fail "nenhum $pattern em $dir"
  fi
  if [ "$(printf '%s\n' "$found" | wc -l)" -ne 1 ]; then
    fail "mais de um $pattern em $dir: $(printf '%s' "$found" | tr '\n' ' ')"
  fi
  printf -v "$var" '%s' "$found"
}

extract_deb() { # <.deb> <destino>
  mkdir -p "$2"
  dpkg-deb -x "$1" "$2" || fail "dpkg-deb não extraiu $1"
}

extract_rpm() { # <.rpm> <destino>
  mkdir -p "$2"
  bsdtar -xf "$1" -C "$2" || fail "bsdtar não extraiu $1"
}

# O AppImage (tipo 2) é um ELF do runtime seguido do squashfs. Sem executar o
# artefato (nem o `--appimage-extract`, que roda o que acabou de sair do
# bundler e não roda sob emulação): o squashfs começa onde o ELF termina,
# no fim da tabela de seções.
appimage_offset() { # <.AppImage>; imprime onde o squashfs começa
  local header shoff shentsize shnum
  header=$(readelf -hW "$1") || fail "readelf não leu o cabeçalho de $1"
  shoff=$(awk -F: '/Start of section headers/ { print $2 + 0 }' <<<"$header")
  shentsize=$(awk -F: '/Size of section headers/ { print $2 + 0 }' <<<"$header")
  shnum=$(awk -F: '/Number of section headers/ { print $2 + 0 }' <<<"$header")
  [ "${shoff:-0}" -gt 0 ] && [ "${shentsize:-0}" -gt 0 ] && [ "${shnum:-0}" -gt 0 ] \
    || fail "cabeçalho ELF de $1 sem tabela de seções"
  echo $((shoff + shentsize * shnum))
}

extract_appimage() { # <.AppImage> <destino>; sai em <destino>/squashfs-root
  local off
  mkdir -p "$2"
  off=$(appimage_offset "$1")
  unsquashfs -no-progress -q -d "$2/squashfs-root" -o "$off" "$1" >/dev/null \
    || fail "unsquashfs não extraiu $1"
}

# Bibliotecas que o AppImage não pode levar: têm de casar com o driver
# gráfico do sistema. A `libwayland` do Ubuntu 22.04 com o Mesa de uma distro
# nova (Arch, Fedora atual) faz o WebKit morrer com `EGL_BAD_PARAMETER` e a
# janela não abre (relato na 2.1.0, KDE no Wayland). Saem só as três que o
# GTK 3 já exige do sistema (quem roda app GTK as tem); a `libwayland-server`
# fica, porque o `tyba` a pede e distro sem Mesa completo pode não ter.
# Quem tira é `scripts/appimage-system-libs.sh`; aqui só se confere.
APPIMAGE_SYSTEM_LIBS=('libwayland-client.so*' 'libwayland-egl.so*' 'libwayland-cursor.so*')

no_system_libs() { # <usr/lib do AppImage extraído>
  local pattern found
  for pattern in "${APPIMAGE_SYSTEM_LIBS[@]}"; do
    found=$(find "$1" -name "$pattern" | head -5)
    [ -z "$found" ] || fail "o AppImage leva biblioteca do sistema ($pattern): $(printf '%s' "$found" | tr '\n' ' ')"
  done
  echo "ok: AppImage sem ${APPIMAGE_SYSTEM_LIBS[*]}"
}

extract_tarball() { # <.tar.gz> <destino>
  mkdir -p "$2"
  tar -xzf "$1" -C "$2" || fail "tar não extraiu $1"
}

# check <pasta do executável> <rótulo>
check() {
  local dir=$1 what=$2 pair name want got
  [ -d "$dir" ] || fail "$what: não há a pasta do executável $dir"
  for pair in "tyba-tailnet:$TYBA_TAILNET_SHA256" "tyba-ptyd-local:$TYBA_LOCAL_PTYD_SHA256"; do
    name=${pair%%:*}
    want=${pair#*:}
    if [ ! -f "$dir/$name" ] || [ -L "$dir/$name" ]; then
      fail "$what não leva $name na pasta do executável"
    fi
    got=$(shasum -a 256 "$dir/$name" | cut -d' ' -f1)
    [ "$got" = "$want" ] || fail "$name em $what ($got) difere do hash compilado ($want)"
    echo "ok: $what $name $got"
  done
  # Um env que não chegou ao cargo do tauri-action daria um app sem hash,
  # que recusa tudo (`no_hash`) em silêncio na máquina de quem instalou.
  [ -f "$dir/tyba" ] || fail "$what não leva o tyba em $dir"
  for want in "$TYBA_TAILNET_SHA256" "$TYBA_LOCAL_PTYD_SHA256"; do
    grep -qaF "$want" "$dir/tyba" || fail "o tyba de $what não tem o hash $want compilado"
  done
  echo "ok: $what tyba leva os dois hashes"
}

main() {
  local bundle=${1:?uso: scripts/check-sidecars.sh <pasta bundle/>}
  local hex='^[0-9a-f]{64}$' x f app
  [[ "${TYBA_TAILNET_SHA256:-}" =~ $hex ]] || fail "TYBA_TAILNET_SHA256 vazio ou malformado"
  [[ "${TYBA_LOCAL_PTYD_SHA256:-}" =~ $hex ]] || fail "TYBA_LOCAL_PTYD_SHA256 vazio ou malformado"
  bundle=$(cd "$bundle" && pwd) || fail "não há a pasta $1"

  if [ "$(uname -s)" = Darwin ]; then
    app=$(find "$bundle/macos" -maxdepth 1 -name '*.app' -type d)
    [ -n "$app" ] && [ "$(printf '%s\n' "$app" | wc -l)" -eq 1 ] \
      || fail "esperava um .app em $bundle/macos, achei: ${app:-nada}"
    check "$app/Contents/MacOS" "$(basename "$app")"
    return
  fi

  x=$(mktemp -d)
  one f "$bundle/deb" '*.deb'
  extract_deb "$f" "$x/deb"
  check "$x/deb/usr/bin" deb
  one f "$bundle/rpm" '*.rpm'
  extract_rpm "$f" "$x/rpm"
  check "$x/rpm/usr/bin" rpm
  one f "$bundle/appimage" '*.AppImage'
  extract_appimage "$f" "$x/appimage"
  check "$x/appimage/squashfs-root/usr/bin" AppImage
  no_system_libs "$x/appimage/squashfs-root/usr/lib"
  one f "$bundle/tarball" '*.tar.gz'
  extract_tarball "$f" "$x/tgz"
  check "$x/tgz/bin" tarball
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
