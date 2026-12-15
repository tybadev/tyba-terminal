#!/usr/bin/env bash
# Abre o AppImage numa distro atual, sem tela (Xvfb + Mesa por software), e
# falha se o app ou o WebKit morrerem. É a prova de que a janela abre fora do
# Ubuntu onde o pacote é montado: a 2.1.0 saiu com a libwayland do 22.04 e,
# no Arch, o WebKit abortava com EGL_BAD_PARAMETER (janela preta).
#
#   scripts/smoke-appimage.sh <arquivo .AppImage> <imagem docker>
#   ex.: scripts/smoke-appimage.sh Tyba_2.1.1_amd64.AppImage archlinux:latest
#
# Roda no host com docker; dentro do container, só o próprio script.
set -euo pipefail

if [ "${1:-}" = --inside ]; then
  # Base de um desktop comum: fontconfig, GTK 3 e Mesa vêm em qualquer um.
  if command -v pacman >/dev/null; then
    pacman -Sy --disable-sandbox --noconfirm --needed \
      xorg-server-xvfb mesa fontconfig ttf-dejavu gtk3 squashfs-tools binutils procps-ng >/dev/null
  elif command -v dnf >/dev/null; then
    dnf install -y -q xorg-x11-server-Xvfb mesa-dri-drivers mesa-libEGL fontconfig \
      dejavu-sans-fonts gtk3 squashfs-tools binutils procps-ng >/dev/null
  else
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq >/dev/null
    apt-get install -y -qq xvfb libgl1-mesa-dri libegl1 fontconfig fonts-dejavu-core \
      libgtk-3-0 squashfs-tools binutils procps >/dev/null
  fi
  # shellcheck source=scripts/check-sidecars.sh
  . /s/check-sidecars.sh
  extract_appimage /in/app.AppImage /a
  Xvfb :99 -screen 0 1280x800x24 >/tmp/xvfb.log 2>&1 &
  sleep 3
  mkdir -p /tmp/home
  set +e
  (cd /a/squashfs-root && HOME=/tmp/home DISPLAY=:99 timeout 45 ./AppRun >/tmp/app.log 2>&1)
  code=$?
  set -e
  bad=$(grep -E "EGL_BAD|Aborting|panicked|error while loading shared libraries" /tmp/app.log | sort -u | head -5 || true)
  if [ "$code" -ne 124 ] || [ -n "$bad" ]; then
    echo "::error::o AppImage não ficou de pé (saída $code): ${bad:-sem mensagem}"
    tail -20 /tmp/app.log
    exit 1
  fi
  echo "ok: o app e o WebKit ficaram de pé por 45 s"
  exit 0
fi

img=${1:?uso: scripts/smoke-appimage.sh <arquivo .AppImage> <imagem docker>}
image=${2:?uso: scripts/smoke-appimage.sh <arquivo .AppImage> <imagem docker>}
here=$(cd "$(dirname "$0")" && pwd)
echo "== $image"
docker run --rm --platform linux/amd64 \
  -v "$here:/s:ro" -v "$(cd "$(dirname "$img")" && pwd)/$(basename "$img"):/in/app.AppImage:ro" \
  "$image" bash /s/smoke-appimage.sh --inside
