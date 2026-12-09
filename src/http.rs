//! Cliente HTTP minimo (solo localhost, HTTP/1.1, sin TLS).
//! Evita meter `reqwest` en un binario que debe pesar poco.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Tope para abrir la conexión: un host que no contesta no puede congelar el
/// colector (antes solo había timeout de lectura, tras un `connect` que podía
/// quedarse en SYN).
const TOPE_CONEXION: Duration = Duration::from_millis(500);

fn conectar(host: &str, port: u16) -> Option<TcpStream> {
    let destino = (host, port).to_socket_addrs().ok()?.next()?;
    TcpStream::connect_timeout(&destino, TOPE_CONEXION).ok()
}

/// GET simple. Devuelve el cuerpo (sin cabeceras) o cadena vacia si falla.
pub fn get(host: &str, port: u16, path: &str) -> String {
    get_con_estado(host, port, path)
        .map(|(_, cuerpo)| cuerpo)
        .unwrap_or_default()
}

/// GET con el código de estado HTTP (`None` si no hubo conexión/respuesta).
pub fn get_con_estado(host: &str, port: u16, path: &str) -> Option<(u16, String)> {
    let mut s = conectar(host, port)?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(700)));
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n\r\n",
        path, host, port
    );
    if s.write_all(req.as_bytes()).is_err() {
        return None;
    }
    let mut buf = String::new();
    let _ = s.read_to_string(&mut buf);
    let (cabeceras, cuerpo) = match buf.split_once("\r\n\r\n") {
        Some((c, b)) => (c, b.to_string()),
        None => (buf.as_str(), String::new()),
    };
    let estado = cabeceras
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    Some((estado, cuerpo))
}

/// `true` si el trozo SSE trae ya un delta de **contenido** no vacío.
///
/// El primer `data:` de llama.cpp solo lleva `delta.role`; contar eso daba
/// 7 ms de "TTFT" en un modelo de 125B. El primer token real es el primer
/// `delta.content` no vacío (o `text` en el formato antiguo).
pub fn primer_contenido_sse(trozo: &str) -> bool {
    for linea in trozo.lines() {
        let Some(datos) = linea.trim_start().strip_prefix("data:") else {
            continue;
        };
        let d = datos.trim();
        if d.is_empty() || d == "[DONE]" {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(d) else {
            continue;
        };
        if let Some(c) = v
            .pointer("/choices/0/delta/content")
            .and_then(|x| x.as_str())
        {
            if !c.is_empty() {
                return true;
            }
        }
        if let Some(t) = v.pointer("/choices/0/text").and_then(|x| x.as_str()) {
            if !t.is_empty() {
                return true;
            }
        }
    }
    false
}

/// POST en streaming y tiempo hasta el primer token de contenido (TTFT, ms).
pub fn ttft(host: &str, port: u16, path: &str, body: &str) -> Option<f32> {
    let mut s = conectar(host, port)?;
    s.set_read_timeout(Some(Duration::from_secs(30))).ok()?;
    let req = format!(
        "POST {} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        path, host, port, body.len(), body
    );
    let t0 = Instant::now();
    s.write_all(req.as_bytes()).ok()?;
    let mut buf = [0u8; 4096];
    let mut resto = String::new();
    loop {
        let n = s.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        resto.push_str(&String::from_utf8_lossy(&buf[..n]));
        // Solo se consumen lineas completas: un chunk puede partir un JSON.
        while let Some(pos) = resto.find('\n') {
            let linea: String = resto.drain(..=pos).collect();
            if primer_contenido_sse(&linea) {
                return Some(t0.elapsed().as_secs_f32() * 1000.0);
            }
        }
    }
}

/// Extrae el valor de una metrica Prometheus (`nombre valor` por linea).
///
/// Solo acepta coincidencia exacta del nombre: si la linea es de una metrica
/// mas larga que empieza igual (`..._total_extra`), se ignora en vez de
/// devolver el primer numero que aparezca.
pub fn prom(name: &str, body: &str) -> Option<f64> {
    for line in body.lines() {
        let rest = match line.strip_prefix(name) {
            Some(r) => r,
            None => continue,
        };
        // Tras el nombre debe venir espacio (valor) o `{` (etiquetas).
        if !rest.starts_with(' ') && !rest.starts_with('\t') && !rest.starts_with('{') {
            continue;
        }
        let rest = rest.trim_start();
        if rest.is_empty() {
            continue;
        }
        if let Some(v) = rest.split_whitespace().next().and_then(|v| v.parse().ok()) {
            return Some(v);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUERPO: &str = "# HELP llamacpp:prompt_tokens_total Total prompt tokens\n\
# TYPE llamacpp:prompt_tokens_total counter\n\
llamacpp:prompt_tokens_total 43839\n\
llamacpp:tokens_predicted_total 2841\n\
llamacpp:tokens_predicted_total_extra 999\n\
llamacpp:requests_processing 0\n\
llamacpp:predicted_tokens_seconds 79.563344780027535\n";

    #[test]
    fn lee_el_valor_de_una_metrica() {
        assert_eq!(prom("llamacpp:prompt_tokens_total", CUERPO), Some(43839.0));
        assert_eq!(
            prom("llamacpp:tokens_predicted_total", CUERPO),
            Some(2841.0)
        );
        let v = prom("llamacpp:predicted_tokens_seconds", CUERPO).expect("metrica presente");
        assert!((v - 79.5633).abs() < 0.001, "salio {v}");
    }

    #[test]
    fn no_confunde_metricas_con_prefijo_comun() {
        // `..._total_extra` empieza por `..._total` pero no es la misma metrica.
        assert_eq!(
            prom("llamacpp:tokens_predicted", CUERPO),
            None,
            "un prefijo parcial no debe devolver otra metrica"
        );
    }

    #[test]
    fn metricas_ausentes_o_con_etiquetas() {
        assert_eq!(prom("no:existe", CUERPO), None);
        // Linea solo con etiquetas y sin valor: se ignora.
        assert_eq!(prom("x", "x{a=\"b\"}\n"), None);
    }

    #[test]
    fn ttft_espera_al_contenido_no_al_rol() {
        // Primer chunk de llama.cpp: solo el rol. No es el primer token.
        let rol = r#"data: {"choices":[{"index":0,"delta":{"role":"assistant"}}]}"#;
        assert!(!primer_contenido_sse(rol));
        // Contenido vacío tampoco.
        assert!(!primer_contenido_sse(
            r#"data: {"choices":[{"delta":{"content":""}}]}"#
        ));
        // El primer token real sí.
        assert!(primer_contenido_sse(
            r#"data: {"choices":[{"delta":{"content":"H"}}]}"#
        ));
        // Formato antiguo `text`.
        assert!(primer_contenido_sse(
            r#"data: {"choices":[{"text":"Hola"}]}"#
        ));
        // Líneas que no son datos o JSON roto no cuentan.
        assert!(!primer_contenido_sse("event: ping"));
        assert!(!primer_contenido_sse("data: no json"));
        assert!(!primer_contenido_sse("data: [DONE]"));
    }
}
