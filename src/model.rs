//! Modelo de datos: una muestra por colector y el snapshot agregado.

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct HwSample {
    // CPU
    pub cpu_pct: f32,
    pub cores: Vec<f32>,
    pub cpu_mhz: f32,
    pub cpu_temp_c: f32,
    /// `false` si no se encontro hwmon de k10temp/zenpower: la UI pinta `n/d`,
    /// no un `0 °C` que parece medido.
    pub cpu_temp_ok: bool,
    pub throttle: u64,
    pub ctxt_s: f32,
    pub intr_s: f32,
    pub softirq_s: f32,
    /// Geometría de caché (estática): se lee una vez de sysfs, no es "uso".
    pub cache: Vec<CacheNivel>,
    // memoria
    pub ram_used_gib: f32,
    pub ram_total_gib: f32,
    pub ram_cached_gib: f32,
    pub ram_dirty_mib: f32,
    pub swap_used_gib: f32,
    pub zram_used_gib: f32,
    // GPU
    pub gpu_busy: f32,
    pub gpu_mhz: f32,
    pub gpu_temp_c: f32,
    pub gpu_w: f32,
    /// Disponibilidad por campo: una fuente que no existe se pinta `n/d`.
    pub gpu_busy_ok: bool,
    pub gpu_mhz_ok: bool,
    pub gpu_temp_ok: bool,
    pub gpu_power_ok: bool,
    pub gtt_gib: f32,
    pub vram_gib: f32,
    // energía
    pub pkg_w: f32,
    pub pkg_w_ok: bool,
    // presión
    pub psi_cpu: f32,
    pub psi_mem: f32,
    pub psi_io: f32,
    /// `false` si el kernel no expone `/proc/pressure/*`.
    pub psi_ok: bool,
    pub load1: f32,
    // red
    pub net_rx_mbs: f32,
    pub net_tx_mbs: f32,
    pub net_err: u64,
    pub net_mbit: u32,
    /// Interfaz realmente medida (autodetectada por ruta por defecto).
    pub net_iface: String,
    /// Interfaces con direccion y portadora (una o varias: wifi + cable).
    pub ifaces: Vec<IfaceNet>,
    /// `false` si no tiene portadora: las tasas se muestran `n/d`, no 0.
    pub net_up: bool,
    // disco
    pub disk_r_mbs: f32,
    pub disk_w_mbs: f32,
    pub disk_iops: f32,
    pub disk_lat_ms: f32,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LlmSample {
    pub ok: bool,
    pub modelo: String,
    pub tok_s: f32,
    pub prompt_tok_s: f32,
    pub processing: f64,
    pub deferred: f64,
    pub n_ctx: u64,
    /// Tokens de contexto en uso. `None` = el motor no lo publica: `n/d`, no 0.
    pub ctx_usado: Option<f32>,
    /// De donde salió: `slots` (`n_past`), `kv_cache`
    /// (`kv_cache_usage_ratio·n_ctx`) o `n/d`.
    pub ctx_fuente: String,
    /// Se conserva por compatibilidad; 0 cuando el motor no da `n_past`.
    pub n_past: u64,
    pub predicted_total: f64,
    pub prompt_total: f64,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PerfSample {
    pub disponible: bool,
    pub ipc: f32,
    /// Fallos de carga de L1 sobre el total de cargas (%). `None` si `perf` no
    /// devolvio cargas: se pinta `n/d`, no 0.
    pub l1_miss_pct: Option<f32>,
    /// Proceso medido (el que sirve el puerto del motor). Si el socket lo
    /// sirve un proxy (`pasta`, `slirp4netns`), es el motor del contenedor.
    pub pid: u32,
    /// `comm` del proceso medido (`gufo`, `llama-server`). Publicarlo evita
    /// volver a medir un proxy sin darse cuenta.
    pub proceso: String,
    /// Vacio si esta disponible; si no, el motivo (`sin binario perf`,
    /// `sin proceso escuchando en :11434`, ...). Asi el panel puede decir *por
    /// que* no hay IPC en vez de un cero mudo.
    pub motivo: String,
}

/// Una interfaz de red con direccion, tal como se pinta en el panel `NET`.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct IfaceNet {
    pub nombre: String,
    /// `wifi`, `eth` o `?` (se deduce de la presencia de `.../wireless`).
    pub tipo: String,
    /// IPv4 en texto; vacia si la interfaz no tiene direccion.
    pub ipv4: String,
    pub rx_mbs: f32,
    pub tx_mbs: f32,
    /// Velocidad de enlace; 0 cuando el driver no la publica (Wi-Fi).
    pub mbit: u32,
    /// `false` sin portadora: no se lista, pero se sabe.
    pub up: bool,
    /// Lleva la ruta por defecto (la que sale a internet).
    pub por_defecto: bool,
}

/// Un nivel de cache del CPU. Es geometria estatica leida de sysfs: no existe
/// un "% de uso" de L1/L2/L3 y no se inventa.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct CacheNivel {
    pub nivel: u8,
    /// `d` (datos), `i` (instrucciones), `u` (unificada).
    pub tipo: String,
    pub kib: u32,
    /// Instancias fisicas (la L3 de este Zen esta partida en 2 CCX).
    pub instancias: u32,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ProcInfo {
    pub pid: u32,
    pub nombre: String,
    pub rss_mb: f32,
}

/// Una GPU NVIDIA tal como la publica `nvidia-smi --query-gpu`.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct GpuNvidia {
    pub indice: u32,
    pub nombre: String,
    /// `None` cuando el driver no devuelve el campo (`[N/A]`), no 0: con la GPU
    /// colgada (`Xid 175`) `nvidia-smi` responde a medias y publicar 0 °C
    /// seria mentir.
    pub util_pct: Option<f32>,
    pub mem_used_mib: f32,
    pub mem_total_mib: f32,
    pub temp_c: Option<f32>,
    pub power_w: Option<f32>,
    pub power_limit_w: Option<f32>,
    pub clk_graphics_mhz: Option<f32>,
    pub clk_mem_mhz: Option<f32>,
    pub fan_pct: Option<f32>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct NvidiaSample {
    pub disponible: bool,
    /// Vacio si hay driver; si no, el motivo (`sin driver nvidia`, ...).
    pub motivo: String,
    pub gpus: Vec<GpuNvidia>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct GovSample {
    pub hitl_pendientes: u32,
    pub brier: f32,
    pub decisiones_verificadas: u32,
    /// `n >= BRIER_MIN_MUESTRAS`. Con menos decisiones el score es ruido y no
    /// debe presentarse como calibracion.
    pub brier_fiable: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StateSample {
    pub fase: String,
    pub hechos: u32,
    pub total: u32,
    pub events_mb: f32,
    pub events_s: f32,
    pub uptime: String,
    pub mrr: f32,
    pub recall10: f32,
    /// `false` sin benchmem legible: IDX pinta `n/d` en vez de `0.000`.
    pub idx_ok: bool,
}

/// Coste energético calculado (W y Wh por 1000 tokens) con su fuente.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct EnergiaSample {
    pub wh_1k: f32,
    pub vatios: f32,
    /// `rapl` (paquete) o `igpu-ppt`; nunca la suma de ambos.
    pub fuente: String,
}

/// Version del esquema del snapshot. Subir al cambiar o quitar campos: quien
/// consuma `--jsonl` necesita saber si puede interpretar la linea.
/// `2`: `perf.cache_miss_pct` pasa a `perf.l1_miss_pct` (opcional) y se anade
/// `perf.pid`; la L3 no existe en este CPU y no se publica un 0.
/// `3`: `meta.maquina/so/so_largo/kernel` y `hw.ifaces` (una entrada por
/// interfaz con IP); las tasas de `hw.net_*` siguen siendo el total.
/// `4`: `perf.proceso` (qué se mide de verdad), `llm.ctx_usado/ctx_fuente`
/// (con `n_past` nulo se usa `kv_cache_usage_ratio`), `energia` (W y Wh/1k con
/// fuente única) y banderas `*_ok` para pintar `n/d` sin inventar ceros.
pub const SCHEMA: u32 = 4;

/// Metadatos de la muestra. Sin esto una serie de `--jsonl` no se puede
/// ordenar, comparar entre motores ni fechar.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Meta {
    pub schema: u32,
    /// Milisegundos desde epoch. Es telemetria de host (reloj de pared), no un
    /// evento del Event Store: ahi el `Ts` es logico.
    pub ts_unix_ms: u64,
    /// Segundos que tardó en formarse la muestra (en `--once`, la espera de
    /// colectores). No es una ventana de promedio: las tasas ya son deltas.
    pub window_s: f32,
    pub version: String,
    pub host: String,
    pub puerto: u16,
    pub modelo: String,
    /// Nombre comercial de la maquina (`MS-S1 MAX`, del DMI); si el firmware no
    /// lo publica, el hostname. Sirve para saber de que equipo viene una linea
    /// del historico.
    pub maquina: String,
    /// Sistema operativo corto (`NixOS 26.11`).
    pub so: String,
    /// `PRETTY_NAME` completo (`NixOS 26.11 (Zokor)`).
    pub so_largo: String,
    /// Version del kernel en marcha (`7.3.0`).
    pub kernel: String,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Snapshot {
    pub meta: Meta,
    pub hw: HwSample,
    pub llm: LlmSample,
    pub gov: GovSample,
    pub state: StateSample,
    pub perf: PerfSample,
    pub nvidia: NvidiaSample,
    pub procs: Vec<ProcInfo>,
    /// Coste energético calculado (`None` si falta potencia o tokens).
    pub energia: Option<EnergiaSample>,
    /// `None` = la sonda no está activa o falló (se muestra `n/d`, no un 0).
    pub ttft_ms: Option<f32>,
    /// `false` hasta que llegó la primera muestra de HW y de LLM: la TUI pinta
    /// "cargando" en vez de un motor "caído" con ceros.
    #[serde(skip)]
    pub listo: bool,
}

pub enum Msg {
    Hw(Box<HwSample>),
    Llm(Box<LlmSample>),
    Gov(Box<GovSample>),
    State(Box<StateSample>),
    Perf(Box<PerfSample>),
    Procs(Vec<ProcInfo>),
    Nvidia(Box<NvidiaSample>),
    /// `Some(ms)` si la sonda respondió; `None` si falló (no se queda pegado).
    Ttft(Option<f32>),
}
