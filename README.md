<p align="center">
  <img src="assets/astrocap-logo.png" alt="ASTROCAP Logo" width="420">
</p>

<h1 align="center">ASTROCAP</h1>

<p align="center">
  <strong>Aplicativo nativo para Linux focado em astrofotografia planet\u00e1ria, lunar, solar e colima\u00e7\u00e3o \u00f3ptica.</strong><br>
  Desenvolvido em Rust para m\u00e1xima performance, baixa lat\u00eancia e uso pr\u00e1tico em campo.
</p>

<p align="center">
  <img alt="Platform" src="https://img.shields.io/badge/Linux-Ubuntu%20%2F%20Debian-orange">
  <img alt="Language" src="https://img.shields.io/badge/Rust-Native-black">
  <img alt="Localization" src="https://img.shields.io/badge/Idiomas-PT--BR%20%7C%20EN%20%7C%20JA-blue">
</p>

---

## Principais Funcionalidades

### C\u00e2meras e Hardware
- **V4L2 nativo:** Suporte a c\u00e2meras planet\u00e1rias USB (validado na SVBONY SV105C).
- **DSLR:** Integra\u00e7\u00e3o via `libgphoto2`.
- **INDI:** Controle de montagens, focalizadores motorizados e rodas de filtros.
- **SDKs de Fabricantes:** Carregamento din\u00e2mico de bibliotecas Linux (`.so`), como SVBONY e QHY, com gerenciamento seguro de mem\u00f3ria.

### Captura de Alta Velocidade
- Grava\u00e7\u00e3o em **`.SER`**, **`.AVI`** e **`.FITS`**.
- Nomenclatura autom\u00e1tica compat\u00edvel com **WinJUPOS**.
- **ROI / CutOut**, **Auto-Align** e **Surface Feature Tracking**.
- Calibra\u00e7\u00e3o em tempo real com **Master Dark** e **Master Flat**.
- **Autorun**, **Sequenciador** de capturas e **Folder Monitor**.

### Assistentes e Processamento ao Vivo
- **Assistente de Foco:** Medi\u00e7\u00e3o de Contraste, FWHM e M\u00e1scara de Bahtinov.
- **Monitor de Seeing** em tempo real.
- **Live Stacking Planet\u00e1rio** com ajuste de **Wavelets**.
- **Assistente de ADC** (Corretor de Dispers\u00e3o Atmosf\u00e9rica).
- **Alinhamento Polar** guiado.
- **Mosaico Solar e Lunar**.
- **Assistente de Colima\u00e7\u00e3o \u00d3ptica** para telesc\u00f3pios Newtonianos, Maksutov e SCT.

### Interface, Usabilidade e Plugins
- **Vis\u00e3o Noturna:** 4 modos de tema (incluindo Vermelho, \u00c2mbar e Roxo) que preservam as cores reais no preview da c\u00e2mera.
- **Modo Dois Monitores:** Possibilidade de destacar a visualiza\u00e7\u00e3o da c\u00e2mera.
- **Multil\u00edngue:** Interface completa em **Portugu\u00eas (PT-BR)**, **Ingl\u00eas (EN)** e **Japon\u00eas (JA)**.
- **Sistema de Plugins da Comunidade:** Suporte a temas, overlays, perfis e scripts p\u00f3s-captura na pasta `~/.config/astrocap/plugins/`.

---

## Instala\u00e7\u00e3o (Ubuntu / Debian)

1. Acesse a aba **[Releases](../../releases)** deste reposit\u00f3rio e baixe o arquivo `astrocap_1.0.0_amd64.deb`.
2. Instale pelo terminal (as depend\u00eancias ser\u00e3o resolvidas automaticamente):

    sudo apt install ./astrocap_1.0.0_amd64.deb

3. Abra o **ASTROCAP** pelo menu de aplicativos do sistema ou rodando `astrocap` no terminal.

---

## Compilando a partir do C\u00f3digo-Fonte

Certifique-se de ter o **Rust/Cargo** e as bibliotecas b\u00e1sicas de build instaladas no Ubuntu/Debian:

    sudo apt update
    sudo apt install -y build-essential pkg-config libusb-1.0-0 v4l-utils libgphoto2-dev
    cargo build --release

O execut\u00e1vel otimizado ser\u00e1 gerado em `target/release/astrocap`.

---

## Cr\u00e9ditos

Software desenvolvido via *vibecoding* por **Matheus de Paula Wolf**, criado para estimular e fortalecer a comunidade de astronomia open source no Linux.
