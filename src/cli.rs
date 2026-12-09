//! Parseo de la línea de comandos, separado de `main` para poder testearlo.
//!
//! Regla: un argumento desconocido o un valor inválido **falla** (código 2).
//! Antes se avisaba y se seguía con los valores por defecto, con lo que un
//! `--por 11434` arrancaba el panel contra otro puerto sin que el operador lo
//! supiera.

use crate::graph::Estilo;

/// Opciones efectivas del panel.
#[derive(Debug, Clone, PartialEq)]
pub struct Opciones {
    pub host: String,
    pub puerto: Option<u16>,
    pub once: bool,
    pub json: bool,
    pub ttft: bool,
    pub jsonl: Option<String>,
    pub estilo: Estilo,
}

impl Default for Opciones {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            puerto: None,
            once: false,
            json: false,
            ttft: false,
            jsonl: None,
            estilo: Estilo::Braille,
        }
    }
}

/// Qué hacer tras parsear.
#[derive(Debug, Clone, PartialEq)]
pub enum Accion {
    Ejecutar(Opciones),
    Ayuda,
    Version,
}

fn valor<I: Iterator<Item = String>>(args: &mut I, flag: &str) -> Result<String, String> {
    args.next()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{flag} necesita un valor"))
}

/// Aplica los argumentos sobre `base` (que ya trae los valores del entorno).
///
/// `--json` y `--jsonl` implican `--once`: una línea/snapshot no tiene sentido
/// en el bucle de la TUI y antes se ignoraban en silencio.
pub fn parsear<I: Iterator<Item = String>>(mut args: I, mut o: Opciones) -> Result<Accion, String> {
    while let Some(a) = args.next() {
        match a.as_str() {
            "--host" => o.host = valor(&mut args, "--host")?,
            "--port" => {
                let v = valor(&mut args, "--port")?;
                let p: u16 = v
                    .parse()
                    .map_err(|_| format!("puerto inválido '{v}' (1-65535)"))?;
                if p == 0 {
                    return Err("puerto inválido '0' (1-65535)".to_string());
                }
                o.puerto = Some(p);
            }
            "--once" => o.once = true,
            "--json" => {
                o.json = true;
                o.once = true;
            }
            "--ttft" => o.ttft = true,
            "--jsonl" => {
                o.jsonl = Some(valor(&mut args, "--jsonl")?);
                o.once = true;
            }
            "--graph" => {
                let v = valor(&mut args, "--graph")?;
                o.estilo = Estilo::parsear(&v).ok_or_else(|| {
                    format!("estilo de gráfica inválido '{v}' (braille|ascii|bloques)")
                })?;
            }
            "-V" | "--version" => return Ok(Accion::Version),
            "-h" | "--help" => return Ok(Accion::Ayuda),
            otro => return Err(format!("argumento desconocido '{otro}' (usa --help)")),
        }
    }
    Ok(Accion::Ejecutar(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Accion, String> {
        parsear(args.iter().map(|s| s.to_string()), Opciones::default())
    }

    #[test]
    fn opciones_normales() {
        let a = parse(&["--host", "localhost", "--port", "11434", "--once"]).expect("ok");
        let Accion::Ejecutar(o) = a else {
            panic!("no es ejecutar")
        };
        assert_eq!(o.host, "localhost");
        assert_eq!(o.puerto, Some(11434));
        assert!(o.once);
    }

    #[test]
    fn json_y_jsonl_implican_once() {
        let Accion::Ejecutar(o) = parse(&["--json"]).expect("ok") else {
            panic!()
        };
        assert!(o.json && o.once);
        let Accion::Ejecutar(o) = parse(&["--jsonl", "/tmp/x"]).expect("ok") else {
            panic!()
        };
        assert_eq!(o.jsonl.as_deref(), Some("/tmp/x"));
        assert!(o.once, "sin --once el histórico no se escribiría");
    }

    #[test]
    fn argumento_desconocido_falla() {
        let e = parse(&["--por", "11434"]).expect_err("debe fallar");
        assert!(e.contains("--por"), "{e}");
        // El valor `11434` tampoco se ignora: primero falla la bandera.
    }

    #[test]
    fn puerto_invalido_falla_en_vez_de_ignorarse() {
        let e = parse(&["--port", "abc"]).expect_err("debe fallar");
        assert!(e.contains("abc"), "{e}");
        let e = parse(&["--port", "0"]).expect_err("debe fallar");
        assert!(e.contains("0"), "{e}");
    }

    #[test]
    fn grafica_invalida_falla() {
        let e = parse(&["--graph", "basura"]).expect_err("debe fallar");
        assert!(e.contains("basura"), "{e}");
    }

    #[test]
    fn faltan_valores() {
        assert!(parse(&["--port"]).is_err());
        assert!(parse(&["--graph"]).is_err());
    }

    #[test]
    fn ayuda_y_version() {
        assert_eq!(parse(&["-h"]).unwrap(), Accion::Ayuda);
        assert_eq!(parse(&["--version"]).unwrap(), Accion::Version);
    }
}
