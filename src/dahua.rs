//! Cliente da API HTTP (CGI) de DVRs Intelbras/Dahua, com autenticação Digest.

use crate::config::Config;
use digest_auth::{AuthContext, WwwAuthenticateHeader};
use reqwest::blocking::{Client, Response};
use reqwest::StatusCode;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub type Res<T> = Result<T, String>;

enum GetError {
    Transport(reqwest::Error),
    Protocol(String),
}

impl std::fmt::Display for GetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(e) => write!(f, "falha de conexão: {e}"),
            Self::Protocol(message) => f.write_str(message),
        }
    }
}

pub struct Dvr {
    cfg: Config,
    http: Client,
    /// Último desafio Digest recebido; reaproveitado para evitar um 401 por requisição.
    prompt: Mutex<Option<WwwAuthenticateHeader>>,
    /// Nome do método de download que funcionou por último (tentado primeiro).
    preferred_download: Mutex<Option<&'static str>>,
}

#[derive(Clone, Debug, Default)]
pub struct RecordFile {
    pub channel: u32,
    pub start: String,
    pub end: String,
    pub path: String,
    pub size_kb: u64,
    pub events: String,
    pub kind: String,
}

impl RecordFile {
    pub fn duration_secs(&self) -> Option<i64> {
        let f = "%Y-%m-%d %H:%M:%S";
        let s = chrono::NaiveDateTime::parse_from_str(&self.start, f).ok()?;
        let e = chrono::NaiveDateTime::parse_from_str(&self.end, f).ok()?;
        Some((e - s).num_seconds())
    }

    pub fn file_stem(&self) -> String {
        let clean = |s: &str| s.replace(['-', ':'], "").replace(' ', "_");
        format!("ch{:02}_{}_{}", self.channel, clean(&self.start), clean(&self.end))
    }
}

/// Converte "2026-12-01 08:00:00" para "2026_12_01_08_00_00" (formato do RTSP de playback).
pub fn rtsp_time(t: &str) -> String {
    t.replace(['-', ' ', ':'], "_")
}

/// Interpreta respostas `chave=valor` linha a linha.
pub fn parse_kv(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim_end_matches('\r');
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_string(), v.to_string()))
        })
        .collect()
}

impl Dvr {
    pub fn new(cfg: Config) -> Res<Self> {
        let http = Client::builder()
            // DVRs usam certificado autoassinado.
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { cfg, http, prompt: Mutex::new(None), preferred_download: Mutex::new(None) })
    }

    pub fn cache_identity<'a>(&'a self, serial: &'a str) -> (&'a str, bool, u16, &'a str, &'a str) {
        (&self.cfg.host, self.cfg.https, self.cfg.http_port, &self.cfg.user, serial)
    }

    fn base(&self) -> String {
        let scheme = if self.cfg.https { "https" } else { "http" };
        format!("{scheme}://{}:{}", self.cfg.host, self.cfg.http_port)
    }

    fn authorization(&self, uri: &str) -> Option<String> {
        let mut guard = self.prompt.lock().unwrap();
        let prompt = guard.as_mut()?;
        let ctx = AuthContext::new(self.cfg.user.as_str(), self.cfg.password.as_str(), uri);
        prompt.respond(&ctx).ok().map(|h| h.to_header_string())
    }

    /// GET com Digest. `path_query` deve começar com '/' e já estar codificado.
    fn get(&self, path_query: &str, timeout: Option<Duration>) -> Res<Response> {
        self.get_response(path_query, timeout).map_err(|e| e.to_string())
    }

    fn get_response(&self, path_query: &str, timeout: Option<Duration>) -> Result<Response, GetError> {
        let url = format!("{}{}", self.base(), path_query);
        let send = |auth: Option<String>| {
            let mut req = self.http.get(&url);
            if let Some(t) = timeout {
                req = req.timeout(t);
            }
            if let Some(a) = auth {
                req = req.header("Authorization", a);
            }
            req.send().map_err(GetError::Transport)
        };

        let resp = send(self.authorization(path_query))?;
        if resp.status() != StatusCode::UNAUTHORIZED {
            return Ok(resp);
        }
        let challenge = resp
            .headers()
            .get("www-authenticate")
            .and_then(|h| h.to_str().ok())
            .ok_or_else(|| GetError::Protocol("DVR pediu autenticação sem desafio Digest".into()))?
            .to_string();
        let parsed = digest_auth::parse(&challenge).map_err(|e| GetError::Protocol(e.to_string()))?;
        *self.prompt.lock().unwrap() = Some(parsed);

        let resp = send(self.authorization(path_query))?;
        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(GetError::Protocol("usuário ou senha inválidos (ou usuário bloqueado temporariamente)".into()));
        }
        Ok(resp)
    }

    fn get_text(&self, path_query: &str) -> Res<String> {
        let resp = self.get(path_query, Some(Duration::from_secs(15)))?;
        let status = resp.status();
        let body = resp.text().map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("HTTP {status}: {}", body.trim()));
        }
        if body.trim_start().starts_with("Error") {
            return Err(body.trim().to_string());
        }
        Ok(body)
    }

    // ----- Informações -----

    pub fn device_info(&self) -> Res<Vec<(String, String)>> {
        let mut out = Vec::new();
        for action in ["getDeviceType", "getSystemInfo", "getSoftwareVersion", "getMachineName", "getSerialNo"] {
            if let Ok(t) = self.get_text(&format!("/cgi-bin/magicBox.cgi?action={action}")) {
                for (k, v) in parse_kv(&t) {
                    if !out.iter().any(|(ek, _)| ek == &k) {
                        out.push((k, v));
                    }
                }
            }
        }
        if out.is_empty() {
            // Força a mensagem de erro real (ex.: senha errada).
            self.get_text("/cgi-bin/magicBox.cgi?action=getSystemInfo")?;
        }
        if let Ok(t) = self.get_text("/cgi-bin/global.cgi?action=getCurrentTime") {
            out.extend(parse_kv(&t).into_iter().map(|(_, v)| ("Hora do DVR".to_string(), v)));
        }
        Ok(out)
    }

    /// Discos e partições. Tenta a API CGI; firmwares antigos (ex.: MHDX 2019) só expõem isso
    /// pela API RPC2 (a mesma da interface web).
    pub fn storage_info(&self) -> Res<Vec<(String, String)>> {
        match self.get_text("/cgi-bin/storageDevice.cgi?action=getDeviceAllInfo") {
            Ok(t) => Ok(parse_kv(&t)),
            Err(cgi_err) => self.storage_info_rpc2().map_err(|e| format!("CGI: {cgi_err} | RPC2: {e}")),
        }
    }

    fn storage_info_rpc2(&self) -> Res<Vec<(String, String)>> {
        let rpc = Rpc2::login(self)?;
        let result = (|| {
            let names = rpc.call("storage.getDeviceNames", Value::Null, None)?;
            let names: Vec<String> = names["params"]["list"]
                .as_array()
                .map(|l| l.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default();
            if names.is_empty() {
                return Ok(vec![("Discos".into(), "nenhum disco encontrado".into())]);
            }
            let mut out = Vec::new();
            for name in names {
                let inst = rpc.call("devStorage.factory.instance", serde_json::json!({ "name": name }), None)?;
                let obj = inst["result"].as_u64().ok_or("devStorage.factory.instance sem objeto")?;
                let info = rpc.call("devStorage.getDeviceInfo", Value::Null, Some(obj));
                let _ = rpc.call("devStorage.destroy", Value::Null, Some(obj));
                out.extend(describe_disk(&info?["params"]["device"]));
            }
            Ok(out)
        })();
        rpc.logout();
        result
    }

    /// Lista (nome) dos canais, na ordem; o canal N da API é o índice + 1.
    pub fn channels(&self) -> Res<Vec<String>> {
        let t = self.get_text("/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle")?;
        let mut names: Vec<(usize, String)> = parse_kv(&t)
            .into_iter()
            .filter_map(|(k, v)| {
                let rest = k.strip_prefix("table.ChannelTitle[")?;
                let (idx, field) = rest.split_once(']')?;
                (field == ".Name").then(|| (idx.parse().ok(), v)).and_then(|(i, v)| Some((i?, v)))
            })
            .collect();
        names.sort_by_key(|(i, _)| *i);
        Ok(names.into_iter().map(|(_, n)| n).collect())
    }

    pub fn snapshot(&self, channel: u32) -> Res<Vec<u8>> {
        let uri = format!("/cgi-bin/snapshot.cgi?channel={channel}");
        let http = self.get_response(&uri, Some(Duration::from_secs(10))).and_then(|resp| {
            if !resp.status().is_success() {
                return Err(GetError::Protocol(format!("HTTP {}", resp.status())));
            }
            resp.bytes().map(|bytes| bytes.to_vec()).map_err(GetError::Transport)
        });
        match http {
            Ok(bytes) => Ok(bytes),
            Err(GetError::Transport(e)) => self.snapshot_rtsp(channel)
                .map_err(|detail| format!("Miniatura HTTP: {e}. Stream extra: {detail}")),
            Err(e) => Err(e.to_string()),
        }
    }

    fn snapshot_rtsp(&self, channel: u32) -> Res<Vec<u8>> {
        // Mesmo que o DVR abra o RTSP sem entregar quadros, libera a fila em até 6 s.
        let out = Command::new("timeout")
            .args(["-s", "KILL", "6s", "ffmpeg", "-nostdin", "-loglevel", "error",
                "-rtsp_transport", "tcp", "-allowed_media_types", "video", "-analyzeduration", "500000",
                "-timeout", "3000000", "-i", &self.live_url(channel, true), "-frames:v", "1",
                "-vf", "scale='min(640,iw)':-2", "-c:v", "mjpeg", "-f", "image2pipe", "pipe:1"])
            .stdin(Stdio::null()).stderr(Stdio::null()).output()
            .map_err(|e| format!("falha ao iniciar a captura: {e}"))?;
        if out.status.success() && !out.stdout.is_empty() {
            Ok(out.stdout)
        } else {
            Err("nenhum quadro recebido".into())
        }
    }

    // ----- Gravações -----

    pub fn find_files(&self, channel: u32, start: &str, end: &str) -> Res<Vec<RecordFile>> {
        let created = self.get_text("/cgi-bin/mediaFileFind.cgi?action=factory.create")?;
        let obj = parse_kv(&created)
            .into_iter()
            .find(|(k, _)| k == "result")
            .map(|(_, v)| v.trim().to_string())
            .ok_or_else(|| format!("resposta inesperada: {created}"))?;

        let result = (|| {
            let enc = |s: &str| s.replace(' ', "%20");
            self.get_text(&format!(
                "/cgi-bin/mediaFileFind.cgi?action=findFile&object={obj}&condition.Channel={channel}\
                 &condition.StartTime={}&condition.EndTime={}&condition.Types[0]=dav",
                enc(start),
                enc(end)
            ))?;

            let mut files = Vec::new();
            loop {
                let t = self.get_text(&format!(
                    "/cgi-bin/mediaFileFind.cgi?action=findNextFile&object={obj}&count=100"
                ))?;
                let kv = parse_kv(&t);
                let found: usize = kv
                    .iter()
                    .find(|(k, _)| k == "found")
                    .and_then(|(_, v)| v.trim().parse().ok())
                    .unwrap_or(0);
                let mut batch: Vec<RecordFile> = vec![RecordFile::default(); found];
                for (k, v) in kv {
                    let Some(rest) = k.strip_prefix("items[") else { continue };
                    let Some((idx, field)) = rest.split_once("].") else { continue };
                    let Some(f) = idx.parse::<usize>().ok().and_then(|i| batch.get_mut(i)) else { continue };
                    match field {
                        "Channel" => f.channel = v.trim().parse().unwrap_or(0),
                        "StartTime" => f.start = v,
                        "EndTime" => f.end = v,
                        "FilePath" => f.path = v,
                        "Length" => f.size_kb = v.trim().parse::<u64>().unwrap_or(0) / 1024,
                        "Type" => f.kind = v,
                        _ if field.starts_with("Events[") => {
                            if !f.events.is_empty() {
                                f.events.push_str(", ");
                            }
                            f.events.push_str(&v);
                        }
                        _ => {}
                    }
                }
                // O DVR às vezes informa o canal com base 0; usamos sempre o canal pesquisado.
                for f in &mut batch {
                    f.channel = channel;
                }
                files.extend(batch);
                if found < 100 || files.len() >= 10_000 {
                    break;
                }
            }
            Ok(files)
        })();

        let _ = self.get_text(&format!("/cgi-bin/mediaFileFind.cgi?action=close&object={obj}"));
        let _ = self.get_text(&format!("/cgi-bin/mediaFileFind.cgi?action=destroy&object={obj}"));
        result
    }

    /// Endereços de download direto, em ordem de preferência. Firmwares diferentes
    /// aceitam formas diferentes, então tentamos todas antes de recorrer ao RTSP.
    pub fn download_candidates(&self, file: &RecordFile) -> Vec<(&'static str, String)> {
        let mut v = vec![("RPC_Loadfile", format!("/cgi-bin/RPC_Loadfile{}", file.path))];
        let encoded: String = file
            .path
            .split('/')
            .map(|seg| urlencoding::encode(seg).into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if encoded != file.path {
            v.push(("RPC_Loadfile (codificado)", format!("/cgi-bin/RPC_Loadfile{encoded}")));
        }
        v.push((
            "loadfile.cgi",
            format!(
                "/cgi-bin/loadfile.cgi?action=startLoad&channel={}&startTime={}&endTime={}&subtype=0",
                file.channel,
                file.start.replace(' ', "%20"),
                file.end.replace(' ', "%20")
            ),
        ));
        v
    }

    /// Abre o download e confere se o conteúdo parece vídeo (e não uma mensagem de erro).
    /// Devolve a resposta e os primeiros bytes já lidos.
    pub fn open_download(&self, path_query: &str) -> Res<(Response, Vec<u8>)> {
        let mut resp = self.get(path_query, None)?;
        let status = resp.status();
        let mut head = vec![0u8; 64];
        let mut got = 0;
        while got < head.len() {
            match resp.read(&mut head[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) => return Err(format!("leitura falhou: {e}")),
            }
        }
        head.truncate(got);
        let preview = || String::from_utf8_lossy(&head).split_whitespace().collect::<Vec<_>>().join(" ");
        if !status.is_success() {
            return Err(format!("HTTP {status} {}", preview()));
        }
        if got == 0 {
            return Err("resposta vazia".into());
        }
        let text_like = head.iter().take(16).all(|b| b.is_ascii_graphic() || b.is_ascii_whitespace());
        if text_like && !head.starts_with(b"DHAV") {
            return Err(format!("DVR respondeu texto em vez de vídeo: \"{}\"", preview()));
        }
        Ok((resp, head))
    }

    /// Baixa o arquivo .dav original (rápido). Em erro, explica o que cada método respondeu.
    pub fn download_dav(
        &self,
        file: &RecordFile,
        dest: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(f32),
    ) -> Res<()> {
        let mut errors = Vec::new();
        let mut opened = None;
        let mut candidates = self.download_candidates(file);
        let preferred = *self.preferred_download.lock().unwrap();
        if let Some(pos) = candidates.iter().position(|(n, _)| Some(*n) == preferred) {
            let c = candidates.remove(pos);
            candidates.insert(0, c);
        }
        for (name, url) in candidates {
            match self.open_download(&url) {
                Ok(r) => {
                    *self.preferred_download.lock().unwrap() = Some(name);
                    opened = Some(r);
                    break;
                }
                Err(e) => errors.push(format!("{name}: {e}")),
            }
        }
        let Some((mut reader, head)) = opened else {
            return Err(errors.join(" | "));
        };

        // Este firmware informa CONTENT-LENGTH: 0 e envia o vídeo mesmo assim; usa o tamanho da busca.
        let total = reader
            .content_length()
            .filter(|l| *l > 0)
            .map(|l| l + head.len() as u64)
            .unwrap_or(file.size_kb * 1024)
            .max(1);
        stream_to_file(&mut reader, &head, dest, cancel, |done| progress((done as f32 / total as f32).min(1.0)))?;
        progress(1.0);
        Ok(())
    }

    /// Baixa tudo o que foi gravado no canal entre `start` e `end` num único .dav
    /// (o DVR corta no período e emenda os clipes). Devolve os bytes gravados.
    pub fn download_range(
        &self,
        channel: u32,
        start: &str,
        end: &str,
        dest: &Path,
        cancel: &AtomicBool,
        on_bytes: impl FnMut(u64),
    ) -> Res<u64> {
        let url = format!(
            "/cgi-bin/loadfile.cgi?action=startLoad&channel={channel}&startTime={}&endTime={}&subtype=0",
            start.replace(' ', "%20"),
            end.replace(' ', "%20")
        );
        let (mut reader, head) = self.open_download(&url)?;
        stream_to_file(&mut reader, &head, dest, cancel, on_bytes)
    }


    // ----- Configurações -----

    pub fn get_config(&self, name: &str) -> Res<Vec<(String, String)>> {
        let t = self.get_text(&format!("/cgi-bin/configManager.cgi?action=getConfig&name={name}"))?;
        Ok(parse_kv(&t)
            .into_iter()
            .map(|(k, v)| (k.strip_prefix("table.").unwrap_or(&k).to_string(), v))
            .collect())
    }

    pub fn set_config(&self, changes: &[(String, String)]) -> Res<()> {
        // Envia em lotes pequenos para não estourar o tamanho de URL de firmwares antigos.
        for chunk in changes.chunks(10) {
            let params: Vec<String> = chunk
                .iter()
                .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
                .collect();
            let t = self.get_text(&format!("/cgi-bin/configManager.cgi?action=setConfig&{}", params.join("&")))?;
            if !t.trim().starts_with("OK") {
                return Err(format!("DVR recusou: {}", t.trim()));
            }
        }
        Ok(())
    }

    // ----- RTSP -----

    fn rtsp_base(&self) -> String {
        format!(
            "rtsp://{}:{}@{}:{}",
            urlencoding::encode(&self.cfg.user),
            urlencoding::encode(&self.cfg.password),
            self.cfg.host,
            self.cfg.rtsp_port
        )
    }

    pub fn live_url(&self, channel: u32, substream: bool) -> String {
        format!("{}/cam/realmonitor?channel={channel}&subtype={}", self.rtsp_base(), substream as u8)
    }

    pub fn playback_url(&self, channel: u32, start: &str, end: &str) -> String {
        format!(
            "{}/cam/playback?channel={channel}&starttime={}&endtime={}",
            self.rtsp_base(),
            rtsp_time(start),
            rtsp_time(end)
        )
    }
}

/// Sessão na API JSON "RPC2" (usada pela interface web). Login em duas etapas com o hash
/// "Default" da Dahua: MD5(usuário:random:MD5(usuário:realm:senha)), tudo em maiúsculas.
struct Rpc2<'a> {
    dvr: &'a Dvr,
    session: Value,
    next_id: std::cell::Cell<u64>,
}

impl<'a> Rpc2<'a> {
    fn post(dvr: &Dvr, path: &str, body: &Value) -> Res<Value> {
        let url = format!("{}{}", dvr.base(), path);
        let resp = dvr
            .http
            .post(url)
            .timeout(Duration::from_secs(15))
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .map_err(|e| format!("falha de conexão: {e}"))?;
        let text = resp.text().map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|_| format!("resposta inválida: {}", text.trim()))
    }

    fn login(dvr: &'a Dvr) -> Res<Self> {
        let (user, pass) = (&dvr.cfg.user, &dvr.cfg.password);
        let first = Self::post(
            dvr,
            "/RPC2_Login",
            &serde_json::json!({"method": "global.login", "params": {"userName": user, "password": "", "clientType": "Web3.0"}, "id": 1}),
        )?;
        let p = &first["params"];
        let (realm, random) = (p["realm"].as_str().unwrap_or(""), p["random"].as_str().unwrap_or(""));
        let encryption = p["encryption"].as_str().unwrap_or("Default");
        if encryption != "Default" {
            return Err(format!("tipo de login RPC2 não suportado: {encryption}"));
        }
        let md5 = |s: String| format!("{:X}", md5::compute(s));
        let hash = md5(format!("{user}:{random}:{}", md5(format!("{user}:{realm}:{pass}"))));
        let session = first["session"].clone();
        let second = Self::post(
            dvr,
            "/RPC2_Login",
            &serde_json::json!({"method": "global.login", "session": session, "id": 2, "params": {
                "userName": user, "password": hash, "clientType": "Web3.0",
                "authorityType": encryption, "passwordType": encryption}}),
        )?;
        if second["result"].as_bool() != Some(true) {
            return Err(format!("login RPC2 recusado: {}", second["error"]));
        }
        Ok(Self { dvr, session, next_id: std::cell::Cell::new(3) })
    }

    fn call(&self, method: &str, params: Value, object: Option<u64>) -> Res<Value> {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let mut body = serde_json::json!({"method": method, "params": params, "session": self.session, "id": id});
        if let Some(o) = object {
            body["object"] = o.into();
        }
        let r = Self::post(self.dvr, "/RPC2", &body)?;
        if r["result"] == Value::Bool(false) {
            return Err(format!("{method}: {}", r["error"]["message"].as_str().unwrap_or("erro")));
        }
        Ok(r)
    }

    fn logout(&self) {
        let _ = self.call("global.logout", Value::Null, None);
    }
}

fn describe_disk(d: &Value) -> Vec<(String, String)> {
    let gb = |v: &Value| v.as_f64().map_or("?".into(), |b| format!("{:.1} GB", b / 1e9));
    let name = d["Name"].as_str().unwrap_or("?");
    let state = match d["State"].as_str().unwrap_or("?") {
        "Running" => "funcionando",
        "Error" => "ERRO",
        "Sleeping" => "em repouso",
        "ReadOnly" => "somente leitura",
        other => other,
    };
    let mut out = vec![(
        format!("Disco {name}"),
        format!("{} {}, {}, {state}", d["BUS"].as_str().unwrap_or(""), d["Media"].as_str().unwrap_or(""), gb(&d["Capacity"])),
    )];
    let parts = d["Partitions"].as_array().cloned().unwrap_or_default();
    let (mut total, mut free) = (0.0, 0.0);
    for (i, p) in parts.iter().enumerate() {
        total += p["Total"].as_f64().unwrap_or(0.0);
        free += p["Remain"].as_f64().unwrap_or(0.0);
        out.push((
            format!("   Partição {}", i + 1),
            format!("{} total, {} livre ({})", gb(&p["Total"]), gb(&p["Remain"]), p["Status"].as_str().unwrap_or("?")),
        ));
    }
    if total > 0.0 {
        let used = (total - free) / total * 100.0;
        let note = if free < total * 0.01 {
            " — cheio: o DVR grava por cima das gravações mais antigas (se \"Sobrescrever\" estiver ativo)"
        } else {
            ""
        };
        out.push(("   Uso".into(), format!("{used:.0}% de {:.1} GB{note}", total / 1e9)));
    }
    out
}

/// Grava `head` + o restante de `reader` em `dest` (via arquivo .part). `on_bytes` recebe o total acumulado.
fn stream_to_file(
    reader: &mut impl Read,
    head: &[u8],
    dest: &Path,
    cancel: &AtomicBool,
    mut on_bytes: impl FnMut(u64),
) -> Res<u64> {
    let tmp = dest.with_extension("part");
    let mut out = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    out.write_all(head).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = head.len() as u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(out);
            let _ = std::fs::remove_file(&tmp);
            return Err("cancelado".into());
        }
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        done += n as u64;
        on_bytes(done);
    }
    drop(out);
    std::fs::rename(&tmp, dest).map_err(|e| e.to_string())?;
    Ok(done)
}

/// Junta vários MP4 (mesmo codec/resolução) num só, sem recodificar.
pub fn concat_mp4(parts: &[std::path::PathBuf], out: &Path) -> Res<()> {
    if let [only] = parts {
        return std::fs::rename(only, out).map_err(|e| e.to_string());
    }
    let list = out.with_extension("txt");
    let body: String = parts
        .iter()
        .map(|p| format!("file '{}'\n", p.display().to_string().replace('\'', "'\\''")))
        .collect();
    std::fs::write(&list, body).map_err(|e| e.to_string())?;
    let res = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&list)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(out)
        .output();
    let _ = std::fs::remove_file(&list);
    let out = res.map_err(|e| format!("ffmpeg: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("ffmpeg (junção) falhou: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

pub fn open_in_mpv(url: &str, title: &str) -> Res<()> {
    Command::new("mpv")
        .args([
            "--rtsp-transport=tcp",
            "--profile=low-latency",
            "--force-window=immediate",
            &format!("--title={title}"),
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("não foi possível abrir o mpv: {e}"))
}

/// Converte .dav → .mp4 sem recodificar.
pub fn dav_to_mp4(dav: &Path, mp4: &Path) -> Res<()> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(dav)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(mp4)
        .output()
        .map_err(|e| format!("ffmpeg: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("ffmpeg falhou: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Grava um trecho via RTSP de playback (alternativa quando o download HTTP não é suportado).
/// O DVR envia em tempo real, então demora o mesmo tempo que a duração do trecho.
pub fn record_rtsp(
    url: &str,
    duration_secs: i64,
    dest: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Res<()> {
    let mut child = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-rtsp_transport", "tcp", "-i", url])
        .args(["-t", &duration_secs.max(1).to_string(), "-c", "copy", "-progress", "pipe:1", "-nostats"])
        .arg(dest)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffmpeg: {e}"))?;

    let stdout = child.stdout.take().unwrap();
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if cancel.load(Ordering::Relaxed) {
            // 'q' encerra o ffmpeg finalizando o arquivo corretamente.
            if let Some(stdin) = child.stdin.as_mut() {
                let _ = stdin.write_all(b"q");
            }
            let _ = child.wait();
            return Err("cancelado (parte gravada foi mantida)".into());
        }
        if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok()) {
            progress((us / 1e6 / duration_secs.max(1) as f64).clamp(0.0, 1.0) as f32);
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("ffmpeg falhou: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_resposta_chave_valor() {
        let kv = parse_kv("found=1\r\nitems[0].FilePath=/mnt/dvr/a.dav\r\nitems[0].StartTime=2026-12-01 08:00:00\r\n");
        assert_eq!(kv[0], ("found".into(), "1".into()));
        assert_eq!(kv[1].1, "/mnt/dvr/a.dav");
        assert_eq!(kv[2].1, "2026-12-01 08:00:00");
    }

    #[test]
    fn formato_hora_rtsp() {
        assert_eq!(rtsp_time("2026-12-01 08:05:09"), "2026_12_01_08_05_09");
    }

    #[test]
    fn senha_com_arroba_na_url_rtsp() {
        let cfg = Config { password: "abc@123".into(), ..Config::default() };
        let dvr = Dvr::new(cfg).unwrap();
        assert!(dvr.live_url(1, false).contains("admin:abc%40123@192.168.1.108:554/cam/realmonitor?channel=1&subtype=0"));
    }

    #[test]
    fn duracao_e_nome_de_arquivo() {
        let f = RecordFile { channel: 3, start: "2026-12-01 08:00:00".into(), end: "2026-12-01 08:30:15".into(), ..Default::default() };
        assert_eq!(f.duration_secs(), Some(1815));
        assert_eq!(f.file_stem(), "ch03_20261201_080000_20261201_083015");
    }
}
