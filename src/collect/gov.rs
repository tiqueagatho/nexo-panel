//! Colector de gobernanza: HITL pendientes y Brier del ledger de decisiones.
//!
//! El directorio se resuelve como el resto del stack (`ORQUESTADOR_STORE_DIR`
//! o `$HOME/.local/share/orquestador`), no con una ruta fija.

use crate::model::{GovSample, Msg};
use std::fs;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Muestras minimas para que el Brier signifique algo. Con una sola decision un
/// “0.02” parece una calibracion excelente cuando solo es un dato.
pub const BRIER_MIN_MUESTRAS: u32 = 20;

/// Cache del ledger: `(mtime, tamaño, pares)`.
type LedgerCache = (SystemTime, u64, Vec<(f64, bool)>);

/// Cache del ledger: se relee solo si cambia el `mtime` o el tamaño.
///
/// Antes se parseaba el fichero entero cada 5 s aunque no hubiera cambiado; un
/// ledger de miles de decisiones costaba CPU sin cambiar un solo número.
#[derive(Default)]
pub struct CacheLedger {
    clave: Option<LedgerCache>,
}

/// Pares `(confianza, acierto)` de las decisiones verificadas de un JSONL.
pub fn pares_de(txt: &str) -> Vec<(f64, bool)> {
    let mut pares = Vec::new();
    for linea in txt.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = match serde_json::from_str(linea) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let estado = v.get("estado").and_then(|x| x.as_str()).unwrap_or("");
        if estado != "verificada" {
            continue;
        }
        let conf = v.get("confianza").and_then(|x| x.as_f64());
        let ok = v.get("veredicto").and_then(|x| x.as_bool());
        if let (Some(c), Some(o)) = (conf, ok) {
            pares.push((c, o));
        }
    }
    pares
}

/// Brier score sobre pares `(confianza, acierto)`.
///
/// Devuelve `(brier, n)`. Con `n == 0` el score no significa nada: el llamante
/// debe enseñar el numero de decisiones junto al valor (con una sola decision
/// un Brier “bueno” es ruido, no calibracion).
pub fn brier(pares: impl Iterator<Item = (f64, bool)>) -> (f32, u32) {
    let mut suma = 0.0f64;
    let mut n = 0u32;
    for (confianza, acierto) in pares {
        let y = if acierto { 1.0 } else { 0.0 };
        suma += (confianza - y).powi(2);
        n += 1;
    }
    let valor = if n > 0 { (suma / n as f64) as f32 } else { 0.0 };
    (valor, n)
}

pub fn muestrear() -> GovSample {
    muestrear_con(&mut CacheLedger::default())
}

pub fn muestrear_con(cache: &mut CacheLedger) -> GovSample {
    let mut s = GovSample::default();
    let store = crate::rutas::store_dir();

    if let Ok(dir) = fs::read_dir(store.join("hitl/pendientes")) {
        // Solo ficheros: un subdirectorio (.git, tmp) no es una aprobación.
        s.hitl_pendientes = dir.flatten().filter(|e| e.path().is_file()).count() as u32;
    }

    let ruta = store.join("decisiones.jsonl");
    let clave = fs::metadata(&ruta)
        .ok()
        .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
    match clave {
        Some(clave) => {
            let vigente = matches!(
                &cache.clave,
                Some((t, l, _)) if *t == clave.0 && *l == clave.1
            );
            if !vigente {
                match fs::read_to_string(&ruta) {
                    Ok(txt) => cache.clave = Some((clave.0, clave.1, pares_de(&txt))),
                    Err(_) => cache.clave = None,
                }
            }
            if let Some((_, _, pares)) = &cache.clave {
                let (valor, n) = brier(pares.iter().copied());
                s.decisiones_verificadas = n;
                s.brier = valor;
                s.brier_fiable = n >= BRIER_MIN_MUESTRAS;
            }
        }
        None => cache.clave = None,
    }
    s
}

pub fn spawn(tx: Sender<Msg>, every: Duration) {
    thread::spawn(move || {
        let mut cache = CacheLedger::default();
        loop {
            let t0 = Instant::now();
            if tx
                .send(Msg::Gov(Box::new(muestrear_con(&mut cache))))
                .is_err()
            {
                break;
            }
            let dt = t0.elapsed();
            if dt < every {
                thread::sleep(every - dt);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aprox(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn acierto_con_confianza_alta_puntua_bajo() {
        let (b, n) = brier([(0.85, true)].into_iter());
        assert_eq!(n, 1);
        assert!(aprox(b, 0.0225), "(0.85 - 1)^2 = 0.0225, salio {b}");
    }

    #[test]
    fn error_con_confianza_alta_puntua_alto() {
        let (b, n) = brier([(0.9, false), (0.1, false)].into_iter());
        assert_eq!(n, 2);
        // (0.81 + 0.01) / 2 = 0.41
        assert!(aprox(b, 0.41), "salio {b}");
    }

    #[test]
    fn sin_decisiones_no_inventa_calibracion() {
        let (b, n) = brier(std::iter::empty());
        assert_eq!(n, 0);
        assert_eq!(b, 0.0);
    }

    #[test]
    fn el_umbral_de_muestra_es_explicito() {
        // Con 1 decision el score no es fiable; con 20 o mas, si.
        let una = brier([(0.85, true)].into_iter());
        assert_eq!(una.1, 1);
        assert!(una.1 < BRIER_MIN_MUESTRAS, "1 < {BRIER_MIN_MUESTRAS}");

        let veinte: Vec<(f64, bool)> = (0..20).map(|_| (0.85, true)).collect();
        let (_, n) = brier(veinte.into_iter());
        assert_eq!(n, 20);
        assert!(n >= BRIER_MIN_MUESTRAS);
    }

    #[test]
    fn solo_cuentan_las_decisiones_verificadas() {
        let jsonl = concat!(
            r#"{"estado":"verificada","confianza":0.8,"veredicto":true}"#,
            "\n",
            r#"{"estado":"pendiente","confianza":0.9,"veredicto":false}"#,
            "\n",
            "no json\n",
            r#"{"estado":"verificada","confianza":0.6}"#,
            "\n",
        );
        assert_eq!(pares_de(jsonl), vec![(0.8, true)]);
    }
}
