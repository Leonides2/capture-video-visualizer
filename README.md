<p align="center"><img src="assets/icons/256.png" alt="" width="160"></p>

# Capture Video Visualizer

Visor ligero de capturadoras de video y cámaras, para cuando solo necesitas ver la señal y no todo OBS. Es una app nativa: Rust, [GStreamer](https://gstreamer.freedesktop.org/) para video y audio, y [Slint](https://slint.dev/) para la interfaz.

## Descargar

En [Releases](https://github.com/Leonides2/capture-video-visualizer/releases) hay una versión para cada sistema:

- **Windows**: descomprime el `.zip` completo y abre `capture-video-visualizer.exe`. Incluye GStreamer; no hay que instalar nada, pero el `.exe` no funciona fuera de su carpeta.
- **Linux**: usa el GStreamer de la distribución, 1.24 o posterior, con los plugins *base* y *good*.

La app recuerda el último dispositivo, su formato y audio, y el volumen. Si ese dispositivo no está conectado, lo espera y lo abre en cuanto aparece; si se desconecta mientras se usa, lo vuelve a abrir al regresar.

## Compilar y ejecutar

Necesitas [Rust](https://rustup.rs/) y GStreamer 1.24 o posterior con los plugins *base*, *good* y *bad*.

**Fedora**

```bash
sudo dnf install gstreamer1-devel gstreamer1-plugins-base-devel \
  gstreamer1-plugins-good gstreamer1-plugins-bad-free \
  fontconfig-devel libxkbcommon-devel mesa-libEGL-devel mesa-libGL-devel
```

**Windows**: instala los paquetes *runtime* y *devel* MSVC de [GStreamer](https://gstreamer.freedesktop.org/download/) y añade su carpeta `bin` al `PATH`.

```bash
cargo run --release                    # abre la primera capturadora con audio
cargo run --release -- --list          # dispositivos, formatos y audio emparejado
cargo run --release -- --test-source   # señal de prueba, sin hardware
cargo run --release -- --size 1280x720 --bench 10   # métricas durante 10 s
cargo test
```

### Instalar en Linux

```bash
./packaging/linux/install.sh
```

Añade la app al menú con su icono, en `~/.local`. En Wayland el icono de la ventana solo aparece con la app instalada.

### Publicar una versión

```bash
git tag v0.4.0 && git push origin v0.4.0
```

El tag debe apuntar a un commit de `main`. GitHub compila los dos sistemas y publica la versión; con un guion (`v0.4.0-alpha.1`) sale como preliminar.

En Windows, `packaging\windows\bundle.ps1` reúne el `.exe` con la parte de GStreamer que usa la app. Si el motor empieza a usar otro elemento, hay que añadir su plugin a la lista del script.

### Teclas

`F11` o `F` pantalla completa, `Esc` salir de ella, `M` silenciar, rueda del ratón para el zoom.

## Cómo está organizado

| Parte | Responsabilidad |
|---|---|
| `core/` | Motor de captura, sin dependencia de la interfaz |
| `core/src/backend.rs` | `CaptureBackend`: punto de extensión para hardware que necesite otra API |
| `core/src/system.rs` | Dispositivos reales: V4L2, Media Foundation o AVFoundation según el sistema |
| `core/src/engine.rs` | Hilo que posee el pipeline y el estado |
| `app/src/video/gl.rs` | Video en la GPU, sin copias (Linux) |
| `app/src/video/software.rs` | Video a través de memoria de CPU (Windows, macOS y `--software`) |
| `app/src/settings.rs` | Lo que se recuerda entre ejecuciones |
| `app/ui/` | Interfaz e iconos de los botones |
| `assets/icons/` | Logo de la app (PNG, ICO e ICNS) |
| `packaging/linux/` | Entrada del menú e instalador |
| `packaging/windows/` | Reúne la app con GStreamer |

El motor es el único que modifica el estado. La interfaz envía comandos (`Command`) y se redibuja con el estado que recibe (`Event::State`), así que no puede mostrar algo distinto de lo que ocurre.

Video y audio van en el mismo pipeline y comparten reloj. **Sincronizar A/V** retrasa el video lo necesario para que coincida con el audio; desactivado, cada frame se muestra en cuanto llega.

En Linux el audio se empareja por puerto USB. En los demás sistemas se empareja por nombre, y puede elegirse a mano. Si el aparato no tiene audio, no se abre ningún micrófono.

## Mediciones

Fedora 45, AMD Picasso, capturadora MacroSilicon MS2109 (534d:2109), MJPEG. La latencia va desde la marca de tiempo del driver hasta que se dibuja el frame; no incluye la de la capturadora ni la del monitor.

| Formato | Sincronizado | Sin sincronizar |
|---|---|---|
| 1280x720 a 60 fps | 60 fps, ~65 ms | 58-60 fps, ~30 ms |
| 1920x1080 a 60 fps | 30 fps, ~60 ms | 15-27 fps, ~39 ms |

A 1080p60 esta capturadora entrega los frames de dos en dos, también al leerla con `v4l2-ctl`, y solo uno de cada pareja llega a verse. Para juegos conviene 720p60.

## Pendiente

- Probar en Windows con capturadoras reales.

## Licencia

[GPL-3.0-or-later](LICENSE). Puedes usar, modificar y distribuir la aplicación; si la distribuyes, modificada o no, debes ofrecer también su código fuente bajo la misma licencia.

Las versiones publicadas hasta la v0.3.1, hechas con Tauri y React, siguen disponibles bajo la licencia MIT.

Los iconos de los botones son de [Material Symbols](https://fonts.google.com/icons) (Apache-2.0). `app/src/video/gl.rs` adapta un ejemplo de Slint (MIT).
