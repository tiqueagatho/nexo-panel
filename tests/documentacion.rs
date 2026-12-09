//! Guardas de documentación: impiden que el README vuelva a prometer cosas
//! que el código no hace (ya pasó con el `n/d` y con el puerto del motor).

use std::path::Path;

fn raiz() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn readme_documenta_las_variables_de_entorno() {
    let doc = std::fs::read_to_string(raiz().join("README.md")).expect("README.md");
    for var in [
        "NEXO_PANEL_PORT",
        "NEXO_PANEL_HOST",
        "NEXO_PANEL_IFACE",
        "NEXO_PANEL_DISCO",
        "NEXO_PANEL_JSONL",
        "NEXO_PANEL_TTFT",
    ] {
        assert!(doc.contains(var), "README.md no menciona `{var}`");
    }
}
