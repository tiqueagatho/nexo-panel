//! Colector NVIDIA via `nvidia-smi --query-gpu`.
//!
//! Se evita NVML/FFI a proposito: el panel mantiene cinco dependencias. Si el
//! driver no esta cargado (`my.nvidia.enable = false`), no se lanza nada y se
//! publica el motivo; se reintenta cada minuto.

use crate::collect::en_path;
use crate::model::{GpuNvidia, Msg, NvidiaSample};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

/// Campos que se piden a `nvidia-smi` (el orden importa: `parsear_csv` los lee).
pub const CAMPOS: &str = "index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,power.limit,clocks.current.graphics,clocks.current.memory,fan.speed";

/// Motivo por el que no se puede consultar la GPU, si lo hay.
pub fn motivo() -> Option<String> {
    let driver = std::path::Path::new("/dev/nvidia0").exists()
        || std::path::Path::new("/proc/driver/nvidia/version").exists();
    if !driver {
        return Some("sin driver nvidia".to_string());
    }
    if !en_path("nvidia-smi") {
        return Some("sin nvidia-smi".to_string());
    }
    None
}

fn num(s: &str) -> Option<f32> {
    s.trim().parse().ok()
}

/// Convierte la salida CSV de `nvidia-smi` en GPUs. Ignora lineas vacias y
/// campos `[N/A]` (que quedan como `None`, no como 0).
pub fn parsear_csv(salida: &str) -> Vec<GpuNvidia> {
    salida
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(parsear_linea)
        .collect()
}

fn parsear_linea(linea: &str) -> Option<GpuNvidia> {
    let c: Vec<&str> = linea.split(',').map(str::trim).collect();
    if c.len() < 11 {
        return None;
    }
    Some(GpuNvidia {
        indice: c[0].parse().ok()?,
        nombre: c[1].to_string(),
        // Todo lo que puede venir `[N/A]` es `Option`: nunca un 0 falso.
        util_pct: num(c[2]),
        mem_used_mib: num(c[3]).unwrap_or(0.0),
        mem_total_mib: num(c[4]).unwrap_or(0.0),
        temp_c: num(c[5]),
        power_w: num(c[6]),
        power_limit_w: num(c[7]),
        clk_graphics_mhz: num(c[8]),
        clk_mem_mhz: num(c[9]),
        fan_pct: num(c[10]),
    })
}

/// Ejecuta `nvidia-smi` una vez. `Err` lleva el motivo legible.
/// Tiempo maximo de una llamada a `nvidia-smi`.
///
/// Con el driver sano tarda milisegundos. Si la GPU esta colgada
/// (`NV_ERR_RESET_REQUIRED`, Xid 154/175) `nvidia-smi` **no vuelve nunca**: sin
/// este limite el hilo del colector se quedaba bloqueado para siempre y el
/// panel no lo decia.
pub const LIMITE: Duration = Duration::from_secs(3);

/// Ejecuta el comando y devuelve su salida, matandolo si tarda mas de `limite`.
pub fn ejecutar(cmd: &mut Command, limite: Duration) -> Result<Output, String> {
    let mut hijo = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("no se pudo ejecutar: {e}"))?;
    let t0 = Instant::now();
    loop {
        match hijo.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if t0.elapsed() >= limite {
                    // `kill()` + `wait()` no sirve si el proceso esta en estado
                    // D (bloqueado en un ioctl del driver): SIGKILL queda
                    // pendiente y `wait()` colgaria al colector. Se mata y, si
                    // no muere en 300 ms, se recoge en un hilo aparte para no
                    // dejar un zombie por cada reintento.
                    let _ = hijo.kill();
                    let fin = Instant::now() + Duration::from_millis(300);
                    loop {
                        match hijo.try_wait() {
                            Ok(Some(_)) => break,
                            Ok(None) if Instant::now() < fin => {
                                thread::sleep(Duration::from_millis(50))
                            }
                            _ => {
                                thread::spawn(move || {
                                    let _ = hijo.wait();
                                });
                                break;
                            }
                        }
                    }
                    return Err(format!(
                        "sin respuesta en {}s (driver colgado?)",
                        limite.as_secs().max(1)
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("no se pudo esperar al proceso: {e}")),
        }
    }
    hijo.wait_with_output()
        .map_err(|e| format!("no se pudo leer la salida: {e}"))
}

pub fn consultar() -> Result<Vec<GpuNvidia>, String> {
    if let Some(m) = motivo() {
        return Err(m);
    }
    let consulta = format!("--query-gpu={CAMPOS}");
    let mut cmd = Command::new("nvidia-smi");
    cmd.args([consulta.as_str(), "--format=csv,noheader,nounits"]);
    let salida = ejecutar(&mut cmd, LIMITE).map_err(|e| format!("nvidia-smi: {e}"))?;
    if !salida.status.success() {
        let err = String::from_utf8_lossy(&salida.stderr);
        let primera = err.lines().next().unwrap_or("").trim().to_string();
        return Err(if primera.is_empty() {
            "nvidia-smi fallo".to_string()
        } else {
            format!("nvidia-smi: {primera}")
        });
    }
    let gpus = parsear_csv(&String::from_utf8_lossy(&salida.stdout));
    if gpus.is_empty() {
        return Err("nvidia-smi no devolvio GPUs".to_string());
    }
    Ok(gpus)
}

pub fn spawn(tx: Sender<Msg>, every: Duration) {
    thread::spawn(move || {
        let reintento = Duration::from_secs(60);
        let mut ultimo_fallo: Option<Instant> = None;
        let mut ultimo: Option<NvidiaSample> = None;
        loop {
            let ahora = Instant::now();
            let toca = match (&ultimo, ultimo_fallo) {
                (None, _) => true,
                (Some(s), _) if s.disponible => true,
                (Some(_), Some(t)) => ahora.duration_since(t) >= reintento,
                (Some(_), None) => true,
            };
            if toca {
                let muestra = match consultar() {
                    Ok(gpus) => NvidiaSample {
                        disponible: true,
                        motivo: String::new(),
                        gpus,
                    },
                    Err(m) => {
                        ultimo_fallo = Some(ahora);
                        NvidiaSample {
                            disponible: false,
                            motivo: m,
                            gpus: Vec::new(),
                        }
                    }
                };
                if tx.send(Msg::Nvidia(Box::new(muestra.clone()))).is_err() {
                    break;
                }
                ultimo = Some(muestra);
            }
            thread::sleep(every);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNA: &str =
        "0, NVIDIA GeForce RTX 5060 Ti, 45, 4096, 16311, 62, 92.34, 180.00, 2400, 7001, 40\n";

    #[test]
    fn parsea_una_gpu() {
        let g = parsear_csv(UNA);
        assert_eq!(g.len(), 1);
        let g = &g[0];
        assert_eq!(g.indice, 0);
        assert_eq!(g.nombre, "NVIDIA GeForce RTX 5060 Ti");
        assert_eq!(g.util_pct, Some(45.0));
        assert!((g.mem_total_mib - 16311.0).abs() < 1e-6);
        assert_eq!(g.power_w, Some(92.34));
        assert_eq!(g.fan_pct, Some(40.0));
        assert_eq!(g.temp_c, Some(62.0));
    }

    #[test]
    fn campos_no_soportados_son_none_no_cero() {
        let linea = "0, RTX, 10, 100, 8192, 40, [N/A], [N/A], 1000, 6000, [N/A]\n";
        let g = &parsear_csv(linea)[0];
        assert_eq!(g.power_w, None);
        assert_eq!(g.power_limit_w, None);
        assert_eq!(g.fan_pct, None);
        assert_eq!(g.util_pct, Some(10.0));
        assert_eq!(g.temp_c, Some(40.0), "este si venia");

        // GPU colgada (Xid 175): el driver responde `[N/A]` a casi todo.
        let colgada = "0, RTX, [N/A], 8299, 16311, [N/A], [N/A], [N/A], [N/A], [N/A], [N/A]\n";
        let g = &parsear_csv(colgada)[0];
        assert_eq!(g.util_pct, None);
        assert_eq!(g.temp_c, None);
        assert_eq!(g.clk_mem_mhz, None);
        assert_eq!(g.power_limit_w, None);
        assert_eq!(g.mem_used_mib, 8299.0, "lo que si dice, se dice");
    }

    #[test]
    fn varias_gpus_y_lineas_rotas() {
        let txt = format!("{UNA}1, RTX 4090, 5, 10, 24564, 35, 20, 450, 210, 10501, 30\nbasura\n");
        let g = parsear_csv(&txt);
        assert_eq!(g.len(), 2);
        assert_eq!(g[1].indice, 1);
        assert_eq!(parsear_csv("").len(), 0);
    }

    #[test]
    fn un_comando_que_no_vuelve_se_mata() {
        // `sleep 30` con limite de 200 ms: debe volver con error, no colgarse.
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let t0 = Instant::now();
        let r = ejecutar(&mut cmd, Duration::from_millis(200));
        assert!(r.is_err(), "deberia rendirse");
        assert!(
            t0.elapsed() < Duration::from_secs(3),
            "no puede esperar 30 s"
        );
        assert!(r.unwrap_err().contains("sin respuesta"));
    }

    #[test]
    fn un_comando_rapido_devuelve_su_salida() {
        let mut cmd = Command::new("printf");
        cmd.arg("hola");
        let out = ejecutar(&mut cmd, Duration::from_secs(5)).expect("printf responde");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "hola");
    }
}
