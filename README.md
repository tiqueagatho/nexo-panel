# nexo-panel

Panel TUI de métricas del stack ASI, escrito en Rust con `ratatui`, pensado para
consumir < 1 % de CPU y no perturbar lo que mide.

## Estado

**v1.1.0.** Colectores de hardware, LLM, gobernanza, NVIDIA y perf + TUI
adaptativa + modos `--once`, `--json` y `--jsonl` (histórico) + ayuda `h`.
Esquema JSON **4**.

Cambios de la última tanda (2026-11-25):

- `perf` mide el **motor real**, no el proxy de podman (`pasta`): con el motor
  en contenedor rootless el dueño del socket no genera tokens.
- `Wh/1k` corregido a `W / (3.6 · t/s)` y con **una** fuente de potencia (RAPL
  o PPT), no la suma (antes salía ~13× alto).
- `ctx` ya no miente con 0: si `/slots` devuelve `n_past: null` se usa
  `kv_cache_usage_ratio · n_ctx`, y si no hay ninguna fuente, `n/d`.
- Rutas del stack vía `ORQUESTADOR_STORE_DIR` / `$HOME/.local/share/orquestador`.
- Flags inválidos fallan con código 2; `--json`/`--jsonl` implican `--once`;
  un fallo de escritura del histórico sale con código ≠ 0.
- Sin fuente, `n/d`: iGPU, PSI, temperatura, IDX. El primer frame dice
  `recogiendo la primera muestra…`, no "caído" con ceros.
- `ip` y `nvidia-smi` con tope de tiempo; `Ctrl-C` sale de la TUI.

## Pantalla

**Cabecera**: identidad del equipo y aviso, todo detectado solo.

```
MS-S1 MAX · qwen3.8-flash-next · :11434 · up 02h 40m · NixOS 26.11 · 7.3.0
```

- Máquina: `product_name` del DMI (`/sys/class/dmi/id/product_name`); si el
  firmware no lo rellena (`To Be Filled By O.E.M.`, `Default string`…) se usa
  el hostname.
- SO y kernel: `NAME`+`VERSION_ID` de `/etc/os-release` y
  `/proc/sys/kernel/osrelease`.
- Si no cabe, se abrevia en este orden: `up 02h 40m` → `up 02h40m`, fuera el
  SO+kernel, y por último el modelo recortado con `…`. **La máquina, el puerto
  y el `HITL n` en rojo no se ocultan nunca.**

La TUI se adapta al terminal (no hay que elegir nada a mano) y **cada métrica
vive en un solo panel**: no hay vistas que dupliquen valores.

| Modo | Cuándo | Qué se ve |
|---|---|---|
| **Completo** | ≥ 110×38 (monitor grande) | 11 paneles con gráfica de área braille, una regla y el detalle |
| **Compacto** | ≥ 76×22 (SSH en portátil) | los 11 paneles en **una sola pantalla**: barra o sparkline de una fila + métrica |
| **Lista** | menos | una línea por métrica, sin bordes; el TOP usa las líneas que sobran |

En **Compacto** y **Lista** la gráfica es una **barra** (`████░░░░ 78%`) para las
métricas acotadas 0-100 % y una **sparkline** (`▁▂▃▅▆▇▅▃▂`) para las tasas sin
techo (t/s, ev/s, red, disco). La barra es el valor; la sparkline enseña la
tendencia. Con eso las 11 métricas caben en un portátil de 80×24 sin teclas de
vista.

Teclas: `q` o `Ctrl-C` salir · `r` repintar · `g` ciclo de gráfica (braille →
ascii → bloques) · `h`/`?` ayuda · `↑↓`/`j`/`k` desplazan la ayuda. En la ayuda,
`q`, `Esc` o `h` la cierran (no salen del panel).

La ayuda sale de `src/ayuda.rs`: la pantalla y un test leen la misma tabla, así
que si se añade un panel sin documentarlo el test falla.

```bash
# TUI interactiva (q o Ctrl-C para salir, r para repintar)
nexo-panel                 # autodetecta el motor (11434, 8082, 8085, 8083)
nexo-panel --port 11434    # forzar puerto (o NEXO_PANEL_PORT=11434)
nexo-panel --ttft          # sonda activa de TTFT (primer token de contenido)

# Una muestra y salir (sin TTY)
nexo-panel --once

# Snapshot JSON (implica --once)
nexo-panel --json

# Histórico: una línea por muestra, un fichero por hora, retención 7 días
nexo-panel --jsonl /var/lib/orquestador/bench/panel

# Versión
nexo-panel --version
```

Variables de entorno:

| Variable | Efecto |
|---|---|
| `NEXO_PANEL_HOST` | host del servidor (por defecto `127.0.0.1`) |
| `NEXO_PANEL_PORT` | puerto fijo; sin ella se autodetecta |
| `NEXO_PANEL_IFACE` | interfaz que se usa como principal si no hay ruta por defecto |
| `NEXO_PANEL_DISCO` | disco que se lee en la fila DISCO; sin ella se autodetecta desde `/proc/self/mountinfo` (soporta LUKS/LVM) y cae a `nvme0n1` |
| `NEXO_PANEL_JSONL` | directorio del histórico (equivale a `--jsonl`) |
| `NEXO_PANEL_JSONL_DIAS` | retención en días (por defecto 7) |
| `NEXO_PANEL_TTFT` | `1`/`true` activa la sonda de TTFT |
| `NEXO_PANEL_GRAPH` | estilo inicial de gráfica (`braille`, `ascii`, `bloques`) |
| `NEXO_PANEL_VERBOSE` | imprime el endpoint resuelto también en TUI |
| `ORQUESTADOR_STORE_DIR` | store del stack (HITL, ledger, Event Store, bench); sin ella, `$HOME/.local/share/orquestador` |

Salida real medida en la MS-S1 MAX (2026-11-25, motor Gufo en `:11434`, con
`perf` y RAPL legible):

```
cpu 1% 2215 MHz 40C 12W | ram 104.4/123.5 GiB | gtt 91.7 | igpu 0% 16.3W | rtx n/d (sin driver nvidia)
llm idle | 0.0 t/s | ttft n/d | ctx 0/65536 | total 175996 | qwen3.8-flash-next
perf ipc 0.16 L1 3.2% (pid 1888 .gufo-wrapped) | psi 0.0/0.0/0.0 | red 0.0/0.0 MB/s (wlp99s0) | disco 0 iops 0.00 ms
gov HITL 0 | Brier 0.023 (n=1, sin muestra) | mrr 0.494 recall 60.0% | up 22h 59m
```

`n/d` significa **no disponible** (no 0). El panel no inventa ceros: TTFT sin
sonda, potencia de CPU sin RAPL legible, una interfaz sin portadora, la RTX sin
driver y la L3 sin contadores salen como `n/d` con el motivo.

## Arquitectura

```
  [ hw  500 ms ] ─┐
  [ llm   1 s  ] ─┼─ std::sync::mpsc ─→ [ render por diff (ratatui) ]
  [ gov   5 s  ] ─┤
  [ state 5 s  ] ─┘
  [ ttft 30 s  ] ─┘  (opcional: --ttft)
  [ nvidia 2 s ] ─┘  (nvidia-smi; si no hay driver, ni se lanza)
  [ perf   5 s ] ─┘  (perf stat -p PID del motor, ventana de 2 s)
```

- **Un hilo por colector**, cada uno con su frecuencia. Nunca bloquean el render.
- **Canal estándar** (`mpsc`), sin dependencias nuevas.
- **Repintado por diff**: si no llega muestra nueva, no se redibuja (evita
  parpadeo y consumo).
- **HTTP mínimo propio** (`src/http.rs`) para hablar con `llama-server`: evita
  meter `reqwest` en un binario que debe pesar poco.
- **Auto-detección del motor**: si no se pasa `--port`, se prueba
  `11434, 8082, 8085, 8083` y se toma el primero que responde `/health`. El
  modelo se lee de `/v1/models` (formato `data[0].id` o `models[0].name`).
- **Auto-detección de red**: se listan **todas** las interfaces con IPv4 y
  portadora (wifi y cable a la vez) leyendo `ip -j -4 addr show`; el `*` marca
  la que lleva la ruta por defecto (`/proc/net/route`). Las tasas son por
  interfaz y la gráfica es la suma.
- **`perf` sobre el motor, no sobre el proxy**: se resuelve el dueño del socket
  en `LISTEN`; si es `pasta`/`passt`/`slirp4netns` (motor en contenedor) se
  busca el proceso `llama-server`/`gufo serve llm` y, con varios candidatos, se
  elige el que más CPU gastó en 250 ms. `perf.proceso` publica cuál se midió.
- **Histórico**: `--jsonl DIR` anexa una línea JSON por muestra a
  `panel-AAAAMMDDHH.jsonl` (UTC) y borra las horas con más de
  `NEXO_PANEL_JSONL_DIAS` días. Cada línea lleva `meta.schema` (4),
  `meta.ts_unix_ms`, `meta.window_s` y el origen (`host`, `puerto`, `modelo`).
  Un fallo de escritura hace que el proceso salga con código ≠ 0.

## Compilar

```bash
cargo build --release
# binario en target/release/nexo-panel
```

## Limitaciones conocidas (honestas)

| Limitación | Motivo | Plan |
|---|---|---|
| IPC y L1 del motor | con `perf_event_paranoid=2` no se puede perfilar el sistema entero (`-a`), pero sí **un proceso**: se mide el motor real con `perf stat -p PID` (ventana de 2 s) | hecho |
| Fallos de L3 salen `n/d` | este Zen no expone el PMU `l3_cache` al kernel; sin evento no hay tasa | no se inventa: se dice en la ayuda |
| `pkg` (vatios de CPU) `n/d` | `energy_uj` de RAPL es `0400 root` si no se hizo el `chmod` | servicio auxiliar que lo haga legible |
| `NET` sin IP | sin `ip` en el `PATH` no se puede leer la dirección; se mide por sysfs y la línea sale sin IP | instalar `iproute2` |
| TTFT sale `n/d` sin `--ttft` | la única forma de medirlo es mandar una petición real, que perturba el motor | sonda pasiva si llama.cpp la publica |
| Historia de 8 min en la TUI | 480 muestras en memoria a 1 Hz (t/s); el histórico largo es el JSONL | hecho: `--jsonl` |
| Braille necesita fuente | U+2800 no está en todas las tipografías de consola | `g` o `NEXO_PANEL_GRAPH=bloques` |
| JSONL ~0,75 MB/día | ~2,6 KB por línea × 288 muestras/día a 5 min | rotación horaria + retención 7 días |

## Licencia

MIT — ver [LICENSE](LICENSE).
