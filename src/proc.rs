//! Ejecutar procesos externos con tope de tiempo.
//!
//! Los colectores no pueden quedarse colgados esperando a `ip` (dos veces por
//! segundo) o a un binario que entra en estado D: si un comando no vuelve, se
//! mata y los hilos lectores terminan con las tuberías cerradas.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Salida de un proceso acotado por tiempo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Salida {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    /// `true` si hubo que matarlo por pasarse del tope.
    pub matado: bool,
}

/// Ejecuta `programa args` y devuelve su salida, matándolo si excede `tope`.
///
/// Devuelve `None` solo si el proceso no se pudo lanzar. Si se mata, `ok` es
/// `false` y `matado` lo explicita: el llamante decide entre `n/d` y un aviso.
pub fn ejecutar(programa: &str, args: &[&str], tope: Duration) -> Option<Salida> {
    let mut child = Command::new(programa)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    let mut so = child.stdout.take()?;
    let mut se = child.stderr.take()?;
    // Lectores propios: `wait_with_output` bloquearía hasta que el hijo muera.
    let (txo, rxo) = mpsc::channel();
    let (txe, rxe) = mpsc::channel();
    thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        let _ = txo.send(b);
    });
    thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        let _ = txe.send(b);
    });

    let t0 = Instant::now();
    let mut matado = false;
    let estado = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {}
            Err(_) => break None,
        }
        if t0.elapsed() >= tope {
            let _ = child.kill();
            matado = true;
            // SIGKILL suele recoger el proceso al instante; en estado D puede
            // tardar. No se bloquea al colector: un hilo reaper espera fuera.
            let limite = Instant::now() + Duration::from_millis(300);
            let st = loop {
                match child.try_wait() {
                    Ok(Some(st)) => break Some(st),
                    Ok(None) if Instant::now() < limite => thread::sleep(Duration::from_millis(10)),
                    _ => break None,
                }
            };
            if st.is_none() {
                thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            break st;
        }
        thread::sleep(Duration::from_millis(10));
    };

    let stdout = rxo
        .recv_timeout(Duration::from_millis(300))
        .unwrap_or_default();
    let stderr = rxe
        .recv_timeout(Duration::from_millis(300))
        .unwrap_or_default();
    Some(Salida {
        ok: estado.map(|s| s.success()).unwrap_or(false),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        matado,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_comando_rapido_devuelve_su_salida() {
        let s = ejecutar("echo", &["hola"], Duration::from_secs(2)).expect("lanza");
        assert!(s.ok);
        assert_eq!(s.stdout.trim(), "hola");
        assert!(!s.matado);
    }

    #[test]
    fn un_comando_que_no_vuelve_se_mata() {
        let t0 = Instant::now();
        let s = ejecutar("sleep", &["5"], Duration::from_millis(100)).expect("lanza");
        assert!(s.matado, "deberia haberse matado");
        assert!(!s.ok);
        assert!(t0.elapsed() < Duration::from_secs(3), "no bloquea 5 s");
    }
}
