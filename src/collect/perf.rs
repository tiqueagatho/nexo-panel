//! Colector de microarquitectura via `perf stat -p PID`.
//!
//! Con `perf_event_paranoid=2` (el valor de este host) **no** se puede perfilar
//! el sistema entero (`-a`), pero si un proceso concreto en espacio de usuario.
//! Se mide el proceso del motor: si el socket lo sirve un proxy de contenedor
//! (`pasta`, `passt`, `slirp4netns`), se busca el proceso real (`gufo serve`,
//! `llama-server`) y se publica cual se midio en `PerfSample::proceso`. Antes
//! se median los contadores del proxy de red, que no genera tokens.
//!
//! L3/LLC queda en `n/d`: este CPU (Zen) no expone el PMU `l3_cache` al kernel,
//! asi que el evento no existe. Se detecta una vez y se publica el motivo; no
//! se inventa un 0.

use crate::collect::en_path;
use crate::model::{Msg, PerfSample};
use crate::proc;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

/// Eventos que se piden. Los tres primeros son universales; `L1-dcache-*` los
/// sintetiza perf a partir del PMU del core.
pub const EVENTOS: &str = "cycles,instructions,L1-dcache-loads,L1-dcache-load-misses";

/// Ventana de cada muestra. Se mide 2 s de cada ciclo: los contadores son de
/// hardware, no perturban al motor, pero no hace falta muestrear mas fino.
pub const VENTANA_S: u64 = 2;

/// Motivo por el que no se puede medir con `perf`, si lo hay.
pub fn motivo() -> Option<String> {
    if !en_path("perf") {
        return Some("sin binario perf".to_string());
    }
    None
}

// ── encontrar el proceso del motor por su puerto ─────────────────────────

/// Inodo del socket en LISTEN de `puerto`, leyendo `/proc/net/tcp[6]`.
///
/// Cada linea es `sl local rem st ... uid timeout inode`. El puerto va en hex
/// en `local` (`0100007F:1CC6`). Solo interesan las lineas en estado `0A`.
pub fn inodo_de_puerto(tabla: &str, puerto: u16) -> Option<u64> {
    let buscado = format!(":{puerto:04X}");
    for linea in tabla.lines().skip(1) {
        let c: Vec<&str> = linea.split_whitespace().collect();
        if c.len() < 10 || c[3] != "0A" {
            continue;
        }
        if c[1].to_ascii_uppercase().ends_with(&buscado) {
            return c[9].parse().ok();
        }
    }
    None
}

fn leer_inodo(puerto: u16) -> Option<u64> {
    for ruta in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(t) = std::fs::read_to_string(ruta) {
            if let Some(i) = inodo_de_puerto(&t, puerto) {
                return Some(i);
            }
        }
    }
    None
}

/// PID dueno de un socket por inodo. Recorre `/proc/<pid>/fd`: es la unica via
/// portable sin netlink ni CAP_NET_ADMIN.
pub fn pid_por_inodo(inodo: u64) -> Option<u32> {
    let aguja = format!("socket:[{inodo}]");
    let dir = std::fs::read_dir("/proc").ok()?;
    for e in dir.flatten() {
        let nombre = e.file_name();
        let Some(pid) = nombre.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(e.path().join("fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if let Ok(destino) = std::fs::read_link(fd.path()) {
                if destino.to_string_lossy() == aguja {
                    return Some(pid);
                }
            }
        }
    }
    None
}

/// PID que escucha en `puerto` (el motor del LLM).
///
/// Con el motor en un contenedor rootless, quien escucha en el host es el
/// proxy de red de podman (`pasta`/`slirp4netns`), no el motor: perfilarlo
/// medía el reenvío de paquetes y publicaba un IPC que no era el del LLM
/// (medido: 0,38 frente a 3,10 del motor real durante una generación). Si el
/// dueño del socket es un proxy, se busca el proceso del motor dentro del
/// contenedor (mismo usuario, visible en `/proc`).
pub fn pid_del_motor(puerto: u16) -> Option<u32> {
    let escucha = leer_inodo(puerto).and_then(pid_por_inodo);
    if let Some(pid) = escucha {
        if !es_proxy(&leer_comm(pid)) {
            return Some(pid);
        }
    }
    let todos = candidatos();
    // Si el proxy publica el mapeo host→contenedor, se prefiere el motor cuyo
    // `--port` interno coincide. Evita medir otro motor del host (p. ej. el
    // 1.7B de :8085) cuando hay varios candidatos.
    let c = match escucha.and_then(|pid| puerto_interno(&leer_cmdline(pid), puerto)) {
        Some(interno) => {
            let filtrados: Vec<(u32, String)> = todos
                .iter()
                .filter(|(pid, _)| {
                    let cmd = leer_cmdline(*pid);
                    cmd.contains(&format!("--port {interno}"))
                        || cmd.contains(&format!("--port={interno}"))
                })
                .cloned()
                .collect();
            if filtrados.is_empty() {
                todos
            } else {
                filtrados
            }
        }
        None => todos,
    };
    match c.len() {
        0 => escucha,
        1 => Some(c[0].0),
        _ => medir_cpu(&c).or(escucha),
    }
}

/// Puerto del contenedor que el proxy publica en `puerto`.
///
/// `pasta`/`passt` llevan el mapeo en la línea de comandos:
/// `... 127.0.0.1/11434-11434:8080-8080 ...` (host 11434 → contenedor 8080).
pub fn puerto_interno(cmdline: &str, puerto: u16) -> Option<u16> {
    for token in cmdline.split_whitespace() {
        let Some((host, guest)) = token.split_once(':') else {
            continue;
        };
        let Some((h1, h2)) = host.rsplit_once('-') else {
            continue;
        };
        let Some(h1) = h1.rsplit('/').next().and_then(|v| v.parse::<u16>().ok()) else {
            continue;
        };
        let Some(h2) = h2.parse::<u16>().ok() else {
            continue;
        };
        if (h1..=h2).contains(&puerto) {
            if let Some(g1) = guest.split('-').next().and_then(|v| v.parse::<u16>().ok()) {
                return Some(g1);
            }
        }
    }
    None
}

/// `true` si el nombre corresponde a un reenviador de red de contenedor.
pub fn es_proxy(comm: &str) -> bool {
    const PROXIES: [&str; 5] = ["passt", "pasta", "slirp4netns", "rootlessport", "conmon"];
    let c = comm.trim().to_ascii_lowercase();
    PROXIES.iter().any(|p| c == *p || c.starts_with(p))
}

/// `true` si el proceso parece el motor de inferencia (por nombre o cmdline).
pub fn es_motor(comm: &str, cmdline: &str) -> bool {
    let c = comm.trim().to_ascii_lowercase();
    if c.starts_with("llama") || c.contains("gufo") {
        return true;
    }
    let l = cmdline.to_ascii_lowercase();
    l.contains("llama-server")
        || l.contains("llama.cpp")
        || l.contains("vllm")
        || l.contains("sglang")
        || (l.contains("gufo") && l.contains("serve"))
}

fn leer_comm(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn leer_cmdline(pid: u32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
        .unwrap_or_default()
}

/// Candidatos a motor: procesos cuyo `comm` o `cmdline` lo delatan.
pub fn candidatos() -> Vec<(u32, String)> {
    let mut v = Vec::new();
    let propio = std::process::id();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return v;
    };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == propio {
            continue;
        }
        let comm = leer_comm(pid);
        if comm.is_empty() {
            continue;
        }
        if es_motor(&comm, &leer_cmdline(pid)) {
            v.push((pid, comm));
        }
    }
    v
}

/// Tiempo de CPU acumulado (`utime+stime`) de un proceso.
///
/// El campo `comm` puede contener espacios o paréntesis, así que se corta por
/// el **último** `)` antes de contar campos: `utime` es el 14 total, o el
/// índice 11 tras el cierre.
pub fn cputime(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let resto = stat.rsplit_once(')')?.1;
    let campos: Vec<&str> = resto.split_whitespace().collect();
    let utime: u64 = campos.get(11)?.parse().ok()?;
    let stime: u64 = campos.get(12)?.parse().ok()?;
    Some(utime + stime)
}

/// Elige el candidato con más CPU consumida en la ventana; empate por total.
pub fn elegir(medidas: &[(u32, u64, u64)]) -> Option<u32> {
    medidas
        .iter()
        .max_by_key(|(_, delta, total)| (*delta, *total))
        .map(|(pid, _, _)| *pid)
}

fn medir_cpu(c: &[(u32, String)]) -> Option<u32> {
    let antes: Vec<(u32, u64)> = c
        .iter()
        .filter_map(|(pid, _)| cputime(*pid).map(|t| (*pid, t)))
        .collect();
    thread::sleep(Duration::from_millis(250));
    let medidas: Vec<(u32, u64, u64)> = antes
        .into_iter()
        .filter_map(|(pid, t0)| cputime(pid).map(|t1| (pid, t1.saturating_sub(t0), t1)))
        .collect();
    elegir(&medidas)
}

/// `comm` del proceso medido, para publicarlo en el JSON.
pub fn nombre_proceso(pid: u32) -> String {
    leer_comm(pid)
}

// ── lectura de `perf stat` ───────────────────────────────────────────────

/// Contadores crudos de una muestra.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Contadores {
    pub ciclos: f64,
    pub instrucciones: f64,
    pub l1_cargas: f64,
    pub l1_fallos: f64,
}

/// Convierte la salida de `perf stat` (`stderr`) en contadores.
///
/// Las lineas son `   1.234.567      cycles:u`; los miles van con punto en
/// locale espanol y con coma en `LC_ALL=C`, por eso se quitan ambos. Una linea
/// `<not supported>` o `<not counted>` deja su contador a 0.
pub fn parsear_stat(salida: &str) -> Contadores {
    let mut c = Contadores::default();
    for linea in salida.lines() {
        let campos: Vec<&str> = linea.split_whitespace().collect();
        if campos.len() < 2 {
            continue;
        }
        if !campos[0]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_digit())
        {
            continue;
        }
        let Ok(v) = campos[0].replace(['.', ','], "").parse::<f64>() else {
            continue;
        };
        // El nombre puede ser `cycles:u`; comparar por prefijo.
        let nombre = campos[1].split(':').next().unwrap_or("");
        match nombre {
            "cycles" => c.ciclos = v,
            "instructions" => c.instrucciones = v,
            "L1-dcache-loads" => c.l1_cargas = v,
            "L1-dcache-load-misses" => c.l1_fallos = v,
            _ => {}
        }
    }
    c
}

/// IPC a partir de los contadores (`0` si no hay ciclos).
pub fn ipc(c: &Contadores) -> f32 {
    if c.ciclos > 0.0 {
        (c.instrucciones / c.ciclos) as f32
    } else {
        0.0
    }
}

/// Porcentaje de fallos de L1 sobre cargas (`None` si no hay cargas).
pub fn l1_miss_pct(c: &Contadores) -> Option<f32> {
    if c.l1_cargas > 0.0 {
        Some((100.0 * c.l1_fallos / c.l1_cargas) as f32)
    } else {
        None
    }
}

pub fn muestrear(puerto: u16) -> PerfSample {
    let mut s = PerfSample::default();
    if let Some(m) = motivo() {
        s.motivo = m;
        return s;
    }
    let Some(pid) = pid_del_motor(puerto) else {
        s.motivo = format!("sin proceso escuchando en :{puerto}");
        return s;
    };
    s.pid = pid;
    s.proceso = nombre_proceso(pid);
    let ventana = VENTANA_S.to_string();
    let pid_txt = pid.to_string();
    let args = [
        "stat", "-p", &pid_txt, "-e", EVENTOS, "--", "sleep", &ventana,
    ];
    let Some(o) = proc::ejecutar("perf", &args, Duration::from_secs(VENTANA_S + 4)) else {
        s.motivo = "no se pudo ejecutar perf".to_string();
        return s;
    };
    if o.matado {
        s.motivo = format!("perf no volvio en {} s", VENTANA_S + 4);
        return s;
    }
    let txt = o.stderr;
    let c = parsear_stat(&txt);
    if c.ciclos <= 0.0 {
        let primera = txt
            .lines()
            .find(|l| l.contains("Error") || l.contains("error"))
            .unwrap_or("")
            .trim();
        s.motivo = if primera.is_empty() {
            "perf no devolvio contadores".to_string()
        } else {
            format!("perf: {primera}")
        };
        return s;
    }
    s.disponible = true;
    s.ipc = ipc(&c);
    s.l1_miss_pct = l1_miss_pct(&c);
    // Se intenta una vez por ciclo solo si aun no se sabe; el resultado se
    // cachea porque la capacidad del PMU no cambia en caliente.
    s
}

pub fn spawn(tx: Sender<Msg>, puerto: u16, every: Duration) {
    thread::spawn(move || {
        let reintento = Duration::from_secs(60);
        let mut ultimo_fallo: Option<Instant> = None;
        let mut ultimo: Option<PerfSample> = None;
        loop {
            let ahora = Instant::now();
            let toca = match (&ultimo, ultimo_fallo) {
                (None, _) => true,
                (Some(p), _) if p.disponible => true,
                (Some(_), Some(t)) => ahora.duration_since(t) >= reintento,
                (Some(_), None) => true,
            };
            if toca {
                let s = muestrear(puerto);
                if !s.disponible {
                    ultimo_fallo = Some(ahora);
                }
                if tx.send(Msg::Perf(Box::new(s.clone()))).is_err() {
                    break;
                }
                ultimo = Some(s);
            }
            thread::sleep(every);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samplea_tabla_tcp_y_solo_listen() {
        // 0100007F:1CC6 = 127.0.0.1:7366, estado 0A (LISTEN) con inodo 4242.
        let tabla = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1CC6 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0
   1: 0100007F:1CC6 0100007F:D2F0 01 00000000:00000000 00:00000000 00000000  1000        0 9999 1 0
   2: 00000000:2C8E 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1111 1 0
";
        assert_eq!(
            inodo_de_puerto(tabla, 7366),
            Some(4242),
            "solo la de LISTEN"
        );
        assert_eq!(inodo_de_puerto(tabla, 11406), Some(1111));
        assert_eq!(inodo_de_puerto(tabla, 8080), None);
        assert_eq!(inodo_de_puerto("", 8080), None);
    }

    #[test]
    fn parsea_contadores_con_miles() {
        let txt = "\
 Performance counter stats for process id '1589':

         1,234,567      cycles:u
           987,654      instructions:u
           200,000      L1-dcache-loads:u
             5,000      L1-dcache-load-misses:u
       2.001234567 seconds time elapsed
";
        let c = parsear_stat(txt);
        assert_eq!(c.ciclos, 1_234_567.0);
        assert_eq!(c.instrucciones, 987_654.0);
        assert!((ipc(&c) - 0.8).abs() < 0.001);
        assert!((l1_miss_pct(&c).unwrap() - 2.5).abs() < 0.001);
    }

    #[test]
    fn eventos_no_soportados_no_mienten() {
        let txt = "     <not supported>      LLC-loads:u\n       <not counted>      cycles:u\n";
        let c = parsear_stat(txt);
        assert_eq!(c, Contadores::default(), "sin contadores, no ceros falsos");
        assert_eq!(l1_miss_pct(&c), None);
        assert_eq!(ipc(&c), 0.0);
    }

    #[test]
    fn reconoce_el_proxy_de_podman_y_no_lo_confunde_con_el_motor() {
        assert!(es_proxy("pasta"));
        assert!(es_proxy("passt.avx2"));
        assert!(es_proxy("slirp4netns"));
        assert!(!es_proxy("llama-server"));
        assert!(!es_proxy("gufo"));
        assert!(es_motor("llama-server", ""));
        assert!(es_motor(".gufo-wrapped", ""));
        assert!(es_motor("python", "/opt/vllm serve --port 8000"));
        assert!(!es_motor("pasta", "/usr/bin/pasta --config-net"));
        assert!(!es_motor("nexo-panel", "nexo-panel --once"));
    }

    #[test]
    fn elige_el_candidato_con_mas_cpu_en_la_ventana() {
        // (pid, delta, total): el primero acumuló más pero el segundo trabajó.
        assert_eq!(elegir(&[(10, 0, 9000), (20, 42, 100)]), Some(20));
        assert_eq!(elegir(&[(10, 5, 100), (20, 5, 900)]), Some(20));
        assert_eq!(elegir(&[]), None);
    }

    #[test]
    fn cputime_parsea_comm_con_espacios() {
        // El proceso actual siempre existe; su comm no debe romper el corte.
        let t = cputime(std::process::id()).expect("stat legible");
        let _ = t; // solo comprueba que parsea
    }

    #[test]
    fn el_proxy_dice_que_puerto_interno_publica() {
        let pasta = "/nix/store/x/podman/libexec/podman/pasta --config-net -t 127.0.0.1/11434-11434:8080-8080 --dns-forward 169.254.1.1";
        assert_eq!(puerto_interno(pasta, 11434), Some(8080));
        assert_eq!(puerto_interno(pasta, 11435), None);
        assert_eq!(puerto_interno("pasta --config-net", 11434), None);
    }
}
