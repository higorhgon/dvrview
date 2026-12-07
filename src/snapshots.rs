//! Miniaturas por sessão. O disco conserva apenas o último JPEG válido de cada canal.
use crate::dahua::{Dvr, Res};
use eframe::egui::ColorImage;
use image::RgbImage;
use std::collections::hash_map::RandomState;
use std::fs::{DirBuilder, File};
use std::hash::BuildHasher;
use std::io::BufReader;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

pub struct Snapshot {
    pub image: ColorImage,
    pub cached_at: Option<SystemTime>,
}

fn display_image(rgb: &RgbImage) -> ColorImage {
    ColorImage::from_rgb([rgb.width() as usize, rgb.height() as usize], rgb.as_raw())
}

pub fn cache_dir(identity: (&str, bool, u16, &str, &str)) -> Option<PathBuf> {
    let key = serde_json::to_vec(&identity).ok()?;
    let dir = dirs::cache_dir()?
        .join("dvrview/miniaturas")
        .join(format!("{:x}", md5::compute(key)));
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .ok()?;
    Some(dir)
}

fn load(path: &Path) -> Option<(RgbImage, SystemTime)> {
    let file = File::open(path).ok()?;
    let modified = file.metadata().ok()?.modified().ok()?;
    let reader = image::ImageReader::with_format(BufReader::new(file), image::ImageFormat::Jpeg);
    let image = reader.decode().ok()?.into_rgb8();
    Some((image, modified))
}

fn store(path: &Path, image: &RgbImage) -> std::io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    image::codecs::jpeg::JpegEncoder::new_with_quality(file.as_file_mut(), 85)
        .encode_image(image)
        .map_err(std::io::Error::other)?;
    file.persist(path)?;
    Ok(())
}

#[derive(Default)]
struct Channel {
    cached_age: Duration,
    last: Option<Instant>,
    failures: u32,
}

impl Channel {
    fn ready(&self, interval: Duration, now: Instant) -> bool {
        let Some(last) = self.last else { return true };
        let delay = match self.failures {
            0 => interval,
            1 => interval.clamp(Duration::from_secs(3), Duration::from_secs(10)),
            n => (interval * (1 << (n - 1).min(9))).min(Duration::from_secs(300)),
        };
        now.duration_since(last).saturating_add(self.cached_age) >= delay
    }
}

// Distribui os pedidos pelo intervalo da grade, inclusive quando vários canais
// vencem juntos ao iniciar. A variação evita sincronizar dois clientes.
fn request_gap(interval: Duration, channels: usize, jitter_ms: u64) -> Duration {
    (interval / channels.max(1) as u32).clamp(Duration::from_millis(400), Duration::from_secs(4))
        + Duration::from_millis(jitter_ms)
}

pub fn run(
    dvr: &Dvr,
    count: usize,
    cache: Option<&Path>,
    alive: &AtomicBool,
    visible: &AtomicBool,
    interval: &AtomicU64,
    send: impl Fn(u32, Res<Snapshot>),
) {
    if count == 0 {
        return;
    }
    let mut channels: Vec<Channel> = (0..count).map(|_| Channel::default()).collect();
    let path = |i: usize| cache.map(|dir| dir.join(format!("{}.jpg", i + 1)));
    for (i, ch) in channels.iter_mut().enumerate() {
        if !alive.load(Ordering::Relaxed) {
            return;
        }
        if let Some((image, time)) = path(i).as_deref().and_then(load) {
            ch.last = Some(Instant::now());
            ch.cached_age = time.elapsed().unwrap_or(Duration::MAX);
            send(
                i as u32 + 1,
                Ok(Snapshot {
                    image: display_image(&image),
                    cached_at: Some(time),
                }),
            );
        }
    }

    let seed = RandomState::new();
    let mut next = seed.hash_one(0u64) as usize % count;
    let mut sequence = 0u64;
    let mut next_request = Instant::now() + Duration::from_millis(seed.hash_one(1u64) % 600);
    while alive.load(Ordering::Relaxed) {
        let now = Instant::now();
        let delay = Duration::from_secs(interval.load(Ordering::Relaxed).max(1));
        if visible.load(Ordering::Relaxed)
            && now >= next_request
            && let Some(i) = (0..count)
                .map(|offset| (next + offset) % count)
                .find(|&i| channels[i].ready(delay, now))
        {
            let number = i as u32 + 1;
            let result = dvr.snapshot(number).and_then(|bytes| {
                let img = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
                let rgb = if img.width() > 640 || img.height() > 480 {
                    img.thumbnail(640, 480)
                } else {
                    img
                }
                .into_rgb8();
                if let Some(path) = path(i) {
                    let _ = store(&path, &rgb);
                }
                Ok(Snapshot {
                    image: display_image(&rgb),
                    cached_at: None,
                })
            });
            let ch = &mut channels[i];
            ch.failures = if result.is_ok() {
                0
            } else {
                ch.failures.saturating_add(1)
            };
            ch.last = Some(Instant::now());
            ch.cached_age = Duration::ZERO;
            send(number, result);
            next = (i + 1) % count;
            sequence += 1;
            next_request =
                Instant::now() + request_gap(delay, count, seed.hash_one(sequence) % 500);
        } else {
            std::thread::sleep(Duration::from_millis(150));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_sobrevive_a_reabertura_e_substitui_o_canal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("3.jpg");
        store(&path, &RgbImage::new(13, 17)).unwrap();
        assert_eq!(load(&path).unwrap().0.dimensions(), (13, 17));
        store(&path, &RgbImage::new(20, 11)).unwrap();
        assert_eq!(load(&path).unwrap().0.dimensions(), (20, 11));
        std::fs::write(&path, b"incompleto").unwrap();
        assert!(load(&path).is_none());
    }

    #[test]
    fn distribui_pedidos_quando_dezoito_canais_vencem_juntos() {
        let gap = request_gap(Duration::from_secs(60), 18, 250);
        assert!((Duration::from_millis(3500)..Duration::from_millis(3600)).contains(&gap));
        assert_eq!(
            request_gap(Duration::from_secs(1), 18, 0),
            Duration::from_millis(400)
        );
    }

    #[test]
    fn respeita_idade_do_cache_e_repete_falha_transitoria() {
        let now = Instant::now();
        let interval = Duration::from_secs(60);
        let mut ch = Channel {
            cached_age: Duration::from_secs(50),
            last: Some(now),
            failures: 0,
        };
        assert!(!ch.ready(interval, now));
        assert!(ch.ready(interval, now + Duration::from_secs(10)));
        ch.cached_age = Duration::ZERO;
        for (failures, wait) in [(1, 10), (2, 120), (4, 300)] {
            ch.failures = failures;
            assert!(!ch.ready(interval, now + Duration::from_secs(wait - 1)));
            assert!(ch.ready(interval, now + Duration::from_secs(wait)));
        }
    }
}
