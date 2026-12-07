//! Tema do Omarchy aplicado ao vivo, como no omapass e no omajim.
//!
//! As cores vêm de `~/.local/state/omarchy/current/theme/colors.toml`; papéis derivados
//! (painel, botão, hover, borda, texto apagado) usam as mesmas misturas do Hype/omapass.
//! Uma thread confere o tema a cada segundo: o Omarchy troca o link `theme` inteiro na
//! mudança de tema, então comparar o conteúdo é mais confiável que observar o arquivo.
//! Sem Omarchy instalado, o app fica com o visual padrão do egui.

use eframe::egui::{self, Color32, CornerRadius, Stroke};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn current_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".local/state/omarchy/current"))
}

fn colors_path() -> Option<PathBuf> {
    current_dir().map(|d| d.join("theme/colors.toml"))
}

fn toggles_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".local/state/omarchy/toggles/hypr"))
}

/// Opacidade do fundo da janela, seguindo o toggle de transparência do Omarchy:
/// opaca = 1.0, glassy = 0.75, transparente (padrão) = 0.96.
fn window_opacity() -> f32 {
    let exists = |name: &str| toggles_dir().is_some_and(|d| d.join(name).exists());
    if !colors_path().is_some_and(|p| p.exists()) || exists("window-opaque.lua") {
        1.0
    } else if exists("window-glassy.lua") {
        0.75
    } else {
        0.96
    }
}

/// Arredondamento das janelas do Hyprland, para os cantos internos combinarem (0 sem Hyprland).
fn hypr_rounding() -> u8 {
    let Ok(out) = std::process::Command::new("hyprctl").args(["getoption", "decoration:rounding", "-j"]).output() else {
        return 0;
    };
    serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .and_then(|v| v["int"].as_u64())
        .map_or(0, |r| r.min(24) as u8)
}

/// Tudo o que, se mudar, exige reaplicar o tema.
#[derive(PartialEq, Clone, Default)]
struct Signature {
    colors: String,
    opacity_bits: u32,
    rounding: u8,
}

fn signature(rounding: u8) -> Signature {
    Signature {
        colors: colors_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default(),
        opacity_bits: window_opacity().to_bits(),
        rounding,
    }
}

fn hex(s: &str) -> Option<Color32> {
    let h = s.trim().trim_start_matches('#');
    let p = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        6 => Some(Color32::from_rgb(p(0)?, p(2)?, p(4)?)),
        8 => Some(Color32::from_rgba_unmultiplied(p(0)?, p(2)?, p(4)?, p(6)?)),
        _ => None,
    }
}

fn mix(base: Color32, ink: Color32, amount: f32) -> Color32 {
    let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    Color32::from_rgb(m(base.r(), ink.r()), m(base.g(), ink.g()), m(base.b(), ink.b()))
}

/// Preto ou branco, o que tiver contraste sobre `c` (luminância relativa WCAG).
fn contrast_ink(c: Color32) -> Color32 {
    let lin = |v: u8| {
        let v = v as f64 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let l = 0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b());
    if l > 0.179 { Color32::from_rgb(0x11, 0x11, 0x11) } else { Color32::WHITE }
}

fn is_dark(c: Color32) -> bool {
    (0.299 * c.r() as f32 + 0.587 * c.g() as f32 + 0.114 * c.b() as f32) < 127.5
}

/// Cores com papel definido, usadas pela interface inteira.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub background: Color32,
    /// Fundo da janela, com a transparência do Omarchy (modais e menus ficam sólidos).
    pub window_background: Color32,
    pub surface: Color32,
    pub foreground: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub accent_hover: Color32,
    pub selection: Color32,
    pub selection_text: Color32,
    pub panel: Color32,
    pub button: Color32,
    pub hover: Color32,
    pub border: Color32,
    pub muted: Color32,
    pub error: Color32,
    pub warn: Color32,
    pub success: Color32,
}

impl Palette {
    /// Paleta para quando não há tema do Omarchy: cores próximas do visual padrão do egui.
    pub fn fallback() -> Self {
        Self::from_colors(&HashMap::new(), 1.0)
    }

    fn from_colors(c: &HashMap<String, String>, opacity: f32) -> Self {
        let pick = |keys: &[&str], fb: Color32| keys.iter().find_map(|k| c.get(*k).and_then(|v| hex(v))).unwrap_or(fb);

        let bg_raw = c.get("background").and_then(|v| hex(v));
        let dark = match c.get("mode").map(String::as_str) {
            Some("dark") => true,
            Some("light") => false,
            _ => bg_raw.is_none_or(is_dark),
        };
        // Catppuccin Mocha/Latte como reserva, igual ao omapass.
        let (fb_bg, fb_surface, fb_sel, fb_fg, fb_accent, fb_red, fb_yellow, fb_green) = if dark {
            ("#1e1e2e", "#313244", "#45475a", "#cdd6f4", "#74c7ec", "#f38ba8", "#f9e2af", "#a6e3a1")
        } else {
            ("#eff1f5", "#dce0e8", "#ccd0da", "#4c4f69", "#209fb5", "#d20f39", "#df8e1d", "#40a02b")
        };
        let h = |s: &str| hex(s).unwrap();

        let background = pick(&["background"], h(fb_bg));
        let foreground = pick(&["foreground"], h(fb_fg));
        let accent = pick(&["accent", "blue"], h(fb_accent));
        let selection = pick(&["selection"], h(fb_sel));
        let mut window_background = background;
        if opacity < 1.0 {
            window_background = Color32::from_rgba_unmultiplied(
                background.r(),
                background.g(),
                background.b(),
                (opacity * 255.0).round() as u8,
            );
        }
        Self {
            dark,
            background,
            window_background,
            surface: pick(&["lighter_background", "dark_background"], h(fb_surface)),
            foreground,
            accent,
            accent_text: contrast_ink(accent),
            accent_hover: mix(accent, foreground, 0.15),
            selection,
            selection_text: contrast_ink(selection),
            panel: mix(background, foreground, 0.025),
            button: pick(&["lighter_background"], mix(background, foreground, 0.08)),
            hover: mix(background, accent, 0.22),
            border: mix(background, foreground, 0.22),
            muted: mix(background, foreground, 0.62),
            error: pick(&["red"], h(fb_red)),
            warn: pick(&["yellow"], h(fb_yellow)),
            success: pick(&["green"], h(fb_green)),
        }
    }

    /// Lê o tema atual do Omarchy. `None` se o Omarchy não estiver presente.
    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(colors_path()?).ok()?;
        let table: toml::Table = toml::from_str(&text).ok()?;
        let colors: HashMap<String, String> = table
            .into_iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string())))
            .collect();
        Some(Self::from_colors(&colors, window_opacity()))
    }
}

/// Aplica a paleta ao egui (widgets, painéis, seleção, cantos).
pub fn apply(ctx: &egui::Context, p: &Palette, rounding: u8) {
    let mut v = if p.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    let r = CornerRadius::same(rounding);
    let small = CornerRadius::same(rounding.min(6));

    // Sem override_text_color: ele forçaria a mesma cor até sobre o destaque (aba ativa),
    // derrubando o contraste. Cada estado define sua própria cor de texto abaixo.
    v.panel_fill = p.window_background;
    v.window_fill = p.panel;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = r;
    v.menu_corner_radius = r;
    v.extreme_bg_color = mix(p.background, if p.dark { Color32::BLACK } else { Color32::WHITE }, 0.35);
    v.faint_bg_color = mix(p.background, p.foreground, 0.04);
    v.code_bg_color = p.button;
    v.hyperlink_color = p.accent;
    v.error_fg_color = p.error;
    v.warn_fg_color = p.warn;
    v.selection.bg_fill = p.accent;
    v.selection.stroke = Stroke::new(1.0, p.accent_text);
    v.text_cursor.stroke = Stroke::new(2.0, p.accent);
    // Mãozinha sobre o que é clicável, como no resto do desktop.
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.background;
    w.noninteractive.weak_bg_fill = p.panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.foreground);
    for (state, fill) in [(&mut w.inactive, p.button), (&mut w.hovered, p.hover), (&mut w.active, mix(p.background, p.accent, 0.38)), (&mut w.open, p.hover)] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = small;
        state.fg_stroke = Stroke::new(1.0, p.foreground);
    }
    w.inactive.bg_stroke = Stroke::NONE;
    w.hovered.bg_stroke = Stroke::new(1.0, p.accent);
    w.active.bg_stroke = Stroke::new(1.0, p.accent_hover);
    // O texto "strong" do egui usa a cor do estado ativo: precisa continuar legível no fundo.
    w.open.bg_stroke = Stroke::new(1.0, p.border);
    // Texto apagado (RichText::weak) usa a cor "muted" do tema.
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.foreground);
    v.weak_text_color = Some(p.muted);

    let theme = if p.dark { egui::Theme::Dark } else { egui::Theme::Light };
    ctx.set_theme(theme);
    ctx.set_visuals_of(theme, v);
}

/// Acompanha o tema: aplica na criação e de novo sempre que algo muda.
pub struct ThemeWatcher {
    changed: Arc<AtomicBool>,
    pub palette: Palette,
}

impl ThemeWatcher {
    pub fn start(ctx: &egui::Context) -> Self {
        let changed = Arc::new(AtomicBool::new(true));
        {
            let (changed, ctx) = (changed.clone(), ctx.clone());
            std::thread::spawn(move || {
                // O arredondamento do Hyprland exige rodar o hyprctl: consulta a cada 5 s, não a cada 1 s.
                let mut rounding = hypr_rounding();
                let mut last = signature(rounding);
                let mut tick = 0u64;
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    tick += 1;
                    if tick.is_multiple_of(5) {
                        rounding = hypr_rounding();
                    }
                    let now = signature(rounding);
                    if now != last {
                        last = now;
                        changed.store(true, Ordering::Relaxed);
                        ctx.request_repaint();
                    }
                }
            });
        }
        Self { changed, palette: Palette::fallback() }
    }

    /// Chamado a cada quadro; só faz trabalho quando o tema mudou.
    pub fn update(&mut self, ctx: &egui::Context) {
        if !self.changed.swap(false, Ordering::Relaxed) {
            return;
        }
        if let Some(p) = Palette::load() {
            apply(ctx, &p, hypr_rounding());
            self.palette = p;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn modo_do_tema_tem_prioridade() {
        let p = Palette::from_colors(&colors(&[("mode", "light"), ("background", "#000000")]), 1.0);
        assert!(!p.dark);
        let p = Palette::from_colors(&colors(&[("background", "#fafafa")]), 1.0);
        assert!(!p.dark, "sem mode, decide pela luminância do fundo");
    }

    #[test]
    fn cores_derivadas_e_transparencia() {
        let p = Palette::from_colors(&colors(&[("background", "#000000"), ("foreground", "#ffffff"), ("accent", "#ffffff")]), 0.75);
        assert_eq!(p.border, Color32::from_rgb(56, 56, 56)); // 22% do caminho até o texto
        assert_eq!(p.accent_text, Color32::from_rgb(0x11, 0x11, 0x11)); // tinta escura sobre destaque claro
        assert_eq!(p.window_background.a(), 191);
        assert_eq!(p.panel.a(), 255, "modais e menus continuam sólidos");
    }

    #[test]
    fn le_hex_com_e_sem_alfa() {
        assert_eq!(hex("#89b4fa"), Some(Color32::from_rgb(0x89, 0xb4, 0xfa)));
        assert_eq!(hex("zz"), None);
    }
}
