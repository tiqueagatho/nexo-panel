//! Top de procesos por memoria residente (estilo btop, pero solo RSS).

use crate::model::{Msg, ProcInfo};
use crate::proc;
use std::fs;
use std::sync::mpsc::Sender;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

/// Tamaño de página en bytes. `statm` cuenta páginas, no bytes: en x86 son
/// 4 KiB, pero aarch64 puede usar 16/64 KiB. Se pregunta una vez a `getconf`
/// y, si no está, se usa 4096 (nunca un RSS 4× menor en silencio).
fn tam_pagina() -> u64 {
    static PAGINA: OnceLock<u64> = OnceLock::new();
    *PAGINA.get_or_init(|| {
        proc::ejecutar("getconf", &["PAGESIZE"], Duration::from_secs(1))
            .filter(|s| s.ok)
            .and_then(|s| s.stdout.trim().parse().ok())
            .unwrap_or(4096)
    })
}

pub fn muestrear() -> Vec<ProcInfo> {
    let pagina = tam_pagina() as f32;
    let mut v: Vec<ProcInfo> = Vec::new();
    if let Ok(rd) = fs::read_dir("/proc") {
        for e in rd.flatten() {
            let nombre_dir = e.file_name().to_string_lossy().to_string();
            if !nombre_dir.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let pid: u32 = match nombre_dir.parse() {
                Ok(p) => p,
                Err(_) => continue,
            };
            let statm = match fs::read_to_string(format!("/proc/{pid}/statm")) {
                Ok(t) => t,
                Err(_) => continue,
            };
            let paginas: u64 = match statm.split_whitespace().nth(1).and_then(|x| x.parse().ok()) {
                Some(p) => p,
                None => continue,
            };
            let mb = paginas as f32 * pagina / 1048576.0;
            if mb < 40.0 {
                continue;
            }
            let nombre = fs::read_to_string(format!("/proc/{pid}/comm"))
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| "?".into());
            v.push(ProcInfo {
                pid,
                nombre,
                rss_mb: mb,
            });
        }
    }
    v.sort_by(|a, b| {
        b.rss_mb
            .partial_cmp(&a.rss_mb)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    v.truncate(12);
    v
}

pub fn spawn(tx: Sender<Msg>, every: Duration) {
    thread::spawn(move || loop {
        let p = muestrear();
        if tx.send(Msg::Procs(p)).is_err() {
            break;
        }
        thread::sleep(every);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_tamano_de_pagina_es_plausible() {
        let p = tam_pagina();
        assert!(p >= 4096 && p.is_power_of_two(), "pagina {p}");
    }

    #[test]
    fn el_top_no_inventa_procesos_pequenos() {
        // En cualquier host hay procesos, pero el filtro de 40 MB puede dejar
        // la lista vacía: lo que no puede es devolver entradas sin nombre.
        for p in muestrear() {
            assert!(p.rss_mb >= 40.0);
            assert!(!p.nombre.is_empty());
        }
    }
}
