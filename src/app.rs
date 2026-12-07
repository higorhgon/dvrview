use crate::config::Config;
use crate::dahua::{self, Dvr, RecordFile, Res};
use crate::player::Player;
use crate::theme::ThemeWatcher;
use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle, TextureOptions};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CONFIG_SECTIONS: &[(&str, &str)] = &[
    ("ChannelTitle", "Nomes dos canais"),
    ("Encode", "Codificação (resolução, bitrate, FPS)"),
    ("VideoColor", "Imagem (brilho, contraste, saturação)"),
    ("VideoWidget", "OSD (textos sobre o vídeo)"),
    ("Record", "Agenda de gravação"),
    ("RecordMode", "Modo de gravação"),
    ("MotionDetect", "Detecção de movimento"),
    ("BlindDetect", "Detecção de mascaramento"),
    ("LossDetect", "Perda de vídeo"),
    ("General", "Geral"),
    ("Locales", "Data, hora e horário de verão"),
    ("NTP", "Servidor de hora (NTP)"),
    ("Network", "Rede (cuidado: pode cortar o acesso)"),
    ("RTSP", "RTSP"),
    ("Email", "E-mail"),
    ("StorageGroup", "Grupos de armazenamento"),
];

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Live,
    Records,
    Downloads,
    Settings,
    Device,
}

enum Msg {
    LoggedIn(Arc<Dvr>, Vec<String>, Vec<(String, String)>),
    LoginFailed(String),
    Snapshot(u32, Res<ColorImage>),
    Files(Res<Vec<RecordFile>>),
    ConfigLoaded(Res<Vec<(String, String)>>),
    ConfigSaved(Res<()>),
    Storage(Res<Vec<(String, String)>>),
    Job(u64, JobState),
}

#[derive(Clone)]
/// O que a fila de downloads deve fazer.
enum Task {
    File(RecordFile),
    /// Um vídeo único com tudo o que o canal gravou no período.
    Range { ch: u32, name: String, start: chrono::NaiveDateTime, end: chrono::NaiveDateTime },
}

pub enum JobState {
    Waiting,
    Running(String, f32),
    Done(String),
    Failed(String),
    /// Terminou sem nada a fazer (ex.: canal sem gravações no período).
    Empty(String),
}

struct Job {
    id: u64,
    label: String,
    state: JobState,
    cancel: Arc<AtomicBool>,
}

fn snapshot_retry_delay(interval: Duration, failures: u32) -> Duration {
    // Uma falha pode ser transitória. A partir da segunda, espaça as tentativas.
    (interval * (1 << failures.saturating_sub(1).min(9))).min(Duration::from_secs(300))
}

struct Session {
    dvr: Arc<Dvr>,
    channels: Vec<String>,
    info: Vec<(String, String)>,
    storage: Vec<(String, String)>,
    live_visible: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    job_tx: Sender<(u64, Task, Arc<AtomicBool>)>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

const TIME_FMT: &str = "%Y-%m-%d %H:%M:%S";

#[derive(Clone, Copy)]
enum Source {
    Live { ch: u32, sub: bool },
    Playback { ch: u32, start: chrono::NaiveDateTime, end: chrono::NaiveDateTime },
}

struct PlayerView {
    src: Source,
    /// `None` quando pausado.
    player: Option<Player>,
    texture: Option<TextureHandle>,
    /// Segundos a partir do início do trecho onde o player atual começou (playback).
    offset: f64,
    /// Valor da barra enquanto o usuário arrasta.
    seek: Option<f64>,
    error: Option<String>,
}

impl PlayerView {
    fn total(&self) -> f64 {
        match self.src {
            Source::Playback { start, end, .. } => (end - start).num_seconds().max(1) as f64,
            Source::Live { .. } => 0.0,
        }
    }
    fn position(&self) -> f64 {
        let p = self.offset + self.player.as_ref().map_or(0.0, |p| p.elapsed());
        p.min(self.total())
    }
}

/// Pasta de destino e "converter para MP4", lidos pela thread de downloads.
pub type DlPrefs = Arc<Mutex<(PathBuf, bool)>>;

pub struct App {
    /// Tema do Omarchy, reaplicado ao vivo quando o desktop troca de tema.
    theme: ThemeWatcher,
    cfg: Config,
    dl_prefs: DlPrefs,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    session: Option<Session>,
    connecting: bool,
    tab: Tab,
    /// (mensagem, é erro, quando apareceu). Avisos somem sozinhos; erros ficam até fechar.
    status: Option<(String, bool, std::time::Instant)>,
    /// Erro do login, mostrado junto do formulário.
    login_error: Option<String>,
    show_password: bool,
    confirm_logout: bool,
    /// Descrição da última busca feita (diferencia "sem resultados" de "ainda não buscou").
    last_search: Option<String>,
    hide_unavailable: bool,

    // Player embutido
    view: Option<PlayerView>,
    fullscreen: bool,

    // Ao vivo
    thumbs: HashMap<u32, TextureHandle>,
    snap_errors: HashMap<u32, String>,
    substream: bool,
    snap_interval: Arc<AtomicU64>,

    // Gravações
    rec_channel: u32, // 0 = todos
    rec_date: String,
    rec_from: String,
    rec_to: String,
    files: Vec<RecordFile>,
    selected: Vec<bool>,
    searching: bool,

    // Downloads
    jobs: Vec<Job>,
    next_job: u64,

    // Configurações
    cfg_section: String,
    cfg_values: Vec<(String, String, String)>, // chave, original, editado
    cfg_filter: String,
    cfg_loading: bool,
    cfg_confirm: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = channel();
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let cfg = Config::load();
        Self {
            theme: ThemeWatcher::start(&cc.egui_ctx),
            dl_prefs: Arc::new(Mutex::new((cfg.download_dir.clone(), cfg.convert_to_mp4))),
            cfg,
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            session: None,
            connecting: false,
            tab: Tab::Live,
            status: None,
            login_error: None,
            show_password: false,
            confirm_logout: false,
            last_search: None,
            hide_unavailable: false,
            view: None,
            fullscreen: false,
            thumbs: HashMap::new(),
            snap_errors: HashMap::new(),
            substream: false,
            snap_interval: Arc::new(AtomicU64::new(60)),
            rec_channel: 1,
            rec_date: today,
            rec_from: "00:00".into(),
            rec_to: "23:59".into(),
            files: Vec::new(),
            selected: Vec::new(),
            searching: false,
            jobs: Vec::new(),
            next_job: 1,
            cfg_section: "Encode".into(),
            cfg_values: Vec::new(),
            cfg_filter: String::new(),
            cfg_loading: false,
            cfg_confirm: false,
        }
    }

    /// Canal que nunca mostrou imagem e está respondendo com erro (provavelmente sem câmera).
    fn is_unavailable(&self, ch: u32) -> bool {
        self.snap_errors.contains_key(&ch) && !self.thumbs.contains_key(&ch)
    }

    fn info(&mut self, s: impl Into<String>) {
        self.status = Some((s.into(), false, std::time::Instant::now()));
    }
    fn error(&mut self, s: impl Into<String>) {
        self.status = Some((s.into(), true, std::time::Instant::now()));
    }

    /// Executa `f` numa thread e manda o resultado de volta como mensagem.
    fn spawn(&self, f: impl FnOnce() -> Msg + Send + 'static) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }

    fn connect(&mut self) {
        self.connecting = true;
        self.status = None;
        self.login_error = None;
        let cfg = self.cfg.clone();
        self.spawn(move || {
            let run = || -> Res<_> {
                let dvr = Dvr::new(cfg)?;
                let info = dvr.device_info()?;
                let channels = dvr.channels().unwrap_or_default();
                Ok((Arc::new(dvr), channels, info))
            };
            match run() {
                Ok((d, c, i)) => Msg::LoggedIn(d, c, i),
                Err(e) => Msg::LoginFailed(e),
            }
        });
    }

    fn start_session(&mut self, dvr: Arc<Dvr>, mut channels: Vec<String>, info: Vec<(String, String)>) {
        if channels.is_empty() {
            channels = (1..=4).map(|i| format!("Canal {i}")).collect();
        }
        let alive = Arc::new(AtomicBool::new(true));
        let live_visible = Arc::new(AtomicBool::new(self.tab == Tab::Live));

        // Thread de snapshots (miniaturas ao vivo).
        {
            let (dvr, alive, visible, tx, ctx) =
                (dvr.clone(), alive.clone(), live_visible.clone(), self.tx.clone(), self.ctx.clone());
            let interval = self.snap_interval.clone();
            let n = channels.len() as u32;
            std::thread::spawn(move || {
                // Guarda as falhas por canal só durante esta sessão.
                let mut failures = HashMap::<u32, (Instant, u32)>::new();
                let mut ch = 1;
                let mut last_round = None::<Instant>;
                while alive.load(Ordering::Relaxed) {
                    let delay = Duration::from_secs(interval.load(Ordering::Relaxed).max(1));
                    if !visible.load(Ordering::Relaxed) || last_round.is_some_and(|t| t.elapsed() < delay) {
                        std::thread::sleep(Duration::from_millis(250));
                        continue;
                    }
                    if failures.get(&ch).is_none_or(|&(at, count)| at.elapsed() >= snapshot_retry_delay(delay, count)) {
                        let img = dvr.snapshot(ch).and_then(|bytes| {
                            let img = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
                            let thumb = if img.width() > 640 || img.height() > 480 {
                                img.thumbnail(640, 480)
                            } else {
                                img
                            }.into_rgb8();
                            Ok(ColorImage::from_rgb([thumb.width() as usize, thumb.height() as usize], thumb.as_raw()))
                        });
                        if img.is_err() {
                            let failure = failures.entry(ch).or_insert((Instant::now(), 0));
                            *failure = (Instant::now(), (failure.1 + 1).min(10));
                        } else {
                            failures.remove(&ch);
                        }
                        let _ = tx.send(Msg::Snapshot(ch, img));
                        ctx.request_repaint();
                    }
                    if ch == n {
                        last_round = Some(Instant::now());
                        ch = 1;
                    } else {
                        ch += 1;
                    }
                }
            });
        }

        // Thread de downloads: um por vez para não sobrecarregar o DVR.
        let (job_tx, job_rx) = channel::<(u64, Task, Arc<AtomicBool>)>();
        {
            let (dvr, tx, ctx, prefs) = (dvr.clone(), self.tx.clone(), self.ctx.clone(), self.dl_prefs.clone());
            std::thread::spawn(move || {
                for (id, task, cancel) in job_rx {
                    let send = |s: JobState| {
                        let _ = tx.send(Msg::Job(id, s));
                        ctx.request_repaint();
                    };
                    if cancel.load(Ordering::Relaxed) {
                        send(JobState::Failed("cancelado".into()));
                        continue;
                    }
                    let result = match &task {
                        Task::File(file) => download(&dvr, file, &prefs, &cancel, &send).map(Some),
                        Task::Range { ch, name, start, end } => {
                            export_range(&dvr, *ch, name, *start, *end, &prefs, &cancel, &send)
                        }
                    };
                    match result {
                        Ok(Some(path)) => send(JobState::Done(path)),
                        Ok(None) => send(JobState::Empty("sem gravações neste período".into())),
                        Err(e) => send(JobState::Failed(e)),
                    }
                }
            });
        }

        self.session = Some(Session {
            dvr,
            channels,
            info,
            storage: Vec::new(),
            live_visible,
            alive,
            job_tx,
        });
        if let Err(e) = self.cfg.save() {
            self.error(format!("não foi possível salvar a configuração: {e}"));
        }
    }

    fn logout(&mut self) {
        for j in &self.jobs {
            j.cancel.store(true, Ordering::Relaxed);
        }
        self.close_player();
        self.session = None;
        self.thumbs.clear();
        self.snap_errors.clear();
        self.files.clear();
        self.selected.clear();
        self.cfg_values.clear();
    }

    fn handle_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::LoggedIn(d, c, i) => {
                    self.connecting = false;
                    self.start_session(d, c, i);
                }
                Msg::LoginFailed(e) => {
                    self.connecting = false;
                    self.login_error = Some(e);
                }
                Msg::Snapshot(ch, Ok(img)) => {
                    self.snap_errors.remove(&ch);
                    match self.thumbs.get_mut(&ch) {
                        Some(t) => t.set(img, TextureOptions::LINEAR),
                        None => {
                            let t = self.ctx.load_texture(format!("ch{ch}"), img, TextureOptions::LINEAR);
                            self.thumbs.insert(ch, t);
                        }
                    }
                }
                Msg::Snapshot(ch, Err(e)) => {
                    self.snap_errors.insert(ch, e);
                }
                Msg::Files(r) => {
                    self.searching = false;
                    match r {
                        Ok(f) => {
                            self.info(format!("{} gravação(ões) encontrada(s)", f.len()));
                            self.selected = vec![false; f.len()];
                            self.files = f;
                        }
                        Err(e) => self.error(format!("busca falhou: {e}")),
                    }
                }
                Msg::ConfigLoaded(r) => {
                    self.cfg_loading = false;
                    match r {
                        Ok(v) => self.cfg_values = v.into_iter().map(|(k, v)| (k, v.clone(), v)).collect(),
                        Err(e) => self.error(format!("não foi possível ler {}: {e}", self.cfg_section)),
                    }
                }
                Msg::ConfigSaved(r) => {
                    self.cfg_loading = false;
                    match r {
                        Ok(()) => {
                            for (_, orig, edit) in &mut self.cfg_values {
                                *orig = edit.clone();
                            }
                            self.info("configuração salva no DVR");
                        }
                        Err(e) => self.error(format!("falha ao salvar: {e}")),
                    }
                }
                Msg::Storage(r) => match r {
                    Ok(v) => {
                        if let Some(s) = &mut self.session {
                            s.storage = v;
                        }
                    }
                    Err(e) => self.error(format!("armazenamento: {e}")),
                },
                Msg::Job(id, state) => {
                    if let Some(j) = self.jobs.iter_mut().find(|j| j.id == id) {
                        j.state = state;
                    }
                }
            }
        }
    }

    fn enqueue(&mut self, file: RecordFile) {
        let name = self.channel_name(file.channel);
        let label = format!("Canal {} {name}  {} → {}", file.channel, file.start, file.end);
        self.enqueue_task(label, Task::File(file));
    }

    fn channel_name(&self, ch: u32) -> String {
        self.session
            .as_ref()
            .and_then(|s| s.channels.get(ch as usize - 1).cloned())
            .unwrap_or_default()
    }

    fn enqueue_task(&mut self, label: String, task: Task) {
        let Some(s) = &self.session else { return };
        let id = self.next_job;
        self.next_job += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        self.jobs.push(Job { id, label, state: JobState::Waiting, cancel: cancel.clone() });
        let _ = s.job_tx.send((id, task, cancel));
    }

    /// Enfileira um vídeo por canal (ou só o canal escolhido) para o período da tela.
    fn export_period(&mut self, n_channels: u32) {
        let (a, b) = match self.range() {
            Ok(r) => r,
            Err(e) => return self.error(e),
        };
        let parse = |t: &str| chrono::NaiveDateTime::parse_from_str(t, TIME_FMT);
        let (Ok(start), Ok(end)) = (parse(&a), parse(&b)) else { return };
        if end <= start {
            return self.error("o horário final precisa ser depois do inicial");
        }
        let list: Vec<u32> = if self.rec_channel == 0 { (1..=n_channels).collect() } else { vec![self.rec_channel] };
        let n = list.len();
        for ch in list {
            let name = self.channel_name(ch);
            let label = format!(
                "Canal {ch} {name}  {} {} → {}",
                start.format("%d/%m/%Y"),
                start.format("%H:%M"),
                end.format("%H:%M")
            );
            self.enqueue_task(label, Task::Range { ch, name, start, end });
        }
        self.info(format!("{n} exportação(ões) na fila — veja a aba Downloads"));
    }

    // ---------------- Player embutido ----------------

    fn open_live(&mut self, ch: u32) {
        self.open(Source::Live { ch, sub: self.substream });
    }

    fn open_playback(&mut self, ch: u32, start: &str, end: &str) {
        let parse = |t: &str| chrono::NaiveDateTime::parse_from_str(t.trim(), TIME_FMT);
        match (parse(start), parse(end)) {
            (Ok(start), Ok(end)) if end > start => self.open(Source::Playback { ch, start, end }),
            _ => self.error(format!("período inválido: {start} → {end}")),
        }
    }

    fn open(&mut self, src: Source) {
        if let Some(s) = &self.session {
            s.live_visible.store(false, Ordering::Relaxed);
        }
        self.view = Some(PlayerView { src, player: None, texture: None, offset: 0.0, seek: None, error: None });
        self.restart_player();
    }

    fn close_player(&mut self) {
        self.view = None;
        if self.fullscreen {
            self.set_fullscreen(false);
        }
    }

    fn set_fullscreen(&mut self, on: bool) {
        self.fullscreen = on;
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    /// (Re)inicia o ffmpeg para a fonte atual, a partir de `offset` no caso de gravações.
    fn restart_player(&mut self) {
        let (Some(s), Some(v)) = (&self.session, &mut self.view) else { return };
        v.player = None; // encerra o anterior antes de abrir outra conexão no DVR
        v.error = None;
        let (url, low_latency, max_w) = match v.src {
            Source::Live { ch, sub } => (s.dvr.live_url(ch, sub), true, if sub { 1280 } else { 1920 }),
            Source::Playback { ch, start, end } => {
                let from = start + chrono::Duration::seconds(v.offset as i64);
                let (a, b) = (from.format(TIME_FMT).to_string(), end.format(TIME_FMT).to_string());
                (s.dvr.playback_url(ch, &a, &b), false, 1920)
            }
        };
        match Player::start(&url, low_latency, max_w, self.ctx.clone()) {
            Ok(p) => v.player = Some(p),
            Err(e) => v.error = Some(e),
        }
    }

    fn view_title(&self) -> String {
        let Some(v) = &self.view else { return String::new() };
        let name = |ch: u32| {
            self.session
                .as_ref()
                .and_then(|s| s.channels.get(ch as usize - 1).cloned())
                .unwrap_or_default()
        };
        match v.src {
            Source::Live { ch, .. } => format!("{ch} - {}  (ao vivo)", name(ch)),
            Source::Playback { ch, start, .. } => format!("{ch} - {}  ({})", name(ch), start.format("%d/%m/%Y")),
        }
    }

    fn step_channel(&mut self, delta: i32) {
        let n = self.session.as_ref().map_or(1, |s| s.channels.len().max(1)) as i32;
        if let Some(v) = &mut self.view
            && let Source::Live { ch, sub } = v.src
        {
            let next = ((ch as i32 - 1 + delta).rem_euclid(n) + 1) as u32;
            v.src = Source::Live { ch: next, sub };
            v.texture = None;
            self.restart_player();
        }
    }

    fn seek_to(&mut self, secs: f64) {
        if let Some(v) = &mut self.view {
            v.offset = secs.clamp(0.0, (v.total() - 1.0).max(0.0));
            v.texture = None;
        }
        self.restart_player();
    }

    fn toggle_pause(&mut self) {
        let Some(v) = &mut self.view else { return };
        let is_playback = matches!(v.src, Source::Playback { .. });
        if v.player.is_none() {
            self.restart_player();
        } else if is_playback {
            v.offset = v.position();
            v.player = None;
        }
    }

    fn player_keys(&mut self, ui: &mut egui::Ui) {
        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let k = |key| ui.input(|i| i.key_pressed(key));
        let is_live = matches!(self.view.as_ref().map(|v| v.src), Some(Source::Live { .. }));
        if k(egui::Key::Escape) {
            if self.fullscreen {
                self.set_fullscreen(false);
            } else {
                self.close_player();
            }
        } else if k(egui::Key::F) {
            self.set_fullscreen(!self.fullscreen);
        } else if is_live && (k(egui::Key::ArrowRight) || k(egui::Key::PageDown)) {
            self.step_channel(1);
        } else if is_live && (k(egui::Key::ArrowLeft) || k(egui::Key::PageUp)) {
            self.step_channel(-1);
        } else if !is_live && k(egui::Key::Space) {
            self.toggle_pause();
        } else if !is_live && k(egui::Key::ArrowRight) {
            let p = self.view.as_ref().map_or(0.0, |v| v.position());
            self.seek_to(p + 30.0);
        } else if !is_live && k(egui::Key::ArrowLeft) {
            let p = self.view.as_ref().map_or(0.0, |v| v.position());
            self.seek_to(p - 30.0);
        }
    }

    fn ui_player(&mut self, ui: &mut egui::Ui) {
        let title = self.view_title();
        let Some(v) = &mut self.view else { return };

        if let Some(img) = v.player.as_ref().and_then(|p| p.take_frame()) {
            match &mut v.texture {
                Some(t) => t.set(img, TextureOptions::LINEAR),
                None => v.texture = Some(self.ctx.load_texture("player", img, TextureOptions::LINEAR)),
            }
        }

        enum Act {
            Close,
            Channel(i32),
            Quality(bool),
            Pause,
            Seek(f64),
            Fullscreen,
            Mpv,
        }
        let mut act = None;
        let src = v.src;
        let fps = v.player.as_ref().map_or(0.0, |p| p.fps());

        // Barra de controles
        ui.horizontal(|ui| {
            if ui.button("← Voltar").on_hover_text("Esc").clicked() {
                act = Some(Act::Close);
            }
            ui.separator();
            if let Source::Live { sub, .. } = src {
                if ui.button("‹").on_hover_text("Canal anterior (←)").clicked() {
                    act = Some(Act::Channel(-1));
                }
                ui.strong(&title);
                if ui.button("›").on_hover_text("Próximo canal (→)").clicked() {
                    act = Some(Act::Channel(1));
                }
                ui.separator();
                if ui.selectable_label(!sub, "HD").clicked() && sub {
                    act = Some(Act::Quality(false));
                }
                if ui.selectable_label(sub, "Leve").clicked() && !sub {
                    act = Some(Act::Quality(true));
                }
            } else {
                ui.strong(&title);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let fs = if self.fullscreen { "Sair da tela cheia" } else { "Tela cheia" };
                if ui.button(fs).on_hover_text("F ou duplo clique no vídeo").clicked() {
                    act = Some(Act::Fullscreen);
                }
                if ui.button("Abrir no mpv").clicked() {
                    act = Some(Act::Mpv);
                }
                if fps > 0.0 {
                    ui.label(RichText::new(format!("{fps:.0} fps")).weak());
                }
            });
        });

        // Linha do tempo (gravações)
        if let Source::Playback { start, .. } = src {
            ui.horizontal(|ui| {
                let paused = v.player.is_none();
                if ui.button(if paused { "Continuar" } else { "Pausar" }).on_hover_text("Espaço").clicked() {
                    act = Some(Act::Pause);
                }
                let total = v.total();
                let cur = v.position();
                if ui.button("-30s").on_hover_text("←").clicked() {
                    act = Some(Act::Seek(cur - 30.0));
                }
                if ui.button("+30s").on_hover_text("→").clicked() {
                    act = Some(Act::Seek(cur + 30.0));
                }
                let at = |secs: f64| (start + chrono::Duration::seconds(secs as i64)).format("%H:%M:%S").to_string();
                let mut pos = v.seek.unwrap_or(cur);
                let label = format!("{} / {}", at(pos), at(total));
                ui.spacing_mut().slider_width = (ui.available_width() - 140.0).max(100.0);
                let resp = ui.add(egui::Slider::new(&mut pos, 0.0..=total).show_value(false));
                if resp.dragged() {
                    v.seek = Some(pos);
                } else if resp.drag_stopped() || resp.changed() {
                    v.seek = None;
                    act = Some(Act::Seek(pos));
                }
                ui.monospace(label);
            });
        }

        // Área do vídeo
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, egui::Sense::click());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::BLACK);
        let preview = match src {
            Source::Live { ch, .. } => self.thumbs.get(&ch),
            Source::Playback { .. } => None,
        };
        if let Some(t) = v.texture.as_ref().or(preview) {
            let size = t.size_vec2();
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            let r = egui::Rect::from_center_size(rect.center(), size * scale);
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            painter.image(t.id(), r, uv, Color32::WHITE);
        }
        let overlay = if let Some(e) = &v.error {
            Some(e.clone())
        } else if let Some(p) = &v.player {
            match p.ended() {
                Some(e) if e.is_empty() => Some(match src {
                    Source::Playback { .. } => "fim do trecho".to_string(),
                    Source::Live { .. } => "transmissão encerrada pelo DVR".to_string(),
                }),
                Some(e) => Some(format!("erro: {e}")),
                None if v.texture.is_none() && preview.is_some() => Some("Última miniatura · conectando ao vivo…".into()),
                None if !p.has_started() => Some(format!("conectando… {}s", p.waiting_secs())),
                None => None,
            }
        } else {
            Some("pausado — clique para continuar".to_string())
        };
        if let Some(text) = overlay {
            let galley = painter.layout(text, egui::FontId::proportional(18.0), Color32::WHITE, rect.width() - 40.0);
            let pos = rect.center() - galley.size() / 2.0;
            painter.rect_filled(egui::Rect::from_min_size(pos, galley.size()).expand(10.0), 6.0, Color32::from_black_alpha(180));
            painter.galley(pos, galley, Color32::WHITE);
            // Mantém o contador "conectando… Ns" andando.
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        }
        if resp.double_clicked() {
            act = Some(Act::Fullscreen);
        } else if resp.clicked() && v.player.is_none() && v.error.is_none() {
            act = Some(Act::Pause);
        }

        match act {
            Some(Act::Close) => self.close_player(),
            Some(Act::Channel(d)) => self.step_channel(d),
            Some(Act::Quality(sub)) => {
                self.substream = sub;
                if let Some(v) = &mut self.view
                    && let Source::Live { ch, .. } = v.src
                {
                    v.src = Source::Live { ch, sub };
                    v.texture = None;
                }
                self.restart_player();
            }
            Some(Act::Pause) => self.toggle_pause(),
            Some(Act::Seek(s)) => self.seek_to(s),
            Some(Act::Fullscreen) => self.set_fullscreen(!self.fullscreen),
            Some(Act::Mpv) => {
                let url = match (&self.session, self.view.as_ref().map(|v| (v.src, v.position()))) {
                    (Some(s), Some((Source::Live { ch, sub }, _))) => Some(s.dvr.live_url(ch, sub)),
                    (Some(s), Some((Source::Playback { ch, start, end }, pos))) => {
                        let from = start + chrono::Duration::seconds(pos as i64);
                        Some(s.dvr.playback_url(ch, &from.format(TIME_FMT).to_string(), &end.format(TIME_FMT).to_string()))
                    }
                    _ => None,
                };
                if let Some(url) = url {
                    // Fecha o player interno para não abrir duas conexões ao mesmo tempo.
                    if let Some(v) = &mut self.view {
                        if matches!(v.src, Source::Playback { .. }) {
                            v.offset = v.position();
                        }
                        v.player = None;
                    }
                    if let Err(e) = dahua::open_in_mpv(&url, &title) {
                        self.error(e);
                    }
                }
            }
            None => {}
        }
    }

    // ---------------- Telas ----------------

    fn ui_login(&mut self, ui: &mut egui::Ui) {
        let pal = self.theme.palette;
        // Largura do conteúdo do cartão; espaçamentos em múltiplos de 8.
        const W: f32 = 360.0;
        const FIELD_MARGIN: egui::Vec2 = egui::vec2(8.0, 6.0);

        // Centraliza o cartão na vertical usando a altura medida no quadro anterior.
        let card_h_id = egui::Id::unique("login_card_h");
        let last_h: f32 = ui.data(|d| d.get_temp(card_h_id)).unwrap_or(480.0);
        ui.add_space(((ui.available_height() - last_h) / 2.0).max(24.0));

        let enabled = !self.connecting;
        let mut submit = false;
        let label = |ui: &mut egui::Ui, text: &str| {
            ui.label(RichText::new(text).color(pal.muted));
        };
        let section = |ui: &mut egui::Ui, text: &str| {
            ui.label(RichText::new(text).strong().color(pal.foreground));
            ui.add_space(4.0);
        };

        let card = ui.vertical_centered(|ui| {
            egui::Frame::NONE
                .fill(pal.panel)
                .stroke(egui::Stroke::new(1.0, pal.border))
                .corner_radius(ui.visuals().window_corner_radius)
                .inner_margin(24)
                .show(ui, |ui| {
                    ui.set_width(W);
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.label(RichText::new("DVR Viewer").size(22.0).strong().color(pal.foreground));
                        ui.label(RichText::new("Intelbras / Dahua, sem ActiveX").color(pal.muted));
                        ui.add_space(24.0);

                        ui.add_enabled_ui(enabled, |ui| {
                            section(ui, "Conexão");
                            label(ui, "Endereço do DVR");
                            let host = ui.add(
                                egui::TextEdit::singleline(&mut self.cfg.host)
                                    .hint_text("ex.: 192.168.1.108")
                                    .desired_width(W)
                                    .margin(FIELD_MARGIN),
                            );
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    label(ui, "Porta web");
                                    ui.horizontal(|ui| {
                                        ui.add(egui::DragValue::new(&mut self.cfg.http_port).range(1..=65535));
                                        ui.checkbox(&mut self.cfg.https, "HTTPS");
                                    });
                                });
                                ui.add_space(24.0);
                                ui.vertical(|ui| {
                                    label(ui, "Porta RTSP (vídeo)");
                                    ui.add(egui::DragValue::new(&mut self.cfg.rtsp_port).range(1..=65535));
                                });
                            });

                            ui.add_space(24.0);
                            section(ui, "Acesso");
                            label(ui, "Usuário");
                            let user = ui.add(egui::TextEdit::singleline(&mut self.cfg.user).desired_width(W).margin(FIELD_MARGIN));
                            ui.add_space(8.0);
                            label(ui, "Senha");
                            let pw = ui
                                .horizontal(|ui| {
                                    let toggle_w = 72.0;
                                    let pw = ui.add(
                                        egui::TextEdit::singleline(&mut self.cfg.password)
                                            .password(!self.show_password)
                                            .desired_width(W - toggle_w - ui.spacing().item_spacing.x)
                                            .margin(FIELD_MARGIN),
                                    );
                                    let text = if self.show_password { "Ocultar" } else { "Mostrar" };
                                    let toggle = egui::Button::new(text).min_size(egui::vec2(toggle_w, pw.rect.height()));
                                    if ui.add(toggle).on_hover_text("Mostrar ou ocultar a senha digitada").clicked() {
                                        self.show_password = !self.show_password;
                                    }
                                    pw
                                })
                                .inner;
                            submit = pw.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            ui.add_space(8.0);
                            ui.checkbox(&mut self.cfg.remember_password, "Lembrar senha neste computador")
                                .on_hover_text("Fica salva só aqui, em ~/.config/dvrview, legível apenas pelo seu usuário.");

                            // Foco inicial: senha quando o resto já está preenchido; senão, o primeiro campo vazio.
                            let focus_id = egui::Id::unique("login_focus_done");
                            if !ui.data(|d| d.get_temp::<bool>(focus_id).unwrap_or(false)) {
                                let target = if self.cfg.host.trim().is_empty() {
                                    host
                                } else if self.cfg.user.trim().is_empty() {
                                    user
                                } else {
                                    pw
                                };
                                target.request_focus();
                                ui.data_mut(|d| d.insert_temp(focus_id, true));
                            }
                        });

                        ui.add_space(24.0);
                        // Ação principal: botão largo na cor de destaque do tema.
                        let text = if self.connecting { "Conectando…" } else { "Conectar" };
                        let btn = egui::Button::new(RichText::new(text).strong().color(pal.accent_text))
                            .fill(pal.accent)
                            .min_size(egui::vec2(W, 36.0));
                        // O texto do botão segue o alinhamento do layout: centraliza só aqui.
                        let resp = ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| ui.add_enabled(enabled, btn)).inner;
                        if self.connecting {
                            let spot = egui::Rect::from_center_size(resp.rect.right_center() - egui::vec2(20.0, 0.0), egui::vec2(16.0, 16.0));
                            ui.put(spot, egui::Spinner::new().color(pal.accent_text));
                        }
                        if resp.clicked() {
                            submit = true;
                        }

                        if let Some(e) = &self.login_error {
                            ui.add_space(16.0);
                            egui::Frame::NONE
                                .fill(pal.panel.lerp_to_gamma(pal.error, 0.12))
                                .stroke(egui::Stroke::new(1.0, pal.error))
                                .corner_radius(ui.visuals().widgets.inactive.corner_radius)
                                .inner_margin(12)
                                .show(ui, |ui| {
                                    ui.set_width(W - 24.0);
                                    ui.label(RichText::new("✖ Não foi possível conectar").strong().color(pal.error));
                                    ui.label(e);
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new("Confira endereço, portas, usuário e senha. Várias senhas erradas seguidas bloqueiam o usuário no DVR por alguns minutos.")
                                            .small()
                                            .color(pal.muted),
                                    );
                                });
                        }
                    });
                });
        });
        ui.data_mut(|d| d.insert_temp(card_h_id, card.response.rect.height()));

        if submit && !self.connecting {
            self.connect();
        }
    }

    fn ui_live(&mut self, ui: &mut egui::Ui) {
        let pal = self.theme.palette;
        let Some(s) = &self.session else { return };
        let channels = s.channels.clone();

        ui.horizontal(|ui| {
            ui.label("Qualidade ao abrir:");
            ui.selectable_value(&mut self.substream, false, "Stream principal (HD)");
            ui.selectable_value(&mut self.substream, true, "Stream extra (leve)");
            ui.separator();
            let mut secs = self.snap_interval.load(Ordering::Relaxed);
            ui.label("Atualizar miniaturas a cada");
            if ui.add(egui::DragValue::new(&mut secs).range(1..=60).suffix(" s")).changed() {
                self.snap_interval.store(secs, Ordering::Relaxed);
            }
            ui.separator();
            let hidden = (1..=channels.len() as u32).filter(|c| self.is_unavailable(*c)).count();
            let label = if hidden > 0 { format!("Ocultar indisponíveis ({hidden})") } else { "Ocultar indisponíveis".into() };
            ui.checkbox(&mut self.hide_unavailable, label)
                .on_hover_text("Esconde canais sem câmera. Eles voltam a aparecer sozinhos se a câmera responder.");
        });
        ui.add_space(6.0);
        // Canais a exibir, com o número real de cada um (a grade pode pular canais ocultos).
        let visible: Vec<(u32, String)> = channels
            .iter()
            .enumerate()
            .map(|(i, n)| (i as u32 + 1, n.clone()))
            .filter(|(ch, _)| !(self.hide_unavailable && self.is_unavailable(*ch)))
            .collect();

        let mut open = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            let cols = if visible.len() <= 4 { 2 } else if visible.len() <= 9 { 3 } else { 4 };
            let spacing = 8.0;
            let w = (ui.available_width() - spacing * (cols as f32 - 1.0)) / cols as f32;
            let h = w * 9.0 / 16.0;
            egui::Grid::new("live").spacing([spacing, spacing]).show(ui, |ui| {
                for (i, (ch, name)) in visible.iter().enumerate() {
                    let ch = *ch;
                    ui.vertical(|ui| {
                        ui.set_width(w);
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
                        let painter = ui.painter_at(rect);
                        painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
                        if let Some(t) = self.thumbs.get(&ch) {
                            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                            let err = self.snap_errors.contains_key(&ch);
                            // Câmera que caiu: mantém a última imagem, escurecida, com aviso.
                            let tint = if err { Color32::from_gray(90) } else { Color32::WHITE };
                            painter.image(t.id(), rect, uv, tint);
                            if err {
                                painter.text(
                                    rect.left_top() + egui::vec2(8.0, 8.0),
                                    egui::Align2::LEFT_TOP,
                                    "Sem sinal",
                                    egui::FontId::proportional(13.0),
                                    pal.warn,
                                );
                            }
                        } else if self.snap_errors.contains_key(&ch) {
                            painter.text(rect.center() - egui::vec2(0.0, 8.0), egui::Align2::CENTER_CENTER, "Câmera indisponível", egui::FontId::proportional(14.0), pal.muted);
                            painter.text(rect.center() + egui::vec2(0.0, 12.0), egui::Align2::CENTER_CENTER, "sem resposta do canal", egui::FontId::proportional(12.0), pal.muted);
                        } else {
                            painter.text(rect.center(), egui::Align2::CENTER_CENTER, "Carregando…", egui::FontId::proportional(13.0), pal.muted);
                        }
                        if resp.hovered() {
                            painter.rect_stroke(rect, 4.0, egui::Stroke::new(2.0, pal.accent), egui::StrokeKind::Inside);
                        }
                        let hover = match self.snap_errors.get(&ch) {
                            Some(e) => format!("Clique para tentar assistir ao vivo\n\nDetalhe: {e}"),
                            None => "Clique para assistir ao vivo".to_string(),
                        };
                        if resp.on_hover_text(hover).clicked() {
                            open = Some(ch);
                        }
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(ch.to_string()).color(pal.muted).monospace());
                            ui.label(name.as_str());
                        });
                    });
                    if (i + 1) % cols == 0 {
                        ui.end_row();
                    }
                }
            });
        });
        if let Some(ch) = open {
            self.open_live(ch);
        }
    }

    fn ui_records(&mut self, ui: &mut egui::Ui) {
        let pal = self.theme.palette;
        let Some(s) = &self.session else { return };
        let dvr = s.dvr.clone();
        let channels = s.channels.clone();

        ui.horizontal_wrapped(|ui| {
            ui.label("Canal");
            let label = |c: u32| {
                if c == 0 {
                    "Todos".to_string()
                } else {
                    format!("{c} - {}", channels.get(c as usize - 1).map_or("", |s| s.as_str()))
                }
            };
            egui::ComboBox::from_id_salt("rec_ch").selected_text(label(self.rec_channel)).show_ui(ui, |ui| {
                for c in 0..=channels.len() as u32 {
                    ui.selectable_value(&mut self.rec_channel, c, label(c));
                }
            });
            ui.separator();
            ui.label("Data");
            let today = chrono::Local::now().date_naive();
            let mut date = chrono::NaiveDate::parse_from_str(&self.rec_date, "%Y-%m-%d").unwrap_or(today);
            if ui.button("‹").on_hover_text("Dia anterior").clicked() {
                date -= chrono::Duration::days(1);
            }
            crate::datepicker::date_picker(ui, "rec_date", &mut date);
            if ui.add_enabled(date < today, egui::Button::new("›")).on_hover_text("Próximo dia").clicked() {
                date += chrono::Duration::days(1);
            }
            self.rec_date = date.format("%Y-%m-%d").to_string();
            ui.separator();
            ui.label("Das");
            ui.add(egui::TextEdit::singleline(&mut self.rec_from).desired_width(50.0));
            ui.label("às");
            ui.add(egui::TextEdit::singleline(&mut self.rec_to).desired_width(50.0));
            ui.separator();
            let range_err = self.range().err();
            let search = ui.add_enabled(!self.searching && range_err.is_none(), primary_button(&pal, "Buscar"));
            if self.searching {
                ui.spinner();
            }
            if search.clicked() {
                self.search(dvr.clone(), channels.len() as u32);
            }
            if let Some(e) = range_err {
                ui.colored_label(pal.error, format!("✖ {e} — use HH:MM, ex.: 08:30"));
            }
        });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let range = self.range();
            let enabled = range.is_ok() && self.rec_channel != 0;
            if ui
                .add_enabled(enabled, egui::Button::new("Assistir período"))
                .on_hover_text("Reproduz o período escolhido, direto do DVR (precisa de um canal específico)")
                .clicked()
                && let Ok((a, b)) = range.clone() {
                    self.open_playback(self.rec_channel, &a, &b);
                }
            if ui
                .add_enabled(range.is_ok(), egui::Button::new("Exportar período em MP4"))
                .on_hover_text(
                    "Gera um único MP4 por canal com tudo o que foi gravado entre os horários escolhidos. \
                     Com \"Todos\", gera um arquivo para cada canal que tiver gravação.",
                )
                .clicked()
            {
                self.export_period(channels.len() as u32);
            }
            if !self.files.is_empty() {
                ui.separator();
                if ui.button("Selecionar todos").clicked() {
                    self.selected.iter_mut().for_each(|s| *s = true);
                }
                if ui.button("Limpar seleção").clicked() {
                    self.selected.iter_mut().for_each(|s| *s = false);
                }
                let n = self.selected.iter().filter(|s| **s).count();
                if ui.add_enabled(n > 0, egui::Button::new(format!("Baixar selecionados ({n})"))).clicked() {
                    let picked: Vec<RecordFile> = self
                        .files
                        .iter()
                        .zip(&self.selected)
                        .filter(|(_, s)| **s)
                        .map(|(f, _)| f.clone())
                        .collect();
                    for f in picked {
                        self.enqueue(f);
                    }
                    self.selected.iter_mut().for_each(|s| *s = false);
                    self.info(format!("{n} download(s) adicionados à fila — veja a aba Downloads"));
                }
            }
        });
        ui.separator();

        // Colunas de largura fixa: cabeçalho e linhas alinham mesmo desenhando só as linhas visíveis.
        const COLS: [(&str, f32); 8] = [
            ("", 24.0),
            ("Canal", 50.0),
            ("Início", 150.0),
            ("Fim", 150.0),
            ("Duração", 70.0),
            ("Tamanho", 80.0),
            ("", 130.0),
            ("Eventos", 160.0),
        ];
        let row_h = ui.spacing().interact_size.y + 4.0;
        let cell = |ui: &mut egui::Ui, w: f32, add: &mut dyn FnMut(&mut egui::Ui)| {
            ui.allocate_ui_with_layout(egui::vec2(w, row_h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_width(w);
                add(ui);
            });
        };

        if !self.files.is_empty() {
            ui.horizontal(|ui| {
                for (h, w) in COLS {
                    cell(ui, w, &mut |ui| {
                        ui.strong(h);
                    });
                }
            });
        }

        let mut play: Option<RecordFile> = None;
        let mut down: Option<RecordFile> = None;
        if self.files.is_empty() {
            if self.searching {
                empty_state(ui, &pal, "Buscando gravações…", &[]);
            } else if let Some(desc) = &self.last_search {
                empty_state(ui, &pal, "Nenhuma gravação encontrada", &[
                    desc.as_str(),
                    "Tente outro dia ou horário, ou escolha \"Todos\" os canais.",
                ]);
            } else {
                empty_state(ui, &pal, "Procure gravações", &[
                    "Escolha o canal, a data e o horário e clique em Buscar para listar os trechos gravados.",
                    "Para ter um único vídeo do período inteiro, use \"Exportar período em MP4\".",
                ]);
            }
        } else {
            let files = &self.files;
            let selected = &mut self.selected;
            egui::ScrollArea::both().auto_shrink(false).show_rows(ui, row_h, files.len(), |ui, rows| {
                for i in rows {
                    let f = &files[i];
                    ui.horizontal(|ui| {
                        let mut it = COLS.iter().map(|c| c.1);
                        cell(ui, it.next().unwrap(), &mut |ui| {
                            ui.checkbox(&mut selected[i], "");
                        });
                        let texts = [
                            f.channel.to_string(),
                            f.start.clone(),
                            f.end.clone(),
                            f.duration_secs().map(fmt_duration).unwrap_or_default(),
                            fmt_size(f.size_kb),
                        ];
                        for t in texts {
                            cell(ui, it.next().unwrap(), &mut |ui| {
                                ui.monospace(&t);
                            });
                        }
                        cell(ui, it.next().unwrap(), &mut |ui| {
                            if ui.small_button("Assistir").clicked() {
                                play = Some(f.clone());
                            }
                            if ui.small_button("Baixar").on_hover_text("Adiciona à fila de downloads").clicked() {
                                down = Some(f.clone());
                            }
                        });
                        cell(ui, it.next().unwrap(), &mut |ui| {
                            ui.label(&f.events);
                        });
                    });
                }
            });
        }
        if let Some(f) = play {
            self.open_playback(f.channel, &f.start, &f.end);
        }
        if let Some(f) = down {
            self.enqueue(f);
            self.info("download adicionado à fila — veja a aba Downloads");
        }
    }

    fn range(&self) -> Res<(String, String)> {
        let d = chrono::NaiveDate::parse_from_str(self.rec_date.trim(), "%Y-%m-%d")
            .map_err(|_| "data inválida (use AAAA-MM-DD)")?;
        let t = |s: &str, end: bool| -> Res<String> {
            let s = s.trim();
            let parsed = chrono::NaiveTime::parse_from_str(s, "%H:%M:%S")
                .or_else(|_| chrono::NaiveTime::parse_from_str(s, "%H:%M"))
                .map_err(|_| format!("hora inválida: {s}"))?;
            let fmt = if end && s.len() <= 5 { "%H:%M:59" } else { "%H:%M:%S" };
            Ok(format!("{} {}", d.format("%Y-%m-%d"), parsed.format(fmt)))
        };
        Ok((t(&self.rec_from, false)?, t(&self.rec_to, true)?))
    }

    fn search(&mut self, dvr: Arc<Dvr>, n_channels: u32) {
        let (start, end) = match self.range() {
            Ok(r) => r,
            Err(e) => return self.error(e),
        };
        self.searching = true;
        let canal = if self.rec_channel == 0 { "todos os canais".to_string() } else { format!("canal {}", self.rec_channel) };
        self.last_search = Some(format!("{canal}, {} das {} às {}", &start[..10], &start[11..16], &end[11..16]));
        self.files.clear();
        self.selected.clear();
        let ch = self.rec_channel;
        self.spawn(move || {
            let list: Vec<u32> = if ch == 0 { (1..=n_channels).collect() } else { vec![ch] };
            let mut all = Vec::new();
            for c in list {
                match dvr.find_files(c, &start, &end) {
                    Ok(f) => all.extend(f),
                    Err(e) if ch != 0 => return Msg::Files(Err(e)),
                    Err(_) => {}
                }
            }
            all.sort_by(|a, b| a.start.cmp(&b.start).then(a.channel.cmp(&b.channel)));
            Msg::Files(Ok(all))
        });
    }

    fn ui_downloads(&mut self, ui: &mut egui::Ui) {
        let pal = self.theme.palette;
        section(ui, &pal, "Onde salvar", |ui| {
            ui.horizontal(|ui| {
                let mut dir = self.cfg.download_dir.display().to_string();
                let w = (ui.available_width() - 110.0).clamp(200.0, 560.0);
                if ui.add(egui::TextEdit::singleline(&mut dir).desired_width(w)).changed() {
                    self.cfg.download_dir = dir.into();
                    let _ = self.cfg.save();
                }
                if ui.button("Abrir pasta").clicked() {
                    let _ = std::fs::create_dir_all(&self.cfg.download_dir);
                    let _ = std::process::Command::new("xdg-open").arg(&self.cfg.download_dir).spawn();
                }
            });
            ui.add_space(4.0);
            if ui
                .checkbox(&mut self.cfg.convert_to_mp4, "Converter para MP4")
                .on_hover_text("Sem recodificar (sem perda); o .dav original é apagado depois.")
                .changed()
            {
                let _ = self.cfg.save();
            }
            ui.label(
                RichText::new(
                    "Vale para os próximos downloads. Se o DVR não permitir download direto, \
                     o trecho é gravado via RTSP em tempo real.",
                )
                .color(pal.muted),
            );
        });
        *self.dl_prefs.lock().unwrap() = (self.cfg.download_dir.clone(), self.cfg.convert_to_mp4);
        ui.add_space(8.0);

        let finished = |j: &Job| matches!(j.state, JobState::Done(_) | JobState::Failed(_) | JobState::Empty(_));
        if !self.jobs.is_empty() {
            ui.horizontal(|ui| {
                ui.strong(format!("Fila ({})", self.jobs.len()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(self.jobs.iter().any(finished), egui::Button::new("Limpar concluídos")).clicked() {
                        self.jobs.retain(|j| !finished(j));
                    }
                });
            });
        }
        let mut go_records = false;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if self.jobs.is_empty() {
                empty_state(ui, &pal, "Nenhum download na fila", &[
                    "Busque gravações e clique em Baixar, ou exporte um período inteiro.",
                ]);
                ui.vertical_centered(|ui| {
                    if ui.button("Ir para Gravações").clicked() {
                        go_records = true;
                    }
                });
            }
            for j in self.jobs.iter().rev() {
                ui.group(|ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.strong(&j.label);
                        let active = matches!(j.state, JobState::Waiting | JobState::Running(..));
                        if active && ui.small_button("Cancelar").clicked() {
                            j.cancel.store(true, Ordering::Relaxed);
                        }
                    });
                    match &j.state {
                        JobState::Waiting => {
                            ui.label("na fila");
                        }
                        JobState::Running(what, p) => {
                            ui.label(RichText::new(what.as_str()).small());
                            ui.add(egui::ProgressBar::new(*p).show_percentage());
                        }
                        JobState::Done(path) => {
                            ui.horizontal(|ui| {
                                ui.colored_label(pal.success, format!("✔ {path}"));
                                if ui.small_button("Abrir").clicked() {
                                    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
                                }
                            });
                        }
                        JobState::Failed(e) => {
                            ui.colored_label(pal.error, format!("✖ {e}"));
                        }
                        JobState::Empty(m) => {
                            ui.label(RichText::new(format!("— {m}")).weak());
                        }
                    }
                });
            }
        });
        if go_records {
            self.tab = Tab::Records;
        }
    }

    fn ui_settings(&mut self, ui: &mut egui::Ui) {
        let pal = self.theme.palette;
        let Some(s) = &self.session else { return };
        let dvr = s.dvr.clone();

        ui.horizontal(|ui| {
            ui.label("Seção");
            let desc = CONFIG_SECTIONS
                .iter()
                .find(|(n, _)| *n == self.cfg_section)
                .map_or(self.cfg_section.clone(), |(n, d)| format!("{d} ({n})"));
            egui::ComboBox::from_id_salt("cfg_sec").width(320.0).selected_text(desc).show_ui(ui, |ui| {
                for (n, d) in CONFIG_SECTIONS {
                    ui.selectable_value(&mut self.cfg_section, n.to_string(), format!("{d} ({n})"));
                }
            });
            ui.label("ou nome:");
            ui.add(egui::TextEdit::singleline(&mut self.cfg_section).desired_width(120.0));
            if ui.add_enabled(!self.cfg_loading, egui::Button::new("Carregar")).clicked() {
                self.cfg_loading = true;
                self.cfg_values.clear();
                let name = self.cfg_section.trim().to_string();
                let d = dvr.clone();
                self.spawn(move || Msg::ConfigLoaded(d.get_config(&name)));
            }
            if self.cfg_loading {
                ui.spinner();
            }
        });

        let changed: Vec<(String, String)> = self
            .cfg_values
            .iter()
            .filter(|(_, o, e)| o != e)
            .map(|(k, _, e)| (k.clone(), e.clone()))
            .collect();

        ui.horizontal(|ui| {
            ui.label("Filtrar");
            ui.add(egui::TextEdit::singleline(&mut self.cfg_filter).desired_width(200.0));
            ui.separator();
            if ui.add_enabled(!changed.is_empty() && !self.cfg_loading, {
                // Só ganha o destaque quando há algo para salvar.
                let t = format!("Salvar alterações ({})", changed.len());
                if changed.is_empty() { egui::Button::new(t) } else { primary_button(&pal, &t) }
            }).clicked() {
                self.cfg_confirm = true;
            }
            if ui.add_enabled(!changed.is_empty(), egui::Button::new("Descartar")).clicked() {
                for (_, o, e) in &mut self.cfg_values {
                    *e = o.clone();
                }
            }
        });
        ui.separator();

        if self.cfg_values.is_empty() && !self.cfg_loading {
            empty_state(ui, &pal, "Nenhuma seção carregada", &[
                "Escolha uma seção acima e clique em Carregar para ver e editar os valores.",
                "Nada muda no DVR até você clicar em Salvar e confirmar.",
            ]);
        }
        let filter = self.cfg_filter.to_lowercase();
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            egui::Grid::new("cfg").striped(true).num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                for (k, o, e) in &mut self.cfg_values {
                    if !filter.is_empty() && !k.to_lowercase().contains(&filter) && !e.to_lowercase().contains(&filter) {
                        continue;
                    }
                    let modified = o != e;
                    let key = if modified { RichText::new(k.as_str()).color(pal.warn) } else { RichText::new(k.as_str()) };
                    ui.label(key).on_hover_text(format!("original: {o}"));
                    if e == "true" || e == "false" {
                        let mut b = e == "true";
                        if ui.checkbox(&mut b, "").changed() {
                            *e = b.to_string();
                        }
                    } else {
                        ui.add(egui::TextEdit::singleline(e).desired_width(320.0));
                    }
                    ui.end_row();
                }
            });
        });

        if self.cfg_confirm {
            let mut close = false;
            let mut apply = false;
            egui::Modal::new(egui::Id::unique("confirm_cfg")).show(ui.ctx(), |ui| {
                ui.heading("Confirmar alterações no DVR");
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                    for (k, v) in &changed {
                        let orig = self.cfg_values.iter().find(|(kk, ..)| kk == k).map_or("", |(_, o, _)| o.as_str());
                        ui.label(format!("{k}:  {orig}  →  {v}"));
                    }
                });
                if self.cfg_section.eq_ignore_ascii_case("Network") || self.cfg_section.eq_ignore_ascii_case("RTSP") {
                    ui.colored_label(pal.error, "Atenção: mudar rede/portas pode fazer você perder o acesso ao DVR.");
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Aplicar").clicked() {
                        apply = true;
                    }
                    if ui.button("Cancelar").clicked() {
                        close = true;
                    }
                });
            });
            if apply {
                self.cfg_confirm = false;
                self.cfg_loading = true;
                let d = dvr.clone();
                self.spawn(move || Msg::ConfigSaved(d.set_config(&changed)));
            } else if close {
                self.cfg_confirm = false;
            }
        }
    }

    fn ui_device(&mut self, ui: &mut egui::Ui) {
        let pal = self.theme.palette;
        let Some(s) = &self.session else { return };
        let dvr = s.dvr.clone();
        let mut query = false;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            section(ui, &pal, "Aparelho", |ui| {
                egui::Grid::new("info").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
                    let serial = s.info.iter().find(|(k, _)| k == "serialNumber").map(|(_, v)| v.as_str());
                    for (k, v) in &s.info {
                        // "sn" repete o número de série.
                        if k == "sn" && Some(v.as_str()) == serial {
                            continue;
                        }
                        ui.label(RichText::new(info_label(k)).color(pal.muted)).on_hover_text(k);
                        ui.label(v);
                        ui.end_row();
                    }
                    ui.label(RichText::new("Canais").color(pal.muted));
                    ui.label(s.channels.len().to_string());
                    ui.end_row();
                });
            });
            ui.add_space(12.0);
            section(ui, &pal, "Armazenamento (HD)", |ui| {
                if s.storage.is_empty() {
                    ui.label(RichText::new("Consulta a capacidade e o uso dos discos do DVR.").color(pal.muted));
                } else {
                    egui::Grid::new("storage").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
                        for (k, v) in &s.storage {
                            let v = if k.contains("TotalBytes") || k.contains("UsedBytes") {
                                v.trim().parse::<f64>().map(|b| format!("{:.1} GB", b / 1e9)).unwrap_or(v.clone())
                            } else {
                                v.clone()
                            };
                            ui.label(RichText::new(k.as_str()).color(pal.muted));
                            ui.label(v);
                            ui.end_row();
                        }
                    });
                }
                ui.add_space(6.0);
                let label = if s.storage.is_empty() { "Consultar" } else { "Atualizar" };
                if ui.button(label).clicked() {
                    query = true;
                }
            });
        });
        if query {
            self.spawn(move || Msg::Storage(dvr.storage_info()));
        }
    }
}

impl eframe::App for App {
    /// Com fundo translúcido (modo Transparente do Omarchy) a janela é limpa sem cor e só os
    /// painéis pintam o fundo, uma única vez. Pintar os dois somaria as camadas.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if visuals.panel_fill.a() < 255 {
            [0.0; 4]
        } else {
            visuals.panel_fill.to_normalized_gamma_f32()
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.theme.update(ui.ctx());
        let pal = self.theme.palette;
        self.handle_messages();

        if let Some(s) = &self.session {
            // Miniaturas só quando a grade está visível (economiza o DVR durante o player).
            s.live_visible.store(self.tab == Tab::Live && self.view.is_none(), Ordering::Relaxed);
        }
        if self.session.is_none() {
            self.view = None;
        }
        if self.view.is_some() {
            self.player_keys(ui);
        }
        if self.fullscreen && self.view.is_some() {
            egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(ui, |ui| self.ui_player(ui));
            return;
        }

        // Avisos informativos somem após alguns segundos; erros ficam até o usuário fechar.
        const INFO_SECS: u64 = 6;
        if let Some((_, false, at)) = &self.status {
            let left = std::time::Duration::from_secs(INFO_SECS).saturating_sub(at.elapsed());
            if left.is_zero() {
                self.status = None;
            } else {
                ui.ctx().request_repaint_after(left);
            }
        }
        // O rodapé só aparece quando há mensagem.
        let show_status = self.status.is_some();
        if show_status {
            egui::Panel::bottom("status").show(ui, |ui| {
                let mut dismiss = false;
                ui.horizontal(|ui| match &self.status {
                    Some((m, true, _)) => {
                        // Ícone + texto: a cor não é o único indicador de erro.
                        ui.colored_label(pal.error, format!("✖ {m}"));
                        if ui.small_button("✕").on_hover_text("Fechar mensagem").clicked() {
                            dismiss = true;
                        }
                    }
                    Some((m, false, _)) => {
                        ui.label(format!("✔ {m}"));
                    }
                    None => {}
                });
                if dismiss {
                    self.status = None;
                }
            });
        }

        if self.session.is_none() {
            egui::CentralPanel::default().show(ui, |ui| self.ui_login(ui));
            return;
        }

        let prev_tab = self.tab;
        egui::Panel::top("tabs")
            .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(8, 6)))
            .show(ui, |ui| {
            ui.horizontal(|ui| {
                let active = self.jobs.iter().filter(|j| matches!(j.state, JobState::Waiting | JobState::Running(..))).count();
                // Abas só com texto: emoji muda de cor/forma conforme a fonte e briga com o tema.
                ui.spacing_mut().button_padding = egui::vec2(10.0, 5.0);
                ui.selectable_value(&mut self.tab, Tab::Live, "Ao vivo");
                ui.selectable_value(&mut self.tab, Tab::Records, "Gravações");
                let dl = if active > 0 { format!("Downloads ({active})") } else { "Downloads".into() };
                ui.selectable_value(&mut self.tab, Tab::Downloads, dl)
                    .on_hover_text(if active > 0 { format!("{active} em andamento ou na fila") } else { "Fila de downloads".into() });
                ui.selectable_value(&mut self.tab, Tab::Settings, "Configurações");
                ui.selectable_value(&mut self.tab, Tab::Device, "Dispositivo");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Desconectar").clicked() {
                        if active > 0 {
                            self.confirm_logout = true;
                        } else {
                            self.logout();
                        }
                    }
                    ui.label(RichText::new(format!("{}@{}", self.cfg.user, self.cfg.host)).weak());
                });
            });
        });

        if self.confirm_logout {
            let active = self.jobs.iter().filter(|j| matches!(j.state, JobState::Waiting | JobState::Running(..))).count();
            let mut choice = None;
            egui::Modal::new(egui::Id::unique("confirm_logout")).show(ui.ctx(), |ui| {
                ui.heading("Desconectar do DVR?");
                ui.add_space(6.0);
                ui.label(format!("Há {active} download(s) em andamento ou na fila. Desconectar cancela todos."));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Continuar conectado").clicked() {
                        choice = Some(false);
                    }
                    if ui.button(RichText::new("Desconectar e cancelar").color(pal.error)).clicked() {
                        choice = Some(true);
                    }
                });
            });
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                choice = Some(false);
            }
            match choice {
                Some(true) => {
                    self.confirm_logout = false;
                    self.logout();
                }
                Some(false) => self.confirm_logout = false,
                None => {}
            }
        }

        if self.session.is_none() {
            return;
        }
        if self.tab != prev_tab {
            self.close_player();
        }
        if self.view.is_some() {
            egui::CentralPanel::default().show(ui, |ui| self.ui_player(ui));
            return;
        }
        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Live => self.ui_live(ui),
            Tab::Records => self.ui_records(ui),
            Tab::Downloads => self.ui_downloads(ui),
            Tab::Settings => self.ui_settings(ui),
            Tab::Device => self.ui_device(ui),
        });
    }
}

// ---------------- Download ----------------

fn download(dvr: &Dvr, f: &RecordFile, prefs: &DlPrefs, cancel: &AtomicBool, send: &dyn Fn(JobState)) -> Res<String> {
    let (dir, convert) = prefs.lock().unwrap().clone();
    let dir = dir.join(f.start.get(..10).unwrap_or("sem-data"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("não foi possível criar {}: {e}", dir.display()))?;
    let stem = f.file_stem();
    let mp4 = dir.join(format!("{stem}.mp4"));
    let dav = dir.join(format!("{stem}.dav"));

    send(JobState::Running("baixando".into(), 0.0));
    match dvr.download_dav(f, &dav, cancel, |p| send(JobState::Running("baixando".into(), p))) {
        Ok(()) => {
            if !convert {
                return Ok(dav.display().to_string());
            }
            send(JobState::Running("convertendo para MP4".into(), 1.0));
            match dahua::dav_to_mp4(&dav, &mp4) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&dav);
                    Ok(mp4.display().to_string())
                }
                // Mantém o .dav se a conversão falhar: o arquivo continua utilizável (mpv/VLC abrem).
                Err(e) => Err(format!("baixado em {}, mas {e}", dav.display())),
            }
        }
        Err(e) if e == "cancelado" => Err(e),
        Err(http_err) => {
            // Alternativa: gravar via RTSP de playback (tempo real).
            let secs = f.duration_secs().unwrap_or(3600);
            let url = dvr.playback_url(f.channel, &f.start, &f.end);
            let why = format!("download direto falhou ({http_err})");
            send(JobState::Running(format!("gravando via RTSP em tempo real — {why}"), 0.0));
            dahua::record_rtsp(&url, secs, &mp4, cancel, |p| {
                send(JobState::Running(format!("gravando via RTSP em tempo real — {why}"), p))
            })
            .map_err(|e| format!("{e} — {why}"))?;
            Ok(mp4.display().to_string())
        }
    }
}

/// Exporta o período de um canal como um único MP4: baixa em blocos de até 1 h
/// (só as horas com gravação), converte cada bloco e junta tudo sem recodificar.
#[allow(clippy::too_many_arguments)]
pub fn export_range(
    dvr: &Dvr,
    ch: u32,
    name: &str,
    start: chrono::NaiveDateTime,
    end: chrono::NaiveDateTime,
    prefs: &DlPrefs,
    cancel: &AtomicBool,
    send: &dyn Fn(JobState),
) -> Res<Option<String>> {
    send(JobState::Running("procurando gravações".into(), 0.0));
    let fmt = |t: chrono::NaiveDateTime| t.format(TIME_FMT).to_string();
    let files = dvr.find_files(ch, &fmt(start), &fmt(end))?;
    let parse = |t: &str| chrono::NaiveDateTime::parse_from_str(t.trim(), TIME_FMT).ok();
    let clips: Vec<(chrono::NaiveDateTime, chrono::NaiveDateTime, u64)> = files
        .iter()
        .filter_map(|f| Some((parse(&f.start)?, parse(&f.end)?, f.size_kb * 1024)))
        .collect();
    if clips.is_empty() {
        return Ok(None);
    }

    // Blocos de até 1 h que tenham algum clipe; o tamanho estimado alimenta a barra de progresso.
    let hour = chrono::Duration::hours(1);
    let mut blocks = Vec::new();
    let mut t = start;
    while t < end {
        let b_end = (t + hour).min(end);
        let est: u64 = clips
            .iter()
            .filter(|(a, b, _)| *a < b_end && *b > t)
            .map(|(a, b, size)| {
                let full = (*b - *a).num_seconds().max(1) as f64;
                let inside = ((*b).min(b_end) - (*a).max(t)).num_seconds().max(0) as f64;
                (*size as f64 * inside / full) as u64
            })
            .sum();
        if clips.iter().any(|(a, b, _)| *a < b_end && *b > t) {
            blocks.push((t, b_end, est.max(1)));
        }
        t = b_end;
    }
    let total: u64 = blocks.iter().map(|b| b.2).sum::<u64>().max(1);

    let (dir, _) = prefs.lock().unwrap().clone();
    let dir = dir.join(start.format("%Y-%m-%d").to_string());
    std::fs::create_dir_all(&dir).map_err(|e| format!("não foi possível criar {}: {e}", dir.display()))?;
    let safe_name: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' })
        .collect::<String>()
        .trim_matches('_')
        .to_string();
    let stem = format!(
        "ch{ch:02}{}{}_{}-{}",
        if safe_name.is_empty() { "" } else { "_" },
        safe_name,
        start.format("%Y%m%d_%H%M%S"),
        end.format("%H%M%S")
    );
    let out = dir.join(format!("{stem}.mp4"));
    let work = dir.join(format!(".{stem}.partes"));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;

    let result = (|| -> Res<Option<String>> {
        let mut parts = Vec::new();
        let mut before = 0u64;
        for (i, (a, b, est)) in blocks.iter().enumerate() {
            let label = format!("baixando bloco {}/{} ({} → {})", i + 1, blocks.len(), a.format("%H:%M"), b.format("%H:%M"));
            let dav = work.join(format!("{i:03}.dav"));
            let res = dvr.download_range(ch, &fmt(*a), &fmt(*b), &dav, cancel, |done| {
                let p = (before + done.min(*est)) as f32 / total as f32;
                send(JobState::Running(label.clone(), p.min(0.99)));
            });
            match res {
                Ok(_) => {}
                // Bloco sem vídeo de fato (a busca é aproximada): só pula.
                Err(e) if e == "resposta vazia" => {
                    before += est;
                    continue;
                }
                Err(e) => return Err(format!("bloco {}: {e}", i + 1)),
            }
            before += est;
            send(JobState::Running(format!("convertendo bloco {}/{}", i + 1, blocks.len()), (before as f32 / total as f32).min(0.99)));
            let mp4 = dav.with_extension("mp4");
            dahua::dav_to_mp4(&dav, &mp4).map_err(|e| format!("bloco {}: {e}", i + 1))?;
            let _ = std::fs::remove_file(&dav);
            parts.push(mp4);
        }
        if parts.is_empty() {
            return Ok(None);
        }
        send(JobState::Running(format!("juntando {} bloco(s) em um vídeo", parts.len()), 0.99));
        dahua::concat_mp4(&parts, &out)?;
        Ok(Some(out.display().to_string()))
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// Botão de ação principal da tela: cor de destaque do tema.
fn primary_button<'a>(pal: &crate::theme::Palette, text: &str) -> egui::Button<'a> {
    egui::Button::new(RichText::new(text).color(pal.accent_text)).fill(pal.accent)
}

/// Bloco com título, fundo de painel e borda do tema, ocupando a largura disponível.
fn section(ui: &mut egui::Ui, pal: &crate::theme::Palette, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(pal.panel)
        .stroke(egui::Stroke::new(1.0, pal.border))
        .corner_radius(ui.visuals().window_corner_radius)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().size(15.0));
            ui.add_space(8.0);
            add(ui);
        });
}

/// Estado vazio centralizado: título e até poucas linhas de orientação.
fn empty_state(ui: &mut egui::Ui, pal: &crate::theme::Palette, title: &str, lines: &[&str]) {
    ui.add_space(48.0);
    ui.vertical_centered(|ui| {
        ui.set_max_width(480.0);
        ui.label(RichText::new(title).size(16.0).strong());
        ui.add_space(6.0);
        for l in lines {
            ui.label(RichText::new(*l).color(pal.muted));
        }
        ui.add_space(12.0);
    });
}

/// Nome legível para os campos do magicBox.
fn info_label(key: &str) -> &str {
    match key {
        "type" | "deviceType" => "Modelo",
        "processor" => "Processador",
        "serialNumber" => "Número de série",
        "updateSerial" => "Série de atualização",
        "version" => "Firmware",
        "name" => "Nome",
        "sn" => "Série (sn)",
        "Hora do DVR" => "Hora do DVR",
        other => other,
    }
}

fn fmt_duration(s: i64) -> String {
    format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

fn fmt_size(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.2} GB", kb as f64 / 1024.0 / 1024.0)
    } else if kb >= 1024 {
        format!("{:.1} MB", kb as f64 / 1024.0)
    } else {
        format!("{kb} KB")
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canal_indisponivel_volta_a_ser_consultado_com_espera_limitada() {
        let interval = Duration::from_secs(60);
        assert_eq!(snapshot_retry_delay(interval, 1), interval);
        assert_eq!(snapshot_retry_delay(interval, 2), Duration::from_secs(120));
        assert_eq!(snapshot_retry_delay(interval, 4), Duration::from_secs(300));
    }
}
