//! Player embutido: o ffmpeg decodifica o RTSP e entrega quadros PPM pelo stdout;
//! uma thread converte cada quadro em `ColorImage` e a interface mostra o mais recente.

use eframe::egui::{self, ColorImage};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Default)]
struct Shared {
    frame: Option<ColorImage>,
    frames: u64,
    first_frame_at: Option<Instant>,
    finished: bool,
    error: Option<String>,
}

pub struct Player {
    child: Child,
    shared: Arc<Mutex<Shared>>,
    started: Instant,
}

impl Player {
    /// `max_width` limita a resolução decodificada (menos CPU); a proporção é mantida.
    pub fn start(url: &str, low_latency: bool, max_width: u32, ctx: egui::Context) -> Result<Self, String> {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-rtsp_transport", "tcp"]);
        if low_latency {
            // Mantém o primeiro quadro-chave recebido durante a sondagem.
            cmd.args(["-allowed_media_types", "video", "-analyzeduration", "500000", "-flags", "low_delay"]);
        }
        cmd.args(["-i", url, "-an", "-sn"])
            .args(["-vf", &format!("scale='min({max_width},iw)':-2")])
            .args(["-f", "image2pipe", "-c:v", "ppm", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;

        let shared = Arc::new(Mutex::new(Shared::default()));
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();

        {
            let shared = shared.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::with_capacity(4 << 20, stdout);
                while let Some(img) = read_ppm(&mut r) {
                    let mut s = shared.lock().unwrap();
                    s.frame = Some(img);
                    s.frames += 1;
                    s.first_frame_at.get_or_insert_with(Instant::now);
                    drop(s);
                    ctx.request_repaint();
                }
                shared.lock().unwrap().finished = true;
                ctx.request_repaint();
            });
        }
        {
            let shared = shared.clone();
            std::thread::spawn(move || {
                let lines: Vec<String> = BufReader::new(stderr).lines().map_while(Result::ok).collect();
                if let Some(last) = lines.iter().rev().find(|l| !l.trim().is_empty()) {
                    shared.lock().unwrap().error = Some(last.clone());
                }
                ctx.request_repaint();
            });
        }

        Ok(Self { child, shared, started: Instant::now() })
    }

    /// Retira o quadro novo, se houver.
    pub fn take_frame(&self) -> Option<ColorImage> {
        self.shared.lock().unwrap().frame.take()
    }

    pub fn has_started(&self) -> bool {
        self.shared.lock().unwrap().first_frame_at.is_some()
    }

    /// Segundos de vídeo exibidos desde o primeiro quadro (o DVR envia em tempo real).
    pub fn elapsed(&self) -> f64 {
        self.shared.lock().unwrap().first_frame_at.map_or(0.0, |t| t.elapsed().as_secs_f64())
    }

    /// Quadros por segundo médios desde o início.
    pub fn fps(&self) -> f64 {
        let s = self.shared.lock().unwrap();
        match s.first_frame_at {
            Some(t) if t.elapsed().as_secs_f64() > 1.0 => s.frames as f64 / t.elapsed().as_secs_f64(),
            _ => 0.0,
        }
    }

    /// `Some(erro)` se o ffmpeg terminou; erro vazio = fim normal do vídeo.
    pub fn ended(&self) -> Option<String> {
        let s = self.shared.lock().unwrap();
        s.finished.then(|| s.error.clone().unwrap_or_default())
    }

    pub fn waiting_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Lê um quadro PPM (P6): "P6 <w> <h> <max>\n" seguido de w*h*3 bytes RGB.
fn read_ppm(r: &mut impl BufRead) -> Option<ColorImage> {
    let mut fields = [0usize; 3];
    let mut magic = [0u8; 2];
    r.read_exact(&mut magic).ok()?;
    if &magic != b"P6" {
        return None;
    }
    for f in &mut fields {
        let mut n = String::new();
        loop {
            let mut b = [0u8; 1];
            r.read_exact(&mut b).ok()?;
            let c = b[0] as char;
            if c.is_ascii_digit() {
                n.push(c);
            } else if c == '#' {
                let mut skip = String::new();
                r.read_line(&mut skip).ok()?;
            } else if !n.is_empty() {
                break; // o único separador após o último campo já foi consumido
            }
        }
        *f = n.parse().ok()?;
    }
    let [w, h, max] = fields;
    if max > 255 || w == 0 || h == 0 {
        return None;
    }
    let mut buf = vec![0u8; w * h * 3];
    r.read_exact(&mut buf).ok()?;
    Some(ColorImage::from_rgb([w, h], &buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_quadros_ppm_em_sequencia() {
        let mut data = b"P6\n2 1\n255\n".to_vec();
        data.extend([255, 0, 0, 0, 255, 0]);
        data.extend(b"P6\n1 1\n255\n");
        data.extend([1, 2, 3]);
        let mut r = std::io::Cursor::new(data);
        let a = read_ppm(&mut r).unwrap();
        assert_eq!(a.size, [2, 1]);
        assert_eq!(a.pixels[1], egui::Color32::from_rgb(0, 255, 0));
        let b = read_ppm(&mut r).unwrap();
        assert_eq!(b.pixels[0], egui::Color32::from_rgb(1, 2, 3));
        assert!(read_ppm(&mut r).is_none());
    }
}
