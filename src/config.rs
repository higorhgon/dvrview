use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub host: String,
    /// Porta da interface web / API CGI.
    pub http_port: u16,
    pub https: bool,
    pub rtsp_port: u16,
    pub user: String,
    /// Só é gravada em disco se `remember_password` estiver ligado.
    pub password: String,
    pub remember_password: bool,
    pub download_dir: PathBuf,
    /// Converte os .dav baixados para .mp4 (ffmpeg, sem recodificar).
    pub convert_to_mp4: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: "192.168.1.108".into(),
            http_port: 443,
            https: true,
            rtsp_port: 554,
            user: "admin".into(),
            password: String::new(),
            remember_password: false,
            download_dir: dirs::video_dir()
                .or_else(dirs::home_dir)
                .unwrap_or_else(|| PathBuf::from("."))
                .join("DVR"),
            convert_to_mp4: true,
        }
    }
}

fn path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("dvrview").join("config.toml"))
}

impl Config {
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let p = path().ok_or("diretório de configuração não encontrado")?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let mut to_save = self.clone();
        if !to_save.remember_password {
            to_save.password.clear();
        }
        let text = toml::to_string_pretty(&to_save).map_err(|e| e.to_string())?;
        std::fs::write(&p, text).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}
