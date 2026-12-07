# dvrview

Cliente desktop (Rust + egui) para DVRs Intelbras/Dahua, sem ActiveX.

- **Ao vivo**: miniaturas de todos os canais; clique abre o vídeo no player embutido
  (HD ou leve, troca de canal com ← →, tela cheia com F ou duplo clique, Esc volta).
- **Gravações**: busca por canal/data/horário, reprodução no player embutido com barra de tempo,
  pausa (Espaço) e ±30 s (← →), e download em lote.
- **Exportar período**: gera um único MP4 por canal com tudo o que foi gravado entre dois horários
  (o DVR corta no período; os blocos de até 1 h são unidos sem recodificar).
  Download direto do `.dav` pela API (rápido) e conversão para `.mp4` sem recodificar;
  se o DVR não permitir, grava o trecho via RTSP de playback (em tempo real).
- **Configurações**: lê e altera qualquer seção do `configManager.cgi` (codificação, imagem,
  gravação, detecção de movimento, rede, NTP...), com confirmação antes de aplicar.
- **Dispositivo**: modelo, firmware, número de série, hora e estado do HD.

## Requisitos

`ffmpeg` no PATH (decodifica o vídeo do player). `mpv` é opcional (botão "Abrir no mpv").

## Uso

```bash
cargo run --release
```

A configuração fica em `~/.config/dvrview/config.toml` (permissão 600). A senha só é gravada
se "Lembrar senha" estiver marcado.

Os downloads vão para `~/Vídeos/DVR/<data>/` por padrão (alterável na aba Downloads).

## Linha de comando

```bash
# Um MP4 com tudo o que o canal 3 gravou entre 08:00 e 12:00
dvrview --exportar 3 "2026-12-07 08:00:00" "2026-12-07 12:00:00" [pasta]

# Testa os métodos de download do DVR (e baixa um arquivo de teste, se der a pasta)
dvrview --diag [pasta]
```

Usam a senha salva no app ou a variável `DVRVIEW_PASSWORD`.
