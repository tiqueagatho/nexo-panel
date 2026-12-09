//! Render de la TUI: un dashboard adaptativo.
//!
//! Tres modos segun el tamano del terminal:
//! - `Completo` (>= 110x38): paneles con grafica de area y todo el detalle.
//! - `Compacto` (>= 76x22): los 11 paneles en una pantalla, con barra o
//!   sparkline de una fila delante de la metrica (portatil, SSH).
//! - `Lista` (< 76x22): una linea por metrica, sin bordes.
//!
//! Cada metrica se pinta en un unico panel; los modos solo cambian la
//! geometria y el formato (area vs barra), nunca duplican valores.

use crate::ayuda;
use crate::graph::{self, Estilo};
use crate::history::History;
use crate::model::{GovSample, HwSample, LlmSample, PerfSample, Snapshot};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;
use std::collections::VecDeque;

// ── modo de pantalla ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modo {
    Completo,
    Compacto,
    Lista,
}

pub fn modo(ancho: u16, alto: u16) -> Modo {
    if ancho >= 110 && alto >= 38 {
        Modo::Completo
    } else if ancho >= 76 && alto >= 22 {
        Modo::Compacto
    } else {
        Modo::Lista
    }
}

// ── primitivas: barra y sparkline de una fila ────────────────────────────

const BLOQUES: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Barra horizontal de `ancho` celdas para un porcentaje 0-100.
///
/// Un valor > 0 siempre pinta al menos una celda: redondear a 0 haria que un
/// 3 % pareciera inactivo. `NaN`/infinito se pintan como 0 (no hay valor).
pub fn barra(pct: f32, ancho: usize) -> String {
    if ancho == 0 {
        return String::new();
    }
    let pct = if pct.is_finite() {
        pct.clamp(0.0, 100.0)
    } else {
        0.0
    };
    let mut llenas = ((pct / 100.0) * ancho as f32).round() as usize;
    if pct > 0.0 {
        llenas = llenas.max(1);
    }
    let llenas = llenas.min(ancho);
    let mut s = String::with_capacity(ancho);
    for i in 0..ancho {
        s.push(if i < llenas { '█' } else { '░' });
    }
    s
}

fn nivel(v: f32, escala: f32) -> char {
    if !v.is_finite() || escala <= 0.0 {
        return BLOQUES[0];
    }
    let f = (v / escala).clamp(0.0, 1.0);
    let i = (f * 7.0).round() as usize;
    BLOQUES[i.min(7)]
}

/// Sparkline de una fila con los ultimos `ancho` valores de la serie.
///
/// No rellena huecos: si solo hay 3 muestras, salen 3 celdas (un relleno a la
/// izquierda se leeria como historico que no existe).
pub fn sparklinea(data: Option<&VecDeque<f32>>, ancho: usize, escala: f32) -> String {
    let Some(d) = data else {
        return String::new();
    };
    let n = d.len().min(ancho);
    if n == 0 {
        return String::new();
    }
    let escala = if escala > 0.0 { escala } else { 1.0 };
    d.iter()
        .skip(d.len() - n)
        .map(|v| nivel(*v, escala))
        .collect()
}

// ── helpers de formato ───────────────────────────────────────────────────

fn color(pct: f32, aviso: f32, critico: f32) -> Color {
    if pct >= critico {
        Color::Red
    } else if pct >= aviso {
        Color::Yellow
    } else {
        Color::Green
    }
}

fn pct_mem(h: &HwSample) -> f32 {
    if h.ram_total_gib > 0.0 {
        100.0 * h.ram_used_gib / h.ram_total_gib
    } else {
        0.0
    }
}

/// Color del panel LLM: mas tokens/s es MEJOR (al contrario que CPU/GPU, donde
/// mas uso es peor). Un motor caido siempre es rojo aunque marque 0 t/s.
fn color_llm(s: &LlmSample) -> Color {
    if !s.ok {
        Color::Red
    } else if s.tok_s < 1.0 {
        Color::Gray
    } else if s.tok_s < 15.0 {
        Color::Yellow
    } else {
        Color::Green
    }
}

fn estado_llm(s: &LlmSample) -> &'static str {
    if !s.ok {
        "caído"
    } else if s.tok_s < 1.0 {
        "idle"
    } else {
        "ok"
    }
}

/// TTFT como texto: `n/d` si la sonda esta desactivada o fallo.
fn texto_ttft(ms: Option<f32>) -> String {
    match ms {
        Some(v) => format!("{v:.0}ms"),
        None => "n/d".into(),
    }
}

/// `4/180W`, `4/n/dW` o `n/dW`: la pareja potencia/limite sin inventar ceros.
fn texto_potencia(p: Option<f32>, limite: Option<f32>) -> String {
    match (p, limite) {
        (Some(a), Some(b)) => format!("{a:.0}/{b:.0}W"),
        (Some(a), None) => format!("{a:.0}/n/dW"),
        (None, Some(b)) => format!("n/d/{b:.0}W"),
        (None, None) => "n/dW".to_string(),
    }
}

/// `12` o `n/d`: un campo que el driver no publica no se pinta como 0.
fn opt(v: Option<f32>, dec: usize) -> String {
    match v {
        Some(x) => format!("{x:.dec$}"),
        None => "n/d".into(),
    }
}

fn texto_ipc(p: &PerfSample) -> String {
    if p.disponible {
        format!("{:.2}", p.ipc)
    } else {
        "n/d".into()
    }
}

fn texto_l1(p: &PerfSample) -> String {
    match (p.disponible, p.l1_miss_pct) {
        (true, Some(v)) => format!("{v:.1}%"),
        _ => "n/d".into(),
    }
}

/// Brier con el tamano de muestra en formato corto.
/// `*` marca que la muestra es insuficiente: con una sola decision el numero
/// es ruido, no calibracion.
fn texto_brier_panel(g: &GovSample) -> String {
    if g.decisiones_verificadas == 0 {
        "n/d".to_string()
    } else if g.brier_fiable {
        format!("{:.3}", g.brier)
    } else {
        format!("{:.3}*·n={}", g.brier, g.decisiones_verificadas)
    }
}

/// Tira de hilos: una celda por hilo (8 niveles), recortada al ancho.
pub fn tira_hilos(cores: &[f32], ancho: usize) -> String {
    let n = cores.len().min(ancho.max(1));
    cores.iter().take(n).map(|c| nivel(*c, 100.0)).collect()
}

/// Marcas cada 8 hilos (`0       8       16     `).
pub fn marcas_hilos(n: usize, ancho: usize) -> String {
    let n = n.min(ancho.max(1));
    let mut v: Vec<char> = vec![' '; n];
    for i in (0..n).step_by(8) {
        for (k, ch) in i.to_string().chars().enumerate() {
            if i + k < n {
                v[i + k] = ch;
            }
        }
    }
    v.into_iter().collect()
}

// ── resumen de una linea (modos Compacto y Lista) ────────────────────────

/// Lo que ocupa una fila: color, grafico (barra o sparkline), metricas y una
/// segunda linea opcional que solo se pinta si el panel tiene alto para ella.
struct Breve {
    color: Color,
    grafico: String,
    texto: String,
    extra: String,
}

fn ancho_grafico(ancho: usize) -> usize {
    if ancho >= 90 {
        14
    } else if ancho >= 50 {
        10
    } else {
        8
    }
}

fn breve_llm(s: &Snapshot, h: &History, ancho: usize) -> Breve {
    let g = sparklinea(
        h.get("tok_s"),
        ancho_grafico(ancho),
        h.pico("tok_s").max(10.0),
    );
    // El coste energetico importa mas que el numero exacto de contexto en el
    // portatil: se queda en la linea, con el contexto abreviado en k.
    let coste = texto_coste(s);
    let mut texto = format!("{:.0}t/s {coste} {}", s.llm.tok_s, texto_ctx(&s.llm));
    if !s.llm.ok {
        texto.push_str(" caído");
    } else if s.llm.tok_s < 1.0 {
        texto.push_str(" idle");
    }
    if s.ttft_ms.is_some() {
        texto.push_str(&format!(" ttft {}", texto_ttft(s.ttft_ms)));
    }
    Breve {
        color: color_llm(&s.llm),
        grafico: g,
        texto,
        extra: format!(
            "prefill {:.0}t/s · cola {:.0}",
            s.llm.prompt_tok_s, s.llm.deferred
        ),
    }
}

/// `ctx 32/64k` (compacto): bajo 1000 tokens se enseña el número exacto y por
/// encima se abrevia en k (65536 → 64k, no 66k). Sin fuente, `n/d`.
fn texto_ctx(l: &LlmSample) -> String {
    let total = l.n_ctx as f32 / 1024.0;
    match l.ctx_usado {
        Some(v) if l.n_ctx > 0 => format!("ctx {}/{}k", tokens_cortos(v), total),
        Some(v) => format!("ctx {}", tokens_cortos(v)),
        None if l.n_ctx > 0 => format!("ctx n/d/{total:.0}k"),
        None => "ctx n/d".to_string(),
    }
}

fn tokens_cortos(v: f32) -> String {
    if v < 999.5 {
        format!("{v:.0}")
    } else {
        format!("{:.1}k", v / 1024.0)
    }
}

/// Contexto exacto para el modo Completo (`ctx 32/65536`).
fn texto_ctx_largo(l: &LlmSample) -> String {
    match l.ctx_usado {
        Some(v) if l.n_ctx > 0 => format!("ctx {v:.0}/{}", l.n_ctx),
        Some(v) => format!("ctx {v:.0}"),
        None if l.n_ctx > 0 => format!("ctx n/d/{}", l.n_ctx),
        None => "ctx n/d".to_string(),
    }
}

fn texto_coste(s: &Snapshot) -> String {
    match &s.energia {
        Some(e) => format!("{:.2}Wh/1k", e.wh_1k),
        None => "Wh n/d".to_string(),
    }
}

/// Valor con unidad, o `n/d` si la fuente no existe.
fn con_unidad(v: f32, ok: bool, unidad: &str, dec: usize) -> String {
    if ok {
        format!("{v:.dec$}{unidad}")
    } else {
        format!("n/d{unidad}")
    }
}

fn texto_temp(v: f32, ok: bool) -> String {
    con_unidad(v, ok, "°C", 0)
}

fn breve_cpu(s: &Snapshot, h: &History, ancho: usize) -> Breve {
    let mut texto = format!(
        "{:.0}% {:.1}G {}",
        s.hw.cpu_pct,
        s.hw.cpu_mhz / 1000.0,
        texto_temp(s.hw.cpu_temp_c, s.hw.cpu_temp_ok)
    );
    if ancho >= 46 {
        texto.push_str(&format!(
            " · IPC {} · L1 {}",
            texto_ipc(&s.perf),
            texto_l1(&s.perf)
        ));
    }
    let _ = h;
    Breve {
        color: color(s.hw.cpu_pct, 60.0, 85.0),
        grafico: barra(s.hw.cpu_pct, ancho_grafico(ancho)),
        texto,
        extra: if ancho >= 46 {
            format!("{} hilos · thr {}", s.hw.cores.len(), s.hw.throttle)
        } else {
            format!("IPC {} · L1 {}", texto_ipc(&s.perf), texto_l1(&s.perf))
        },
    }
}

fn breve_mem(s: &Snapshot, h: &History, ancho: usize) -> Breve {
    let mut texto = format!(
        "{:.0}% {:.0}/{:.0}G",
        pct_mem(&s.hw),
        s.hw.ram_used_gib,
        s.hw.ram_total_gib
    );
    if ancho >= 46 {
        texto.push_str(&format!(" · gtt {:.0}", s.hw.gtt_gib));
    }
    let _ = h;
    Breve {
        color: color(pct_mem(&s.hw), 75.0, 90.0),
        grafico: barra(pct_mem(&s.hw), ancho_grafico(ancho)),
        texto,
        extra: format!(
            "gtt {:.1} · zram {:.1} · swap {:.1}",
            s.hw.gtt_gib, s.hw.zram_used_gib, s.hw.swap_used_gib
        ),
    }
}

fn breve_igpu(s: &Snapshot, h: &History, ancho: usize) -> Breve {
    let hw = &s.hw;
    let texto = format!(
        "{} {} {} {}",
        con_unidad(hw.gpu_busy, hw.gpu_busy_ok, "%", 0),
        con_unidad(hw.gpu_mhz, hw.gpu_mhz_ok, "MHz", 0),
        texto_temp(hw.gpu_temp_c, hw.gpu_temp_ok),
        con_unidad(hw.gpu_w, hw.gpu_power_ok, "W", 0)
    );
    let _ = h;
    Breve {
        color: if hw.gpu_busy_ok {
            color(hw.gpu_busy, 70.0, 90.0)
        } else {
            Color::DarkGray
        },
        grafico: if hw.gpu_busy_ok {
            barra(hw.gpu_busy, ancho_grafico(ancho))
        } else {
            String::new()
        },
        texto,
        extra: format!("vram {:.1}G · gtt {:.1}", hw.vram_gib, hw.gtt_gib),
    }
}

fn breve_rtx(s: &Snapshot, h: &History, ancho: usize) -> Breve {
    let n = &s.nvidia;
    let _ = h;
    match n.gpus.first() {
        Some(g) if n.disponible => Breve {
            color: color(g.util_pct.unwrap_or(0.0), 70.0, 90.0),
            // Sin dato de utilizacion no se pinta barra (una barra vacia
            // parece "0 %" medido).
            grafico: g
                .util_pct
                .map(|u| barra(u, ancho_grafico(ancho)))
                .unwrap_or_default(),
            texto: format!(
                "{}% {:.1}/{:.0}G {}°C {}",
                opt(g.util_pct, 0),
                g.mem_used_mib / 1024.0,
                g.mem_total_mib / 1024.0,
                opt(g.temp_c, 0),
                texto_potencia(g.power_w, g.power_limit_w)
            ),
            extra: format!(
                "clk {}/{}MHz · fan {}",
                opt(g.clk_graphics_mhz, 0),
                opt(g.clk_mem_mhz, 0),
                g.fan_pct
                    .map(|v| format!("{v:.0}%"))
                    .unwrap_or("n/d".into())
            ),
        },
        _ => Breve {
            color: Color::DarkGray,
            grafico: String::new(),
            texto: if n.motivo.is_empty() {
                "sin datos".to_string()
            } else {
                n.motivo.clone()
            },
            extra: String::new(),
        },
    }
}

fn breve_net(s: &Snapshot, h: &History, ancho: usize) -> Breve {
    let g = sparklinea(h.get("net"), ancho_grafico(ancho), h.pico("net").max(1.0));
    let principal = s.hw.ifaces.first();
    let Some(p) = principal else {
        return Breve {
            color: Color::DarkGray,
            grafico: String::new(),
            texto: if s.hw.net_iface.is_empty() {
                "n/d (sin interfaces con IP)".to_string()
            } else {
                format!("n/d ({} sin portadora)", s.hw.net_iface)
            },
            extra: String::new(),
        };
    };
    // Una sola interfaz: sus tasas SON el total. Con varias, la linea lleva el
    // total y la segunda interfaz va en el `extra`.
    let texto = if s.hw.ifaces.len() == 1 {
        format!("{:.1}/{:.1}M {} {}", p.rx_mbs, p.tx_mbs, p.tipo, p.ipv4)
    } else {
        format!(
            "{:.1}/{:.1}M total · {} redes",
            s.hw.net_rx_mbs,
            s.hw.net_tx_mbs,
            s.hw.ifaces.len()
        )
    };
    let extra = if s.hw.ifaces.len() == 1 {
        format!("{} · err {}", p.nombre, s.hw.net_err)
    } else {
        s.hw.ifaces[1..]
            .iter()
            .take(2)
            .map(|i| format!("{} {} {:.1}/{:.1}M", i.nombre, i.ipv4, i.rx_mbs, i.tx_mbs))
            .collect::<Vec<_>>()
            .join(" · ")
    };
    Breve {
        color: if s.hw.net_up {
            Color::Blue
        } else {
            Color::DarkGray
        },
        grafico: g,
        texto,
        extra,
    }
}

fn breve_dsk(s: &Snapshot, h: &History, ancho: usize) -> Breve {
    Breve {
        color: Color::Magenta,
        grafico: sparklinea(
            h.get("disk"),
            ancho_grafico(ancho),
            h.pico("disk").max(10.0),
        ),
        texto: format!(
            "{:.1}M/s {:.0}iops {:.2}ms",
            s.hw.disk_r_mbs + s.hw.disk_w_mbs,
            s.hw.disk_iops,
            s.hw.disk_lat_ms
        ),
        extra: format!("r {:.1} · w {:.1} M/s", s.hw.disk_r_mbs, s.hw.disk_w_mbs),
    }
}

fn breve_psi(s: &Snapshot, h: &History, _ancho: usize) -> Breve {
    let _ = h;
    if !s.hw.psi_ok {
        return Breve {
            color: Color::DarkGray,
            grafico: String::new(),
            texto: "n/d (sin /proc/pressure)".to_string(),
            extra: format!(
                "load {:.1} · cpu {}",
                s.hw.load1,
                texto_temp(s.hw.cpu_temp_c, s.hw.cpu_temp_ok)
            ),
        };
    }
    let mini: String = [s.hw.psi_cpu, s.hw.psi_mem, s.hw.psi_io]
        .iter()
        .map(|v| nivel(*v, 25.0))
        .collect();
    Breve {
        color: Color::Cyan,
        grafico: mini,
        texto: format!(
            "{:.0}/{:.0}/{:.0}% cpu/mem/io",
            s.hw.psi_cpu, s.hw.psi_mem, s.hw.psi_io
        ),
        extra: format!(
            "load {:.1} · cpu {}",
            s.hw.load1,
            texto_temp(s.hw.cpu_temp_c, s.hw.cpu_temp_ok)
        ),
    }
}

fn breve_gov(s: &Snapshot, h: &History, ancho: usize) -> Breve {
    Breve {
        color: Color::Yellow,
        grafico: sparklinea(
            h.get("events"),
            ancho_grafico(ancho),
            h.pico("events").max(10.0),
        ),
        texto: format!(
            "{:.0}ev/s {:.0}MB HITL{} {}",
            s.state.events_s,
            s.state.events_mb,
            s.gov.hitl_pendientes,
            texto_brier_panel(&s.gov)
        ),
        extra: format!("{} {}/{}", s.state.fase, s.state.hechos, s.state.total),
    }
}

fn breve_idx(s: &Snapshot, h: &History, ancho: usize) -> Breve {
    let _ = h;
    if !s.state.idx_ok {
        return Breve {
            color: Color::DarkGray,
            grafico: String::new(),
            texto: "recall@10 n/d mrr n/d".to_string(),
            extra: String::new(),
        };
    }
    Breve {
        color: Color::Green,
        grafico: barra(s.state.recall10 * 100.0, ancho_grafico(ancho)),
        texto: format!(
            "recall@10 {:.0}% mrr {:.3}",
            s.state.recall10 * 100.0,
            s.state.mrr
        ),
        extra: String::new(),
    }
}

fn breve_top(s: &Snapshot, ancho: usize) -> Breve {
    let mut partes: Vec<String> = Vec::new();
    for p in s.procs.iter().take(if ancho >= 60 { 4 } else { 2 }) {
        partes.push(format!("{} {:.1}G", p.nombre, p.rss_mb / 1024.0));
    }
    Breve {
        color: Color::Yellow,
        grafico: String::new(),
        texto: if partes.is_empty() {
            "n/d".to_string()
        } else {
            partes.join(" · ")
        },
        extra: String::new(),
    }
}

// ── primitivas de panel ──────────────────────────────────────────────────

/// Panel con borde. Si hay serie y al menos 2 lineas de detalle, se pinta una
/// regla tenue entre la grafica y los numeros: con braille relleno una fila en
/// blanco se lee como parte del grafico y el texto queda pegado.
#[allow(
    clippy::too_many_arguments,
    reason = "es el constructor de un panel de ratatui: titulo, color, serie, escala, detalle y estilo"
)]
fn panel(
    f: &mut Frame,
    area: Rect,
    titulo: String,
    color: Color,
    data: Option<&VecDeque<f32>>,
    max: f32,
    detalle: Vec<Line>,
    estilo: Estilo,
) {
    let block = Block::bordered()
        .title(Span::styled(
            format!(" {titulo} "),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(Color::DarkGray));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let det = (detalle.len() as u16).min(inner.height);
    let regla = u16::from(data.is_some() && det >= 1 && inner.height > det + 1);
    // Sin serie no hay grafica que dejar arriba: el texto empieza en la
    // primera fila (antes se iba al fondo del panel).
    let gh = if data.is_some() {
        inner.height.saturating_sub(det + regla)
    } else {
        0
    };
    if gh > 0 {
        if let Some(d) = data {
            let lineas = graph::lineas(d, inner.width as usize, gh as usize, max, estilo, color);
            f.render_widget(
                Paragraph::new(lineas),
                Rect::new(inner.x, inner.y, inner.width, gh),
            );
        }
    }
    if regla == 1 {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "─".repeat(inner.width as usize),
                Style::default().fg(Color::DarkGray),
            ))),
            Rect::new(inner.x, inner.y + gh, inner.width, 1),
        );
    }
    if det > 0 {
        let usadas: Vec<Line> = detalle.into_iter().take(det as usize).collect();
        f.render_widget(
            Paragraph::new(usadas),
            Rect::new(inner.x, inner.y + gh + regla, inner.width, det),
        );
    }
}

fn linea(breve: &Breve) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    if !breve.grafico.is_empty() {
        spans.push(Span::styled(
            breve.grafico.clone(),
            Style::default().fg(breve.color),
        ));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::raw(breve.texto.clone()));
    Line::from(spans)
}

/// Panel corto (modos Compacto y Lista): titulo = nombre del panel.
fn panel_breve(f: &mut Frame, area: Rect, nombre: &str, breve: &Breve) {
    let mut det = vec![linea(breve)];
    if !breve.extra.is_empty() {
        det.push(Line::from(Span::styled(
            breve.extra.clone(),
            Style::default().fg(Color::Gray),
        )));
    }
    panel(
        f,
        area,
        nombre.to_string(),
        breve.color,
        None,
        0.0,
        det,
        Estilo::Braille,
    );
}

// ── paneles completos (grafica de area + detalle) ────────────────────────

fn pinta_llm(f: &mut Frame, area: Rect, s: &Snapshot, h: &History, estilo: Estilo) {
    let coste = match &s.energia {
        Some(e) => format!("{:.2} Wh/1k", e.wh_1k),
        None => "Wh/1k n/d".to_string(),
    };
    panel(
        f,
        area,
        "LLM".to_string(),
        color_llm(&s.llm),
        h.get("tok_s"),
        h.pico("tok_s").max(10.0),
        vec![
            Line::from(format!(
                "{:.0} t/s · {} · ttft {}",
                s.llm.tok_s,
                estado_llm(&s.llm),
                texto_ttft(s.ttft_ms)
            )),
            Line::from(format!(
                "{} · prefill {:.0} t/s",
                texto_ctx_largo(&s.llm),
                s.llm.prompt_tok_s
            )),
            Line::from(format!("cola {:.0} · {coste}", s.llm.deferred)),
        ],
        estilo,
    );
}

fn pinta_cpu(f: &mut Frame, area: Rect, s: &Snapshot, h: &History, estilo: Estilo) {
    let mut det = vec![
        Line::from(format!(
            "{:.0}MHz · {} · {} · thr {}",
            s.hw.cpu_mhz,
            texto_temp(s.hw.cpu_temp_c, s.hw.cpu_temp_ok),
            if s.hw.pkg_w_ok {
                format!("pkg {:.0}W", s.hw.pkg_w)
            } else {
                "pkg n/d".into()
            },
            s.hw.throttle
        )),
        Line::from(format!(
            "IPC {} · L1 {} · {:.0}k ctx/s",
            texto_ipc(&s.perf),
            texto_l1(&s.perf),
            s.hw.ctxt_s / 1000.0
        )),
    ];
    // Geometria de cache: estatica y barata, solo donde hay sitio.
    if !s.hw.cache.is_empty() {
        det.push(Line::from(Span::styled(
            crate::collect::hw::texto_cache(&s.hw.cache),
            Style::default().fg(Color::DarkGray),
        )));
    }
    if !s.hw.cores.is_empty() && area.height >= 8 {
        let ancho = area.width.saturating_sub(2) as usize;
        det.push(Line::from(Span::styled(
            tira_hilos(&s.hw.cores, ancho),
            Style::default().fg(Color::Cyan),
        )));
        det.push(Line::from(Span::styled(
            marcas_hilos(s.hw.cores.len(), ancho),
            Style::default().fg(Color::DarkGray),
        )));
    }
    panel(
        f,
        area,
        "CPU".to_string(),
        color(s.hw.cpu_pct, 60.0, 85.0),
        h.get("cpu"),
        h.pico("cpu").max(10.0),
        det,
        estilo,
    );
}

fn pinta_mem(f: &mut Frame, area: Rect, s: &Snapshot, h: &History, estilo: Estilo) {
    panel(
        f,
        area,
        "MEM".to_string(),
        color(pct_mem(&s.hw), 75.0, 90.0),
        h.get("mem"),
        100.0,
        // El panel es de 22 % de ancho: las lineas se abrevian para no
        // cortarse (antes `caché · dirty · swap` no cabia en 120x40).
        vec![
            Line::from(format!(
                "{:.0}/{:.0}G · {:.0}%",
                s.hw.ram_used_gib,
                s.hw.ram_total_gib,
                pct_mem(&s.hw)
            )),
            Line::from(format!(
                "gtt {:.1} · swap {:.1}",
                s.hw.gtt_gib, s.hw.swap_used_gib
            )),
            Line::from(format!(
                "caché {:.0} · dirty {:.0}M",
                s.hw.ram_cached_gib, s.hw.ram_dirty_mib
            )),
        ],
        estilo,
    );
}

fn pinta_igpu(f: &mut Frame, area: Rect, s: &Snapshot, h: &History, estilo: Estilo) {
    let hw = &s.hw;
    let titulo = if hw.gpu_busy_ok {
        color(hw.gpu_busy, 70.0, 90.0)
    } else {
        Color::DarkGray
    };
    panel(
        f,
        area,
        "iGPU".to_string(),
        titulo,
        h.get("gpu"),
        h.pico("gpu").max(10.0),
        vec![
            Line::from(format!(
                "{} · {}",
                con_unidad(hw.gpu_busy, hw.gpu_busy_ok, "%", 0),
                con_unidad(hw.gpu_mhz, hw.gpu_mhz_ok, "MHz", 0)
            )),
            Line::from(format!(
                "{} · {}",
                texto_temp(hw.gpu_temp_c, hw.gpu_temp_ok),
                con_unidad(hw.gpu_w, hw.gpu_power_ok, "W", 0)
            )),
        ],
        estilo,
    );
}

fn pinta_rtx(f: &mut Frame, area: Rect, s: &Snapshot, h: &History, estilo: Estilo) {
    let n = &s.nvidia;
    let (color_titulo, det) = match n.gpus.first() {
        Some(g) if n.disponible => (
            color(g.util_pct.unwrap_or(0.0), 70.0, 90.0),
            // El panel es estrecho (22 %): la utilizacion va en la primera
            // linea, la VRAM total en la tercera. Todo campo que el driver no
            // publique se pinta `n/d`, nunca 0 (con la GPU colgada devuelve
            // `[N/A]` en temperatura, potencia y relojes).
            vec![
                Line::from(format!(
                    "{}% {}°C · {}",
                    opt(g.util_pct, 0),
                    opt(g.temp_c, 0),
                    texto_potencia(g.power_w, g.power_limit_w)
                )),
                Line::from(format!(
                    "clk {}/{}MHz",
                    opt(g.clk_graphics_mhz, 0),
                    opt(g.clk_mem_mhz, 0)
                )),
                Line::from(format!(
                    "vram {:.1}/{:.0}G · fan {}",
                    g.mem_used_mib / 1024.0,
                    g.mem_total_mib / 1024.0,
                    g.fan_pct
                        .map(|v| format!("{v:.0}%"))
                        .unwrap_or("n/d".into())
                )),
            ],
        ),
        _ => (
            Color::DarkGray,
            vec![Line::from(if n.motivo.is_empty() {
                "sin datos".to_string()
            } else {
                n.motivo.clone()
            })],
        ),
    };
    panel(
        f,
        area,
        "RTX".to_string(),
        color_titulo,
        h.get("rtx"),
        h.pico("rtx").max(10.0),
        det,
        estilo,
    );
}

/// Una linea por interfaz activa: `wlp99s0 wifi 100.65.120.58* 0.0/0.1M`.
///
/// Cuando el panel no da para todo se sacrifica en este orden: el tipo
/// (`wifi`/`eth`), luego la tasa, luego la tasa y el tipo. La IP y el nombre
/// nunca se recortan: sin IP la linea no sirve.
fn detalle_net(h: &HwSample, ancho: usize) -> Vec<Line<'static>> {
    if h.ifaces.is_empty() {
        return vec![Line::from(if h.net_iface.is_empty() {
            "n/d (sin interfaces con IP)".to_string()
        } else {
            format!("n/d ({} sin portadora)", h.net_iface)
        })];
    }
    let mut out: Vec<Line<'static>> = Vec::new();
    for i in h.ifaces.iter().take(3) {
        let marca = if i.por_defecto { "*" } else { "" };
        let tasa = format!("{:.1}/{:.1}M", i.rx_mbs, i.tx_mbs);
        // La velocidad de enlace solo se enseña si el driver la publica (Wi-Fi
        // suele dar 0). Antes se recolectaba y no se veía en ningún sitio.
        let vel = if i.mbit > 0 {
            format!(" · {}Mb/s", i.mbit)
        } else {
            String::new()
        };
        let variantes = [
            format!("{} {} {}{marca} {tasa}{vel}", i.nombre, i.tipo, i.ipv4),
            format!("{} {}{marca} {tasa}{vel}", i.nombre, i.ipv4),
            format!("{} {}{marca} {tasa}", i.nombre, i.ipv4),
            format!("{} {}{marca}", i.nombre, i.ipv4),
            format!("{} {}", i.nombre, i.ipv4),
        ];
        let texto = variantes
            .into_iter()
            .find(|v| ancho_de(v) <= ancho)
            .unwrap_or_else(|| format!("{} {}", i.nombre, i.ipv4));
        out.push(Line::from(texto));
    }
    out
}

fn pinta_net(f: &mut Frame, area: Rect, s: &Snapshot, h: &History, estilo: Estilo) {
    let c = if s.hw.net_up {
        Color::Blue
    } else {
        Color::DarkGray
    };
    let ancho = area.width.saturating_sub(2) as usize;
    panel(
        f,
        area,
        "NET".to_string(),
        c,
        h.get("net"),
        h.pico("net").max(1.0),
        detalle_net(&s.hw, ancho),
        estilo,
    );
}

fn pinta_dsk(f: &mut Frame, area: Rect, s: &Snapshot, h: &History, estilo: Estilo) {
    panel(
        f,
        area,
        "DSK".to_string(),
        Color::Magenta,
        h.get("disk"),
        h.pico("disk").max(10.0),
        vec![
            Line::from(format!(
                "{:.1} r · {:.1} w M/s",
                s.hw.disk_r_mbs, s.hw.disk_w_mbs
            )),
            Line::from(format!(
                "{:.0} iops · {:.2}ms",
                s.hw.disk_iops, s.hw.disk_lat_ms
            )),
        ],
        estilo,
    );
}

fn pinta_psi(f: &mut Frame, area: Rect, s: &Snapshot, h: &History, estilo: Estilo) {
    let (color_titulo, det) = if s.hw.psi_ok {
        (
            Color::Cyan,
            vec![
                Line::from(format!(
                    "{:.0}/{:.0}/{:.0}% cpu/mem/io",
                    s.hw.psi_cpu, s.hw.psi_mem, s.hw.psi_io
                )),
                Line::from(format!(
                    "load {:.1} · pkg {}",
                    s.hw.load1,
                    if s.hw.pkg_w_ok {
                        format!("{:.0}W", s.hw.pkg_w)
                    } else {
                        "n/d".into()
                    }
                )),
            ],
        )
    } else {
        (
            Color::DarkGray,
            vec![
                Line::from("n/d (sin /proc/pressure)"),
                Line::from(format!("load {:.1}", s.hw.load1)),
            ],
        )
    };
    panel(
        f,
        area,
        "PSI".to_string(),
        color_titulo,
        h.get("psi"),
        h.pico("psi").max(10.0),
        det,
        estilo,
    );
}

fn pinta_gov(f: &mut Frame, area: Rect, s: &Snapshot, h: &History, estilo: Estilo) {
    panel(
        f,
        area,
        "GOV".to_string(),
        Color::Yellow,
        h.get("events"),
        h.pico("events").max(10.0),
        vec![
            Line::from(format!(
                "{:.0} ev/s · {:.1} MB",
                s.state.events_s, s.state.events_mb
            )),
            Line::from(format!(
                "{} {}/{}",
                s.state.fase, s.state.hechos, s.state.total
            )),
            Line::from(format!(
                "HITL {} · Brier {}",
                s.gov.hitl_pendientes,
                texto_brier_panel(&s.gov)
            )),
        ],
        estilo,
    );
}

fn pinta_idx(f: &mut Frame, area: Rect, s: &Snapshot, _h: &History, estilo: Estilo) {
    let (c, det) = if s.state.idx_ok {
        (
            Color::Green,
            vec![
                Line::from(format!("mrr {:.3}", s.state.mrr)),
                Line::from(format!("recall@10 {:.1}%", s.state.recall10 * 100.0)),
            ],
        )
    } else {
        (
            Color::DarkGray,
            vec![
                Line::from("mrr n/d"),
                Line::from("recall@10 n/d"),
                Line::from("sin benchmem legible"),
            ],
        )
    };
    panel(f, area, "IDX".to_string(), c, None, 0.0, det, estilo);
}

fn pinta_top(f: &mut Frame, area: Rect, s: &Snapshot) {
    let mut det = vec![Line::from(Span::styled(
        " #     RSS     PID   proceso",
        Style::default().fg(Color::DarkGray),
    ))];
    for (i, p) in s.procs.iter().enumerate() {
        det.push(Line::from(format!(
            "{:2} {:>6.0}M {:>6}  {}",
            i + 1,
            p.rss_mb,
            p.pid,
            p.nombre
        )));
    }
    f.render_widget(
        Paragraph::new(det).block(
            Block::bordered()
                .title(Span::styled(
                    " TOP ",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ))
                .border_style(Style::default().fg(Color::DarkGray)),
        ),
        area,
    );
}

// ── cabecera, pie y ayuda ────────────────────────────────────────────────

/// Junta las piezas de la cabecera con el separador comun.
fn componer(maquina: &str, modelo: &str, puerto: &str, up: &str, so: &str) -> String {
    let mut v: Vec<String> = Vec::new();
    if !maquina.is_empty() {
        v.push(maquina.to_string());
    }
    if !modelo.is_empty() {
        v.push(modelo.to_string());
    }
    if !puerto.is_empty() {
        v.push(puerto.to_string());
    }
    if !up.is_empty() {
        v.push(format!("up {up}"));
    }
    if !so.is_empty() {
        v.push(so.to_string());
    }
    v.join(" · ")
}

fn ancho_de(t: &str) -> usize {
    t.chars().count()
}

/// Cabecera degradada al ancho disponible. Se sacrifica primero el formato
/// largo del uptime (`02h 40m` -> `02h40m`), despues el SO con su kernel, luego
/// el uptime y por ultimo el modelo (truncado con puntos suspensivos). La
/// maquina, el puerto y el aviso HITL no se caen nunca.
///
/// `ancho` es el espacio util (sin bordes y con el HITL ya descontado).
pub fn cabecera_texto(s: &Snapshot, ancho: usize) -> String {
    let maquina = s.meta.maquina.as_str();
    let modelo = s.meta.modelo.as_str();
    let puerto = format!(":{}", s.meta.puerto);
    let up = s.state.uptime.clone();
    let up_corto = up.replace(' ', "");
    let so = if s.meta.so.is_empty() {
        String::new()
    } else if s.meta.kernel.is_empty() {
        s.meta.so.clone()
    } else {
        format!("{} · {}", s.meta.so, s.meta.kernel)
    };

    let intentos = [
        componer(maquina, modelo, &puerto, &up, &so),
        componer(maquina, modelo, &puerto, &up_corto, &so),
        componer(maquina, modelo, &puerto, &up_corto, ""),
        componer(maquina, modelo, &puerto, "", ""),
    ];
    for t in intentos {
        if ancho_de(&t) <= ancho {
            return t;
        }
    }
    // Ultimo recurso: modelo recortado con puntos suspensivos. Si ni asi cabe,
    // se devuelve sin modelo: el puerto no se oculta nunca.
    let fijo = componer(maquina, "", &puerto, &up_corto, "");
    let hueco = ancho.saturating_sub(ancho_de(&fijo) + 3);
    if hueco < 4 {
        return fijo;
    }
    let recortado: String = modelo.chars().take(hueco.saturating_sub(1)).collect();
    componer(maquina, &format!("{recortado}…"), &puerto, &up_corto, "")
}

/// Cabecera: identidad del equipo y aviso. Sin metricas (no se duplican).
fn spans_cabecera(s: &Snapshot, ancho: usize) -> Vec<Span<'static>> {
    let hitl = if s.gov.hitl_pendientes > 0 {
        format!(" · HITL {}", s.gov.hitl_pendientes)
    } else {
        String::new()
    };
    let texto = cabecera_texto(s, ancho.saturating_sub(ancho_de(&hitl)));
    let maquina = s.meta.maquina.as_str();
    let mut spans = Vec::new();
    // El nombre de la maquina en cian: es lo que identifica la pantalla.
    if !maquina.is_empty() && texto.starts_with(maquina) {
        spans.push(Span::styled(
            maquina.to_string(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(texto[maquina.len()..].to_string()));
    } else {
        spans.push(Span::raw(texto));
    }
    if !hitl.is_empty() {
        spans.push(Span::styled(
            hitl,
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
    }
    spans
}

fn cabecera(f: &mut Frame, area: Rect, s: &Snapshot) {
    // -2 por los bordes y -2 de margen: el texto no toca el marco.
    let ancho = (area.width as usize).saturating_sub(4);
    f.render_widget(
        Paragraph::new(Line::from(spans_cabecera(s, ancho)))
            .block(Block::bordered().border_style(Style::default().fg(Color::DarkGray))),
        area,
    );
}

fn pie(f: &mut Frame, area: Rect, m: Modo) {
    // `g` solo cambia algo donde hay grafica de area (modo Completo): en los
    // otros dos no se anuncia una tecla que no hace nada.
    let txt = match m {
        Modo::Completo => " q/Ctrl-C salir · r repintar · g gráfico · h ayuda",
        _ => " q/Ctrl-C salir · r repintar · h ayuda",
    };
    f.render_widget(
        Paragraph::new(Span::styled(txt, Style::default().fg(Color::DarkGray))),
        area,
    );
}

/// Pantalla de ayuda a pantalla completa. `scroll` es la primera linea visible.
pub fn dibuja_ayuda(f: &mut Frame, s: &Snapshot, scroll: u16) {
    let area = f.area();
    let block = Block::bordered()
        .title(Span::styled(
            " AYUDA ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(Color::Cyan));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let lineas = ayuda::lineas(inner.width as usize, &s.hw.cache);
    let total = lineas.len() as u16;
    let max_scroll = total.saturating_sub(inner.height);
    let scroll = scroll.min(max_scroll);
    f.render_widget(Paragraph::new(lineas).scroll((scroll, 0)), inner);
}

/// Cuantas lineas tiene la ayuda (para limitar el scroll en `main`).
pub fn alto_ayuda(s: &Snapshot, ancho: u16) -> u16 {
    ayuda::lineas(ancho.saturating_sub(2) as usize, &s.hw.cache).len() as u16
}

// ── geometrias ───────────────────────────────────────────────────────────

fn completa(f: &mut Frame, area: Rect, s: &Snapshot, h: &History, estilo: Estilo) {
    let bandas = Layout::vertical([
        Constraint::Percentage(36),
        Constraint::Percentage(25),
        Constraint::Percentage(22),
        Constraint::Min(1),
    ])
    .split(area);

    let b1 = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(bandas[0]);
    pinta_llm(f, b1[0], s, h, estilo);
    pinta_cpu(f, b1[1], s, h, estilo);

    // NET necesita mas ancho: nombre + IP + tasas no caben en 25 %.
    let b2 = Layout::horizontal([
        Constraint::Percentage(22),
        Constraint::Percentage(22),
        Constraint::Percentage(22),
        Constraint::Percentage(34),
    ])
    .split(bandas[1]);
    pinta_mem(f, b2[0], s, h, estilo);
    pinta_igpu(f, b2[1], s, h, estilo);
    pinta_rtx(f, b2[2], s, h, estilo);
    pinta_net(f, b2[3], s, h, estilo);

    let b3 = Layout::horizontal([Constraint::Percentage(25); 4]).split(bandas[2]);
    pinta_dsk(f, b3[0], s, h, estilo);
    pinta_psi(f, b3[1], s, h, estilo);
    pinta_gov(f, b3[2], s, h, estilo);
    pinta_idx(f, b3[3], s, h, estilo);

    pinta_top(f, bandas[3], s);
}

/// Los 11 paneles en una pantalla: 5 filas x 2 columnas y TOP debajo.
fn compacto(f: &mut Frame, area: Rect, s: &Snapshot, h: &History) {
    // Altura uniforme para los 10 paneles (3 filas = 1 de contenido) y el
    // alto que sobre para el TOP: asi no queda una fila vacia en unos y no en
    // otros segun como reparta el redondeo.
    let alto_fila = area.height.saturating_sub(3).div_euclid(5).max(3);
    let mut filas = vec![Constraint::Length(alto_fila); 5];
    let con_top = area.height.saturating_sub(alto_fila * 5) >= 3;
    if con_top {
        filas.push(Constraint::Min(3));
    }
    let v = Layout::vertical(filas).split(area);

    let filas_paneles: [(&str, Breve, &str, Breve); 5] = [
        ("LLM", breve_llm(s, h, 38), "CPU", breve_cpu(s, h, 38)),
        ("MEM", breve_mem(s, h, 38), "iGPU", breve_igpu(s, h, 38)),
        ("RTX", breve_rtx(s, h, 38), "NET", breve_net(s, h, 38)),
        ("DSK", breve_dsk(s, h, 38), "PSI", breve_psi(s, h, 38)),
        ("GOV", breve_gov(s, h, 38), "IDX", breve_idx(s, h, 38)),
    ];
    for (i, (ni, bi, nd, bd)) in filas_paneles.iter().enumerate() {
        let r = Layout::horizontal([Constraint::Percentage(50); 2]).split(v[i]);
        panel_breve(f, r[0], ni, bi);
        panel_breve(f, r[1], nd, bd);
    }

    if con_top {
        panel_breve(f, v[5], "TOP", &breve_top(s, 78));
    }
}

/// Una linea por metrica, sin bordes: cabe en cualquier terminal.
fn lista(f: &mut Frame, area: Rect, s: &Snapshot, h: &History) {
    let ancho = area.width as usize;
    let mut filas: Vec<Line> = vec![Line::from(spans_cabecera(s, ancho - 1))];
    let mut push = |nombre: &str, breve: Breve| {
        let mut spans = vec![Span::styled(
            format!("{nombre:<5} "),
            Style::default()
                .fg(breve.color)
                .add_modifier(Modifier::BOLD),
        )];
        if !breve.grafico.is_empty() {
            spans.push(Span::styled(
                format!("{} ", breve.grafico),
                Style::default().fg(breve.color),
            ));
        }
        spans.push(Span::raw(breve.texto));
        filas.push(Line::from(spans));
    };
    push("LLM", breve_llm(s, h, ancho));
    push("CPU", breve_cpu(s, h, ancho));
    push("MEM", breve_mem(s, h, ancho));
    push("iGPU", breve_igpu(s, h, ancho));
    push("RTX", breve_rtx(s, h, ancho));
    push("NET", breve_net(s, h, ancho));
    push("DSK", breve_dsk(s, h, ancho));
    push("PSI", breve_psi(s, h, ancho));
    push("GOV", breve_gov(s, h, ancho));
    push("IDX", breve_idx(s, h, ancho));
    // El alto que sobre no se queda en blanco: se usa para el TOP, una linea
    // por proceso.
    let libres = area.height.saturating_sub(filas.len() as u16) as usize;
    if libres > 0 && !s.procs.is_empty() {
        for (i, p) in s.procs.iter().take(libres).enumerate() {
            let etiqueta = if i == 0 { "TOP" } else { "" };
            filas.push(Line::from(vec![
                Span::styled(
                    format!("{etiqueta:<5} "),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("{:>5.1}G  {}", p.rss_mb / 1024.0, p.nombre)),
            ]));
        }
    }
    f.render_widget(Paragraph::new(filas), area);
}

pub fn draw(f: &mut Frame, s: &Snapshot, h: &History, ayuda: bool, scroll: u16, estilo: Estilo) {
    if ayuda {
        dibuja_ayuda(f, s, scroll);
        return;
    }
    // Primer frame: aún no llegó ninguna muestra. Sin esto la TUI enseñaba un
    // motor "caído", RAM 0/0G y un 0 % que parecían medidos.
    if !s.listo {
        let area = f.area();
        let lineas = vec![
            Line::from(""),
            Line::from(Span::styled(
                "recogiendo la primera muestra…",
                Style::default().fg(Color::Gray),
            )),
        ];
        f.render_widget(
            Paragraph::new(lineas).alignment(ratatui::layout::Alignment::Center),
            area,
        );
        return;
    }
    let area = f.area();
    let m = modo(area.width, area.height);

    if m == Modo::Lista {
        let raiz = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(area);
        lista(f, raiz[0], s, h);
        pie(f, raiz[1], m);
        return;
    }

    let raiz = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(4),
        Constraint::Length(1),
    ])
    .split(area);
    cabecera(f, raiz[0], s);
    match m {
        Modo::Completo => completa(f, raiz[1], s, h, estilo),
        Modo::Compacto => compacto(f, raiz[1], s, h),
        Modo::Lista => unreachable!("Lista se resuelve antes, sin cabecera con borde"),
    }
    pie(f, raiz[2], m);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{IfaceNet, NvidiaSample, Snapshot};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn pantalla(ancho: u16, alto: u16) -> String {
        let s = Snapshot {
            listo: true,
            ..Default::default()
        };
        let h = History::new(20);
        let mut term = Terminal::new(TestBackend::new(ancho, alto)).unwrap();
        term.draw(|f| draw(f, &s, &h, false, 0, Estilo::Bloques))
            .unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn umbrales_de_color() {
        assert_eq!(color(10.0, 60.0, 85.0), Color::Green);
        assert_eq!(color(70.0, 60.0, 85.0), Color::Yellow);
        assert_eq!(color(90.0, 60.0, 85.0), Color::Red);
    }

    #[test]
    fn pct_mem_sin_division_por_cero() {
        let h = HwSample::default();
        assert_eq!(pct_mem(&h), 0.0);
    }

    #[test]
    fn motor_caido_es_rojo_aunque_marque_cero() {
        let l = LlmSample {
            ok: false,
            ..Default::default()
        };
        assert_eq!(color_llm(&l), Color::Red);
        assert_eq!(estado_llm(&l), "caído");
    }

    #[test]
    fn throughput_alto_no_es_un_problema() {
        let l = LlmSample {
            ok: true,
            tok_s: 79.6,
            ..Default::default()
        };
        assert_eq!(
            color_llm(&l),
            Color::Green,
            "más t/s no puede pintarse en rojo"
        );

        let idle = LlmSample {
            ok: true,
            tok_s: 0.0,
            ..Default::default()
        };
        assert_eq!(estado_llm(&idle), "idle");
        assert_eq!(color_llm(&idle), Color::Gray);
    }

    #[test]
    fn lo_desconocido_es_n_d() {
        assert_eq!(texto_ttft(None), "n/d");
        assert_eq!(texto_ttft(Some(120.4)), "120ms");
        let p = PerfSample::default();
        assert_eq!(texto_ipc(&p), "n/d");
        assert_eq!(texto_l1(&p), "n/d");

        // Contexto sin `n_past` ni ratio de KV: n/d, no 0.
        let l = LlmSample {
            n_ctx: 65536,
            ..Default::default()
        };
        assert_eq!(texto_ctx(&l), "ctx n/d/64k");
        let l = LlmSample {
            n_ctx: 65536,
            ctx_usado: Some(1200.0),
            ..Default::default()
        };
        assert_eq!(texto_ctx(&l), "ctx 1.2k/64k");
        assert_eq!(texto_ctx_largo(&l), "ctx 1200/65536");
        let l = LlmSample {
            n_ctx: 65536,
            ctx_usado: Some(32.0),
            ..Default::default()
        };
        assert_eq!(texto_ctx(&l), "ctx 32/64k");
        assert_eq!(texto_ctx_largo(&l), "ctx 32/65536");

        // iGPU sin fuente y benchmem ilegible no se pintan como 0.
        let s = Snapshot::default();
        let igpu = breve_igpu(&s, &History::new(1), 38);
        assert!(igpu.texto.contains("n/d"), "{}", igpu.texto);
        assert!(igpu.grafico.is_empty());
        let idx = breve_idx(&s, &History::new(1), 38);
        assert!(idx.texto.contains("n/d"), "{}", idx.texto);
        assert!(breve_psi(&s, &History::new(1), 38).texto.contains("n/d"));
    }

    #[test]
    fn el_primer_frame_dice_cargando_no_ceros() {
        let s = Snapshot::default();
        assert!(!s.listo);
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| draw(f, &s, &History::new(1), false, 0, Estilo::Bloques))
            .unwrap();
        let buf = term.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
        }
        assert!(out.contains("recogiendo la primera muestra"), "{out}");
        assert!(!out.contains("caído"), "no se inventa un motor caído");
    }

    #[test]
    fn brier_sin_muestra_se_marca() {
        let g = GovSample {
            brier: 0.023,
            decisiones_verificadas: 1,
            brier_fiable: false,
            ..Default::default()
        };
        assert_eq!(texto_brier_panel(&g), "0.023*·n=1");

        let fiable = GovSample {
            brier: 0.123,
            decisiones_verificadas: 25,
            brier_fiable: true,
            ..Default::default()
        };
        assert_eq!(texto_brier_panel(&fiable), "0.123");

        let vacio = GovSample::default();
        assert_eq!(texto_brier_panel(&vacio), "n/d");
    }

    #[test]
    fn el_modo_se_adapta_al_tamano() {
        assert_eq!(modo(120, 40), Modo::Completo);
        assert_eq!(modo(110, 38), Modo::Completo);
        assert_eq!(modo(80, 24), Modo::Compacto, "SSH en portátil: todo en uno");
        assert_eq!(modo(76, 22), Modo::Compacto);
        assert_eq!(modo(75, 40), Modo::Lista);
        assert_eq!(modo(120, 21), Modo::Lista);
    }

    #[test]
    fn la_barra_respeta_los_topes() {
        assert_eq!(barra(0.0, 10), "░░░░░░░░░░");
        assert_eq!(barra(50.0, 10), "█████░░░░░");
        assert_eq!(barra(100.0, 10), "██████████");
        assert_eq!(barra(150.0, 10), "██████████", "se recorta a 100");
        assert_eq!(barra(-5.0, 10), "░░░░░░░░░░");
        assert_eq!(barra(50.0, 0), "");
        assert_eq!(barra(f32::NAN, 4), "░░░░");
        assert_eq!(barra(3.0, 10).chars().filter(|c| *c == '█').count(), 1);
    }

    #[test]
    fn la_sparkline_no_inventa_historico() {
        assert_eq!(sparklinea(None, 10, 100.0), "");
        let vacia: VecDeque<f32> = VecDeque::new();
        assert_eq!(sparklinea(Some(&vacia), 10, 100.0), "");
        let d: VecDeque<f32> = [0.0, 50.0, 100.0].into_iter().collect();
        let s = sparklinea(Some(&d), 10, 100.0);
        assert_eq!(s.chars().count(), 3, "3 muestras, 3 celdas");
        assert_eq!(s.chars().next(), Some('▁'));
        assert_eq!(s.chars().last(), Some('█'));
    }

    #[test]
    fn la_sparkline_se_recorta_al_ancho() {
        let d: VecDeque<f32> = (0..100).map(|i| i as f32).collect();
        assert_eq!(sparklinea(Some(&d), 8, 100.0).chars().count(), 8);
    }

    #[test]
    fn la_tira_de_hilos_tiene_una_celda_por_hilo() {
        let cores = vec![0.0, 12.5, 50.0, 100.0];
        let t = tira_hilos(&cores, 80);
        assert_eq!(t.chars().count(), 4);
        assert_eq!(t.chars().next(), Some('▁'));
        assert_eq!(t.chars().last(), Some('█'));
    }

    #[test]
    fn la_tira_se_recorta_al_ancho_y_no_panica() {
        let cores = vec![50.0; 32];
        assert_eq!(tira_hilos(&cores, 16).chars().count(), 16);
        assert_eq!(tira_hilos(&[], 16), "");
        assert_eq!(marcas_hilos(32, 80).chars().count(), 32);
        let m = marcas_hilos(32, 80);
        assert!(m.starts_with('0'));
        assert_eq!(m.chars().nth(8), Some('8'));
        assert_eq!(m.chars().nth(16), Some('1'));
        assert_eq!(m.chars().nth(17), Some('6'));
    }

    #[test]
    fn rtx_sin_driver_no_inventa_ceros() {
        let s = Snapshot {
            nvidia: NvidiaSample {
                disponible: false,
                motivo: "sin driver nvidia".to_string(),
                gpus: vec![],
            },
            ..Default::default()
        };
        let b = breve_rtx(&s, &History::new(1), 38);
        assert_eq!(b.texto, "sin driver nvidia");
        assert!(b.grafico.is_empty(), "sin dato no hay barra");
    }

    #[test]
    fn rtx_con_driver_ensena_util_y_vram() {
        let s = Snapshot {
            nvidia: NvidiaSample {
                disponible: true,
                motivo: String::new(),
                gpus: vec![crate::model::GpuNvidia {
                    indice: 0,
                    nombre: "RTX 5060 Ti".into(),
                    util_pct: Some(45.0),
                    mem_used_mib: 4096.0,
                    mem_total_mib: 16384.0,
                    temp_c: Some(62.0),
                    power_w: Some(92.0),
                    power_limit_w: Some(180.0),
                    ..Default::default()
                }],
            },
            ..Default::default()
        };
        let b = breve_rtx(&s, &History::new(1), 38);
        assert!(
            b.texto.starts_with("45% 4.0/16G 62°C 92/180W"),
            "{}",
            b.texto
        );
        let llenas = b.grafico.chars().filter(|c| *c == '█').count();
        assert!((4..=5).contains(&llenas), "45 % de 10 celdas: {llenas}");
    }

    #[test]
    fn la_potencia_sin_dato_no_se_inventa() {
        assert_eq!(texto_potencia(Some(4.0), Some(180.0)), "4/180W");
        assert_eq!(texto_potencia(Some(4.0), None), "4/n/dW");
        assert_eq!(texto_potencia(None, Some(180.0)), "n/d/180W");
        assert_eq!(texto_potencia(None, None), "n/dW");
    }

    #[test]
    fn gpu_colgada_pinta_n_d_y_no_cero() {
        // Xid 175: el driver responde `[N/A]` a temperatura, potencia y relojes.
        let s = Snapshot {
            nvidia: NvidiaSample {
                disponible: true,
                motivo: String::new(),
                gpus: vec![crate::model::GpuNvidia {
                    nombre: "RTX 5060 Ti".into(),
                    mem_used_mib: 8299.0,
                    mem_total_mib: 16311.0,
                    ..Default::default()
                }],
            },
            ..Default::default()
        };
        let b = breve_rtx(&s, &History::new(1), 38);
        assert!(b.texto.contains("n/d%"), "{}", b.texto);
        assert!(b.texto.contains("n/d°C"), "{}", b.texto);
        assert!(b.texto.contains("n/dW"), "{}", b.texto);
        assert!(b.grafico.is_empty(), "sin utilizacion no hay barra");
        assert!(
            !b.texto.contains("0%"),
            "no puede inventar 0 %: {}",
            b.texto
        );
    }

    #[test]
    fn red_sin_portadora_dice_n_d() {
        let s = Snapshot {
            hw: HwSample {
                net_iface: "wlp99s0".into(),
                net_up: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let b = breve_net(&s, &History::new(1), 38);
        assert!(b.texto.contains("n/d"));
        assert!(b.grafico.is_empty());
    }

    #[test]
    fn compacto_muestra_los_once_paneles() {
        let txt = pantalla(80, 24);
        for p in ayuda::PANELES {
            assert!(txt.contains(p), "el panel {p} no sale en 80x24");
        }
    }

    #[test]
    fn completo_muestra_los_once_paneles() {
        let txt = pantalla(120, 40);
        for p in ayuda::PANELES {
            assert!(txt.contains(p), "el panel {p} no sale en 120x40");
        }
    }

    #[test]
    fn lista_muestra_n_d_y_no_rompe_lineas() {
        let txt = pantalla(60, 20);
        assert!(txt.contains("n/d"), "sin datos debe decir n/d");
        assert!(txt.contains("RTX"));
        for l in txt.lines() {
            assert!(l.chars().count() <= 60, "linea mas ancha que el terminal");
        }
    }

    #[test]
    fn la_ayuda_se_pinta_en_cualquier_tamano() {
        let s = Snapshot::default();
        let h = History::new(20);
        for (w, alto) in [(40u16, 12u16), (80, 24), (120, 40)] {
            let mut term = Terminal::new(TestBackend::new(w, alto)).unwrap();
            term.draw(|f| draw(f, &s, &h, true, 0, Estilo::Bloques))
                .unwrap();
            let buf = term.backend().buffer().clone();
            let mut txt = String::new();
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    txt.push_str(buf[(x, y)].symbol());
                }
            }
            assert!(txt.contains("AYUDA"), "falta el titulo en {w}x{alto}");
        }
    }

    #[test]
    fn el_alto_de_la_ayuda_crece_con_la_cache() {
        let sin = alto_ayuda(&Snapshot::default(), 80);
        let con = Snapshot {
            hw: HwSample {
                cache: vec![crate::model::CacheNivel {
                    nivel: 1,
                    tipo: "d".into(),
                    kib: 48,
                    instancias: 1,
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(alto_ayuda(&con, 80) > sin);
    }
    fn con_meta() -> Snapshot {
        Snapshot {
            meta: crate::model::Meta {
                maquina: "MS-S1 MAX".into(),
                modelo: "qwen3.8-flash-next".into(),
                puerto: 11434,
                so: "NixOS 26.11".into(),
                so_largo: "NixOS 26.11 (Zokor)".into(),
                kernel: "7.3.0".into(),
                ..Default::default()
            },
            state: crate::model::StateSample {
                uptime: "02h 40m".into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn la_cabecera_lleva_maquina_modelo_puerto_up_so_y_kernel() {
        let s = con_meta();
        assert_eq!(
            cabecera_texto(&s, 100),
            "MS-S1 MAX · qwen3.8-flash-next · :11434 · up 02h 40m · NixOS 26.11 · 7.3.0"
        );
    }

    #[test]
    fn si_no_cabe_se_cae_el_so_antes_que_el_modelo() {
        let s = con_meta();
        // 70 columnas: no caben SO+kernel ni con `up` corto.
        let t = cabecera_texto(&s, 70);
        assert!(!t.contains("NixOS"), "{t}");
        assert!(!t.contains("7.3.0"), "{t}");
        assert!(t.contains("qwen3.8-flash-next"), "{t}");
        assert!(t.contains(":11434"), "el puerto no se cae: {t}");
        assert!(t.contains("MS-S1 MAX"), "la maquina no se cae: {t}");
        assert!(t.contains("02h40m"), "up abreviado: {t}");
    }

    #[test]
    fn en_el_ultimo_recurso_se_recorta_el_modelo() {
        let s = con_meta();
        // 45 columnas: el up se cae antes que el modelo (prioridad del plan).
        let t = cabecera_texto(&s, 45);
        assert!(!t.contains("up"), "{t}");
        assert!(t.contains("qwen3.8-flash-next"), "{t}");
        // 32 columnas: maquina + puerto + up (30), sin modelo ni SO.
        let t = cabecera_texto(&s, 32);
        assert!(t.contains(":11434") && t.contains("02h40m"), "{t}");
        assert!(!t.contains("qwen"), "{t}");
        // Sin uptime el modelo es lo unico que se puede recortar.
        let mut sin_up = con_meta();
        sin_up.state.uptime.clear();
        let t = cabecera_texto(&sin_up, 30);
        assert!(t.contains('…'), "{t}");
        assert!(t.contains(":11434"), "{t}");
        assert!(t.chars().count() <= 30, "{t}");
        // Cabecera vacia (sin meta): no imprime separadores sueltos.
        let vacio = Snapshot::default();
        assert_eq!(cabecera_texto(&vacio, 80), ":0");
    }

    #[test]
    fn el_aviso_hitl_nunca_se_cae() {
        let mut s = con_meta();
        s.gov.hitl_pendientes = 3;
        let spans = spans_cabecera(&s, 40);
        let texto: String = spans.iter().map(|x| x.content.to_string()).collect();
        assert!(texto.contains("HITL 3"), "{texto}");
        assert!(texto.contains(":11434"), "{texto}");
    }

    #[test]
    fn net_una_interfaz_con_ip_y_tasas() {
        let h = HwSample {
            net_up: true,
            net_iface: "wlp99s0".into(),
            net_rx_mbs: 0.04,
            net_tx_mbs: 0.12,
            ifaces: vec![IfaceNet {
                nombre: "wlp99s0".into(),
                tipo: "wifi".into(),
                ipv4: "100.65.120.58".into(),
                rx_mbs: 0.04,
                tx_mbs: 0.12,
                mbit: 0,
                up: true,
                por_defecto: true,
            }],
            ..Default::default()
        };
        let l = detalle_net(&h, 38);
        assert_eq!(l.len(), 1, "una interfaz, una linea: {l:?}");
        let t = l[0].to_string();
        assert!(t.contains("wlp99s0") && t.contains("100.65.120.58"), "{t}");
        assert!(t.contains("0.0/0.1M"), "{t}");

        // Estrecho: se sacrifican tipo y tasa, nunca la IP.
        let t = detalle_net(&h, 26)[0].to_string();
        assert!(t.contains("100.65.120.58"), "{t}");
    }

    #[test]
    fn net_dos_interfaces_y_marca_de_ruta() {
        let h = HwSample {
            ifaces: vec![
                IfaceNet {
                    nombre: "wlp99s0".into(),
                    tipo: "wifi".into(),
                    ipv4: "100.65.120.58".into(),
                    rx_mbs: 0.1,
                    tx_mbs: 0.2,
                    up: true,
                    por_defecto: true,
                    ..Default::default()
                },
                IfaceNet {
                    nombre: "enp97s0".into(),
                    tipo: "eth".into(),
                    ipv4: "10.0.0.5".into(),
                    rx_mbs: 1.2,
                    tx_mbs: 0.3,
                    up: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let l = detalle_net(&h, 38);
        assert_eq!(l.len(), 2, "una linea por interfaz");
        assert!(
            l[0].to_string().contains('*'),
            "la ruta por defecto se marca"
        );
        assert!(l[1].to_string().contains("enp97s0"));
        assert!(!l[1].to_string().contains('*'));
    }

    #[test]
    fn net_sin_interfaces_dice_el_motivo() {
        let h = HwSample::default();
        let t = detalle_net(&h, 40)[0].to_string();
        assert!(t.contains("n/d"), "{t}");
    }
}
