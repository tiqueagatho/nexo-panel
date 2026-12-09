//! Coste energético por 1000 tokens generados.
//!
//! Fórmula: `Wh/1k = W / (3.6 · t/s)`. El factor 3.6 convierte vatios a vatios
//! hora por mil tokens (1000 tokens / 3600 s = 1/3.6 h). La versión anterior
//! multiplicaba por 3.6 y sumaba RAPL + PPT: publicaba ~13× de más y contaba dos
//! veces el mismo vatío en una APU.

use crate::model::EnergiaSample;

/// Fuente de potencia usada. En una APU, RAPL (`package-0`) y el PPT de
/// `amdgpu` se solapan (el PPT es el límite del socket): **nunca se suman**.
pub const FUENTE_RAPL: &str = "rapl";
pub const FUENTE_PPT: &str = "igpu-ppt";

/// Coste con la fuente elegida, o `None` si no hay potencia o tokens medidos.
///
/// Se prefiere RAPL (paquete completo). Solo si no hay RAPL se cae al PPT del
/// iGPU, y se publica cuál se usó para que el número sea interpretable.
pub fn coste(pkg_w: f32, pkg_ok: bool, gpu_w: f32, tok_s: f32) -> Option<EnergiaSample> {
    if tok_s <= 1.0 {
        return None;
    }
    let (vatios, fuente) = if pkg_ok && pkg_w > 0.0 {
        (pkg_w, FUENTE_RAPL)
    } else if gpu_w > 0.0 {
        (gpu_w, FUENTE_PPT)
    } else {
        return None;
    };
    Some(EnergiaSample {
        wh_1k: vatios / (3.6 * tok_s),
        vatios,
        fuente: fuente.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ejemplo_del_adr() {
        // ADR-002: 164 W y 55 t/s son ~0,83 Wh por 1000 tokens.
        let c = coste(164.0, true, 100.0, 55.0).expect("hay coste");
        assert!((c.wh_1k - 0.828).abs() < 0.01, "salio {}", c.wh_1k);
        assert_eq!(c.fuente, FUENTE_RAPL);
        assert_eq!(c.vatios, 164.0, "no se suma el PPT al paquete");
    }

    #[test]
    fn sin_rapl_cae_al_ppt_del_igpu() {
        let c = coste(0.0, false, 90.0, 36.0).expect("hay coste");
        assert_eq!(c.fuente, FUENTE_PPT);
        assert!((c.wh_1k - 0.694).abs() < 0.005, "salio {}", c.wh_1k);
    }

    #[test]
    fn sin_potencia_o_sin_tokens_no_inventa() {
        assert!(coste(0.0, false, 0.0, 40.0).is_none());
        assert!(coste(100.0, true, 0.0, 0.0).is_none());
        assert!(coste(100.0, true, 0.0, 1.0).is_none());
    }
}
