//! Colectores: hilos independientes que publican muestras por `mpsc`.

pub mod gov;
pub mod hw;
pub mod llm;
pub mod maquina;
pub mod nvidia;
pub mod perf;
pub mod procs;
pub mod state;
pub mod ttft;

/// `true` si el binario esta en `PATH` (sin lanzarlo).
pub fn en_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}
