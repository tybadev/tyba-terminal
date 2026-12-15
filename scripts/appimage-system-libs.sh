#!/usr/bin/env bash
# Tira do AppImage as bibliotecas que têm de vir do sistema
# (APPIMAGE_SYSTEM_LIBS em check-sidecars.sh) e o remonta no lugar:
#
#   scripts/appimage-system-libs.sh <arquivo .AppImage>
#
# O AppImage (tipo 2) é o ELF do runtime seguido do squashfs. O runtime fica
# byte a byte; só o squashfs é refeito, com a mesma compressão (zstd, bloco de
# 128 KiB) do appimagetool. Roda antes da conferência e dos checksums, que
# então valem para o arquivo final.
set -euo pipefail

# shellcheck source=scripts/check-sidecars.sh
. "$(dirname "$0")/check-sidecars.sh"

img=${1:?uso: scripts/appimage-system-libs.sh <arquivo .AppImage>}
[ -f "$img" ] || fail "não há $img"
x=$(mktemp -d)
trap 'rm -rf "$x"' EXIT

off=$(appimage_offset "$img")
head -c "$off" "$img" >"$x/runtime" || fail "não li o runtime de $img"
extract_appimage "$img" "$x"
root="$x/squashfs-root"

removed=0
for pattern in "${APPIMAGE_SYSTEM_LIBS[@]}"; do
  while IFS= read -r -d '' f; do
    echo "removendo ${f#"$root"/}"
    rm -f "$f"
    removed=$((removed + 1))
  done < <(find "$root/usr/lib" -name "$pattern" -print0)
done
# Nada para tirar quer dizer que o bundler mudou: conferir à mão em vez de
# seguir achando que a correção vale.
[ "$removed" -gt 0 ] || fail "nenhuma de ${APPIMAGE_SYSTEM_LIBS[*]} em $img: o bundler mudou?"

mksquashfs "$root" "$x/fs" -comp zstd -b 131072 -root-owned -noappend -no-progress -quiet \
  || fail "mksquashfs não remontou $img"
cat "$x/runtime" "$x/fs" >"$x/new.AppImage"
chmod 0755 "$x/new.AppImage"
mv "$x/new.AppImage" "$img"
extract_appimage "$img" "$x/check"
no_system_libs "$x/check/squashfs-root/usr/lib"
