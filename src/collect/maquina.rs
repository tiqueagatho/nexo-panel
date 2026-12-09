//! Identidad del equipo: nombre comercial, sistema operativo y kernel.
//!
//! Todo se lee de ficheros del sistema (nada hardcodeado y sin ejecutar
//! `uname`): el nombre sale del DMI, que es lo que el firmware declara, y si el
//! fabricante no lo rellena se cae al hostname.

use std::fs;

/// Datos de identidad de la maquina.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Maquina {
    /// Nombre comercial (`MS-S1 MAX`) o, si el DMI viene vacio, el hostname.
    pub nombre: String,
    /// Forma corta (`NixOS 26.11`); es la que cabe en la cabecera.
    pub so: String,
    /// `PRETTY_NAME` (`NixOS 26.11 (Zokor)`); se ve en la ayuda.
    pub so_largo: String,
    /// Version del kernel en marcha (`7.3.0`).
    pub kernel: String,
}

/// Nombre del equipo. Los DMI de algunos fabricantes traen `"To Be Filled By
/// O.E.M."` o espacios: en ese caso manda el hostname.
pub fn nombre_equipo(dmi: &str, hostname: &str) -> String {
    let d = dmi.trim();
    let invalido = d.is_empty()
        || d.eq_ignore_ascii_case("To Be Filled By O.E.M.")
        || d.eq_ignore_ascii_case("System Product Name")
        || d.eq_ignore_ascii_case("Default string");
    if invalido {
        hostname.trim().to_string()
    } else {
        d.to_string()
    }
}

/// `(corto, largo)` a partir de `/etc/os-release`.
///
/// El corto es `NAME VERSION_ID` (`NixOS 26.11`); el largo, `PRETTY_NAME`
/// (`NixOS 26.11 (Zokor)`). Si falta `PRETTY_NAME` se usa el corto.
pub fn parsear_os_release(txt: &str) -> (String, String) {
    let mut name = String::new();
    let mut version_id = String::new();
    let mut pretty = String::new();
    for linea in txt.lines() {
        let linea = linea.trim();
        let Some((clave, valor)) = linea.split_once('=') else {
            continue;
        };
        let valor = valor
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        match clave.trim() {
            "NAME" => name = valor,
            "VERSION_ID" => version_id = valor,
            "PRETTY_NAME" => pretty = valor,
            _ => {}
        }
    }
    let corto = match (name.is_empty(), version_id.is_empty()) {
        (false, false) => format!("{name} {version_id}"),
        (false, true) => name,
        _ => String::new(),
    };
    let largo = if pretty.is_empty() {
        corto.clone()
    } else {
        pretty
    };
    (corto, largo)
}

fn leer(ruta: &str) -> String {
    fs::read_to_string(ruta).unwrap_or_default()
}

/// Lee la identidad real del sistema. Los campos que no se puedan leer quedan
/// vacios y la cabecera simplemente no los pinta.
pub fn leer_maquina() -> Maquina {
    let dmi = leer("/sys/class/dmi/id/product_name");
    let hostname = leer("/etc/hostname");
    let (so, so_largo) = parsear_os_release(&leer("/etc/os-release"));
    Maquina {
        nombre: nombre_equipo(&dmi, &hostname),
        so,
        so_largo,
        kernel: leer("/proc/sys/kernel/osrelease").trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usa_el_nombre_comercial_del_dmi() {
        assert_eq!(nombre_equipo("MS-S1 MAX\n", "ms1\n"), "MS-S1 MAX");
    }

    #[test]
    fn si_el_dmi_esta_vacio_manda_el_hostname() {
        assert_eq!(nombre_equipo("", "ms1"), "ms1");
        assert_eq!(nombre_equipo("   \n", "ms1"), "ms1");
        assert_eq!(
            nombre_equipo("To Be Filled By O.E.M.", "ms1"),
            "ms1",
            "plantilla del fabricante, no un nombre"
        );
        assert_eq!(nombre_equipo("System Product Name", "ms1"), "ms1");
        assert_eq!(nombre_equipo("Default string", "ms1"), "ms1");
    }

    #[test]
    fn os_release_de_esta_maquina() {
        let txt = r#"NAME="NixOS"
ID=nixos
VERSION="26.11 (Zokor)"
VERSION_ID="26.11"
PRETTY_NAME="NixOS 26.11 (Zokor)"
"#;
        let (corto, largo) = parsear_os_release(txt);
        assert_eq!(corto, "NixOS 26.11");
        assert_eq!(largo, "NixOS 26.11 (Zokor)");
    }

    #[test]
    fn os_release_sin_pretty_name_ni_version() {
        let (corto, largo) = parsear_os_release("NAME=Debian\n");
        assert_eq!(corto, "Debian");
        assert_eq!(largo, "Debian");
        assert_eq!(parsear_os_release(""), (String::new(), String::new()));
        // Comillas simples y espacios alrededor del `=` tambien valen.
        let (c, _) = parsear_os_release("NAME = 'Arch Linux'\nVERSION_ID = \"1\"\n");
        assert_eq!(c, "Arch Linux 1");
    }

    #[test]
    fn lee_la_maquina_real() {
        let m = leer_maquina();
        assert!(!m.nombre.is_empty(), "sin nombre no hay cabecera");
        assert!(!m.kernel.is_empty(), "sin kernel no hay cabecera");
        assert!(!m.so.is_empty(), "sin SO no hay cabecera");
    }
}
