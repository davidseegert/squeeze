# Squeeze — Image Studio

A native **macOS batch image compressor** built with Rust and [GPUI](https://gpui.rs) (Zed's GPU-accelerated UI framework). It has a dark, Photoshop-style studio layout: a large canvas in the middle, a properties panel on the right, and a filmstrip of imported images along the bottom. Everything runs locally on the Mac — nothing is uploaded.

> Note: the earlier single-file web version has been removed. Squeeze is now a Rust + GPUI desktop app (with a headless CLI mode), packaged as a macOS `.app` with a DMG/ZIP build pipeline.

---

## The studio

- **Canvas (centre)** — shows the selected image big and clear.
  - **View switch:** `Original`, `Split`, or `Compressed`.
  - **Split wipe:** the left side shows the original and the right side shows the compressed result. Drag the centre divider (the thin line with the pill handle) to move the split across the image.
  - Opens at **100%** (one image pixel per screen pixel), centred; use **Fit** to fit the stage, **− / +** to zoom, and drag to pan when zoomed. Hold **Space** to peek at the original and release to return.
  - Fixed corner labels (`ORIGINAL` / `COMPRESSED` / format + dimensions) stay visible even when the picture is cropped at 100%.
  - The canvas toolbar shows the file name, format/mode chip, **original → new dimensions** (highlighted in lime when resizing changed them), real output size, delta vs. original, and a **Download** button for the current image.
- **Filmstrip (bottom)** — every imported image as a file thumbnail so you can switch between them like a slideshow:
  - Click any thumbnail (or press **← / →**) to make it the active canvas image. The active card gets a blue outline.
  - Each card shows the thumbnail, a status dot (ready / updating / error / reading), the file name, the real output size and delta, and its resolution. When resizing changes a file's resolution, its card shows **`1600×1067 → 800×534 px`** with the new resolution highlighted in lime — using the planned output size while the encode runs, then the actual encoded size.
  - Each card has a small `×` to remove it; the left of the strip has the image count and **Clear**; an **Add images** tile sits at the end.
- **Properties panel (right)** — all compression settings:
  - **Mode:** Lossy or Lossless.
  - **Output format:** Auto (→ WebP), WebP, AVIF, JPEG XL, PNG, JPEG (unavailable formats are dimmed in each mode).
  - **Per-format settings**, including a real **quality slider with a linked numeric text input** for WebP quality, WebP alpha quality (under Transparency details), JPEG quality, AVIF quality, and JPEG XL quality. Drag the slider or type an exact value: valid numbers apply immediately to both controls; out-of-range values are flagged and clamped/restored on Enter or when focus leaves the field.
  - Effort/method/speed/optimisation levels, chroma subsampling, progressive toggles, JPEG XL effort, AVIF speed, WebP alpha quality, PNG hidden-RGB optimisation.
  - **Resize for the whole batch:** Percent or fixed Width / Height with Crop, Contain or Skew, and *Don’t enlarge*.
  - **Output:** JPEG matte swatches, *Keep original if output is larger*, and a link to the built-in field guide.
  - **Reset** returns settings to defaults.
- **Top bar** — brand, live recipe pill (`Auto → WebP · Lossy`), status (`3 images · Up to date` / `Encoding 1 / 3…`), and actions: **Add images**, **Paste**, **Compare formats**, **Guide**, **Download .zip**, **Save all to folders**.
- **Compare formats** — opens a floating panel over the canvas with real encoded totals for every compatible format using the current geometry, bars, deltas, a `BEST` marker and one-click **Use** buttons. It can run while you keep working.
- **Drag & drop / paste** — drop image files anywhere, pick them with the native file dialog, or paste an image (`⌘V`).
- **Transparency handling** — JPEG warnings with a selectable matte, lossy WebP alpha-quality warning, PNG hidden-RGB warning; “Alpha flattened” / “Original kept” chips.
- **Field guide** — explains formats, browser support, what lossless does and doesn't mean, settings, the canvas/split view, direct-save rules and credits (`? Guide`).

### Full-screen development checks

The canvas replaces what used to be a separate preview modal: you review quality directly in the workspace at 100%, in Split view, or flipping to Original. The **Download** button above the canvas saves the current result (or the kept original) through a standard save dialog; **Download .zip** saves the whole batch with `-min` names.

### Desktop-only: Save all to folders

**Save all to folders** writes every current result directly beside its source image, with no per-file dialog:

- **Same-format result** (e.g. a JPEG output from `photo.jpg`, including `.jpeg`/`.JPG` aliases) targets the original path and therefore **replaces the original file**. This is never silent: collisions open a warning dialog naming how many files will be replaced in place (“This cannot be undone”), with Cancel and Overwrite buttons.
- **Different-extension result** (e.g. `photo.jpg → photo.webp`) is written next to the original as `photo.webp` without a dialog — **unless a file with that target name already exists**, in which case the same warning dialog appears.
- **Kept-original** files (result says “Original kept”) are skipped — the original is left untouched.
- **Pasted images** have no source folder, so they go to `~/Downloads` (or `~/Squeeze` if there is no Downloads folder).
- Two inputs that would map to the same target are de-duplicated with `-2`, `-3`, etc. Cancel leaves every file untouched.

### Lossless in this build

Lossless mode adds no compression loss after the image is decoded to 8-bit sRGB RGBA. It is not a byte-for-byte copy: EXIF/XMP/ICC metadata is stripped, EXIF orientation is applied, bit depth/wide gamut/HDR are normalised, animation is not preserved, and semi-transparent pixels pass through premultiplied intermediates where lossless WebP/AVIF can differ by ±1/255. Verified by tests: PNG, WebP and JPEG XL lossless are bit-exact on synthetic content; lossless AVIF (YUV 4:4:4, quality 100) can differ by ±1/255 due to RGB→YUV rounding. JPEG has no alpha channel and flattens transparent images onto the matte colour.

### Command-line interface (headless)

Squeeze also has a full headless CLI mode for scripts and agents. Running the binary with **no arguments** (or with `--gui`) opens the desktop studio; any other arguments run the converter without opening a window:

```bash
# Inside rust/
cargo run -- convert photo.png --format jxl --quality 80 -o photo.jxl

# Or use the built binary / release app executable directly:
./target/release/squeeze convert photo.png -o photo.jxl -f jxl -q 80 --jxl-effort 8
dist/Squeeze.app/Contents/MacOS/Squeeze convert shots/ -f webp -q 75 --resize-percent 50 -o out/
```

- `squeeze --help` / `squeeze convert --help` prints the complete reference: every format, quality scale, encoder option, resize mode, output naming rule, exit code and examples.
- Supports `webp`, `avif`, `jxl` (aliases `jpeg-xl`, `jpegxl`), `jpeg` (`jpg`), `png`, and `auto` (→ WebP), in `lossy` or `lossless` mode where the format allows it.
- Covers all studio settings: `-q/--quality`, `--webp-method`, `--webp-alpha-quality`, `--jpeg-subsampling`, `--jpeg-progressive`/`--jpeg-baseline`, `--avif-speed`, `--avif-subsampling`, `--jxl-effort`, `--jxl-lossless-effort`, `--jxl-progressive`, `--png-level`, `--png-interlace`, `--png-optimise-alpha`, `--matte`, `--resize-percent`, `--width`/`--height`, `--fit crop|contain|skew`, `--no-enlarge`, and `-j/--jobs` for parallel batches.
- Inputs are files or directories (`--recursive` to descend); format is sniffed from bytes. Output defaults to `<name>-min.<ext>` beside the source, or `-o PATH` for an exact file (single input) / output directory (multi-input or directory input). Existing files are refused unless `--overwrite`.
- `--keep-original` skips writing when the encoded result would not be smaller (and no resize/alpha flattening happened). `--json` emits a machine-readable array of per-file results (including errors) on stdout; `--quiet` suppresses human-readable success lines.
- Exit codes: `0` all succeeded, `1` one or more files failed, `2` invalid usage.

---

## Requirements & running

Tested on macOS 27 (arm64) with Rust **1.100.1** (`edition = "2024"`).

- Xcode Command Line Tools (for `codesign`, `iconutil`, `hdiutil`, `python3`).
- Homebrew `pkg-config`, `libavif` and `jpeg-xl` (libjxl + libjxl_threads):
  ```bash
  brew install pkg-config libavif jpeg-xl
  ```
- Rust stable (`rustup update stable` if your toolchain is older; GPUI 0.3 macros need recently stabilised APIs).

```bash
cd rust
cargo run                              # build and launch the studio
cargo test -p squeeze-codec --lib      # codec + geometry tests (10 tests)
```

The GPUI platform is built with `runtime_shaders` (no optional Metal Toolchain required; shaders compile at runtime) and `font-kit` for system fonts. Default window is 1380×900 (minimum 1080×700).

---

## macOS app bundle & build pipeline

`rust/scripts/package-macos.sh` builds a distributable macOS app:

```bash
cd rust
bash scripts/package-macos.sh
```

Outputs (under `rust/dist/`, or `--output <dir>`):

```
Squeeze.app                    self-contained app bundle (Homebrew dylibs bundled in Contents/Frameworks)
Squeeze-0.1.0-arm64.dmg        compressed disk image with an /Applications shortcut
Squeeze-0.1.0-arm64.zip        zip of the app bundle
```

What the script does:

1. `cargo build --release --locked` (release profile: thin LTO, 4 codegen units, stripped symbols).
2. Creates `Squeeze.app/Contents/{MacOS,Resources,Frameworks}` with `Info.plist` (bundle id `com.squeeze.imagecompressor`, minimum macOS 13, category graphics-design) and `AppIcon.icns`.
3. Runs `scripts/bundle-dylibs.py`: walks the executable's dependency graph, copies every non-system dylib (libavif, libaom, libdav1d, libvmaf, libjxl, libjxl_cms, libjxl_threads, libhwy, libbrotli*, liblcms2 — 12 libraries, ≈9.4 MB) into `Contents/Frameworks`, rewrites the executable to load them via `@rpath/...` with an `@executable_path/../Frameworks` rpath, rewrites library references to `@loader_path/...`, and fails the build if any absolute non-system reference remains.
4. Signs inside-out (each dylib → main executable → app bundle). Default identity is **ad-hoc** (`-`), which launches locally. Set `CODESIGN_IDENTITY` to a Developer ID Application identity for distribution; the script then adds the hardened runtime and timestamps.
5. Builds the DMG (`hdiutil`) and ZIP (`ditto`). With a real identity and `NOTARY_PROFILE` set (a `xcrun notarytool store-credentials` profile), it notarizes and staples the app and DMG.
6. Verifies with `codesign --verify --deep --strict` and prints sizes plus the DMG SHA-256.

Script options: `--debug`, `--skip-build`, `--no-dmg`, `--no-zip`, `--identity <id>`, `--output <dir>`; environment: `CODESIGN_IDENTITY`, `NOTARY_PROFILE`, `BUILD_NUMBER`, `OUT_DIR`.

The app icon is generated from the source artwork `rust/packaging/AppIcon.svg` with `scripts/make-icon.sh` (`rsvg-convert` + `iconutil`); `AppIcon.icns` is checked in and rebuilt automatically when the SVG is newer.

### Continuous integration (GitHub Actions)

`.github/workflows/macos-release.yml` runs tests and builds both architectures on every push to `main` and pull request, manually via **workflow_dispatch**, and on `v*` tags:

- **test job:** runs the full workspace test suite (`cargo test --workspace --locked`) on macOS with the Homebrew codec libraries installed.
- **build matrix:** `macos-15` (arm64) and `macos-15-intel` (x86_64); installs `pkg-config libavif jpeg-xl` via Homebrew, stable Rust and a Rust cache; runs `rust/scripts/package-macos.sh`; uploads the `.dmg` and `.zip` as workflow artifacts.
- **release job:** on `v*` tags it attaches both arch artifacts to a GitHub Release (creating or updating it).
- **optional signing/notarization:** if repository secrets `MACOS_CERTIFICATE_BASE64`, `MACOS_CERTIFICATE_PASSWORD` and `MACOS_KEYCHAIN_PASSWORD` are present, CI imports a Developer ID Application certificate and signs; adding `MACOS_NOTARY_APPLE_ID`, `MACOS_NOTARY_TEAM_ID` and `MACOS_NOTARY_PASSWORD` also stores notary credentials and submits/staples. Without secrets the pipeline still produces working ad-hoc signed builds.

> The repository is hosted at <https://github.com/davidseegert/squeeze>; the workflow runs on GitHub Actions for pushes to `main`, pull requests, and `v*` tags. The certificate/notarization branch requires repository secrets and could not be tested locally (no Developer ID certificate available).

### Verified build & test results

- `cargo test -p squeeze-codec --lib`: **10 passed** (geometry plans, lossy formats’ magic bytes + decode, lossless round trips, JPEG alpha flattening, contain/crop pixels, fallback, filenames/formatting).
- **Packaging (local, arm64, ad-hoc):** `dist/Squeeze.app` passes `codesign --verify --deep --strict`; its only non-system dependencies are `@rpath/...`; `DYLD_PRINT_LIBRARIES=1` shows all 12 codec libraries loading from `Squeeze.app/Contents/Frameworks` and zero from `/opt/homebrew`; the bundled app launches and stays running. Release bundle outputs: ~11 MB DMG, ~9 MB ZIP.
- **UI (offscreen GPUI `VisualTestAppContext` + screenshots, temporary test harness with hooks — not shipped):**
  - dark studio renders correctly at 1380×900, 1240×800 and minimum 1080×700; empty state, loaded batch, format comparison panel, field guide, JPEG alpha warning and overwrite warning dialog all verified visually;
  - drag & drop: simulated platform file-drop events (`Entered` → `Pending` → `Submit`) over the top bar, properties panel, filmstrip and canvas add files to the batch; the drop is handled by the drag overlay itself (an earlier version's overlay swallowed the drop);
  - real pointer events: clicked `Split` / `Compressed` toolbar buttons and filmstrip cards; dragged the WebP quality slider (80 → 62, linked field shows `62`); focused the linked field and typed `15`, then `150` (flagged, not applied) and Enter (clamped to `100`); dragged the split divider from 0.500 to 0.700; panned at 100% by (+55, +35) px; clicked nothing else needed for the batch;
  - keyboard: `←` / `→` switch filmstrip images; holding `Space` peeks at the original and releasing returns to compressed;
  - resize width 800 verified: toolbar shows `1200×800 → 800×533 px`, each filmstrip card shows old → new resolution with new dims highlighted;
  - kept-original fallback (lossless + keep original, no resize) disables Split and shows the kept-original state;
  - remove active selects a neighbour and evicts its preview cache; Clear returns to the empty state;
  - direct-save flows: different-extension WebP saves beside originals untouched; JPEG same-format collision opens the overwrite dialog, Cancel leaves originals untouched, Confirm replaces `photo.jpg` with a valid recompressed JPEG; pre-existing different-extension target also warns; kept-original items are skipped by the save plan; ZIP export passes `unzip -t`.
- **Live window:** the debug binary and the bundled release app both launched and stayed alive with no console errors. Automated clicking in the real on-screen window was not possible in this environment (no screen-recording permission and AppleScript/System Events hung), so interaction verification used GPUI's offscreen visual-test renderer and event simulation instead.

---

## Repository layout

```
.
├── README.md
├── .gitignore
├── .github/
│   └── workflows/
│       └── macos-release.yml      CI: arm64 + x86_64 builds, artifacts, tagged releases, optional signing
└── rust/
    ├── Cargo.toml                 workspace root + `squeeze` app package, release profile
    ├── Cargo.lock
    ├── src/
    │   ├── main.rs                binary entry: CLI when given arguments, else GUI
    │   ├── lib.rs                 exposes app, cli, number_field, theme
    │   ├── app.rs                 state, events, workers, canvas/filmstrip/properties views, overlays
    │   ├── cli.rs                 headless converter: arg parser, help text, batch jobs, JSON output
    │   ├── number_field.rs        numeric text field with select-on-focus, Enter/Esc commit events
    │   └── theme.rs               dark creative-studio palette
    ├── codec/
    │   ├── Cargo.toml             `squeeze-codec` library crate
    │   ├── build.rs               pkg-config + C shim
    │   ├── csrc/codecs.c          libavif / libjxl encode+decode bridge
    │   └── src/lib.rs             formats, geometry planner, resize, encode/decode, fallback, filenames
    ├── packaging/
    │   ├── Info.plist             app bundle metadata
    │   ├── AppIcon.svg            icon source
    │   └── AppIcon.icns           generated icon
    ├── scripts/
    │   ├── package-macos.sh       builds Squeeze.app + DMG + ZIP (bundles dylibs, signs, optional notarize)
    │   ├── bundle-dylibs.py       copies/rewrites non-system dylibs into Contents/Frameworks
    │   └── make-icon.sh           SVG → .icns
    └── dist/                      build output (git-ignored): Squeeze.app, DMG, ZIP
```

### Architecture notes

- **UI:** `SqueezeApp` in `src/app.rs` owns all state. Rendering uses GPUI elements; the canvas previews are decoded asynchronously on background threads into memory-cached PNG frames keyed by `(item, original?, result version)`, so changed results never show stale pixels. A `canvas` element records the stage and image-box bounds each frame for Fit zoom, centred scrolling and split-divider drag math.
- **Sliders:** quality sliders paint their own track/thumb and record their inner-track bounds with a GPUI `canvas`; pointer drags update the setting live via a window-wide mouse-move listener on the root. The linked `NumberField` is kept in sync both ways.
- **Codec crate:** pure logic in `squeeze-codec` — input sniffing/decoding (`image`), staged Lanczos3 resizing (`fast_image_resize`), JPEG (`jpeg-encoder`), WebP (`webp` crate, bundled libwebp), PNG (`oxipng`/`image`), AVIF and JPEG XL through the C shim + Homebrew libavif/libjxl. Every result is signature-checked and measured from the real encoded bytes.

## Credits & licenses

- **Rust crates:** `gpui` / `gpui_platform` (Zed Industries), `image`, `fast_image_resize`, `jpeg-encoder`, `webp`, `oxipng`, `zip`, `rfd`, `arboard`, `async-channel`, `bytemuck`, `anyhow`.
- **System codec libraries (Homebrew):** `libavif` (BSD-2-Clause; libaom BSD-2-Clause + patent license, libdav1d BSD, libvmaf BSD), `libjxl` (BSD-3-Clause) plus its dependencies (highway, brotli, lcms2, highway-related libs) as pulled in by Homebrew. These are copied into the app bundle by the packaging script; review their licenses before redistribution.
- App icon is original artwork for this project (`packaging/AppIcon.svg`).
- Squeeze's own source is provided as-is for you to use and adapt.
