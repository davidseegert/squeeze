# Squeeze — Image Studio

[![macOS app](https://github.com/davidseegert/squeeze/actions/workflows/macos-release.yml/badge.svg)](https://github.com/davidseegert/squeeze/actions/workflows/macos-release.yml)

**Squeeze is a native macOS batch image compressor and format converter.** Drop in one image or a hundred, tune the recipe once, and see real compressed output sizes update live. Review quality directly on the canvas with a before/after split wipe, compare every format side by side, then save individual files, a ZIP, or the whole batch beside the originals.

It is built with **Rust** and **[GPUI](https://gpui.rs)**, the GPU-accelerated UI framework behind the Zed editor. Everything runs locally on your Mac — nothing is uploaded, and no account or network connection is required.

<img width="1535" height="1067" alt="grafik" src="https://github.com/user-attachments/assets/7762c619-8b73-454b-975a-cad8854d64de" />


## What it does

- **Batch compression and conversion** — process multiple images at once with one shared recipe.
- **Modern and classic output formats** — WebP, AVIF, JPEG XL, PNG, and JPEG, with lossy and lossless modes where supported.
- **Live, real output sizes** — sizes are measured from actual encoded bytes, not estimates, and update automatically as you change settings.
- **Visual quality review** — inspect the original, the compressed result, or a draggable split wipe at 100% or fit-to-window zoom.
- **Side-by-side format comparison** — encode the batch with every compatible format and see real totals, deltas, and the `BEST` option before committing.
- **Batch resize** — scale by percent or fixed width/height using crop, contain, or skew, with an optional *Don't enlarge* guard.
- **Flexible saving** — copy the current compressed image back to the clipboard, download the current image, export the whole batch as a ZIP, or save all results directly beside their source files with explicit collision warnings.
- **Drag, drop, and paste** — add files from Finder, drop them anywhere on the window, pick them from the native file dialog, or paste an image with `⌘V`.
- **Finder “Open With” support** — open images directly into Squeeze from Finder, including files with spaces in their names.
- **Headless CLI** — every compression setting is also available from the terminal for scripts, automation, and batch jobs.

### Supported formats

| | Formats |
|---|---|
| **Output** | WebP, AVIF, JPEG XL, PNG, JPEG (`Auto` defaults to WebP) |
| **Input** | PNG, JPEG, WebP, AVIF, JPEG XL, GIF, BMP, TIFF, ICO, QOI, PNM, TGA (detected from file bytes, not just the extension) |

GIF/APNG/animated inputs are processed as their first frame. EXIF orientation is applied and metadata is stripped.

## The studio

Squeeze uses a dark studio workspace with four main areas:

- **Canvas (centre)** — the selected image at 100% (one image pixel per screen pixel), centred. Switch between **Original**, **Split**, and **Compressed**; drag the centre divider in Split view to wipe between them. Use **Fit**, **− / +**, drag to pan when zoomed, or hold **Space** to peek at the original. The toolbar shows the file name, format/mode, original → new dimensions, real output size, delta vs. original, and **Copy** (`⌘C`) and **Download** actions for the current result.
- **Filmstrip (bottom)** — every imported image as a thumbnail card with its status, output size, delta, and resolution. Click a card or press **← / →** to switch. Each card shows planned dimensions while encoding and real dimensions once finished, and has a remove button.
- **Properties panel (right)** — mode (Lossy/Lossless), output format, and per-format options: quality sliders linked to numeric fields for WebP, WebP alpha, JPEG, AVIF, and JPEG XL, plus encoder effort/method/speed, chroma subsampling, progressive toggles, and PNG optimisation. Also includes batch resize, JPEG matte swatches, *Keep original if output is larger*, and Reset.
- **Top bar** — live recipe pill (`Auto → WebP · Lossy`), batch status, and actions for **Add images**, **Paste**, **Compare formats**, **Guide**, **Download .zip**, and **Save all to folders**.

Other built-in details:

- **Transparency handling** — warnings for JPEG alpha flattening, lossy WebP alpha quality, and PNG hidden RGB, with a selectable matte colour.
- **Compare formats panel** — floating results table with bars, deltas, totals, and one-click **Use** buttons.
- **Field guide** — an in-app reference explaining formats, browser support, lossless behaviour, and saving rules.
- **Save all to folders** — different-extension outputs are written beside the source; same-format outputs replace the original only after an explicit overwrite warning. Existing target names also warn. Pasted images go to `~/Downloads` (or `~/Squeeze`). Cancel leaves every file untouched.

### Lossless, precisely

Lossless mode adds no compression loss after decoding to 8-bit sRGB RGBA, but it is not a byte-for-byte copy of the original file:

- EXIF/XMP/ICC metadata is stripped, EXIF orientation is applied, and bit depth, wide gamut, and HDR are normalised to 8-bit sRGB RGBA.
- Animation is not preserved.
- Semi-transparent pixels pass through premultiplied intermediates, so lossless WebP/AVIF can differ by ±1/255.
- PNG, WebP, and JPEG XL lossless are verified bit-exact on synthetic content; lossless AVIF (YUV 4:4:4, quality 100) can differ by ±1/255 from RGB→YUV rounding.
- JPEG has no alpha channel and flattens transparent images onto the selected matte colour.

## Tech stack

| Layer | Technology |
|---|---|
| **Language** | Rust 2024 edition |
| **Desktop UI** | [GPUI](https://gpui.rs) 0.3 (`gpui` + `gpui_platform` with `runtime_shaders` and `font-kit`) — GPU-accelerated, Metal-backed native UI |
| **Image decoding/encoding** | `image`, `fast_image_resize` (Lanczos3), `jpeg-encoder`, `webp` (bundled libwebp), `oxipng`, `libavif`/`libaom`, `libjxl` via a small C shim |
| **Native macOS integration** | Apple Events (`on_open_urls` for Finder “Open With”), `rfd` native file dialogs, `arboard` clipboard, `zip` export |
| **Concurrency** | Background worker threads with `async-channel` for non-blocking encoding and preview rendering |
| **Packaging** | Shell + Python scripts bundle Homebrew codec dylibs into a self-contained `.app`, ad-hoc sign or Developer ID sign, optionally notarize, and produce DMG/ZIP artifacts |
| **CI/CD** | GitHub Actions: workspace tests, arm64 + x86_64 macOS builds, artifact uploads, tagged GitHub Releases, optional signing/notarization |

The codebase is split into two Rust crates:

- **`squeeze`** (`rust/`) — GPUI desktop app, state management, canvas/filmstrip/properties views, drag & drop, saving, and the CLI entry point.
- **`squeeze-codec`** (`rust/codec/`) — pure image logic: input sniffing, decoding, resize planning, format encoding, alpha flattening, fallback rules, naming, and result validation.

## Command-line interface

Squeeze also works as a headless converter. Running the binary with **no arguments** (or `--gui`) opens the desktop studio; any other arguments run the CLI without opening a window.

```bash
# Inside rust/
cargo run -- convert photo.png --format jxl --quality 80 -o photo.jxl

# Or use a built binary / the app bundle executable directly:
./target/release/squeeze convert photo.png -o photo.jxl -f jxl -q 80 --jxl-effort 8
dist/Squeeze.app/Contents/MacOS/Squeeze convert shots/ -f webp -q 75 --resize-percent 50 -o out/
```

- `squeeze --help` and `squeeze convert --help` print the complete reference: formats, quality scales, encoder options, resize modes, naming rules, exit codes, and examples.
- Formats: `webp`, `avif`, `jxl` (aliases `jpeg-xl`, `jpegxl`), `jpeg` (`jpg`), `png`, and `auto` (→ WebP), in `lossy` or `lossless` mode where supported.
- Every studio setting is available: `-q/--quality`, `--webp-method`, `--webp-alpha-quality`, `--jpeg-subsampling`, `--jpeg-progressive`/`--jpeg-baseline`, `--avif-speed`, `--avif-subsampling`, `--jxl-effort`, `--jxl-lossless-effort`, `--jxl-progressive`, `--png-level`, `--png-interlace`, `--png-optimise-alpha`, `--matte`, `--resize-percent`, `--width`/`--height`, `--fit crop|contain|skew`, `--no-enlarge`, and `-j/--jobs`.
- Inputs can be files or directories (`--recursive` descends); format is sniffed from bytes. Output defaults to `<name>-min.<ext>` beside the source, or `-o PATH` for an exact file (single input) / output directory (multi-input or directory input). Existing files are refused unless `--overwrite`.
- `--keep-original` skips writing when the result would not be smaller and no resize/alpha flattening happened.
- `--json` emits a machine-readable array of per-file results on stdout; `--quiet` suppresses human-readable success lines.
- Exit codes: `0` all succeeded, `1` one or more files failed, `2` invalid usage.

## Requirements & running

Built and tested on macOS (arm64 and x86_64) with a recent stable Rust toolchain (`edition = "2024"`).

Prerequisites:

- Xcode Command Line Tools (`codesign`, `iconutil`, `hdiutil`, `python3`)
- Homebrew `pkg-config`, `libavif`, and `jpeg-xl` (libjxl + libjxl_threads):

```bash
brew install pkg-config libavif jpeg-xl
```

- Rust stable (`rustup update stable` if your toolchain is older)

```bash
cd rust
cargo run                             # build and launch the studio
cargo test --workspace --locked       # run app + codec tests
```

The default window is 1380×900 with a minimum size of 1080×700. GPUI is built with runtime shader compilation, so the optional Xcode Metal Toolchain is not required.

## macOS app bundle & build pipeline

`rust/scripts/package-macos.sh` builds a distributable, self-contained macOS app:

```bash
cd rust
bash scripts/package-macos.sh
```

Outputs under `rust/dist/`:

```text
Squeeze.app                    self-contained app bundle (Homebrew dylibs in Contents/Frameworks)
Squeeze-0.1.0-arm64.dmg        compressed disk image with an /Applications shortcut
Squeeze-0.1.0-arm64.zip        zip of the app bundle
```

What the script does:

1. Runs `cargo build --release --locked` (thin LTO, 4 codegen units, stripped symbols).
2. Assembles `Squeeze.app/Contents/{MacOS,Resources,Frameworks}` using `Info.plist` (bundle id `com.squeeze.imagecompressor`, minimum macOS 13, image document types for “Open With”) and `AppIcon.icns`.
3. Runs `scripts/bundle-dylibs.py` to copy every non-system dylib (libavif, libaom, libdav1d, libvmaf, libjxl, libjxl_cms, libjxl_threads, libhwy, libbrotli*, liblcms2 — 12 libraries) into `Contents/Frameworks`, rewrite install names to `@rpath`/`@loader_path`, and fail if any absolute non-system reference remains.
4. Signs inside-out (dylibs → executable → app bundle). Default is ad-hoc (`-`); set `CODESIGN_IDENTITY` to a Developer ID Application identity for distribution with hardened runtime and timestamps.
5. Builds the DMG and ZIP. With a real identity and `NOTARY_PROFILE` set, it notarizes and staples the app and DMG.
6. Verifies with `codesign --verify --deep --strict` and prints sizes plus the DMG SHA-256.

Script options: `--debug`, `--skip-build`, `--no-dmg`, `--no-zip`, `--identity <id>`, `--output <dir>`. Environment: `CODESIGN_IDENTITY`, `NOTARY_PROFILE`, `BUILD_NUMBER`, `OUT_DIR`.

The app icon is generated from `rust/packaging/AppIcon.svg` with `scripts/make-icon.sh` (`rsvg-convert` + `iconutil`); `AppIcon.icns` is checked in and rebuilt when the SVG is newer.

### GitHub Actions

`.github/workflows/macos-release.yml` runs on pushes to `main`, pull requests, manual dispatch, and `v*` tags:

- **test** — installs Homebrew codec dependencies, caches Rust, and runs `cargo test --workspace --locked`.
- **build** — matrix across `macos-15` (arm64) and `macos-15-intel` (x86_64), runs `rust/scripts/package-macos.sh`, and uploads the `.dmg` and `.zip` artifacts.
- **release** — on `v*` tags, downloads both architectures’ artifacts and creates or updates the GitHub Release.
- **optional signing/notarization** — if repository secrets `MACOS_CERTIFICATE_BASE64`, `MACOS_CERTIFICATE_PASSWORD`, and `MACOS_KEYCHAIN_PASSWORD` are set, CI imports a Developer ID Application certificate and signs. Adding `MACOS_NOTARY_APPLE_ID`, `MACOS_NOTARY_TEAM_ID`, and `MACOS_NOTARY_PASSWORD` also notarizes and staples. Without secrets, the pipeline still produces working ad-hoc-signed builds.

## Repository layout

```text
.
├── README.md
├── .gitignore
├── .github/
│   └── workflows/
│       └── macos-release.yml      CI: tests, arm64 + x86_64 builds, artifacts, tagged releases
└── rust/
    ├── Cargo.toml                 workspace root + `squeeze` app package
    ├── Cargo.lock
    ├── src/
    │   ├── main.rs                binary entry: CLI when given arguments, else GUI
    │   ├── lib.rs                 exposes app, cli, number_field, theme
    │   ├── app.rs                 state, events, workers, canvas/filmstrip/properties views, overlays
    │   ├── cli.rs                 headless converter: arg parser, help text, batch jobs, JSON output
    │   ├── number_field.rs        numeric text field with select-on-focus and commit events
    │   └── theme.rs               dark creative-studio palette
    ├── codec/
    │   ├── Cargo.toml             `squeeze-codec` library crate
    │   ├── build.rs               pkg-config + C shim build
    │   ├── csrc/codecs.c          libavif / libjxl encode+decode bridge
    │   └── src/lib.rs             formats, geometry planner, resize, encode/decode, fallback, filenames
    ├── packaging/
    │   ├── Info.plist             app bundle metadata + image document types
    │   ├── AppIcon.svg            icon source
    │   └── AppIcon.icns           generated icon
    ├── scripts/
    │   ├── package-macos.sh       builds Squeeze.app + DMG + ZIP (bundles dylibs, signs, optional notarize)
    │   ├── bundle-dylibs.py       copies/rewrites non-system dylibs into Contents/Frameworks
    │   └── make-icon.sh           SVG → .icns
    └── dist/                      local build output (git-ignored)
```

### Architecture notes

- **UI state:** `SqueezeApp` in `src/app.rs` owns all state. Rendering uses GPUI elements; canvas previews are decoded asynchronously on background threads into memory-cached PNG frames keyed by `(item, original?, result version)`, so changed results never show stale pixels.
- **Canvas math:** a GPUI `canvas` element records stage and image-box bounds each frame for Fit zoom, centred scrolling, and split-divider dragging.
- **Sliders:** quality sliders paint their own track/thumb and record inner-track bounds; pointer drags update settings live, and linked `NumberField` inputs stay in sync both ways.
- **Codecs:** `squeeze-codec` handles input sniffing/decoding (`image`), staged Lanczos3 resizing (`fast_image_resize`), JPEG (`jpeg-encoder`), WebP (`webp` crate / libwebp), PNG (`oxipng`/`image`), and AVIF/JPEG XL through the C shim + libavif/libjxl. Every result is signature-checked and measured from its actual encoded bytes.

## Credits & licenses

- **Rust crates:** `gpui` / `gpui_platform` (Zed Industries), `image`, `fast_image_resize`, `jpeg-encoder`, `webp`, `oxipng`, `zip`, `rfd`, `arboard`, `async-channel`, `bytemuck`, `anyhow`, `url`.
- **System codec libraries (Homebrew):** `libavif` (BSD-2-Clause; libaom BSD-2-Clause + patent license, libdav1d BSD, libvmaf BSD), `libjxl` (BSD-3-Clause) plus its dependencies (highway, brotli, lcms2, and related libs). These are copied into the app bundle by the packaging script; review their licenses before redistribution.
- App icon is original artwork for this project (`rust/packaging/AppIcon.svg`).
- Squeeze's own source is provided as-is for you to use and adapt.
