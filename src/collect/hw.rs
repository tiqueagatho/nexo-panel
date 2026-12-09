//! Colector de hardware: CPU, RAM, GPU, energía, PSI, red y disco.

use crate::model::{CacheNivel, HwSample, IfaceNet, Msg};
use crate::proc;
use std::collections::BTreeMap;
use std::fs;
use std::sync::mpsc::Sender;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

/// Disco por defecto cuando no se puede detectar la raíz (ver `disco_raiz`).
const DISCO: &str = "nvme0n1";

/// Nombre del dispositivo físico que monta `/`, desde `/proc/self/mountinfo`.
///
/// Una línea de mountinfo es `... root mount_point mount_opts - fstype
/// source super_opts`; la fuente va tras el separador `-`. Acepta las formas
/// que produce el kernel (`/dev/nvme0n1p2`, `/dev/mapper/cryptroot`,
/// `/dev/disk/by-uuid/...`) y reduce partición/mapa al disco entero:
/// - `nvmeXnYpN` / `mmcblkXpN` / `loopXpN` → quita el sufijo `pN`.
/// - `sda3` → quita el dígito final.
/// - `cryptroot` u otro mapper → recurre a `/sys/block` para el padre.
///
/// Si nada funciona, `DISCO` (el comportamiento histórico).
pub fn disco_raiz(mountinfo: &str) -> String {
    for l in mountinfo.lines() {
        let c: Vec<&str> = l.split_whitespace().collect();
        // Campos fijos: 1 id · 2 parent · 3 major:minor · 4 root · 5 mount_point
        // · 6 mount_opts · …opts opcionales… · `-` · fstype · source.
        // El separador `-` NO tiene posición fija (las opciones opcionales van
        // entre 0 y N), así que se busca su primera ocurrencia tras el índice 5.
        let sep = match c.iter().skip(6).position(|&x| x == "-") {
            Some(rel) => rel + 6,
            None => continue,
        };
        if sep + 1 >= c.len() {
            continue;
        }
        // Ojo: "/" ES un patrón de recorte — trim_end_matches('/') vaciaría la
        // raíz — por eso se compara con eq, sin trim.
        if c[4] != "/" {
            continue;
        }
        // Tras `-` vienen fstype y source: la fuente es sep+2.
        let src = c[sep + 2];
        // Quitar prefijos de ruta hasta el último segmento.
        let base = src.rsplit('/').next().unwrap_or("");
        if let Some(d) = candidato_directo(base) {
            return d;
        }
        // Mapper (LUKS/LVM): `/dev/mapper/<name>` NO vive en /sys/block con su
        // nombre: el kernel lo expone como dm-N. Se resuelve el symlink de
        // /dev/mapper y se leen sus slaves (p. ej. nvme0n1p2 → nvme0n1).
        if src.starts_with("/dev/mapper/")
            || std::path::Path::new(&format!("/dev/mapper/{base}")).exists()
        {
            let dev_mapper = format!("/dev/mapper/{base}");
            if let Ok(target) = fs::read_link(&dev_mapper) {
                let dm = target
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| base.to_string());
                if let Ok(slaves) = fs::read_dir(format!("/sys/block/{dm}/slaves")) {
                    if let Some(e) = slaves.flatten().next() {
                        let slave = e.file_name().to_string_lossy().to_string();
                        // El slave es una partición (nvme0n1p2): reducirla al disco.
                        return candidato_directo(&slave).unwrap_or(slave);
                    }
                }
            }
        }
        break;
    }
    DISCO.to_string()
}

/// Reduce el nombre de una partición o dispositivo al disco entero, si tiene
/// forma reconocible (`nvme0n1p2`→`nvme0n1`, `sda3`→`sda`, `md0`→`md0`).
/// `None` si ya es un disco entero o no hay forma de partición.
///
/// Antes se recortaba el último dígito de cualquier nombre: `nvme0n1` se
/// convertía en `nvme0n` (disco inexistente), `md0` en `md` y `loop0` en
/// `loop`. Ahora cada familia tiene su patrón y un disco entero no se toca.
fn candidato_directo(base: &str) -> Option<String> {
    let es_entero = [
        "nvme", "mmcblk", "loop", "nbd", "md", "dm-", "zram", "sr", "sg",
    ]
    .iter()
    .any(|p| base.starts_with(p))
        && !base.contains('p') // nvme0n1 (sin `pN`) o md0
        && base.chars().next_back().is_some_and(|c| c.is_ascii_digit());
    if es_entero {
        return None;
    }
    // nvme0n1p2, mmcblk0p1, loop0p3, nbd0p1: lo que precede a `pN` es el disco.
    if let Some(pos) = base.rfind('p') {
        let (head, tail) = base.split_at(pos);
        let es_numero = !tail[1..].is_empty() && tail[1..].chars().all(|c| c.is_ascii_digit());
        let familia = head.starts_with("nvme")
            || head.starts_with("mmcblk")
            || head.starts_with("loop")
            || head.starts_with("nbd");
        if es_numero && familia {
            return Some(head.to_string());
        }
    }
    // sda3, vda2, hdb1: acaban en dígito y el resto es `sd`/`vd`/`hd` + letras.
    if let Some(sin) = base.strip_suffix(|c: char| c.is_ascii_digit()) {
        let letras = sin
            .strip_prefix("sd")
            .or_else(|| sin.strip_prefix("vd"))
            .or_else(|| sin.strip_prefix("hd"))?;
        if !letras.is_empty() && letras.chars().all(|c| c.is_ascii_alphabetic()) {
            return Some(sin.to_string());
        }
    }
    None
}

#[derive(Default)]
struct Prev {
    cpu_total: Vec<u64>,
    cpu_idle: Vec<u64>,
    energy: Option<(u64, Instant)>,
    ctx: u64,
    intr: u64,
    softirq: u64,
    /// Ultimo `(rx, tx)` por interfaz: las tasas se calculan por interfaz.
    redes: BTreeMap<String, (u64, u64)>,
    disk_r: u64,
    disk_w: u64,
    disk_ios: u64,
    disk_ms: u64,
    t: Option<Instant>,
}

pub fn spawn(tx: Sender<Msg>, every: Duration) {
    thread::spawn(move || {
        // La interfaz se resuelve una vez: la ruta por defecto puede ser Wi-Fi
        // (en este host enp97s0 esta sin portadora) y mirar el cable
        // desenchufado daba 0.0 MB/s como si no hubiera trafico.
        let iface = std::env::var("NEXO_PANEL_IFACE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(interfaz_por_defecto);
        // El disco sigue a la raiz: si algun dia se arranca desde otro NVMe,
        // el contador hardcodeado mediria un dispositivo muerto. Con LUKS la
        // fuente es un mapper y `disco_raiz` lo reduce al padre via /sys/block.
        let disco = std::env::var("NEXO_PANEL_DISCO")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                fs::read_to_string("/proc/self/mountinfo")
                    .ok()
                    .map(|mi| disco_raiz(&mi))
                    // Si el nombre deducido no existe en /sys/block, mejor el
                    // fallback que medir un dispositivo fantasma.
                    .filter(|d| std::path::Path::new(&format!("/sys/block/{d}")).exists())
            })
            .unwrap_or_else(|| DISCO.to_string());
        let mut prev = Prev::default();
        loop {
            let t0 = Instant::now();
            let s = leer(&mut prev, &iface, &disco);
            if tx.send(Msg::Hw(Box::new(s))).is_err() {
                break;
            }
            let dt = t0.elapsed();
            if dt < every {
                thread::sleep(every - dt);
            }
        }
    });
}

fn leer(p: &mut Prev, iface: &str, disco: &str) -> HwSample {
    let mut s = HwSample::default();
    let ahora = Instant::now();
    let dt =
        p.t.map(|t| ahora.duration_since(t).as_secs_f32())
            .unwrap_or(0.0);

    // ── CPU ────────────────────────────────────────────────────────────
    let stat = fs::read_to_string("/proc/stat").unwrap_or_default();
    let c = parse_cpu(&stat);
    if !p.cpu_total.is_empty() && c.total.len() == p.cpu_total.len() {
        let mut cores = Vec::new();
        for i in 0..c.total.len() {
            let dtc = c.total[i].saturating_sub(p.cpu_total[i]) as f32;
            let dic = c.idle[i].saturating_sub(p.cpu_idle[i]) as f32;
            cores.push(if dtc > 0.0 {
                100.0 * (dtc - dic) / dtc
            } else {
                0.0
            });
        }
        if cores.len() > 1 {
            s.cpu_pct = cores[1..].iter().sum::<f32>() / (cores.len() - 1) as f32;
            s.cores = cores[1..].to_vec();
        }
    }
    p.cpu_total = c.total;
    p.cpu_idle = c.idle;
    if dt > 0.05 {
        s.ctxt_s = c.ctxt.saturating_sub(p.ctx) as f32 / dt;
        s.intr_s = c.intr.saturating_sub(p.intr) as f32 / dt;
        s.softirq_s = c.softirq.saturating_sub(p.softirq) as f32 / dt;
    }
    p.ctx = c.ctxt;
    p.intr = c.intr;
    p.softirq = c.softirq;

    // frecuencia media (kHz -> MHz)
    let mut suma = 0u64;
    let mut n = 0u64;
    for i in 0..n_cpus() {
        if let Ok(t) = fs::read_to_string(format!(
            "/sys/devices/system/cpu/cpu{i}/cpufreq/scaling_cur_freq"
        )) {
            if let Ok(v) = t.trim().parse::<u64>() {
                suma += v;
                n += 1;
            }
        }
    }
    if let Some(media) = suma.checked_div(n) {
        s.cpu_mhz = media as f32 / 1000.0;
    }

    // throttling (contadores acumulados)
    let mut thr = 0u64;
    for i in 0..n_cpus() {
        thr += leer_u64(&format!(
            "/sys/devices/system/cpu/cpu{i}/thermal_throttle/core_throttle_count"
        ));
    }
    s.throttle = thr;

    // ── memoria ────────────────────────────────────────────────────────
    let m = parse_meminfo(&fs::read_to_string("/proc/meminfo").unwrap_or_default());
    if m.total_gib > 0.0 {
        s.ram_total_gib = m.total_gib;
        s.ram_used_gib = (m.total_gib - m.available_gib).max(0.0);
        s.ram_cached_gib = m.cached_gib;
        s.ram_dirty_mib = m.dirty_mib;
        s.swap_used_gib = (m.swap_total_gib - m.swap_free_gib).max(0.0);
    }

    // zram (mem_used_total en bytes)
    if let Ok(t) = fs::read_to_string("/sys/block/zram0/mm_stat") {
        if let Some(v) = t
            .split_whitespace()
            .nth(2)
            .and_then(|x| x.parse::<u64>().ok())
        {
            s.zram_used_gib = v as f32 / 1073741824.0;
        }
    }

    s.cache = cache_estatica().to_vec();

    s.load1 = fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|l| l.split_whitespace().next().and_then(|x| x.parse().ok()))
        .unwrap_or(0.0);

    // ── PSI ────────────────────────────────────────────────────────────
    s.psi_ok = std::path::Path::new("/proc/pressure/cpu").exists();
    s.psi_cpu = psi("cpu");
    s.psi_mem = psi("memory");
    s.psi_io = psi("io");

    // ── red: una entrada por interfaz activa (wifi y cable a la vez) ────
    s.ifaces = leer_redes(p, dt, iface);
    if s.ifaces.is_empty() {
        // Sin `ip` o sin ninguna interfaz con IP: al menos se mide la de la
        // ruta por defecto por sysfs, sin direccion.
        let base = format!("/sys/class/net/{iface}/statistics");
        let rx = leer_u64(&format!("{base}/rx_bytes"));
        let tx = leer_u64(&format!("{base}/tx_bytes"));
        let (rx_mbs, tx_mbs) = tasas(p, iface, rx, tx, dt);
        s.ifaces.push(IfaceNet {
            nombre: iface.to_string(),
            tipo: tipo_de(iface),
            ipv4: String::new(),
            rx_mbs,
            tx_mbs,
            mbit: leer_u64(&format!("/sys/class/net/{iface}/speed")) as u32,
            up: leer_u64(&format!("/sys/class/net/{iface}/carrier")) == 1,
            por_defecto: true,
        });
    }
    // Totales: es lo que dibuja la grafica del panel (la suma de lo activo).
    s.net_rx_mbs = s.ifaces.iter().map(|i| i.rx_mbs).sum();
    s.net_tx_mbs = s.ifaces.iter().map(|i| i.tx_mbs).sum();
    let principal = s
        .ifaces
        .iter()
        .find(|i| i.por_defecto)
        .or_else(|| s.ifaces.first());
    if let Some(pr) = principal {
        let base = format!("/sys/class/net/{}/statistics", pr.nombre);
        s.net_err =
            leer_u64(&format!("{base}/rx_errors")) + leer_u64(&format!("{base}/rx_dropped"));
        s.net_mbit = pr.mbit;
        s.net_iface = pr.nombre.clone();
        s.net_up = pr.up;
    }

    // ── disco: Mbps, IOPS y latencia media ─────────────────────────────
    if let Ok(ds) = fs::read_to_string("/proc/diskstats") {
        for l in ds.lines() {
            let c: Vec<&str> = l.split_whitespace().collect();
            if c.len() > 12 && c[2] == disco {
                let r: u64 = c[5].parse().unwrap_or(0);
                let w: u64 = c[9].parse().unwrap_or(0);
                let ios: u64 = c[3].parse::<u64>().unwrap_or(0) + c[7].parse::<u64>().unwrap_or(0);
                let ms: u64 = c[12].parse().unwrap_or(0);
                if dt > 0.05 {
                    s.disk_r_mbs = r.saturating_sub(p.disk_r) as f32 * 512.0 / dt / 1e6;
                    s.disk_w_mbs = w.saturating_sub(p.disk_w) as f32 * 512.0 / dt / 1e6;
                    let dios = ios.saturating_sub(p.disk_ios);
                    s.disk_iops = dios as f32 / dt;
                    if dios > 0 {
                        s.disk_lat_ms = ms.saturating_sub(p.disk_ms) as f32 / dios as f32;
                    }
                }
                p.disk_r = r;
                p.disk_w = w;
                p.disk_ios = ios;
                p.disk_ms = ms;
                break;
            }
        }
    }

    // ── temperaturas, potencia, clocks ─────────────────────────────────
    if let Ok(dir) = fs::read_dir("/sys/class/hwmon") {
        for e in dir.flatten() {
            let b = e.path();
            let name = fs::read_to_string(b.join("name")).unwrap_or_default();
            match name.trim() {
                "k10temp" | "zenpower" => {
                    if let Some(t) = leer_mili(&b.join("temp1_input")) {
                        s.cpu_temp_c = t;
                        s.cpu_temp_ok = true;
                    }
                }
                "amdgpu" => {
                    if let Some(t) = leer_mili(&b.join("temp1_input")) {
                        s.gpu_temp_c = t;
                        s.gpu_temp_ok = true;
                    }
                    if let Some(w) = leer_micro(&b.join("power1_average")) {
                        s.gpu_w = w;
                        s.gpu_power_ok = true;
                    }
                    if let Some(f) = leer_u64_op(&b.join("freq1_input")) {
                        s.gpu_mhz = f as f32 / 1e6;
                        s.gpu_mhz_ok = true;
                    }
                }
                _ => {}
            }
        }
    }
    // La tarjeta del iGPU se busca por vendor AMD, no por `card1`: al cargar
    // el driver NVIDIA la numeración DRM puede cambiar y el panel se quedaba
    // en un 0 % mudo.
    if let Some(tarjeta) = tarjeta_igpu() {
        if let Some(b) = leer_u64_op(
            &std::path::Path::new("/sys/class/drm")
                .join(&tarjeta)
                .join("device/gpu_busy_percent"),
        ) {
            s.gpu_busy = b as f32;
            s.gpu_busy_ok = true;
        }
    }

    // RAPL (root)
    if let Ok(txt) = fs::read_to_string("/sys/class/powercap/intel-rapl:0/energy_uj") {
        s.pkg_w_ok = true;
        if let Ok(e) = txt.trim().parse::<u64>() {
            if let Some((pe, pt)) = p.energy {
                let d = ahora.duration_since(pt).as_secs_f32();
                if d > 0.05 && e >= pe {
                    s.pkg_w = (e - pe) as f32 / 1e6 / d;
                }
            }
            p.energy = Some((e, ahora));
        }
    }

    // GTT y VRAM del iGPU
    let mut gtt = 0u64;
    let mut vram = 0u64;
    if let Ok(dir) = fs::read_dir("/sys/class/drm") {
        for e in dir.flatten() {
            let d = e.path().join("device");
            gtt = gtt.max(leer_u64(&d.join("mem_info_gtt_used").to_string_lossy()));
            vram = vram.max(leer_u64(&d.join("mem_info_vram_used").to_string_lossy()));
        }
    }
    s.gtt_gib = gtt as f32 / 1073741824.0;
    s.vram_gib = vram as f32 / 1073741824.0;

    p.t = Some(ahora);
    s
}

// ── geometria de cache (estatica) ────────────────────────────────────────

/// Tamano de cache de sysfs (`48K`, `1024K`, `32M`) en KiB.
pub fn kib_de(size: &str) -> Option<u32> {
    let s = size.trim();
    let (num, mult) = match s.chars().last()? {
        'K' | 'k' => (&s[..s.len() - 1], 1),
        'M' | 'm' => (&s[..s.len() - 1], 1024),
        _ => return None,
    };
    num.trim().parse::<u32>().ok().map(|v| v * mult)
}

fn tipo_abreviado(tipo: &str) -> String {
    match tipo.trim() {
        "Data" => "d".to_string(),
        "Instruction" => "i".to_string(),
        _ => "u".to_string(),
    }
}

fn orden_tipo(t: &str) -> u8 {
    match t {
        "d" => 0,
        "i" => 1,
        _ => 2,
    }
}

/// Agrupa las entradas `(nivel, tipo, tamano, id)` de sysfs en niveles.
///
/// sysfs repite una entrada por instancia fisica (la L3 de este Zen aparece
/// dos veces, una por CCX); aqui se cuenta en `instancias` en vez de duplicar
/// el nivel.
pub fn parsear_cache(entradas: &[(u8, String, String, u32)]) -> Vec<CacheNivel> {
    let mut salida: Vec<CacheNivel> = Vec::new();
    for (nivel, tipo, size, _id) in entradas {
        let Some(kib) = kib_de(size) else {
            continue;
        };
        let t = tipo_abreviado(tipo);
        match salida.iter_mut().find(|c| c.nivel == *nivel && c.tipo == t) {
            Some(c) => c.instancias = c.instancias.saturating_add(1),
            None => salida.push(CacheNivel {
                nivel: *nivel,
                tipo: t,
                kib,
                instancias: 1,
            }),
        }
    }
    salida.sort_by_key(|c| (c.nivel, orden_tipo(&c.tipo)));
    salida
}

fn leer_cache() -> Vec<CacheNivel> {
    use std::collections::BTreeSet;
    // Ni el fichero `id` (se repite entre niveles) ni la ruta real del
    // directorio sirven para identificar una cache fisica: cada CPU tiene su
    // propio indexN. La identidad es `shared_cpu_list`, que comparten
    // exactamente los hilos/nucleos que usan esa cache (en la L3, un CCX).
    // `shared_cpu_list` identifica el grupo que comparte la cache, pero la L1,
    // la L2 y la L3 del mismo nucleo tienen la misma lista: el nivel y el tipo
    // entran en la clave.
    let mut vistos: BTreeSet<(u8, String, String)> = BTreeSet::new();
    let mut entradas: Vec<(u8, String, String, u32)> = Vec::new();
    let Ok(dir) = fs::read_dir("/sys/devices/system/cpu") else {
        return Vec::new();
    };
    for e in dir.flatten() {
        let nombre = e.file_name();
        let Some(resto) = nombre
            .to_string_lossy()
            .strip_prefix("cpu")
            .map(str::to_string)
        else {
            continue;
        };
        if resto.parse::<u32>().is_err() {
            continue;
        }
        let Ok(caches) = fs::read_dir(e.path().join("cache")) else {
            continue;
        };
        for c in caches.flatten() {
            let b = c.path();
            let nivel = leer_u64_op(&b.join("level")).unwrap_or(0) as u8;
            let Ok(cpu_lista) = fs::read_to_string(b.join("shared_cpu_list")) else {
                continue;
            };
            let tipo = fs::read_to_string(b.join("type")).unwrap_or_default();
            let clave = (nivel, tipo.trim().to_string(), cpu_lista.trim().to_string());
            if nivel == 0 || !vistos.insert(clave) {
                continue;
            }
            let id = leer_u64_op(&b.join("id")).unwrap_or(0) as u32;
            entradas.push((
                nivel,
                tipo,
                fs::read_to_string(b.join("size")).unwrap_or_default(),
                id,
            ));
        }
    }
    parsear_cache(&entradas)
}

fn cache_estatica() -> &'static [CacheNivel] {
    static CACHE: std::sync::OnceLock<Vec<CacheNivel>> = std::sync::OnceLock::new();
    CACHE.get_or_init(leer_cache)
}

/// Sizes en MiB para el texto (`32M`); por debajo de 1 MiB, en KiB (`48K`).
pub fn tamano_texto(kib: u32) -> String {
    if kib >= 1024 {
        format!("{}M", kib / 1024)
    } else {
        format!("{kib}K")
    }
}

/// Linea compacta para el panel: `L1 48K+32K · L2 1M · L3 32M×2`.
pub fn texto_cache(c: &[CacheNivel]) -> String {
    let mut partes: Vec<String> = Vec::new();
    let mut nivel = 0u8;
    let mut tamanos: Vec<String> = Vec::new();
    let mut instancias = 1u32;
    let volcar = |nivel: u8, tamanos: &[String], instancias: u32, dst: &mut Vec<String>| {
        if nivel == 0 || tamanos.is_empty() {
            return;
        }
        let mut s = format!("L{nivel} {}", tamanos.join("+"));
        // Solo la L3 se parte en varios trozos fisicos que importan (CCX);
        // la L1/L2 es por nucleo y decir ×16 no aporta nada en una linea.
        if instancias > 1 && nivel >= 3 {
            s.push_str(&format!("×{instancias}"));
        }
        dst.push(s);
    };
    for c in c {
        if c.nivel != nivel && nivel != 0 {
            volcar(nivel, &tamanos, instancias, &mut partes);
            tamanos.clear();
            instancias = 1;
        }
        nivel = c.nivel;
        tamanos.push(tamano_texto(c.kib));
        instancias = instancias.max(c.instancias);
    }
    volcar(nivel, &tamanos, instancias, &mut partes);
    partes.join(" · ")
}

/// `wifi` si el driver expone `/sys/class/net/<if>/wireless`; si no, `eth`.
fn tipo_de(nombre: &str) -> String {
    if std::path::Path::new(&format!("/sys/class/net/{nombre}/wireless")).exists() {
        "wifi".to_string()
    } else {
        "eth".to_string()
    }
}

/// Tasas de una interfaz en MB/s (decimal) a partir de los contadores.
fn tasas(p: &mut Prev, nombre: &str, rx: u64, tx: u64, dt: f32) -> (f32, f32) {
    let anterior = p.redes.insert(nombre.to_string(), (rx, tx));
    match anterior {
        // La primera lectura no tiene contra que comparar: 0 y en el siguiente
        // ciclo ya hay tasa real (no se inventa un pico).
        Some((prx, ptx)) if dt > 0.05 => (
            rx.saturating_sub(prx) as f32 / dt / 1e6,
            tx.saturating_sub(ptx) as f32 / dt / 1e6,
        ),
        _ => (0.0, 0.0),
    }
}

/// Una interfaz segun `ip -j addr show`.
#[derive(Debug, Clone, PartialEq)]
pub struct IfaceIp {
    pub nombre: String,
    pub ipv4: String,
    pub operativa: bool,
}

/// Convierte la salida JSON de `ip -j -4 addr show` en interfaces.
///
/// Interesa una sola direccion IPv4 por interfaz (la principal). Se descarta
/// `lo` y cualquier interfaz sin `addr_info.inet`.
pub fn parsear_ip_json(txt: &str) -> Vec<IfaceIp> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(txt) else {
        return Vec::new();
    };
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    let mut salida = Vec::new();
    for it in arr {
        let Some(nombre) = it.get("ifname").and_then(|x| x.as_str()) else {
            continue;
        };
        if nombre == "lo" {
            continue;
        }
        let operativa = it
            .get("operstate")
            .and_then(|x| x.as_str())
            .is_some_and(|s| s == "UP");
        let ipv4 = it
            .get("addr_info")
            .and_then(|x| x.as_array())
            .and_then(|dirs| {
                dirs.iter().find_map(|d| {
                    let inet = d.get("family").and_then(|f| f.as_str()) == Some("inet");
                    inet.then(|| d.get("local").and_then(|l| l.as_str()).unwrap_or(""))
                        .filter(|s| !s.is_empty())
                })
            })
            .unwrap_or("")
            .to_string();
        if ipv4.is_empty() {
            continue;
        }
        salida.push(IfaceIp {
            nombre: nombre.to_string(),
            ipv4,
            operativa,
        });
    }
    salida
}

/// Interfaces con IPv4 y portadora, con su tasa y su IP.
fn leer_redes(p: &mut Prev, dt: f32, por_defecto: &str) -> Vec<IfaceNet> {
    let Some(out) = proc::ejecutar("ip", &["-j", "-4", "addr", "show"], Duration::from_secs(2))
    else {
        return Vec::new();
    };
    if !out.ok {
        return Vec::new();
    }
    let mut redes: Vec<IfaceNet> = Vec::new();
    for c in parsear_ip_json(&out.stdout) {
        let base = format!("/sys/class/net/{}", c.nombre);
        let carrier = leer_u64(&format!("{base}/carrier")) == 1;
        // Sin portadora no esta en uso: no se lista (un cable desconectado no
        // es trafico cero, es ausencia).
        if !carrier && !c.operativa {
            continue;
        }
        let stats = format!("{base}/statistics");
        let rx = leer_u64(&format!("{stats}/rx_bytes"));
        let tx = leer_u64(&format!("{stats}/tx_bytes"));
        let (rx_mbs, tx_mbs) = tasas(p, &c.nombre, rx, tx, dt);
        redes.push(IfaceNet {
            tipo: tipo_de(&c.nombre),
            nombre: c.nombre.clone(),
            ipv4: c.ipv4,
            rx_mbs,
            tx_mbs,
            mbit: leer_u64(&format!("{base}/speed")) as u32,
            up: true,
            por_defecto: c.nombre == por_defecto,
        });
    }
    // La de la ruta por defecto, primero: es la que sale a internet.
    redes.sort_by(|a, b| {
        b.por_defecto
            .cmp(&a.por_defecto)
            .then(a.nombre.cmp(&b.nombre))
    });
    redes
}

/// Tarjeta DRM del iGPU AMD, sin clavar `card1`: se busca por `vendor` para
/// sobrevivir a una renumeración de tarjetas (p. ej. al cargar NVIDIA).
fn tarjeta_igpu() -> Option<String> {
    let dir = fs::read_dir("/sys/class/drm").ok()?;
    for e in dir.flatten() {
        let nombre = e.file_name().to_string_lossy().to_string();
        if !nombre.starts_with("card") || nombre.contains('-') {
            continue;
        }
        let dev = e.path().join("device");
        let vendor = fs::read_to_string(dev.join("vendor")).unwrap_or_default();
        if vendor.trim().eq_ignore_ascii_case("0x1002") && dev.join("gpu_busy_percent").exists() {
            return Some(nombre);
        }
    }
    None
}

/// Número de CPUs del sistema, leído de `/sys/devices/system/cpu/online`.
///
/// Los bucles de cpufreq y throttling estaban fijos a 32: en un equipo con más
/// hilos se ignoraban los últimos y en uno con menos se leían ficheros de menos
/// sin avisar. Si `online` no existe se cuentan los directorios `cpuN`.
pub fn n_cpus() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        if let Ok(txt) = fs::read_to_string("/sys/devices/system/cpu/online") {
            if let Some(n) = cpus_de(&txt) {
                return n;
            }
        }
        fs::read_dir("/sys/devices/system/cpu")
            .ok()
            .map(|d| {
                d.flatten()
                    .filter(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .strip_prefix("cpu")
                            .map(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()))
                            .unwrap_or(false)
                    })
                    .count()
            })
            .filter(|n| *n > 0)
            .unwrap_or(32)
    })
}

/// Cuenta CPUs de una lista del kernel (`0-31`, `0-7,16-23`).
pub fn cpus_de(txt: &str) -> Option<usize> {
    let t = txt.trim();
    if t.is_empty() {
        return None;
    }
    let mut total = 0usize;
    for parte in t.split(',') {
        match parte.split_once('-') {
            Some((a, b)) => {
                let a: usize = a.trim().parse().ok()?;
                let b: usize = b.trim().parse().ok()?;
                if b < a {
                    return None;
                }
                total = total.checked_add(b - a + 1)?;
            }
            None => {
                parte.trim().parse::<usize>().ok()?;
                total = total.checked_add(1)?;
            }
        }
    }
    Some(total)
}

fn psi(recurso: &str) -> f32 {
    let txt = fs::read_to_string(format!("/proc/pressure/{recurso}")).unwrap_or_default();
    for l in txt.lines() {
        if l.starts_with("some ") {
            for campo in l.split_whitespace() {
                if let Some(v) = campo.strip_prefix("avg10=") {
                    return v.parse().unwrap_or(0.0);
                }
            }
        }
    }
    0.0
}

fn leer_u64(p: &str) -> u64 {
    fs::read_to_string(p)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0)
}

fn leer_u64_op(p: &std::path::Path) -> Option<u64> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

fn campo_kb(linea: &str) -> f32 {
    linea
        .split_whitespace()
        .nth(1)
        .and_then(|x| x.parse().ok())
        .unwrap_or(0.0)
}

fn leer_mili(p: &std::path::Path) -> Option<f32> {
    fs::read_to_string(p)
        .ok()?
        .trim()
        .parse::<f32>()
        .ok()
        .map(|v| v / 1000.0)
}

fn leer_micro(p: &std::path::Path) -> Option<f32> {
    fs::read_to_string(p)
        .ok()?
        .trim()
        .parse::<f32>()
        .ok()
        .map(|v| v / 1e6)
}

/// Interfaz que lleva la ruta por defecto, segun `/proc/net/route`.
///
/// Formato: `Iface Destination Gateway Flags RefCnt Use Metric Mask ...`. La
/// ruta por defecto es `Destination == 00000000` con `RTF_GATEWAY` (0x2).
pub fn iface_de_ruta(txt: &str) -> Option<String> {
    for linea in txt.lines().skip(1) {
        let c: Vec<&str> = linea.split_whitespace().collect();
        if c.len() < 4 {
            continue;
        }
        let flags = u32::from_str_radix(c[3], 16).unwrap_or(0);
        if c[1] == "00000000" && flags & 0x2 != 0 {
            return Some(c[0].to_string());
        }
    }
    None
}

fn interfaz_por_defecto() -> String {
    if let Ok(txt) = fs::read_to_string("/proc/net/route") {
        if let Some(i) = iface_de_ruta(&txt) {
            return i;
        }
    }
    "enp97s0".to_string()
}

/// Campos de `/proc/stat` que usa el panel. `total`/`idle` incluyen la linea
/// agregada `cpu` en la posicion 0 (por eso el uso medio salta `[1..]`).
#[derive(Debug, Default, PartialEq)]
pub struct CpuStat {
    pub total: Vec<u64>,
    pub idle: Vec<u64>,
    pub ctxt: u64,
    pub intr: u64,
    pub softirq: u64,
}

pub fn parse_cpu(stat: &str) -> CpuStat {
    let mut c = CpuStat::default();
    for line in stat.lines() {
        if line.starts_with("cpu") {
            let campos: Vec<u64> = line
                .split_whitespace()
                .skip(1)
                .filter_map(|x| x.parse().ok())
                .collect();
            if campos.len() < 4 {
                continue;
            }
            c.total.push(campos.iter().take(8).sum());
            c.idle.push(campos[3] + campos.get(4).copied().unwrap_or(0));
        } else if let Some(v) = line.strip_prefix("ctxt ") {
            c.ctxt = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("intr ") {
            c.intr = v
                .split_whitespace()
                .next()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("softirq ") {
            c.softirq = v
                .split_whitespace()
                .filter_map(|x| x.parse::<u64>().ok())
                .sum();
        }
    }
    c
}

/// Memoria de `/proc/meminfo` ya normalizada (GiB salvo `dirty_mib`).
#[derive(Debug, Default, PartialEq)]
pub struct MemInfo {
    pub total_gib: f32,
    pub available_gib: f32,
    pub cached_gib: f32,
    pub dirty_mib: f32,
    pub swap_total_gib: f32,
    pub swap_free_gib: f32,
}

pub fn parse_meminfo(txt: &str) -> MemInfo {
    let mut m = MemInfo::default();
    for l in txt.lines() {
        let kib = campo_kb(l);
        if l.starts_with("MemTotal:") {
            m.total_gib = kib / 1048576.0;
        } else if l.starts_with("MemAvailable:") {
            m.available_gib = kib / 1048576.0;
        } else if l.starts_with("Cached:") {
            m.cached_gib = kib / 1048576.0;
        } else if l.starts_with("Dirty:") {
            m.dirty_mib = kib / 1024.0;
        } else if l.starts_with("SwapTotal:") {
            m.swap_total_gib = kib / 1048576.0;
        } else if l.starts_with("SwapFree:") {
            m.swap_free_gib = kib / 1048576.0;
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const STAT: &str = "cpu  100 0 50 850 0 0 0 0 0 0\n\
cpu0 50 0 25 425 0 0 0 0 0 0\n\
cpu1 50 0 25 425 0 0 0 0 0 0\n\
intr 12345 0 0\n\
ctxt 6789\n\
softirq 100 50 50\n";

    #[test]
    fn parse_cpu_suma_y_separa_idle() {
        let c = parse_cpu(STAT);
        assert_eq!(c.total, vec![1000, 500, 500]);
        // idle + iowait (campos 4 y 5)
        assert_eq!(c.idle, vec![850, 425, 425]);
        assert_eq!(c.ctxt, 6789);
        assert_eq!(c.intr, 12345);
        assert_eq!(c.softirq, 200, "softirq suma todos los campos");
    }

    #[test]
    fn parse_cpu_ignora_lineas_rotas() {
        let c = parse_cpu("cpu 1 2\nbasura\n");
        assert!(c.total.is_empty(), "una linea cpu incompleta se descarta");
        assert_eq!(c.ctxt, 0);
    }

    const MEMINFO: &str = "MemTotal:       129450880 kB\n\
MemFree:          1048576 kB\n\
MemAvailable:   24746393 kB\n\
Cached:          8912896 kB\n\
SwapCached:            0 kB\n\
Dirty:               512 kB\n\
SwapTotal:        1048576 kB\n\
SwapFree:         1048576 kB\n";

    #[test]
    fn parse_meminfo_normaliza_gib_y_mib() {
        let m = parse_meminfo(MEMINFO);
        assert!((m.total_gib - 123.4541).abs() < 0.001, "{}", m.total_gib);
        assert!((m.available_gib - 23.6).abs() < 0.01);
        assert!((m.cached_gib - 8.5).abs() < 0.01);
        assert_eq!(m.dirty_mib, 0.5);
        assert_eq!(m.swap_total_gib, 1.0);
        assert_eq!(
            m.swap_free_gib, 1.0,
            "SwapFree no debe confundirse con SwapCached"
        );
    }

    #[test]
    fn meminfo_vacio_no_panica() {
        let m = parse_meminfo("");
        assert_eq!(m.total_gib, 0.0);
    }

    #[test]
    fn elige_la_interfaz_de_la_ruta_por_defecto() {
        // wlp99s0 lleva la ruta por defecto; enp97s0 no.
        let txt =
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
enp97s0\t0000A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n\
wlp99s0\t00000000\t01016564\t0003\t0\t0\t600\t00000000\t0\t0\t0\n";
        assert_eq!(iface_de_ruta(txt).as_deref(), Some("wlp99s0"));
    }

    #[test]
    fn sin_ruta_por_defecto_no_inventa_interfaz() {
        let txt = "Iface\tDestination\tGateway \tFlags\n\
enp97s0\t0000A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";
        assert_eq!(iface_de_ruta(txt), None);
        assert_eq!(iface_de_ruta(""), None);
    }

    #[test]
    fn cpus_de_entiende_las_listas_del_kernel() {
        assert_eq!(cpus_de("0-31"), Some(32));
        assert_eq!(cpus_de("0-7,16-23"), Some(16));
        assert_eq!(cpus_de("0-0"), Some(1));
        assert_eq!(cpus_de("3"), Some(1));
        assert_eq!(cpus_de(""), None);
        assert_eq!(cpus_de("7-3"), None);
        assert_eq!(cpus_de("0-x"), None);
        assert!(n_cpus() >= 1);
    }

    #[test]
    fn disco_raiz_reconoce_las_formas_del_kernel() {
        // nvme con particion: mount_point en el campo 5 (indice 4)
        let mi = "36 35 259:2 / / rw - btrfs /dev/nvme1n1p3 ro\n";
        assert_eq!(disco_raiz(mi), "nvme1n1");
        // subvol montado en la raiz real (este host): campo 4="/@", campo 5="/"
        let mi = "43 1 0:36 /@ / rw - btrfs /dev/nvme0n1p2 rw\n";
        assert_eq!(disco_raiz(mi), "nvme0n1");
        // scsi/virtio (forma corta: sin opciones opcionales, `-` en indice 5)
        let mi = "24 23 8:2 / / rw - ext4 /dev/sda2 rw\n";
        assert_eq!(disco_raiz(mi), "sda");
        let mi = "24 23 254:2 / / rw - ext4 /dev/vda1 rw\n";
        assert_eq!(disco_raiz(mi), "vda");
        // mmcblk
        let mi = "24 23 179:1 / / rw - ext4 /dev/mmcblk0p1 rw\n";
        assert_eq!(disco_raiz(mi), "mmcblk0");
        // LUKS (este host): la fuente es el mapper. En CI o sin el device abierto
        // no hay symlink ni slaves y se cae a DISCO de forma honesta.
        let mi = "43 1 0:36 /@ / rw shared:1 - btrfs /dev/mapper/cryptroot rw,ssd\n";
        let r = disco_raiz(mi);
        if Path::new("/dev/mapper/cryptroot").exists() {
            assert_eq!(
                r, "nvme0n1",
                "con el mapper real debe resolver el disco fisico"
            );
        } else {
            assert_eq!(r, DISCO);
        }
        // por uuid: el segmento final no tiene forma de particion → DISCO
        let mi = "24 23 259:2 / / rw - btrfs /dev/disk/by-uuid/8680 rw\n";
        assert_eq!(disco_raiz(mi), DISCO);
    }

    #[test]
    fn candidato_directo_no_destruye_discos_enteros() {
        // Particiones: se reducen al disco.
        assert_eq!(candidato_directo("nvme0n1p2").as_deref(), Some("nvme0n1"));
        assert_eq!(candidato_directo("mmcblk0p1").as_deref(), Some("mmcblk0"));
        assert_eq!(candidato_directo("sda3").as_deref(), Some("sda"));
        // Discos enteros: no se tocan (antes nvme0n1→nvme0n, md0→md, loop0→loop).
        assert_eq!(candidato_directo("nvme0n1"), None);
        assert_eq!(candidato_directo("md0"), None);
        assert_eq!(candidato_directo("loop0"), None);
        assert_eq!(candidato_directo("dm-0"), None);
        assert_eq!(candidato_directo("sdp1").as_deref(), Some("sdp"));
    }

    #[test]
    fn disco_raiz_sin_linea_de_root_no_inventa() {
        let mi = "36 35 259:2 /home /home rw - btrfs /dev/nvme1n1p3 rw\n";
        assert_eq!(disco_raiz(mi), DISCO);
        assert_eq!(disco_raiz(""), DISCO);
        assert_eq!(disco_raiz("basura sin separadores"), DISCO);
    }

    #[test]
    fn tamanos_de_cache_de_sysfs() {
        assert_eq!(kib_de("48K"), Some(48));
        assert_eq!(kib_de("1024K"), Some(1024));
        assert_eq!(kib_de("32M"), Some(32768));
        assert_eq!(kib_de(""), None);
        assert_eq!(kib_de("basura"), None);
    }

    #[test]
    fn geometria_real_de_este_zen() {
        // 16 nucleos (32 hilos): L1d/L1i/L2 por nucleo; L3 partida en 2 CCX.
        let mut e: Vec<(u8, String, String, u32)> = Vec::new();
        for _ in 0..16 {
            e.push((1, "Data".into(), "48K".into(), 0));
            e.push((1, "Instruction".into(), "32K".into(), 1));
            e.push((2, "Unified".into(), "1024K".into(), 2));
        }
        e.push((3, "Unified".into(), "32768K".into(), 3));
        e.push((3, "Unified".into(), "32768K".into(), 4));
        let c = parsear_cache(&e);
        assert_eq!(c.len(), 4);
        assert_eq!(c[0].tipo, "d");
        assert_eq!(c[0].instancias, 16);
        assert_eq!(
            c[1].tipo, "i",
            "las de datos van antes que las de instrucciones"
        );
        assert_eq!(c[2].nivel, 2);
        assert_eq!(c[3].nivel, 3);
        assert_eq!(c[3].instancias, 2);
        // El texto no ensena ×16 en L1/L2 (ruido), si ×2 en L3.
        assert_eq!(texto_cache(&c), "L1 48K+32K · L2 1M · L3 32M×2");
    }

    #[test]
    fn una_cache_sin_tamano_legible_se_ignora() {
        let e = vec![(1u8, "Data".to_string(), "???K".to_string(), 0u32)];
        assert!(parsear_cache(&e).is_empty());
        assert_eq!(texto_cache(&[]), "");
    }
    #[test]
    fn parsea_ip_json_con_wifi_y_cable() {
        // Recorte real de `ip -j -4 addr show` en esta maquina: lo, wifi con
        // IP, una ethernet sin direccion y otra caida.
        let txt = r#"[
          {"ifname":"lo","operstate":"UNKNOWN","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8}]},
          {"ifname":"wlp99s0","operstate":"UP","addr_info":[{"family":"inet","local":"100.65.120.58","prefixlen":16}]},
          {"ifname":"enp97s0","operstate":"DOWN","addr_info":[]},
          {"ifname":"enp98s0","operstate":"UP","addr_info":[{"family":"inet","local":"10.0.0.5","prefixlen":24}]}
        ]"#;
        let i = parsear_ip_json(txt);
        assert_eq!(i.len(), 2, "lo y las que no tienen IP no entran: {i:?}");
        assert_eq!(i[0].nombre, "wlp99s0");
        assert_eq!(i[0].ipv4, "100.65.120.58");
        assert!(i[0].operativa);
        assert_eq!(i[1].nombre, "enp98s0");
        assert_eq!(i[1].ipv4, "10.0.0.5");
        // El orden de salida es el del kernel; quien ordena es leer_redes.
        assert_eq!(parsear_ip_json("[]"), vec![]);
        assert_eq!(parsear_ip_json("no es json"), vec![]);
        assert_eq!(parsear_ip_json(""), Vec::new());
    }
}
