//! `nexo-panel`: panel TUI de metricas.

use std::io;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use nexo_panel::cli::{self, Accion, Opciones};
use nexo_panel::collect;
use nexo_panel::energia;
use nexo_panel::graph::Estilo;
use nexo_panel::history::History;
use nexo_panel::jsonl;
use nexo_panel::model::{Meta, Msg, Snapshot, SCHEMA};
use nexo_panel::ui;

fn ahora_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn main() -> Result<()> {
    let puerto_env = std::env::var("NEXO_PANEL_PORT").ok();
    let base = Opciones {
        host: std::env::var("NEXO_PANEL_HOST").unwrap_or_else(|_| "127.0.0.1".to_string()),
        puerto: match puerto_env {
            Some(v) => match v.parse() {
                Ok(p) => Some(p),
                Err(_) => {
                    eprintln!("nexo-panel: NEXO_PANEL_PORT='{v}' no es un puerto; lo ignoro");
                    None
                }
            },
            None => None,
        },
        ttft: std::env::var("NEXO_PANEL_TTFT")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false),
        jsonl: std::env::var("NEXO_PANEL_JSONL")
            .ok()
            .filter(|s| !s.is_empty()),
        estilo: Estilo::por_defecto(),
        ..Default::default()
    };
    let bruto = match cli::parsear(std::env::args().skip(1), base) {
        Ok(a) => a,
        Err(e) => {
            // Un flag mal escrito no puede arrancar el panel con otros valores.
            eprintln!("nexo-panel: {e}");
            std::process::exit(2);
        }
    };
    let Opciones {
        host,
        puerto: puerto_fijado,
        once,
        json,
        ttft,
        jsonl: jsonl_dir,
        estilo: estilo_inicial,
    } = match bruto {
        Accion::Ejecutar(o) => o,
        Accion::Version => {
            println!("nexo-panel {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Accion::Ayuda => {
            println!(
                "nexo-panel [--host H] [--port P] [--once] [--json] [--jsonl DIR] [--ttft] [--graph bloques|braille|ascii]"
            );
            println!();
            println!("  --host   host de llama-server (por defecto NEXO_PANEL_HOST o 127.0.0.1)");
            println!(
                "  --port   puerto (por defecto NEXO_PANEL_PORT; si no, autodeteccion en {:?}; si no, 8082)",
                collect::llm::PUERTOS_CANDIDATOS
            );
            println!("  --once   una muestra y salir (sin TTY)");
            println!("  --json   snapshot JSON (implica --once)");
            println!("  --jsonl  anexa una linea por muestra a DIR (implica --once)");
            println!(
                "  --ttft   sonda activa de TTFT (primer token de contenido; perturba el motor)"
            );
            println!("  --graph  estilo de grafica: braille | ascii | bloques (defecto braille)");
            println!("  --version  version del binario");
            println!();
            println!("La TUI se adapta: paneles con grafica >= 110x38, barras y los 11");
            println!("paneles en una pantalla >= 76x22, y lista de una linea por debajo.");
            println!(
                "Teclas: q o Ctrl-C salir · r repintar · g grafico · h ayuda (flechas desplazan)."
            );
            return Ok(());
        }
    };
    let mut estilo: Estilo = estilo_inicial;
    if jsonl_dir.is_some() && !once {
        eprintln!(
            "nexo-panel: --jsonl solo se aplica con --once (el historico se escribe por muestra)"
        );
    }

    // El motor cambia de puerto mas a menudo que el panel: el gpt-oss-120b de
    // :8082 se retiro el 2026-11-08 y el primario paso a :11434. Si no hay
    // puerto explicito, se prueba la lista de candidatos.
    let (port, autodetectado) = match puerto_fijado {
        Some(p) => (p, false),
        None => match collect::llm::detectar_puerto(&host) {
            Some(p) => (p, true),
            None => (8082, false),
        },
    };
    let modelo = collect::llm::detectar_modelo(&host, port);
    let ident = collect::maquina::leer_maquina();
    if once || std::env::var("NEXO_PANEL_VERBOSE").is_ok() {
        eprintln!(
            "nexo-panel: {} · {} · {} · llm {host}:{port} {}{}",
            ident.nombre,
            ident.so,
            ident.kernel,
            if modelo.is_empty() {
                "(modelo desconocido)"
            } else {
                modelo.as_str()
            },
            if autodetectado {
                " [autodetectado]"
            } else {
                ""
            }
        );
    }

    // Metadatos comunes a TUI, --json y --jsonl: sin `ts` ni `schema` una serie
    // historica no se puede ordenar ni interpretar.
    let meta = Meta {
        schema: SCHEMA,
        ts_unix_ms: ahora_ms(),
        window_s: 0.0,
        version: env!("CARGO_PKG_VERSION").to_string(),
        host: host.clone(),
        puerto: port,
        modelo: modelo.clone(),
        maquina: ident.nombre,
        so: ident.so,
        so_largo: ident.so_largo,
        kernel: ident.kernel,
    };

    let (tx, rx) = mpsc::channel::<Msg>();
    collect::hw::spawn(tx.clone(), Duration::from_millis(500));
    collect::llm::spawn(tx.clone(), host.clone(), port, Duration::from_secs(1));
    collect::state::spawn(tx.clone(), Duration::from_secs(5));
    collect::gov::spawn(tx.clone(), Duration::from_secs(5));
    collect::perf::spawn(tx.clone(), port, Duration::from_secs(5));
    collect::procs::spawn(tx.clone(), Duration::from_secs(5));
    collect::nvidia::spawn(tx.clone(), Duration::from_secs(2));
    if ttft {
        collect::ttft::spawn(tx, host, port, modelo, Duration::from_secs(30));
    }

    if once {
        let mut snap = Snapshot {
            meta: meta.clone(),
            ..Default::default()
        };
        // Bit por colector: 1 hw, 2 llm, 4 gov, 8 state, 16 perf, 32 procs,
        // 64 ttft, 128 nvidia.
        const B_TODOS: u8 = 1 | 2 | 4 | 8 | 16 | 32 | 128;
        let mut recibido: u8 = 0;
        let mut hw_muestras: u32 = 0;
        let necesario: u8 = if ttft { B_TODOS | 64 } else { B_TODOS };
        let t0 = std::time::Instant::now();
        while t0.elapsed() < Duration::from_millis(4500) {
            while let Ok(m) = rx.try_recv() {
                recibido |= match &m {
                    Msg::Hw(_) => 1,
                    Msg::Llm(_) => 2,
                    Msg::Gov(_) => 4,
                    Msg::State(_) => 8,
                    Msg::Perf(_) => 16,
                    Msg::Procs(_) => 32,
                    Msg::Ttft(_) => 64,
                    Msg::Nvidia(_) => 128,
                };
                match m {
                    Msg::Hw(s) => {
                        // Las tasas (CPU, red, disco) necesitan dos muestras:
                        // con una sola, `--once` publicaba 0.0 MB/s.
                        hw_muestras = hw_muestras.saturating_add(1);
                        snap.hw = *s;
                    }
                    Msg::Llm(s) => snap.llm = *s,
                    Msg::Gov(s) => snap.gov = *s,
                    Msg::State(s) => snap.state = *s,
                    Msg::Perf(s) => snap.perf = *s,
                    Msg::Nvidia(s) => snap.nvidia = *s,
                    Msg::Procs(p) => snap.procs = p,
                    Msg::Ttft(v) => snap.ttft_ms = v,
                }
            }
            if recibido & necesario == necesario && hw_muestras >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // `events/s` tambien necesita dos lecturas; el colector muestrea cada
        // 5 s y `--once` no puede esperar tanto, asi que se mide aqui 1 s.
        let mut prev_estado = collect::state::Prev::default();
        let _ = collect::state::muestrear(&mut prev_estado);
        std::thread::sleep(Duration::from_millis(1000));
        snap.state = collect::state::muestrear(&mut prev_estado);

        snap.meta.ts_unix_ms = ahora_ms();
        snap.meta.window_s = t0.elapsed().as_secs_f32();
        snap.energia = energia::coste(
            snap.hw.pkg_w,
            snap.hw.pkg_w_ok,
            snap.hw.gpu_w,
            snap.llm.tok_s,
        );
        snap.listo = true;

        if let Some(dir) = &jsonl_dir {
            let linea = serde_json::to_string(&snap)?;
            match jsonl::escribir(Path::new(dir), &linea) {
                Ok(ruta) => eprintln!("nexo-panel: linea anexada a {}", ruta.display()),
                Err(e) => {
                    // Un timer systemd no puede dar por bueno un histórico que
                    // no se escribió.
                    return Err(anyhow::anyhow!(
                        "no se pudo escribir el historico en {dir}: {e}"
                    ));
                }
            }
            let dias = std::env::var("NEXO_PANEL_JSONL_DIAS")
                .ok()
                .and_then(|d| d.parse().ok())
                .unwrap_or(7);
            let borrados = jsonl::limpiar(Path::new(dir), dias);
            if borrados > 0 {
                eprintln!("nexo-panel: {borrados} ficheros de historico borrados (> {dias} dias)");
            }
        }

        if json {
            println!("{}", serde_json::to_string_pretty(&snap)?);
            return Ok(());
        }
        let estado_llm = if !snap.llm.ok {
            "caido"
        } else if snap.llm.tok_s < 1.0 {
            "idle"
        } else {
            "ok"
        };
        let ttft_txt = match snap.ttft_ms {
            Some(ms) => format!("{ms:.0} ms"),
            None => "n/d".into(),
        };
        let perf_txt = if snap.perf.disponible {
            let l1 = match snap.perf.l1_miss_pct {
                Some(v) => format!("{v:.1}%"),
                None => "n/d".into(),
            };
            format!(
                "perf ipc {:.2} L1 {} (pid {} {})",
                snap.perf.ipc, l1, snap.perf.pid, snap.perf.proceso
            )
        } else {
            format!(
                "perf n/d ({})",
                if snap.perf.motivo.is_empty() {
                    "sin datos"
                } else {
                    snap.perf.motivo.as_str()
                }
            )
        };
        let brier_txt = if snap.gov.decisiones_verificadas == 0 {
            "n/d".to_string()
        } else if snap.gov.brier_fiable {
            format!(
                "{:.3} (n={})",
                snap.gov.brier, snap.gov.decisiones_verificadas
            )
        } else {
            format!(
                "{:.3} (n={}, sin muestra)",
                snap.gov.brier, snap.gov.decisiones_verificadas
            )
        };
        let opt = |v: Option<f32>| v.map(|x| format!("{x:.0}")).unwrap_or("n/d".into());
        let pot = |p: Option<f32>, l: Option<f32>| match (p, l) {
            (Some(a), Some(b)) => format!("{a:.0}/{b:.0}W"),
            (Some(a), None) => format!("{a:.0}/n/dW"),
            (None, Some(b)) => format!("n/d/{b:.0}W"),
            (None, None) => "n/dW".into(),
        };
        let rtx_txt = match snap.nvidia.gpus.first() {
            Some(g) if snap.nvidia.disponible => format!(
                "rtx {}% {:.1}/{:.0}G {}C {}",
                opt(g.util_pct),
                g.mem_used_mib / 1024.0,
                g.mem_total_mib / 1024.0,
                opt(g.temp_c),
                pot(g.power_w, g.power_limit_w)
            ),
            _ => format!(
                "rtx n/d ({})",
                if snap.nvidia.motivo.is_empty() {
                    "sin datos"
                } else {
                    snap.nvidia.motivo.as_str()
                }
            ),
        };
        println!(
            "cpu {:.0}% {:.0} MHz {} {} | ram {:.1}/{:.1} GiB | gtt {:.1} | igpu {} {} | {}",
            snap.hw.cpu_pct,
            snap.hw.cpu_mhz,
            if snap.hw.cpu_temp_ok {
                format!("{:.0}C", snap.hw.cpu_temp_c)
            } else {
                "n/d".into()
            },
            if snap.hw.pkg_w_ok {
                format!("{:.0}W", snap.hw.pkg_w)
            } else {
                "n/d".into()
            },
            snap.hw.ram_used_gib,
            snap.hw.ram_total_gib,
            snap.hw.gtt_gib,
            if snap.hw.gpu_busy_ok {
                format!("{:.0}%", snap.hw.gpu_busy)
            } else {
                "n/d".into()
            },
            if snap.hw.gpu_power_ok {
                format!("{:.1}W", snap.hw.gpu_w)
            } else {
                "n/d".into()
            },
            rtx_txt
        );
        let ctx_txt = match snap.llm.ctx_usado {
            Some(v) if snap.llm.n_ctx > 0 => format!("{v:.0}/{}", snap.llm.n_ctx),
            Some(v) => format!("{v:.0}"),
            None if snap.llm.n_ctx > 0 => format!("n/d/{}", snap.llm.n_ctx),
            None => "n/d".to_string(),
        };
        let coste_txt = match &snap.energia {
            Some(e) => format!(" | {:.2} Wh/1k ({})", e.wh_1k, e.fuente),
            None => String::new(),
        };
        println!(
            "llm {} | {:.1} t/s | ttft {} | ctx {} | total {:.0} | {}{}",
            estado_llm,
            snap.llm.tok_s,
            ttft_txt,
            ctx_txt,
            snap.llm.predicted_total,
            if snap.llm.modelo.is_empty() {
                "?"
            } else {
                snap.llm.modelo.as_str()
            },
            coste_txt
        );
        let red_txt = if snap.hw.net_up {
            let vel = if snap.hw.net_mbit > 0 {
                format!(" {}Mb/s", snap.hw.net_mbit)
            } else {
                String::new()
            };
            format!(
                "red {:.1}/{:.1} MB/s ({}{vel})",
                snap.hw.net_rx_mbs, snap.hw.net_tx_mbs, snap.hw.net_iface
            )
        } else {
            format!("red n/d ({} down)", snap.hw.net_iface)
        };
        let psi_txt = if snap.hw.psi_ok {
            format!(
                "psi {:.1}/{:.1}/{:.1}",
                snap.hw.psi_cpu, snap.hw.psi_mem, snap.hw.psi_io
            )
        } else {
            "psi n/d".to_string()
        };
        println!(
            "{} | {} | {} | disco {:.0} iops {:.2} ms",
            perf_txt, psi_txt, red_txt, snap.hw.disk_iops, snap.hw.disk_lat_ms
        );
        println!(
            "gov HITL {} | Brier {} | mrr {} recall {} | up {}",
            snap.gov.hitl_pendientes,
            brier_txt,
            if snap.state.idx_ok {
                format!("{:.3}", snap.state.mrr)
            } else {
                "n/d".into()
            },
            if snap.state.idx_ok {
                format!("{:.1}%", snap.state.recall10 * 100.0)
            } else {
                "n/d".into()
            },
            snap.state.uptime
        );
        return Ok(());
    }

    let hook_previo = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Un panic no puede dejar el terminal en raw mode ni en pantalla
        // alternativa: el operador se queda sin prompt.
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        hook_previo(info);
    }));
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(out);
    let mut terminal = Terminal::new(backend)?;

    let mut snap = Snapshot {
        meta: meta.clone(),
        ..Default::default()
    };
    let mut hist = History::new(480);
    let mut ayuda = false;
    let mut scroll: u16 = 0;
    let mut sucio = true;
    let mut visto_hw = false;
    let mut visto_llm = false;
    let res = (|| -> Result<()> {
        loop {
            while let Ok(m) = rx.try_recv() {
                match m {
                    Msg::Hw(s) => {
                        hist.push("cpu", s.cpu_pct);
                        hist.push(
                            "mem",
                            if s.ram_total_gib > 0.0 {
                                100.0 * s.ram_used_gib / s.ram_total_gib
                            } else {
                                0.0
                            },
                        );
                        // Sin fuente no se inventa una muestra de 0 en la serie.
                        if s.gpu_busy_ok {
                            hist.push("gpu", s.gpu_busy);
                        }
                        hist.push("disk", s.disk_r_mbs + s.disk_w_mbs);
                        hist.push("net", s.net_rx_mbs + s.net_tx_mbs);
                        if s.psi_ok {
                            hist.push("psi", s.psi_cpu);
                        }
                        snap.energia = energia::coste(s.pkg_w, s.pkg_w_ok, s.gpu_w, snap.llm.tok_s);
                        snap.hw = *s;
                        visto_hw = true;
                    }
                    Msg::Llm(s) => {
                        hist.push("tok_s", s.tok_s);
                        snap.energia =
                            energia::coste(snap.hw.pkg_w, snap.hw.pkg_w_ok, snap.hw.gpu_w, s.tok_s);
                        snap.llm = *s;
                        visto_llm = true;
                    }
                    Msg::Gov(s) => snap.gov = *s,
                    Msg::State(s) => {
                        hist.push("events", s.events_s);
                        snap.state = *s;
                    }
                    Msg::Perf(s) => snap.perf = *s,
                    Msg::Nvidia(s) => {
                        // Sin dato de utilizacion (`[N/A]`) no se inventa una
                        // muestra de 0 en el historico.
                        if let Some(u) = s.gpus.first().and_then(|g| g.util_pct) {
                            if s.disponible {
                                hist.push("rtx", u);
                            }
                        }
                        snap.nvidia = *s;
                    }
                    Msg::Procs(p) => snap.procs = p,
                    Msg::Ttft(v) => snap.ttft_ms = v,
                }
                snap.listo = visto_hw && visto_llm;
                sucio = true;
            }
            if sucio {
                terminal.draw(|f| ui::draw(f, &snap, &hist, ayuda, scroll, estilo))?;
                sucio = false;
            }
            if event::poll(Duration::from_millis(120))? {
                match event::read()? {
                    Event::Resize(_, _) => sucio = true,
                    Event::Key(k) => match k.code {
                        // `q` siempre sale; en la ayuda, la cierra (no se
                        // abandona el panel por error al leerla).
                        KeyCode::Char('q') => {
                            if ayuda {
                                ayuda = false;
                                scroll = 0;
                                sucio = true;
                            } else {
                                break;
                            }
                        }
                        // Ctrl-C no llega a la TUI como señal en raw mode: se
                        // atiende como tecla, que es lo que espera el operador.
                        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                            break;
                        }
                        KeyCode::Esc => {
                            if ayuda {
                                ayuda = false;
                                scroll = 0;
                                sucio = true;
                            } else {
                                break;
                            }
                        }
                        KeyCode::Char('h') | KeyCode::Char('?') => {
                            ayuda = !ayuda;
                            scroll = 0;
                            sucio = true;
                        }
                        KeyCode::Char('r') => sucio = true,
                        KeyCode::Up | KeyCode::Char('k') if ayuda => {
                            scroll = scroll.saturating_sub(1);
                            sucio = true;
                        }
                        KeyCode::Down | KeyCode::Char('j') if ayuda => {
                            let visible = terminal.size()?.height.saturating_sub(2);
                            let total = ui::alto_ayuda(&snap, terminal.size()?.width);
                            scroll = (scroll + 1).min(total.saturating_sub(visible));
                            sucio = true;
                        }
                        KeyCode::Char('g') if !ayuda => {
                            estilo = match estilo {
                                Estilo::Bloques => Estilo::Braille,
                                Estilo::Braille => Estilo::Ascii,
                                Estilo::Ascii => Estilo::Bloques,
                            };
                            sucio = true;
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        Ok(())
    })();

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    res
}
