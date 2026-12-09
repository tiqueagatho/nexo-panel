//! Sonda activa de TTFT: peticion minima en streaming cada N segundos.
//!
//! Es **opcional** (`--ttft`): manda una generacion real al servidor y por
//! tanto perturba los contadores que el panel mide. Nunca se activa sola y,
//! si no se conoce el nombre del modelo, no se lanza (el servidor la
//! rechazaria y el TTFT quedaria en `n/d`).

use crate::http;
use crate::model::Msg;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

/// Cuerpo de la sonda: un solo token y `stream:true` para medir el primer
/// chunk SSE. El modelo se toma del `/v1/models` real (antes iba fijo a
/// `"local"`, que los servidores con router rechazan).
fn cuerpo(modelo: &str) -> String {
    serde_json::json!({
        "model": modelo,
        "messages": [{ "role": "user", "content": "ok" }],
        "max_tokens": 1,
        "stream": true
    })
    .to_string()
}

pub fn spawn(tx: Sender<Msg>, host: String, port: u16, modelo: String, every: Duration) {
    thread::spawn(move || loop {
        let muestra = if modelo.is_empty() {
            None
        } else {
            http::ttft(&host, port, "/v1/chat/completions", &cuerpo(&modelo))
        };
        // Se envia tambien el fallo: asi el panel muestra `n/d` en vez de
        // quedarse con la ultima medida buena para siempre.
        if tx.send(Msg::Ttft(muestra)).is_err() {
            break;
        }
        thread::sleep(every);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_cuerpo_lleva_el_modelo_real_y_stream() {
        let c = cuerpo("qwen3.8-flash-next");
        let v: serde_json::Value = serde_json::from_str(&c).expect("json valido");
        assert_eq!(v["model"], "qwen3.8-flash-next");
        assert_eq!(v["stream"], true);
        assert_eq!(v["max_tokens"], 1);
    }
}
