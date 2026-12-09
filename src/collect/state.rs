//! Colector de estado del stack: turno de noche, Event Store y recuperacion.
//!
//! Las rutas salen del store efectivo (`ORQUESTADOR_STORE_DIR` o
//! `$HOME/.local/share/orquestador`), igual que en el CLI del orquestador.

use crate::model::{Msg, StateSample};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Cache del último benchmem: `(ruta, mtime, (recall, mrr) si se pudo leer)`.
type BenchCache = (PathBuf, SystemTime, Option<(f32, f32)>);

/// Estado que sobrevive entre muestras: delta del Event Store y cache del
/// último benchmem (se reparsea solo si cambia su `mtime`).
#[derive(Default)]
pub struct Prev {
    events: Option<(u64, Instant)>,
    bench: Option<BenchCache>,
}

/// Tope de lectura del delta del Event Store en una muestra.
///
/// A 5 s son 800 KB/s sostenidos; por encima de eso el ritmo se subestima (el
/// tamaño total y el MB del log siguen siendo exactos). Antes eran 1 MB, que
/// se alcanzaba con rachas de 200 KB/s.
const MAX_DELTA: u64 = 4 * 1024 * 1024;

pub fn muestrear(prev: &mut Prev) -> StateSample {
    let mut s = StateSample::default();
    let store = crate::rutas::store_dir();
    let ruta_estado = store.join("noche/estado.json");
    let events = store.join("events.jsonl");
    let bench = store.join("bench");

    if let Ok(txt) = fs::read_to_string(&ruta_estado) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
            s.fase = v
                .get("fase")
                .and_then(|x| x.as_str())
                .unwrap_or("-")
                .to_string();
            s.hechos = v.get("hechos").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            s.total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        }
    }

    // eventos: tamano y ritmo (lineas nuevas reales en el delta)
    if let Ok(md) = fs::metadata(&events) {
        let bytes = md.len();
        s.events_mb = bytes as f32 / 1048576.0;
        let ahora = Instant::now();
        if let Some((prev_bytes, t)) = prev.events.as_ref() {
            let dt = ahora.duration_since(*t).as_secs_f32();
            if dt > 0.05 {
                s.events_s = lineas_nuevas(&events, *prev_bytes, bytes) as f32 / dt;
            }
        }
        prev.events = Some((bytes, ahora));
    }

    // ultima medicion de recuperacion (benchmem)
    let mut mejor: Option<(std::time::SystemTime, PathBuf)> = None;
    if let Ok(rd) = fs::read_dir(&bench) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if es_benchmem(&n) {
                if let Ok(md) = e.metadata() {
                    if let Ok(t) = md.modified() {
                        if mejor.as_ref().map(|(mt, _)| t > *mt).unwrap_or(true) {
                            mejor = Some((t, e.path()));
                        }
                    }
                }
            }
        }
    }
    if let Some((_, ruta)) = mejor {
        let mtime = fs::metadata(&ruta).ok().and_then(|m| m.modified().ok());
        let valor = match (&prev.bench, mtime) {
            (Some((r, t, v)), Some(t2)) if r == &ruta && *t == t2 => *v,
            _ => {
                let v = fs::read_to_string(&ruta)
                    .ok()
                    .and_then(|txt| mejor_metodo(&txt));
                if let Some(t) = mtime {
                    prev.bench = Some((ruta, t, v));
                }
                v
            }
        };
        if let Some((recall, mrr)) = valor {
            s.recall10 = recall;
            s.mrr = mrr;
            s.idx_ok = true;
        }
    } else {
        prev.bench = None;
    }

    if let Ok(up) = fs::read_to_string("/proc/uptime") {
        if let Some(seg) = up
            .split_whitespace()
            .next()
            .and_then(|x| x.parse::<f64>().ok())
            .map(|x| x as u64)
        {
            let d = seg / 86400;
            let h = (seg % 86400) / 3600;
            let m = (seg % 3600) / 60;
            s.uptime = if d > 0 {
                format!("{d}d {h:02}h {m:02}m")
            } else {
                format!("{h:02}h {m:02}m")
            };
        }
    }
    s
}

pub fn spawn(tx: Sender<Msg>, every: Duration) {
    thread::spawn(move || {
        let mut prev = Prev::default();
        loop {
            let t0 = Instant::now();
            let s = muestrear(&mut prev);
            if tx.send(Msg::State(Box::new(s))).is_err() {
                break;
            }
            let dt = t0.elapsed();
            if dt < every {
                thread::sleep(every - dt);
            }
        }
    });
}

/// Nombre de un snapshot de `benchmem`: `mem_<digitos>.json`.
///
/// Los ficheros de ablaciones o migracion tambien empiezan por `mem_`, pero no
/// traen `recall_10`; si se colaban, el panel ensenaba 0 % de recall.
pub fn es_benchmem(nombre: &str) -> bool {
    match nombre
        .strip_prefix("mem_")
        .and_then(|r| r.strip_suffix(".json"))
    {
        Some(resto) => !resto.is_empty() && resto.chars().all(|c| c.is_ascii_digit()),
        None => false,
    }
}

/// `(recall_10, mrr)` del metodo con mejor recall del snapshot.
pub fn mejor_metodo(json: &str) -> Option<(f32, f32)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let mut mejor: Option<(f32, f32)> = None;
    for m in v.get("metodos")?.as_array()? {
        let recall = match m.get("recall_10").and_then(|x| x.as_f64()) {
            Some(r) => r as f32,
            None => continue,
        };
        let mrr = m.get("mrr").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32;
        match mejor {
            Some((r, _)) if r >= recall => {}
            _ => mejor = Some((recall, mrr)),
        }
    }
    mejor
}

/// Cuenta los eventos nuevos entre dos offsets del Event Store.
///
/// Lee solo el delta (tope 1 MB) y cuenta `\n`: el invariante del store es un
/// evento por linea (`seq == indice de linea`). Antes se estimaba con una
/// constante de 250 B/evento, que se inventaba el ritmo. Si el fichero se trunca
/// o rota, devuelve 0.
fn lineas_nuevas(ruta: &std::path::Path, desde: u64, hasta: u64) -> u64 {
    if hasta <= desde {
        return 0;
    }
    let mut f = match fs::File::open(ruta) {
        Ok(f) => f,
        Err(_) => return 0,
    };
    if f.seek(SeekFrom::Start(desde)).is_err() {
        return 0;
    }
    let mut buf = Vec::new();
    let _ = f.take(MAX_DELTA).read_to_end(&mut buf);
    buf.iter().filter(|b| **b == b'\n').count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_los_snapshots_de_benchmem_cuentan() {
        assert!(es_benchmem("mem_202611080957.json"));
        assert!(!es_benchmem("mem_ablaciones_2026-10-24.json"));
        assert!(!es_benchmem("mem_antes_migracion.json"));
        assert!(!es_benchmem("mem_despues_migracion.json"));
        assert!(!es_benchmem("mem_metricas_2026-10-24.json"));
        assert!(!es_benchmem("mem_.json"));
        assert!(!es_benchmem("otra_cosa.json"));
    }

    #[test]
    fn toma_el_metodo_con_mas_recall_y_su_mrr() {
        let j = r#"{"metodos":[
            {"metodo":"hdc","recall_10":0.50,"mrr":0.30},
            {"metodo":"hibrido","recall_10":0.67,"mrr":0.545},
            {"metodo":"semantico","recall_10":0.40,"mrr":0.25}
        ]}"#;
        let (recall, mrr) = mejor_metodo(j).expect("hay metodos");
        assert!((recall - 0.67).abs() < 1e-6);
        assert!(
            (mrr - 0.545).abs() < 1e-6,
            "el mrr debe ser del mismo metodo"
        );
    }

    #[test]
    fn snapshot_sin_metricas_no_inventa() {
        assert_eq!(mejor_metodo("{}"), None);
        assert_eq!(mejor_metodo(r#"{"metodos":[]}"#), None);
        assert_eq!(mejor_metodo(r#"{"metodos":[{"metodo":"x"}]}"#), None);
        assert_eq!(mejor_metodo("no json"), None);
    }

    #[test]
    fn cuenta_lineas_nuevas_del_event_store() {
        let dir = std::env::temp_dir().join(format!("nexo-ev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let ruta = dir.join("events.jsonl");
        std::fs::write(&ruta, "{\"seq\":0}\n{\"seq\":1}\n{\"seq\":2}\n").expect("escribe");
        let total = std::fs::metadata(&ruta).expect("metadata").len();

        assert_eq!(lineas_nuevas(&ruta, 0, total), 3);
        let tras_primera = 10; // "{\"seq\":0}\n"
        assert_eq!(lineas_nuevas(&ruta, tras_primera, total), 2);
        assert_eq!(
            lineas_nuevas(&ruta, total, total),
            0,
            "sin crecimiento no hay eventos"
        );
        assert_eq!(
            lineas_nuevas(std::path::Path::new("/no/existe"), 0, 100),
            0,
            "sin fichero, 0"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
