//! Gráficas con tres estilos:
//! - `Bloques`: barras con color de fondo ANSI (no depende de la fuente, ideal
//!   para consola y SSH).
//! - `Braille`: 2x4 puntos por celda (requiere fuente con U+2800).
//! - `Ascii`: último recurso para terminales sin color ni unicode.

use crate::braille;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Estilo {
    Bloques,
    Braille,
    Ascii,
}

impl Estilo {
    /// Estilo inicial. Braille por defecto (es el que se quiere ver); se puede
    /// fijar con `NEXO_PANEL_GRAPH=braille|ascii|bloques`.
    pub fn por_defecto() -> Estilo {
        match std::env::var("NEXO_PANEL_GRAPH") {
            Ok(v) => Estilo::parsear(&v).unwrap_or_else(|| {
                eprintln!(
                    "nexo-panel: NEXO_PANEL_GRAPH='{v}' no es braille|ascii|bloques; uso braille"
                );
                Estilo::Braille
            }),
            Err(_) => Estilo::Braille,
        }
    }

    /// Nombre válido (`braille`, `ascii`, `bloques`), o `None` si no lo es.
    /// Antes cualquier texto caía a Bloques sin aviso.
    pub fn parsear(texto: &str) -> Option<Estilo> {
        match texto.trim().to_lowercase().as_str() {
            "braille" => Some(Estilo::Braille),
            "ascii" => Some(Estilo::Ascii),
            "bloques" | "blocks" => Some(Estilo::Bloques),
            _ => None,
        }
    }
}

/// Dibuja la serie en el área pedida y devuelve las líneas ya coloreadas.
pub fn lineas(
    data: &VecDeque<f32>,
    ancho: usize,
    alto: usize,
    max: f32,
    estilo: Estilo,
    color: Color,
) -> Vec<Line<'static>> {
    if ancho == 0 || alto == 0 {
        return Vec::new();
    }
    match estilo {
        Estilo::Braille => braille::filas(data, ancho, alto, max)
            .into_iter()
            .map(|l| Line::from(Span::styled(l, Style::default().fg(color))))
            .collect(),
        Estilo::Ascii => ascii(data, ancho, alto, max),
        Estilo::Bloques => bloques(data, ancho, alto, max, color),
    }
}

fn valor(data: &VecDeque<f32>, x: usize, ancho: usize) -> f32 {
    let n = data.len();
    if n == 0 {
        return 0.0;
    }
    // cada columna resume su bloque tomando el máximo
    let a = x * n / ancho;
    let b = (((x + 1) * n) / ancho).max(a + 1).min(n);
    data.iter()
        .skip(a)
        .take(b - a)
        .copied()
        .fold(0.0f32, f32::max)
}

fn bloques(
    data: &VecDeque<f32>,
    ancho: usize,
    alto: usize,
    max: f32,
    color: Color,
) -> Vec<Line<'static>> {
    let max = if max > 0.0 { max } else { 1.0 };
    let mut salida = Vec::with_capacity(alto);
    for fila in 0..alto {
        // fila 0 = arriba; cuantas filas desde abajo esta esta
        let desde_abajo = alto - fila;
        let mut spans: Vec<Span<'static>> = Vec::with_capacity(ancho);
        let mut run = String::new();
        let mut run_lleno = false;
        for x in 0..ancho {
            let v = valor(data, x, ancho);
            let h = ((v / max).clamp(0.0, 1.0) * alto as f32).round() as usize;
            let lleno = h >= desde_abajo;
            if !run.is_empty() && lleno != run_lleno {
                spans.push(span_run(run, run_lleno, color));
                run = String::new();
            }
            run_lleno = lleno;
            run.push(if lleno { '█' } else { ' ' });
        }
        if !run.is_empty() {
            spans.push(span_run(run, run_lleno, color));
        }
        salida.push(Line::from(spans));
    }
    salida
}

fn span_run(s: String, lleno: bool, color: Color) -> Span<'static> {
    if lleno {
        Span::styled(s, Style::default().fg(color))
    } else {
        Span::raw(s)
    }
}

fn ascii(data: &VecDeque<f32>, ancho: usize, alto: usize, max: f32) -> Vec<Line<'static>> {
    let max = if max > 0.0 { max } else { 1.0 };
    let mut salida = Vec::with_capacity(alto);
    for fila in 0..alto {
        let desde_abajo = alto - fila;
        let mut s = String::with_capacity(ancho);
        for x in 0..ancho {
            let v = valor(data, x, ancho);
            let h = ((v / max).clamp(0.0, 1.0) * alto as f32).round() as usize;
            s.push(if h >= desde_abajo { '#' } else { ' ' });
        }
        salida.push(Line::from(s));
    }
    salida
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bloques_respeta_el_tamano() {
        let mut d = VecDeque::new();
        for i in 0..100 {
            d.push_back(i as f32);
        }
        let l = lineas(&d, 20, 5, 100.0, Estilo::Bloques, Color::Green);
        assert_eq!(l.len(), 5);
    }

    #[test]
    fn serie_vacia_no_panica() {
        let d = VecDeque::new();
        for e in [Estilo::Bloques, Estilo::Braille, Estilo::Ascii] {
            let l = lineas(&d, 10, 3, 100.0, e, Color::Red);
            assert_eq!(l.len(), 3);
        }
    }
}
