#!/bin/sh
# Instala la app, su icono y la entrada del menú en ~/.local (o en $PREFIX).
set -eu
cd "$(dirname "$0")/../.."

prefix=${PREFIX:-$HOME/.local}
id=com.leoni.capture-video-visualizer
binary=$prefix/bin/capture-video-visualizer

cargo build --release --locked
install -Dm755 target/release/capture-video-visualizer "$binary"
for size in 32 64 128 256 512; do
    install -Dm644 "assets/icons/$size.png" \
        "$prefix/share/icons/hicolor/${size}x$size/apps/$id.png"
done
install -d "$prefix/share/applications"
# Ruta completa: ~/.local/bin no siempre está en el PATH de la sesión gráfica.
sed "s|^Exec=.*|Exec=\"$binary\"|" "packaging/linux/$id.desktop" \
    > "$prefix/share/applications/$id.desktop"

echo "Instalado en $prefix"
