//! Colector del LLM: salud, metricas Prometheus, slots (contexto) y modelo.

use crate::http;
use crate::model::{LlmSample, Msg};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

/// Puertos candidatos cuando no se pasa `--port` (orden de preferencia:
/// motor primario local, luego los antiguos/auxiliares).
pub const PUERTOS_CANDIDATOS: [u16; 4] = [11434, 8082, 8085, 8083];

/// Metricas Prometheus de llama.cpp que consume el colector. Se centralizan
/// para que un test verifique que `docs/panel/METRICAS.md` las documenta todas.
pub const M_PREDICHOS: &str = "llamacpp:tokens_predicted_total";
pub const M_PROMPT: &str = "llamacpp:prompt_tokens_total";
pub const M_EN_PROCESO: &str = "llamacpp:requests_processing";
pub const M_EN_COLA: &str = "llamacpp:requests_deferred";
pub const M_TPS_HISTORICO: &str = "llamacpp:predicted_tokens_seconds";
/// Proporción del contexto en uso. Es la única fuente de contexto cuando el
/// servidor devuelve `n_past: null` en `/slots` (el motor actual lo hace).
pub const M_KV: &str = "llamacpp:kv_cache_usage_ratio";
pub const METRICAS: [&str; 6] = [
    M_PREDICHOS,
    M_PROMPT,
    M_EN_PROCESO,
    M_EN_COLA,
    M_TPS_HISTORICO,
    M_KV,
];

/// Extrae el nombre del modelo de `/v1/models`.
///
/// Acepta el formato OpenAI/llama.cpp moderno (`data[0].id`) y el antiguo
/// (`models[0].name`), para no depender de la version del servidor.
pub fn modelo_de(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    if let Some(n) = v
        .get("data")
        .and_then(|d| d.as_array())
        .and_then(|a| a.first())
        .and_then(|m| m.get("id"))
        .and_then(|x| x.as_str())
    {
        return Some(n.to_string());
    }
    v.get("models")
        .and_then(|m| m.as_array())
        .and_then(|a| a.first())
        .and_then(|m| m.get("name").or_else(|| m.get("model")))
        .and_then(|x| x.as_str())
        .map(|n| n.to_string())
}

/// `true` si el endpoint responde 200 y el cuerpo de salud dice `ok`.
///
/// Antes bastaba con que el cuerpo contuviera `"ok"`, aunque el servidor
/// devolviera 503: el panel podía pintar "ok" un motor saturado.
pub fn sano(host: &str, port: u16) -> bool {
    match http::get_con_estado(host, port, "/health") {
        Some((200, cuerpo)) => cuerpo.contains("\"ok\"") || cuerpo.contains("\"status\":\"ok\""),
        _ => false,
    }
}

/// Pregunta al servidor por su modelo (cadena vacia si no lo publica).
pub fn detectar_modelo(host: &str, port: u16) -> String {
    modelo_de(&http::get(host, port, "/v1/models")).unwrap_or_default()
}

/// `(n_ctx, max n_past)` de `/slots`. `None` en `n_past` si el servidor lo
/// publica nulo (no es un 0: es que no lo da).
pub fn contexto_slots(json: &str) -> (u64, Option<u64>) {
    let mut n_ctx = 0u64;
    let mut max_past: Option<u64> = None;
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(json) {
        if let Some(arr) = v.as_array() {
            for slot in arr {
                n_ctx = n_ctx.max(slot.get("n_ctx").and_then(|x| x.as_u64()).unwrap_or(0));
                if let Some(p) = slot.get("n_past").and_then(|x| x.as_u64()) {
                    max_past = Some(max_past.map_or(p, |m| m.max(p)));
                }
            }
        }
    }
    (n_ctx, max_past)
}

/// Tokens de contexto en uso y su fuente.
///
/// Orden: `n_past` del slot (exacto) → `kv_cache_usage_ratio · n_ctx` (lo que
/// publica el motor de este host, donde `n_past` es `null`) → `n/d`.
pub fn tokens_contexto(
    n_ctx: u64,
    n_past: Option<u64>,
    metrics: &str,
) -> (Option<f32>, &'static str) {
    if let Some(p) = n_past {
        return (Some(p as f32), "slots");
    }
    if n_ctx > 0 {
        if let Some(r) = http::prom(M_KV, metrics) {
            return (Some((r * n_ctx as f64) as f32), "kv_cache");
        }
    }
    (None, "n/d")
}

/// Primer puerto candidato que responde sano (para no depender de que el
/// motor siga en el puerto de ayer).
pub fn detectar_puerto(host: &str) -> Option<u16> {
    PUERTOS_CANDIDATOS.iter().copied().find(|p| sano(host, *p))
}

pub fn spawn(tx: Sender<Msg>, host: String, port: u16, every: Duration) {
    thread::spawn(move || {
        // nombre del modelo (una vez)
        let modelo = detectar_modelo(&host, port);

        let mut prev: Option<(f64, f64, Instant)> = None;
        loop {
            let t0 = Instant::now();
            let mut s = LlmSample {
                modelo: modelo.clone(),
                ok: sano(&host, port),
                ..Default::default()
            };

            if s.ok {
                let m = http::get(&host, port, "/metrics");
                let pred = http::prom(M_PREDICHOS, &m).unwrap_or(0.0);
                let prompt = http::prom(M_PROMPT, &m).unwrap_or(0.0);
                s.predicted_total = pred;
                s.prompt_total = prompt;
                s.processing = http::prom(M_EN_PROCESO, &m).unwrap_or(0.0);
                s.deferred = http::prom(M_EN_COLA, &m).unwrap_or(0.0);

                let ahora = Instant::now();
                if let Some((pp, pq, pt)) = prev {
                    let dt = ahora.duration_since(pt).as_secs_f64();
                    if dt > 0.2 {
                        if pred >= pp {
                            s.tok_s = ((pred - pp) / dt) as f32;
                        }
                        if prompt >= pq {
                            s.prompt_tok_s = ((prompt - pq) / dt) as f32;
                        }
                    }
                }
                if s.tok_s == 0.0 && s.processing > 0.0 {
                    // Solo como arranque: `predicted_tokens_seconds` es la media
                    // historica, no la velocidad actual. Con el motor idle se
                    // mostraria como si estuviera generando.
                    s.tok_s = http::prom(M_TPS_HISTORICO, &m).unwrap_or(0.0) as f32;
                }
                prev = Some((pred, prompt, ahora));

                // contexto por slot; si `n_past` viene nulo se deduce del
                // ratio de KV cache (el motor actual no publica n_past).
                let (n_ctx, n_past) = contexto_slots(&http::get(&host, port, "/slots"));
                s.n_ctx = n_ctx;
                s.n_past = n_past.unwrap_or(0);
                let (usado, fuente) = tokens_contexto(n_ctx, n_past, &m);
                s.ctx_usado = usado;
                s.ctx_fuente = fuente.to_string();
            }

            if tx.send(Msg::Llm(Box::new(s))).is_err() {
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

    #[test]
    fn modelo_formato_openai_moderno() {
        // Lo que devuelve el motor actual (Gufo/llama.cpp router).
        let j = r#"{"object":"list","data":[{"id":"qwen3.8-flash-next","object":"model"}]}"#;
        assert_eq!(modelo_de(j).as_deref(), Some("qwen3.8-flash-next"));
    }

    #[test]
    fn modelo_formato_antiguo_y_variantes() {
        let j = r#"{"models":[{"name":"qwen3-1.7b"}]}"#;
        assert_eq!(modelo_de(j).as_deref(), Some("qwen3-1.7b"));
        let j2 = r#"{"models":[{"model":"qwen3-1.7b"}]}"#;
        assert_eq!(modelo_de(j2).as_deref(), Some("qwen3-1.7b"));
    }

    #[test]
    fn modelo_ausente_no_inventa() {
        assert_eq!(modelo_de(""), None);
        assert_eq!(modelo_de("{}"), None);
        assert_eq!(modelo_de(r#"{"data":[]}"#), None);
        assert_eq!(modelo_de("not json"), None);
    }

    #[test]
    fn contexto_con_n_past_nulo_usa_kv_cache() {
        // Lo que devuelve el motor de este host: n_ctx y n_past null.
        let slots = r#"[{"id":0,"n_ctx":65536,"n_past":null,"is_processing":true}]"#;
        let (n_ctx, past) = contexto_slots(slots);
        assert_eq!(n_ctx, 65536);
        assert_eq!(past, None, "null no es 0");

        let metrics = "llamacpp:kv_cache_usage_ratio 0.0005035400390625\n";
        let (usado, fuente) = tokens_contexto(n_ctx, past, metrics);
        assert_eq!(fuente, "kv_cache");
        assert!((usado.unwrap() - 33.0).abs() < 1.0, "{usado:?}");

        // Sin la métrica, `n/d`; nunca un 0 inventado.
        assert_eq!(tokens_contexto(n_ctx, None, ""), (None, "n/d"));
    }

    #[test]
    fn contexto_prefiere_n_past_si_existe() {
        let slots = r#"[{"n_ctx":8192,"n_past":1200},{"n_ctx":8192,"n_past":300}]"#;
        let (n_ctx, past) = contexto_slots(slots);
        assert_eq!(n_ctx, 8192);
        assert_eq!(past, Some(1200));
        assert_eq!(
            tokens_contexto(n_ctx, past, "llamacpp:kv_cache_usage_ratio 1\n"),
            (Some(1200.0), "slots")
        );
    }

    #[test]
    fn slots_vacios_o_rotos_no_mienten() {
        assert_eq!(contexto_slots(""), (0, None));
        assert_eq!(contexto_slots("[]"), (0, None));
        assert_eq!(contexto_slots("no json"), (0, None));
    }
}
