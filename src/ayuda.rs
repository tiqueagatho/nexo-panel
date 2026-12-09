//! Texto de la pantalla de ayuda (`h`).
//!
//! Vive en una tabla para que la ayuda y los tests lean lo mismo: si se anade
//! un panel y no se documenta, `tests::todos_los_paneles_documentados` falla.

use crate::collect::hw::texto_cache;
use crate::model::CacheNivel;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Paneles que pinta la TUI, en el mismo orden que la pantalla.
pub const PANELES: [&str; 11] = [
    "LLM", "CPU", "MEM", "iGPU", "RTX", "NET", "DSK", "PSI", "GOV", "IDX", "TOP",
];

/// Una entrada por panel: `(nombre, que significa)`.
pub const AYUDA: &[(&str, &str)] = &[
    (
        "LLM",
        "Generacion en tokens/s y estado (ok / idle / caido). TTFT: ms hasta el \
         primer token de contenido (solo con --ttft). ctx: tokens usados del \
         contexto; n/d si el motor no lo publica. prefill: t/s procesando el \
         prompt. cola: peticiones diferidas. Wh/1k: energia por cada 1000 \
         tokens generados, con una sola fuente de potencia (RAPL o PPT).",
    ),
    (
        "CPU",
        "Uso medio de los hilos, frecuencia media, temperatura, potencia de \
         paquete (n/d si RAPL no es legible), throttling acumulado, IPC y \
         fallos de L1 del proceso del motor (perf), cambios de contexto/s y la \
         tira de hilos: un bloque por hilo, de vacio a 100 %.",
    ),
    (
        "MEM",
        "RAM usada/total, GTT (memoria unificada que reserva la iGPU), zram \
         comprimida, cache de pagina y swap.",
    ),
    (
        "iGPU",
        "Ocupacion del iGPU AMD, frecuencia, temperatura y potencia; cada campo \
         es n/d si su fuente no existe.",
    ),
    (
        "RTX",
        "Utilizacion, VRAM usada/total, temperatura, potencia y limite, relojes \
         y ventilador de la 5060 Ti (via nvidia-smi). Sin driver se pinta n/d \
         con el motivo, y no se lanza el proceso.",
    ),
    (
        "NET",
        "Una linea por interfaz en uso (wifi y cable a la vez), con su IPv4 y su \
         tasa. El asterisco marca la que lleva la ruta por defecto. La grafica \
         es la suma de todas las interfaces activas. Las que estan sin \
         portadora no se listan: un cable desconectado no es trafico cero.",
    ),
    (
        "DSK",
        "Lectura/escritura, IOPS y latencia media del disco nvme.",
    ),
    (
        "PSI",
        "Presion de CPU / memoria / IO: porcentaje del tiempo con tareas \
         esperando (media de 10 s).",
    ),
    (
        "GOV",
        "Eventos/s del Event Store, tamano del log, fase del turno de noche, \
         decisiones HITL pendientes y Brier (calibracion) con n decisiones; \
         el asterisco marca muestra insuficiente.",
    ),
    (
        "IDX",
        "MRR y recall@10 del indice de memoria (ultimo benchmem); n/d si no hay \
         ninguno legible.",
    ),
    ("TOP", "Procesos por memoria residente (RSS)."),
];

/// Simbolos comunes a todos los paneles.
pub const SIMBOLOS: &[&str] = &[
    "██░░ barra: valor actual de una metrica acotada (0-100 %).",
    "▁▂▃▅ sparkline: historico reciente de una tasa; la escala es el pico \
     de la ventana.",
    "n/d = no disponible (nunca un 0 falso) · * = muestra insuficiente; en \
     NET, la interfaz con la ruta por defecto.",
];

/// Teclas.
pub const TECLAS: &str = "q o Ctrl-C salir · r repintar · g estilo de grafica \
                          (solo modo completo) · h ayuda · flechas o j/k \
                          desplazan esta pantalla";

/// Ancho que se reserva para el nombre del panel.
const SANGRIA: usize = 6;

/// Parte `texto` en lineas de como mucho `ancho` columnas, por palabras.
pub fn envolver(texto: &str, ancho: usize) -> Vec<String> {
    let ancho = ancho.max(20);
    let mut salida: Vec<String> = Vec::new();
    let mut actual = String::new();
    for palabra in texto.split_whitespace() {
        if actual.is_empty() {
            actual.push_str(palabra);
        } else if actual.chars().count() + 1 + palabra.chars().count() <= ancho {
            actual.push(' ');
            actual.push_str(palabra);
        } else {
            salida.push(std::mem::take(&mut actual));
            actual.push_str(palabra);
        }
    }
    if !actual.is_empty() {
        salida.push(actual);
    }
    salida
}

fn entrada(nombre: &str, texto: &str, ancho: usize) -> Vec<Line<'static>> {
    // Una columna menos: el texto no debe tocar el borde derecho.
    let util = ancho.saturating_sub(SANGRIA + 1);
    let mut salida = Vec::new();
    for (i, trozo) in envolver(texto, util).into_iter().enumerate() {
        if i == 0 {
            salida.push(Line::from(vec![
                Span::styled(
                    format!("{nombre:<SANGRIA$}"),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(trozo),
            ]));
        } else {
            salida.push(Line::from(format!("{}{trozo}", " ".repeat(SANGRIA))));
        }
    }
    salida
}

/// Nota secundaria (gris) con la misma sangria y sin tocar el borde.
fn nota(texto: &str, ancho: usize) -> Vec<Line<'static>> {
    let util = ancho.saturating_sub(SANGRIA + 1);
    envolver(texto, util)
        .into_iter()
        .map(|t| {
            Line::from(Span::styled(
                format!("{}{t}", " ".repeat(SANGRIA)),
                Style::default().fg(Color::DarkGray),
            ))
        })
        .collect()
}

fn titulo(t: &str) -> Line<'static> {
    Line::from(Span::styled(
        t.to_string(),
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    ))
}

/// Lineas completas de la ayuda para un ancho dado. `cache` es la geometria
/// real leida de sysfs (vacia si no se pudo leer).
pub fn lineas(ancho: usize, cache: &[CacheNivel]) -> Vec<Line<'static>> {
    let mut out = vec![Line::from("")];
    for (nombre, texto) in AYUDA {
        out.extend(entrada(nombre, texto, ancho));
        out.push(Line::from(""));
    }
    if !cache.is_empty() {
        out.push(titulo("Cache del CPU (geometria, no uso)"));
        out.extend(entrada(
            "",
            &format!(
                "{}. El tamaño es fijo; en x86 no existe un \"% de uso\" de \
                 L1/L2/L3 y no se inventa. La L3 va partida por CCX (×n).",
                texto_cache(cache)
            ),
            ancho,
        ));
        out.push(Line::from(""));
        out.extend(nota(
            "La L3 no tiene contadores en este CPU: el PMU l3_cache no esta \
             expuesto, asi que no se muestra tasa de fallos de L3.",
            ancho,
        ));
        out.push(Line::from(""));
    }
    out.push(titulo("Cabecera"));
    out.extend(entrada(
        "",
        "Nombre del equipo (DMI), modelo, puerto, uptime, sistema operativo y \
         kernel, todo detectado solo. Si no cabe se abrevia el uptime, luego se \
         quita el SO y, en ultimo caso, se recorta el modelo: la maquina, el \
         puerto y el aviso HITL no se ocultan nunca.",
        ancho,
    ));
    out.push(Line::from(""));
    out.push(titulo("Simbolos"));
    for s in SIMBOLOS {
        out.extend(entrada("", s, ancho));
    }
    out.push(Line::from(""));
    out.push(titulo("Teclas"));
    out.extend(entrada("", TECLAS, ancho));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todos_los_paneles_documentados() {
        for p in PANELES {
            assert!(
                AYUDA.iter().any(|(n, _)| *n == p),
                "el panel {p} no tiene entrada de ayuda"
            );
        }
        assert_eq!(AYUDA.len(), PANELES.len(), "entradas de mas o de menos");
    }

    #[test]
    fn el_texto_se_envuelve_sin_pasar_del_ancho() {
        let texto = "una frase larga con palabras de distinto tamano para envolver";
        for ancho in [20, 30, 41, 80] {
            for l in envolver(texto, ancho) {
                assert!(
                    l.chars().count() <= ancho.max(20),
                    "linea de {} > {ancho}: {l:?}",
                    l.chars().count()
                );
            }
        }
        assert!(envolver("", 40).is_empty());
        assert_eq!(envolver("corta", 40), vec!["corta".to_string()]);
    }

    #[test]
    fn siempre_dice_que_es_n_d() {
        let l = lineas(40, &[]);
        let txt: String = l.iter().map(|x| x.to_string()).collect();
        assert!(txt.contains("n/d"), "la ayuda debe explicar n/d");
        assert!(txt.contains("LLM") && txt.contains("RTX") && txt.contains("TOP"));
    }

    #[test]
    fn la_geometria_de_cache_aparece_cuando_hay_datos() {
        let cache = vec![
            CacheNivel {
                nivel: 1,
                tipo: "d".into(),
                kib: 48,
                instancias: 1,
            },
            CacheNivel {
                nivel: 3,
                tipo: "u".into(),
                kib: 32768,
                instancias: 2,
            },
        ];
        let txt: String = lineas(60, &cache).iter().map(|x| x.to_string()).collect();
        assert!(txt.contains("L1 48K"));
        assert!(txt.contains("L3 32M×2"));
    }
}
