mod app;
mod config;
mod dahua;
mod datepicker;
mod player;
mod snapshots;
mod theme;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--exportar") {
        exportar(&args[i + 1..]);
        return Ok(());
    }
    if std::env::args().any(|a| a == "--diag") {
        diag();
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("DVR Viewer")
            .with_app_id("dvrview")
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([800.0, 500.0])
            // Superfície opaca: a transparência das janelas do Omarchy é aplicada pelo Hyprland
            // (regra em ~/.config/hypr/apps/dvrview.lua), como no herdr-app.
            .with_transparent(false),
        ..Default::default()
    };
    eframe::run_native("dvrview", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}

/// `dvrview --exportar <canal> "<AAAA-MM-DD HH:MM:SS>" "<AAAA-MM-DD HH:MM:SS>" [pasta]`
/// Gera um MP4 único com tudo o que o canal gravou no período (mesma lógica do botão "Exportar período").
fn exportar(args: &[String]) {
    let uso = "uso: dvrview --exportar <canal> \"AAAA-MM-DD HH:MM:SS\" \"AAAA-MM-DD HH:MM:SS\" [pasta]";
    let parse = |t: &String| chrono::NaiveDateTime::parse_from_str(t.trim(), "%Y-%m-%d %H:%M:%S").ok();
    let (Some(ch), Some(start), Some(end)) = (
        args.first().and_then(|c| c.parse::<u32>().ok()),
        args.get(1).and_then(parse),
        args.get(2).and_then(parse),
    ) else {
        return eprintln!("{uso}");
    };
    let mut cfg = config::Config::load();
    if let Ok(p) = std::env::var("DVRVIEW_PASSWORD") {
        cfg.password = p;
    }
    let dir = args.get(3).map(std::path::PathBuf::from).unwrap_or(cfg.download_dir.clone());
    let dvr = match dahua::Dvr::new(cfg) {
        Ok(d) => d,
        Err(e) => return eprintln!("erro: {e}"),
    };
    let name = dvr.channels().ok().and_then(|c| c.get(ch as usize - 1).cloned()).unwrap_or_default();
    let prefs = std::sync::Arc::new(std::sync::Mutex::new((dir, true)));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let last = std::cell::RefCell::new(String::new());
    let send = |s: app::JobState| {
        if let app::JobState::Running(what, p) = s {
            let line = format!("{what} {:.0}%", p * 100.0);
            if *last.borrow() != line {
                eprintln!("{line}");
                *last.borrow_mut() = line;
            }
        }
    };
    let t = std::time::Instant::now();
    match app::export_range(&dvr, ch, &name, start, end, &prefs, &cancel, &send) {
        Ok(Some(path)) => println!("ok ({:.0}s): {path}", t.elapsed().as_secs_f32()),
        Ok(None) => println!("sem gravações nesse período"),
        Err(e) => eprintln!("falhou: {e}"),
    }
}

/// `dvrview --diag`: testa os métodos de download direto no DVR. Não imprime a senha.
/// Senha: a salva em "Lembrar senha" ou a variável DVRVIEW_PASSWORD.
fn diag() {
    let mut cfg = config::Config::load();
    if let Ok(p) = std::env::var("DVRVIEW_PASSWORD") {
        cfg.password = p;
    }
    if cfg.password.is_empty() {
        eprintln!("Sem senha: marque \"Lembrar senha\" no app ou defina DVRVIEW_PASSWORD.");
        return;
    }
    println!("DVR {}:{} (https={})", cfg.host, cfg.http_port, cfg.https);
    let dvr = match dahua::Dvr::new(cfg) {
        Ok(d) => d,
        Err(e) => return eprintln!("erro: {e}"),
    };
    match dvr.device_info() {
        Ok(info) => {
            // Não exibe o número de série do aparelho.
            let private = |k: &str| k.to_lowercase().contains("serial") || k.eq_ignore_ascii_case("sn");
            for (k, v) in info.iter().filter(|(k, _)| !private(k)) {
                println!("  {k} = {v}");
            }
        }
        Err(e) => return eprintln!("login falhou: {e}"),
    }
    match dvr.storage_info() {
        Ok(hd) => hd.iter().for_each(|(k, v)| println!("  {k}: {v}")),
        Err(e) => println!("  armazenamento: erro {e}"),
    }
    let channels = dvr.channels().unwrap_or_default().len().max(1) as u32;
    let today = chrono::Local::now().date_naive();

    let mut file = None;
    'busca: for days in 0..3 {
        let d = today - chrono::Duration::days(days);
        for ch in 1..=channels {
            let (a, b) = (format!("{d} 00:00:00"), format!("{d} 23:59:59"));
            match dvr.find_files(ch, &a, &b) {
                Ok(f) if !f.is_empty() => {
                    println!("busca canal {ch} em {d}: {} arquivo(s)", f.len());
                    file = f.into_iter().next();
                    break 'busca;
                }
                Ok(_) => {}
                Err(e) => println!("busca canal {ch} em {d}: erro {e}"),
            }
        }
    }
    let Some(f) = file else {
        return println!("nenhuma gravação encontrada nos últimos 3 dias");
    };
    println!("arquivo: {}  ({} → {}, {} KB)", f.path, f.start, f.end, f.size_kb);

    for (name, url) in dvr.download_candidates(&f) {
        match dvr.open_download(&url) {
            Ok((resp, head)) => {
                let hex: Vec<String> = head.iter().take(8).map(|b| format!("{b:02x}")).collect();
                println!(
                    "OK   {name}: HTTP {} tipo={:?} tamanho={:?} início={}",
                    resp.status(),
                    resp.headers().get("content-type"),
                    resp.content_length(),
                    hex.join(" ")
                );
            }
            Err(e) => println!("FALHA {name}: {e}"),
        }
    }

    // `--diag <pasta>`: também baixa o arquivo completo e converte para MP4.
    let args: Vec<String> = std::env::args().collect();
    if let Some(dir) = args.iter().position(|a| a == "--diag").and_then(|i| args.get(i + 1)) {
        let dir = std::path::Path::new(dir);
        let dav = dir.join(format!("{}.dav", f.file_stem()));
        let mp4 = dav.with_extension("mp4");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let t = std::time::Instant::now();
        let mut last = 0.0;
        match dvr.download_dav(&f, &dav, &cancel, |p| last = p) {
            Ok(()) => {
                let size = std::fs::metadata(&dav).map(|m| m.len()).unwrap_or(0);
                println!("download: {} KB em {:.1}s (progresso final {:.0}%)", size / 1024, t.elapsed().as_secs_f32(), last * 100.0);
                match dahua::dav_to_mp4(&dav, &mp4) {
                    Ok(()) => println!("mp4: {}", mp4.display()),
                    Err(e) => println!("conversão: {e}"),
                }
            }
            Err(e) => println!("download falhou: {e}"),
        }
    }
}
