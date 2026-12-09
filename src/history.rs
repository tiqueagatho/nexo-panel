//! Historial en memoria: ring buffers por serie, tamaño fijo.

use std::collections::{BTreeMap, VecDeque};

pub struct History {
    cap: usize,
    series: BTreeMap<&'static str, VecDeque<f32>>,
}

impl History {
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            series: BTreeMap::new(),
        }
    }

    pub fn push(&mut self, clave: &'static str, valor: f32) {
        let serie = self.series.entry(clave).or_default();
        if serie.len() >= self.cap {
            serie.pop_front();
        }
        serie.push_back(valor);
    }

    pub fn get(&self, clave: &str) -> Option<&VecDeque<f32>> {
        self.series.get(clave)
    }

    pub fn pico(&self, clave: &str) -> f32 {
        self.series
            .get(clave)
            .map(|s| s.iter().copied().fold(0.0f32, f32::max))
            .unwrap_or(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respeta_la_capacidad() {
        let mut h = History::new(3);
        for v in 0..10 {
            h.push("cpu", v as f32);
        }
        assert_eq!(h.get("cpu").unwrap().len(), 3);
        assert_eq!(*h.get("cpu").unwrap().back().unwrap(), 9.0);
        assert_eq!(h.pico("cpu"), 9.0);
    }
}
