# Credits

## Typography

Bundled fonts are used under the SIL Open Font License 1.1. Original upstream sources and copyright notices:

- **Inter** — Copyright 2020 The Inter Project Authors; OFL text: `assets/fonts/inter-OFL.txt`.
- **Archivo** — Copyright 2016 The Archivo Project Authors; OFL text: `assets/fonts/archivo-OFL.txt`.
- **Geist Mono** — Copyright 2023 Vercel, Inc.; OFL text: `assets/fonts/geistmono-OFL.txt`.

Static font instances in `assets/fonts/*-Display.ttf` and the Inter/GeistMono regular/weight files are generated from the included upstream variable fonts by `tools/prepare_fonts.py`; they are not modified glyph artwork.

## Software

Rust, eframe/egui, reqwest, serde, SHA-256 and other dependencies are listed in `Cargo.toml` and `Cargo.lock`, under their respective licenses.

## Original application research

The original ArtCraft Launcher 0.13.0 binary is retained only as local analysis evidence and is not linked or embedded in the application. Historical public source and analysis provenance are documented in `MECHANICS.md` and `evidence/original-source/manifest.json`. Xinghe Launcher uses independently written code, new visible names, and geometric artwork drawn in Rust.
