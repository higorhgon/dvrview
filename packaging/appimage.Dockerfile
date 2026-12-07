# Ambiente do build portátil (AppImage). Ubuntu LTS de propósito: um AppImage
# só roda onde a glibc é pelo menos tão nova quanto a de onde foi gerado, e o
# 24.04 é a base do Linux Mint 22. Fica numa imagem para o Rust e o FFmpeg
# serem baixados uma vez, não a cada `bin/appimage`.
FROM ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive LANG=C.UTF-8

# libssl: o reqwest fala TLS pelo OpenSSL do sistema (o DVR só aceita
# TLS 1.2 com troca de chaves RSA, que o rustls recusa).
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends \
        build-essential pkg-config git curl ca-certificates file xz-utils \
        libssl-dev desktop-file-utils \
    && rm -rf /var/lib/apt/lists/*

# Rust estável do rustup: o do Ubuntu é velho demais para a edição 2024.
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain stable \
    && chmod -R a+rwX /opt/cargo /opt/rustup

# FFmpeg estático (builds do BtbN, que exigem só glibc 2.28): vai dentro do
# AppImage para o player e a conversão funcionarem sem nada instalado. O
# ffmpeg do Ubuntu levaria dezenas de bibliotecas junto.
# Os nomes trazem a versão e saem da release quando chega outra, então a
# estável mais nova (nX.Y, não a master) é escolhida pela API do GitHub.
ARG FFMPEG_URL
RUN url="$FFMPEG_URL"; if [ -z "$url" ]; then \
    arquivo="$(curl -fsSL https://api.github.com/repos/BtbN/FFmpeg-Builds/releases/tags/latest \
        | grep -o '"name": *"ffmpeg-n[0-9.]*-latest-linux64-gpl-[0-9.]*\.tar\.xz"' \
        | sed 's/.*"\(ffmpeg-[^"]*\)"/\1/' | sort -V | tail -1)" \
    && test -n "$arquivo" \
    && url="https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/$arquivo" || exit 1; fi \
    && curl -fsSL --retry 3 -o /tmp/ffmpeg.tar.xz "$url" \
    && mkdir -p /opt/ffmpeg \
    && tar -xJf /tmp/ffmpeg.tar.xz -C /opt/ffmpeg --strip-components=1 \
    && rm /tmp/ffmpeg.tar.xz \
    && /opt/ffmpeg/bin/ffmpeg -hide_banner -version | head -1
ENV FFMPEG_DIR=/opt/ffmpeg
