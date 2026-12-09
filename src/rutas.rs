//! Rutas del stack orquestador, con la misma precedencia que el CLI.
//!
//! `nexo-panel` no debe clavar `/var/lib/orquestador`: el stack resuelve su
//! store con `ORQUESTADOR_STORE_DIR` y, si no existe, `$HOME/.local/share/
//! orquestador` (que en la MS-S1 MAX es un symlink al primero). Con una ruta
//! fija, un despliegue con otro store enseñaba GOV/IDX/eventos a 0 en silencio.

use std::path::PathBuf;

/// Directorio del store a partir de los valores del entorno.
///
/// - `ORQUESTADOR_STORE_DIR` no vacío manda.
/// - si no, `$HOME/.local/share/orquestador`.
/// - sin `HOME` (servicios raros) se conserva la ruta histórica
///   `/var/lib/orquestador` para no perder los datos existentes.
pub fn store_dir_desde(var: Option<&str>, home: Option<&str>) -> PathBuf {
    if let Some(v) = var.map(str::trim).filter(|v| !v.is_empty()) {
        return PathBuf::from(v);
    }
    match home.map(str::trim).filter(|h| !h.is_empty()) {
        Some(h) => PathBuf::from(h).join(".local/share/orquestador"),
        None => PathBuf::from("/var/lib/orquestador"),
    }
}

/// Store real de este proceso.
pub fn store_dir() -> PathBuf {
    store_dir_desde(
        std::env::var("ORQUESTADOR_STORE_DIR").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_variable_manda_sobre_home() {
        assert_eq!(
            store_dir_desde(Some("/srv/store"), Some("/home/ana")),
            PathBuf::from("/srv/store")
        );
        // Espacios o vacío no cuentan como ruta.
        assert_eq!(
            store_dir_desde(Some("   "), Some("/home/ana")),
            PathBuf::from("/home/ana/.local/share/orquestador")
        );
    }

    #[test]
    fn sin_variable_usa_el_home_del_usuario() {
        assert_eq!(
            store_dir_desde(None, Some("/home/ana")),
            PathBuf::from("/home/ana/.local/share/orquestador")
        );
    }

    #[test]
    fn sin_home_conserva_la_ruta_historica() {
        assert_eq!(
            store_dir_desde(None, None),
            PathBuf::from("/var/lib/orquestador")
        );
    }
}
