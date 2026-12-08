<p align="center">
  <img src="assets/astrocap-logo.png" alt="ASTROCAP Logo" width="420">
</p>

<h1 align="center">ASTROCAP</h1>

<p align="center">
  <strong>Aplicativo nativo para Linux focado em astrofotografia planetaria, lunar, solar e colimacao optica.</strong><br>
  Desenvolvido em Rust para maxima performance, baixa latencia e uso pratico em campo.
</p>

<p align="center">
  <img alt="Platform" src="https://img.shields.io/badge/Linux-Ubuntu%20%2F%20Debian-orange">
  <img alt="Language" src="https://img.shields.io/badge/Rust-Native-black">
  <img alt="Localization" src="https://img.shields.io/badge/Idiomas-PT--BR%20%7C%20EN%20%7C%20JA-blue">
</p>

---

## Principais Funcionalidades

### Cameras e Hardware
- **V4L2 nativo:** Suporte a cameras planetarias USB (validado na SVBONY SV105C).
- **DSLR:** Integracao via `libgphoto2`.
- **INDI:** Controle de montagens, focalizadores motorizados e rodas de filtros.
- **SDKs de Fabricantes:** Carregamento dinamico de bibliotecas Linux (`.so`), como SVBONY e QHY, com gerenciamento seguro de memoria.

### Captura de Alta Velocidade
- Gravacao em **`.SER`**, **`.AVI`** e **`.FITS`**.
- Nomenclatura automatica compativel com **WinJUPOS**.
- **ROI / CutOut**, **Auto-Align** e **Surface Feature Tracking**.
- Calibracao em tempo real com **Master Dark** e **Master Flat**.
- **Autorun**, **Sequenciador** de capturas e **Folder Monitor**.

### Assistentes e Processamento ao Vivo
- **Assistente de Foco:** Medicao de Contraste, FWHM e Mascara de Bahtinov.
- **Monitor de Seeing** em tempo real.
- **Live Stacking Planetario** com ajuste de **Wavelets**.
- **Assistente de ADC** (Corretor de Dispersao Atmosferica).
- **Alinhamento Polar** guiado.
- **Mosaico Solar e Lunar**.
- **Assistente de Colimacao Optica** para telescopios Newtonianos, Maksutov e SCT.

### Interface, Usabilidade e Plugins
- **Visao Noturna:** 4 modos de tema (incluindo Vermelho, Ambar e Roxo) que preservam as cores reais no preview da camera.
- **Modo Dois Monitores:** Possibilidade de destacar a visualizacao da camera.
- **Multilingue:** Interface completa em **Portugues (PT-BR)**, **Ingles (EN)** e **Japones (JA)**.
- **Sistema de Plugins da Comunidade:** Suporte a temas, overlays, perfis e scripts pos-captura na pasta `~/.config/astrocap/plugins/`.

---

## Instalacao (Ubuntu / Debian)

1. Acesse a aba **[Releases](../../releases)** deste repositorio e baixe o arquivo `astrocap_1.0.0_amd64.deb`.
2. Instale pelo terminal (as dependencias serao resolvidas automaticamente):

    sudo apt install ./astrocap_1.0.0_amd64.deb

3. Abra o **ASTROCAP** pelo menu de aplicativos do sistema ou rodando `astrocap` no terminal.

---

## Compilando a partir do Codigo-Fonte

Certifique-se de ter o **Rust/Cargo** e as bibliotecas basicas de build instaladas no Ubuntu/Debian:

    sudo apt update
    sudo apt install -y build-essential pkg-config libusb-1.0-0 v4l-utils libgphoto2-dev
    cargo build --release

O executavel otimizado sera gerado em `target/release/astrocap`.

---

## Creditos

Software desenvolvido via *vibecoding* por **Matheus de Paula Wolf**, criado para estimular e fortalecer a comunidade de astronomia open source no Linux.
