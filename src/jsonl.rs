//! Volcado de snapshots a JSONL con rotacion horaria y retencion.
//!
//! Un fichero por hora (`panel-AAAAMMDDHH.jsonl`) evita que el historico crezca
//! sin limite y hace trivial buscar "que paso a las 03:00". La fecha se calcula
//! en UTC a partir del epoch, sin dependencias de fecha/hora.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Marca `AAAAMMDDHH` (UTC) de un instante epoch en segundos.
pub fn marca_horaria(secs: u64) -> String {
    let dias = (secs / 86400) as i64;
    let hora = (secs % 86400) / 3600;
    let (a, m, d) = civil_from_days(dias);
    format!("{a:04}{m:02}{d:02}{hora:02}")
}

/// Dias desde 1970-01-01 a (ano, mes, dia) del calendario civil.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn ahora_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Anexa una linea (JSON sin saltos) al fichero de la hora actual.
pub fn escribir(dir: &Path, json: &str) -> std::io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let ruta = dir.join(format!("panel-{}.jsonl", marca_horaria(ahora_secs())));
    let mut f = OpenOptions::new().create(true).append(true).open(&ruta)?;
    // Una sola escritura con O_APPEND: dos instancias no parten la línea.
    let mut linea = String::with_capacity(json.len() + 1);
    linea.push_str(json);
    linea.push('\n');
    f.write_all(linea.as_bytes())?;
    Ok(ruta)
}

/// Borra los `panel-*.jsonl` con mas de `dias` de antiguedad. Devuelve cuantos.
pub fn limpiar(dir: &Path, dias: u64) -> usize {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let limite = std::time::Duration::from_secs(dias.max(1) * 86_400);
    let mut borrados = 0;
    for e in rd.flatten() {
        let nombre = e.file_name().to_string_lossy().to_string();
        if !(nombre.starts_with("panel-") && nombre.ends_with(".jsonl")) {
            continue;
        }
        let viejo = e
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .map(|edad| edad > limite)
            .unwrap_or(false);
        if viejo && fs::remove_file(e.path()).is_ok() {
            borrados += 1;
        }
    }
    borrados
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marca_horaria_en_utc() {
        assert_eq!(marca_horaria(0), "1970010100");
        // 2026-11-08 09:06:48 UTC
        assert_eq!(marca_horaria(1_794_131_208), "2026110809");
        // fin de ano
        assert_eq!(marca_horaria(1_767_225_599), "2025123123");
    }

    #[test]
    fn escribe_y_acumula_lineas() {
        let dir = std::env::temp_dir().join(format!("nexo-jsonl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let a = escribir(&dir, "{\"a\":1}").expect("escribe");
        let b = escribir(&dir, "{\"a\":2}").expect("escribe");
        // Si la hora cambiara entre las dos escrituras serian dos ficheros; si
        // no, leer el mismo dos veces contaria el doble.
        let total = if a == b {
            fs::read_to_string(&a)
                .map(|t| t.lines().count())
                .unwrap_or(0)
        } else {
            [&a, &b]
                .iter()
                .map(|p| {
                    fs::read_to_string(p)
                        .map(|t| t.lines().count())
                        .unwrap_or(0)
                })
                .sum()
        };
        assert_eq!(total, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn limpiar_no_toca_ficheros_recientes() {
        let dir = std::env::temp_dir().join(format!("nexo-jsonl-limpieza-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ruta = escribir(&dir, "{}").expect("escribe");
        assert_eq!(limpiar(&dir, 7), 0, "un fichero de ahora no se borra");
        assert!(ruta.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
