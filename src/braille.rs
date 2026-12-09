//! Gráfica Braille: 2x4 puntos por celda de terminal (4x la resolución de una
//! sparkline). Sin dependencias: se construye como filas de texto.

use std::collections::VecDeque;

/// Convierte una serie en filas de caracteres Braille del tamaño pedido.
/// `max` fija la escala vertical (si es 0 se usa el máximo de la serie).
pub fn filas(data: &VecDeque<f32>, ancho: usize, alto: usize, max: f32) -> Vec<String> {
    if ancho == 0 || alto == 0 {
        return Vec::new();
    }
    let puntos_x = ancho * 2;
    let puntos_y = alto * 4;
    let n = data.len();
    let max = if max > 0.0 {
        max
    } else {
        data.iter().copied().fold(0.0f32, f32::max).max(1.0)
    };

    // remuestreo por bloques tomando el máximo (conserva picos)
    let mut v = vec![0.0f32; puntos_x];
    if n > 0 {
        for (x, slot) in v.iter_mut().enumerate() {
            let a = x * n / puntos_x;
            let b = (((x + 1) * n) / puntos_x).max(a + 1).min(n);
            *slot = data
                .iter()
                .skip(a)
                .take(b - a)
                .copied()
                .fold(0.0f32, f32::max);
        }
    }

    // acumulador de bits por celda
    let mut celdas = vec![vec![0u16; ancho]; alto];
    for (x, valor) in v.iter().enumerate() {
        let h = ((*valor / max).clamp(0.0, 1.0) * puntos_y as f32).round() as usize;
        let col = x / 2;
        let derecha = x % 2 == 1;
        for y in 0..h {
            let fila_desde_abajo = y;
            let celda_fila = alto - 1 - fila_desde_abajo / 4;
            let sub = fila_desde_abajo % 4;
            if celda_fila >= alto {
                continue;
            }
            let bit = match (derecha, sub) {
                (false, 0) => 0x01,
                (false, 1) => 0x02,
                (false, 2) => 0x04,
                (true, 0) => 0x08,
                (true, 1) => 0x10,
                (true, 2) => 0x20,
                (false, 3) => 0x40,
                (true, 3) => 0x80,
                _ => 0,
            };
            celdas[celda_fila][col] |= bit;
        }
    }

    celdas
        .into_iter()
        .map(|fila| {
            fila.into_iter()
                .map(|bits| char::from_u32(0x2800 + bits as u32).unwrap_or(' '))
                .collect()
        })
        .collect()
}

/// Serie de ceros del tamaño pedido (para paneles sin datos aún).
pub fn vacia(ancho: usize) -> String {
    " ".repeat(ancho)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sin_datos_no_panica() {
        let d = VecDeque::new();
        let f = filas(&d, 10, 3, 100.0);
        assert_eq!(f.len(), 3);
        assert!(f.iter().all(|l| l.chars().count() == 10));
    }

    #[test]
    fn serie_llena_pinta_puntos() {
        let mut d = VecDeque::new();
        for _ in 0..40 {
            d.push_back(100.0);
        }
        let f = filas(&d, 10, 2, 100.0);
        let con_puntos = f.iter().filter(|l| l.chars().any(|c| c != ' ')).count();
        assert_eq!(con_puntos, 2, "deberia pintar las dos filas");
    }
}
