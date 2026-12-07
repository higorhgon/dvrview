# dvrview

Cliente desktop para DVRs Intelbras/Dahua, feito em Rust com egui. Não precisa de ActiveX nem de Internet Explorer.

O que dá para fazer:

- Ver todos os canais ao vivo em miniaturas. Um clique abre o canal no player do app, em HD ou na versão leve. As setas ← → trocam de canal, F ou duplo clique põe em tela cheia e Esc volta.
- Buscar gravações por canal, data e horário e assistir no próprio app, com barra de tempo, pausa no Espaço e as setas ← → para voltar ou avançar 30 s.
- Baixar gravações, uma a uma ou em lote. O `.dav` vem direto da API do DVR e é convertido para `.mp4` sem recodificar. Se o DVR não permitir o download direto, o trecho é gravado pelo RTSP em tempo real.
- Exportar um período inteiro: um único MP4 por canal com tudo o que foi gravado entre dois horários. O DVR corta o período e os blocos de até 1 h são unidos sem recodificar.
- Ler e alterar as configurações do DVR, seção por seção (codificação, imagem, gravação, detecção de movimento, rede, NTP etc.). Nada é aplicado sem você confirmar.
- Ver modelo, firmware, número de série, hora e estado do HD.

## Instalação

No Arch (e no Omarchy), pelo meu repositório pacman [arch-repo](https://github.com/higorhgon/arch-repo):

```sh
sudo pacman -Syu dvrview-git
```

Em qualquer outra distribuição, baixe o AppImage da [última release](../../releases/latest). Ele já traz o ffmpeg e roda onde a glibc for igual ou mais nova que a do Ubuntu 24.04 (Linux Mint 22, Fedora, Debian 13...):

```sh
chmod +x dvrview-*-x86_64.AppImage
./dvrview-*-x86_64.AppImage
```

## Compilar

Precisa do Rust e do `ffmpeg` no PATH, que decodifica o vídeo do player. O `mpv` é opcional e só serve para o botão "Abrir no mpv".

```bash
bin/build      # target/release/dvrview
bin/test       # testes e clippy, os mesmos do CI
bin/appimage   # dist/dvrview-<versão>-x86_64.AppImage, num container Ubuntu 24.04
```

O PKGBUILD fica em `packaging/PKGBUILD`.

## Uso

A configuração fica em `~/.config/dvrview/config.toml`, com permissão 600. A senha só vai para esse arquivo se "Lembrar senha" estiver marcado.

Por padrão os downloads vão para `~/Vídeos/DVR/<data>/`. Dá para mudar a pasta na aba Downloads.

## Linha de comando

```bash
# Um MP4 com tudo o que o canal 3 gravou entre 08:00 e 12:00
dvrview --exportar 3 "2026-12-07 08:00:00" "2026-12-07 12:00:00" [pasta]

# Testa os métodos de download do DVR (e baixa um arquivo de teste, se der a pasta)
dvrview --diag [pasta]
```

Os dois comandos usam a variável `DVRVIEW_PASSWORD`, se ela existir. Se não, usam a senha salva no app.

## Omarchy

As cores acompanham o tema do Omarchy. Se você trocar de tema, o app muda junto, sem reiniciar.

Quem aplica a transparência das janelas (Opaco, Transparente ou Glassy) é o Hyprland. Para o dvrview seguir essa opção como os terminais, crie `~/.config/hypr/apps/dvrview.lua`:

```lua
o.transparent_window("^dvrview$")

-- Fundo nítido fora do Glassy, mesmo com o blur global ligado (ex.: dock glassy).
local state_home = os.getenv("XDG_STATE_HOME")
if not state_home or state_home == "" then
  state_home = (os.getenv("HOME") or "") .. "/.local/state"
end
local glassy = io.open(state_home .. "/omarchy/toggles/hypr/window-glassy.lua", "r")
if glassy then
  glassy:close()
else
  o.window("^dvrview$", { no_blur = true })
end
```

Depois acrescente `require("hypr.apps.dvrview")` em `~/.config/hypr/apps.lua`.
