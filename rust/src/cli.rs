//! Headless command-line interface for Squeeze.
//!
//! Running `squeeze` with no arguments (or with `--gui`) launches the desktop
//! studio. Any other invocation runs the command-line converter, which shares
//! the exact same codec, geometry, fallback and naming logic as the UI.
//!
//! The parser is hand-written so the CLI adds no extra dependencies.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use squeeze_codec::{
    AvifSubsample, FitMode, Format, JpegSubsample, MAX_INPUT_DIM, Mode, ResizeMode, Settings,
    SourceImage, delta_percent, encode_source, format_bytes, format_delta, load_source,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const CLI_HELP: &str = r#"Squeeze — batch image compressor and format converter

USAGE
  squeeze [convert] [OPTIONS] <INPUT>...
  squeeze --help
  squeeze convert --help
  squeeze --version
  squeeze                              Launch the desktop studio (same as --gui)

DESCRIPTION
  With no arguments, squeeze opens the native studio window. With arguments it
  runs headlessly on the command line: it decodes each input image, applies the
  requested resize/format/quality recipe and writes the encoded result.

  Inputs may be image files of any supported input format (PNG, JPEG, WebP,
  AVIF, JPEG XL, GIF, BMP, TIFF, ICO, QOI, PNM, TGA). Input format is sniffed
  from the file bytes, not the extension. Directories are expanded to the
  supported image files directly inside them (use --recursive to descend).
  GIF/APNG/animated inputs are processed as their first frame; metadata is
  stripped and EXIF orientation is applied.

  OUTPUT RULES
    * Without -o, each result is written beside its source as
      <name>-min.<format-ext> (for example photo.png -> photo-min.jxl).
    * For a single file input, -o PATH is the exact output file path. If PATH
      is an existing directory or ends with '/', the file is written inside it
      as <name>.<format-ext>.
    * For multiple inputs or a directory input, -o DIR names an output
      directory (created if missing); files are written as <name>.<format-ext>.
      Duplicate names get -2, -3, ... suffixes.
    * Existing output files are refused unless --overwrite is given.
    * --keep-original: if the encoded result would not be smaller than the
      source and no resize or JPEG alpha flattening occurred, nothing is
      written and the original file is left untouched.

  Exit status: 0 all requested files succeeded; 1 one or more files failed;
  2 invalid command-line usage.

GENERAL OPTIONS
  -f, --format <FORMAT>       Output format. Default: auto (resolves to WebP).
                              Choices: auto, webp, avif, jxl, jpeg, png.
                              Aliases: jpg = jpeg; jpegxl / jpeg-xl = jxl.
  -m, --mode <MODE>           lossy (default) or lossless. JPEG is lossy only;
                              PNG is lossless only (the mode is chosen
                              automatically for those two formats). WebP, AVIF,
                              JPEG XL and Auto support both modes.
  -q, --quality <1-100>       Lossy quality for the selected format. Sets the
                              matching encoder's quality: JPEG default 80,
                              WebP default 80, JPEG XL default 80, AVIF default
                              55. AVIF uses a different scale: 50-65 is roughly
                              comparable to JPEG/WebP 80. Not valid for PNG or
                              lossless mode. Quality 100 is still lossy for
                              JPEG/WebP/AVIF/JXL; use --mode lossless for exact
                              pixels.
  -o, --output <PATH>         Output file or directory (see OUTPUT RULES).
      --overwrite, --force    Replace existing output files.
      --keep-original         Leave sources untouched and skip writing when the
                              encoded output is not smaller (see above).
      --matte <#RRGGBB>       Flatten colour for JPEG alpha and Contain padding
                              (default #FFFFFF).
      --recursive             Descend into subdirectories for directory inputs.
  -j, --jobs <N>              Number of parallel input files to process,
                              1-64 (default 1). Encoders may also use internal
                              threads (AVIF up to 4).
      --json                  Print a machine-readable JSON array of results to
                              stdout instead of human-readable lines. Errors are
                              included as objects with "ok": false and "error".
      --quiet                 Suppress human-readable success lines and summary
                              (errors still go to stderr). Ignored with --json.
  -h, --help                  Show this help and exit.
  -V, --version               Show version and exit.

RESIZE OPTIONS
  All resize options are optional; by default images keep their dimensions.
      --resize-percent <N>    Scale every image by N percent (0 < N <= 1000).
                              Alias: --percent. Cannot combine with --width or
                              --height.
      --width <PX>            Resize to this width in pixels (1-16000). Leave
                              --height unset to preserve aspect ratio, or set
                              both sides and choose --fit.
      --height <PX>           Resize to this height in pixels (1-16000).
      --fit <MODE>            How to handle a two-sided box: crop (default;
                              fill box and centre-crop overflow), contain (fit
                              inside and pad), or skew (stretch to exact box).
      --no-enlarge            Never scale an image larger than its source.

WEBP OPTIONS (--format webp, or auto)
      --webp-method <0-6>     Encoder effort, 0 fastest .. 6 smallest
                              (default 4).
      --webp-alpha-quality <0-100>
                              Lossy WebP alpha quality, 0-100 (default 100 =
                              lossless alpha). Only valid in lossy mode.

JPEG OPTIONS (--format jpeg)
      --jpeg-subsampling <auto|444|420>
                              Chroma subsampling: auto (default; 4:4:4 at
                              quality >= 95, otherwise 4:2:0), 444 (4:4:4 best
                              colour) or 420 (4:2:0 smallest). Also accepts
                              4:4:4 and 4:2:0.
      --jpeg-progressive      Use progressive JPEG (default).
      --jpeg-baseline         Use baseline (non-progressive) JPEG.

AVIF OPTIONS (--format avif)
      --avif-speed <0-10>     Encoder speed, 0 slowest/smallest .. 10 fastest
                              (default 8; 6-8 is a good everyday range).
      --avif-subsampling <420|422|444>
                              Lossy chroma subsampling: 420 (default, smallest),
                              422 (balanced) or 444 (best text/colour). Also
                              accepts 4:2:0, 4:2:2, 4:4:4. Not used in lossless
                              mode (lossless is always 4:4:4).
      Lossless AVIF runs at quality 100 / 4:4:4; pixels can differ by at most
      +/-1/255 from RGB->YUV rounding, and files are often larger than PNG or
      JPEG XL.

JPEG XL OPTIONS (--format jxl)
  -q, --quality <1-100>       Lossy quality (default 80); converted internally
                              to a JPEG XL distance.
      --jxl-effort <6-9>      Lossy effort, 6 fastest .. 9 slowest/smallest
                              (default 6).
      --jxl-progressive       Progressive lossy JPEG XL (off by default; adds
                              about 2-13% to size).
      --jxl-lossless-effort <2-9>
                              Lossless effort, 2 fastest .. 9 slowest/smallest
                              (default 6). Only valid in lossless mode.
      Lossless JPEG XL (--mode lossless) is pixel-exact.

PNG OPTIONS (--format png, always lossless)
      --png-level <1-4>       OxiPNG optimisation level, 1 fastest .. 4
                              slowest/smallest (default 2).
      --png-interlace         Adam7 interlacing (usually larger).
      --png-optimise-alpha    Rewrite invisible RGB of fully transparent pixels
                              to compress better. Alias: --png-optimize-alpha.

EXAMPLES
  Convert a PNG to JPEG XL at quality 80 beside the source (photo-min.jxl):
    squeeze convert photo.png --format jxl --quality 80

  Convert PNG to JPEG XL to an explicit path with higher effort:
    squeeze convert input.png -o output.jxl -f jxl -q 80 --jxl-effort 8

  Batch convert every PNG in a folder to WebP at quality 75, half size:
    squeeze convert shots/ --format webp --quality 75 --resize-percent 50 -o webp-out/

  Convert to lossless JPEG XL with effort 8:
    squeeze convert scan.png -f jxl -m lossless --jxl-lossless-effort 8 -o scan.jxl

  Convert to AVIF with custom quality, speed and 4:4:4 colour:
    squeeze convert hero.png -f avif -q 60 --avif-speed 6 --avif-subsampling 444 -o hero.avif

  Optimise a PNG losslessly at the slowest level:
    squeeze convert icon.png -f png --png-level 4 -o icon-min.png

  Convert a JPEG to WebP, but only write it if it actually gets smaller:
    squeeze convert photo.jpg -f webp -q 80 --keep-original -o photo.webp

  Resize to a 1200x800 box with centre-crop, then encode to WebP:
    squeeze convert wide.png -f webp --width 1200 --height 800 --fit crop -o wide.webp

  Machine-readable batch result (JSON) with 4 workers:
    squeeze convert *.png -f jxl -q 80 -o out/ --json --jobs 4
"#;

#[derive(Clone, Debug)]
struct OutputSpec {
    path: PathBuf,
    dir_hint: bool,
}

#[derive(Clone, Debug)]
struct ConvertArgs {
    settings: Settings,
    output: Option<OutputSpec>,
    overwrite: bool,
    jobs: usize,
    recursive: bool,
    json: bool,
    quiet: bool,
    inputs: Vec<String>,
}

#[derive(Clone, Debug)]
struct Job {
    input: PathBuf,
    output: PathBuf,
}

#[derive(Clone, Debug)]
enum ExpandedInput {
    File(PathBuf),
    Error { input: String, message: String },
}

#[derive(Clone, Debug, Default)]
struct Outcome {
    input: String,
    output: Option<String>,
    ok: bool,
    error: Option<String>,
    target_format: Option<String>,
    actual_format: Option<String>,
    mode: Option<String>,
    config: Option<String>,
    source_bytes: u64,
    output_bytes: u64,
    source_width: u32,
    source_height: u32,
    output_width: u32,
    output_height: u32,
    delta_percent: i64,
    kept_original: bool,
}

impl Outcome {
    fn error(input: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            input: input.into(),
            ok: false,
            error: Some(message.into()),
            ..Self::default()
        }
    }
}

enum Command {
    Help,
    Version,
    Convert(ConvertArgs),
}

/// Entry point used by `main`. Returns `None` when the GUI should launch,
/// otherwise `Some(exit_code)` for a completed CLI invocation.
pub fn maybe_run(args: Vec<String>) -> Option<i32> {
    if args.is_empty() {
        return None;
    }
    // LaunchServices can append a process serial number flag when opening the
    // app bundle from Finder; treat that like a no-argument GUI launch.
    if args.iter().all(|a| a.starts_with("-psn_")) {
        return None;
    }
    if args.len() == 1 && args[0] == "--gui" {
        return None;
    }
    Some(run_cli(&args))
}

/// Run the CLI with already-split arguments (without program name).
pub fn run_cli(args: &[String]) -> i32 {
    match parse_command(args) {
        Ok(Command::Help) => {
            print!("{CLI_HELP}");
            0
        }
        Ok(Command::Version) => {
            println!("squeeze {VERSION}");
            0
        }
        Ok(Command::Convert(convert)) => run_convert(convert),
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("Run 'squeeze convert --help' for usage.");
            2
        }
    }
}

fn parse_command(args: &[String]) -> Result<Command, String> {
    if args.is_empty() {
        return Ok(Command::Help);
    }
    let mut slice = args;
    if let Some(first) = slice.first() {
        match first.as_str() {
            "-h" | "--help" | "help" => {
                if first == "help" && slice.get(1).map(String::as_str) == Some("convert") {
                    return Ok(Command::Help);
                }
                return Ok(Command::Help);
            }
            "-V" | "--version" | "version" => return Ok(Command::Version),
            "convert" => slice = &slice[1..],
            _ => {}
        }
    }
    let mut parsed = match parse_convert(slice) {
        Ok(parsed) => parsed,
        Err(err) if err == "__HELP__" => return Ok(Command::Help),
        Err(err) => return Err(err),
    };
    // `squeeze convert` with no inputs is a usage error.
    if parsed.inputs.is_empty() {
        return Err("no input files specified".into());
    }
    finalize(&mut parsed)?;
    Ok(Command::Convert(ConvertArgs {
        settings: parsed.settings,
        output: parsed.output,
        overwrite: parsed.overwrite,
        jobs: parsed.jobs,
        recursive: parsed.recursive,
        json: parsed.json,
        quiet: parsed.quiet,
        inputs: parsed.inputs,
    }))
}

struct RawOptions {
    settings: Settings,
    output: Option<OutputSpec>,
    overwrite: bool,
    jobs: usize,
    recursive: bool,
    json: bool,
    quiet: bool,
    inputs: Vec<String>,
    format_explicit: bool,
    mode_explicit: bool,
    quality: Option<u8>,
    resize_percent: Option<f64>,
    width_set: bool,
    height_set: bool,
    set: HashSet<&'static str>,
}

impl RawOptions {
    fn new() -> Self {
        Self {
            settings: Settings::default(),
            output: None,
            overwrite: false,
            jobs: 1,
            recursive: false,
            json: false,
            quiet: false,
            inputs: Vec::new(),
            format_explicit: false,
            mode_explicit: false,
            quality: None,
            resize_percent: None,
            width_set: false,
            height_set: false,
            set: HashSet::new(),
        }
    }
}

fn parse_convert(args: &[String]) -> Result<RawOptions, String> {
    let mut raw = RawOptions::new();
    let mut idx = 0usize;
    let mut end_of_options = false;

    while idx < args.len() {
        let arg = args[idx].clone();
        if end_of_options {
            raw.inputs.push(arg);
            idx += 1;
            continue;
        }
        if arg == "--" {
            end_of_options = true;
            idx += 1;
            continue;
        }
        if arg == "-h" || arg == "--help" {
            return Err("__HELP__".into());
        }
        if !arg.starts_with('-') || arg == "-" {
            raw.inputs.push(arg);
            idx += 1;
            continue;
        }

        // Split `--name=value` / `-q=80` into name and inline value.
        let (name, inline): (String, Option<String>) = match arg.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (arg.clone(), None),
        };

        let take_value = |idx: &mut usize,
                          name: &str,
                          inline: Option<String>|
         -> Result<String, String> {
            if let Some(v) = inline {
                if v.is_empty() {
                    return Err(format!("option {name} requires a value"));
                }
                return Ok(v);
            }
            if *idx + 1 >= args.len() {
                return Err(format!("option {name} requires a value"));
            }
            *idx += 1;
            Ok(args[*idx].clone())
        };

        let no_value = |name: &str, inline: &Option<String>| -> Result<(), String> {
            if inline.is_some() {
                return Err(format!("option {name} does not take a value"));
            }
            Ok(())
        };

        match name.as_str() {
            "-h" | "--help" => return Err("__HELP__".into()),
            "-f" | "--format" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.format = parse_format(&v)?;
                raw.format_explicit = true;
                raw.set.insert("format");
            }
            "-m" | "--mode" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.mode = parse_mode(&v)?;
                raw.mode_explicit = true;
                raw.set.insert("mode");
            }
            "-q" | "--quality" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.quality = Some(parse_u8(&v, &name, 1, 100)?);
                raw.set.insert("quality");
            }
            "-o" | "--output" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.output = Some(OutputSpec {
                    dir_hint: v.ends_with('/') || v.ends_with(std::path::MAIN_SEPARATOR),
                    path: PathBuf::from(v),
                });
            }
            "--overwrite" | "--force" => {
                no_value(&name, &inline)?;
                raw.overwrite = true;
            }
            "--keep-original" => {
                no_value(&name, &inline)?;
                raw.settings.keep_original = true;
            }
            "--recursive" => {
                no_value(&name, &inline)?;
                raw.recursive = true;
            }
            "--json" => {
                no_value(&name, &inline)?;
                raw.json = true;
            }
            "--quiet" => {
                no_value(&name, &inline)?;
                raw.quiet = true;
            }
            "--matte" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.matte = parse_matte(&v)?;
                raw.set.insert("matte");
            }
            "-j" | "--jobs" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.jobs = parse_u32(&v, &name, 1, 64)? as usize;
            }
            "--resize-percent" | "--percent" => {
                let v = take_value(&mut idx, &name, inline)?;
                let pct: f64 = v
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid value '{v}' for {name}: expected a number"))?;
                if !pct.is_finite() || pct <= 0.0 || pct > 1000.0 {
                    return Err(format!(
                        "invalid value '{v}' for {name}: percentage must be greater than 0 and at most 1000"
                    ));
                }
                raw.resize_percent = Some(pct);
                raw.set.insert("resize-percent");
            }
            "--width" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.width = Some(parse_u32(&v, &name, 1, MAX_INPUT_DIM)?);
                raw.width_set = true;
                raw.set.insert("width");
            }
            "--height" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.height = Some(parse_u32(&v, &name, 1, MAX_INPUT_DIM)?);
                raw.height_set = true;
                raw.set.insert("height");
            }
            "--fit" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.fit = parse_fit(&v)?;
                raw.set.insert("fit");
            }
            "--no-enlarge" => {
                no_value(&name, &inline)?;
                raw.settings.no_enlarge = true;
            }
            "--webp-method" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.webp_method = parse_u8(&v, &name, 0, 6)?;
                raw.set.insert("webp-method");
            }
            "--webp-alpha-quality" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.webp_alpha_quality = parse_u8(&v, &name, 0, 100)?;
                raw.set.insert("webp-alpha-quality");
            }
            "--jpeg-subsampling" | "--jpeg-subsample" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.jpeg_subsample = parse_jpeg_subsample(&v)?;
                raw.set.insert("jpeg-subsampling");
            }
            "--jpeg-progressive" => {
                no_value(&name, &inline)?;
                raw.settings.jpeg_progressive = true;
                raw.set.insert("jpeg-progressive");
            }
            "--jpeg-baseline" => {
                no_value(&name, &inline)?;
                raw.settings.jpeg_progressive = false;
                raw.set.insert("jpeg-progressive");
            }
            "--avif-speed" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.avif_speed = parse_u8(&v, &name, 0, 10)?;
                raw.set.insert("avif-speed");
            }
            "--avif-subsampling" | "--avif-subsample" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.avif_subsample = parse_avif_subsample(&v)?;
                raw.set.insert("avif-subsampling");
            }
            "--jxl-effort" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.jxl_effort = parse_u8(&v, &name, 6, 9)?;
                raw.set.insert("jxl-effort");
            }
            "--jxl-lossless-effort" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.jxl_exact_effort = parse_u8(&v, &name, 2, 9)?;
                raw.set.insert("jxl-lossless-effort");
            }
            "--jxl-progressive" => {
                no_value(&name, &inline)?;
                raw.settings.jxl_progressive = true;
                raw.set.insert("jxl-progressive");
            }
            "--png-level" => {
                let v = take_value(&mut idx, &name, inline)?;
                raw.settings.png_level = parse_u8(&v, &name, 1, 4)?;
                raw.set.insert("png-level");
            }
            "--png-interlace" => {
                no_value(&name, &inline)?;
                raw.settings.png_interlace = true;
                raw.set.insert("png-interlace");
            }
            "--png-optimise-alpha" | "--png-optimize-alpha" => {
                no_value(&name, &inline)?;
                raw.settings.png_optimise_alpha = true;
                raw.set.insert("png-optimise-alpha");
            }
            other => {
                return Err(format!("unknown option '{other}'"));
            }
        }
        idx += 1;
    }

    Ok(raw)
}

fn finalize(raw: &mut RawOptions) -> Result<(), String> {
    // Resize mode selection.
    if raw.resize_percent.is_some() && (raw.width_set || raw.height_set) {
        return Err("--resize-percent cannot be combined with --width/--height".into());
    }
    if let Some(pct) = raw.resize_percent {
        raw.settings.resize_mode = ResizeMode::Percent;
        raw.settings.percent = pct;
    } else if raw.width_set || raw.height_set {
        raw.settings.resize_mode = ResizeMode::Dimensions;
        if !raw.width_set {
            raw.settings.width = None;
        }
        if !raw.height_set {
            raw.settings.height = None;
        }
    }

    // Format / mode compatibility.
    let target = raw.settings.resolved_format();
    match target {
        Format::Png => {
            if raw.mode_explicit && raw.settings.mode == Mode::Lossy {
                return Err("PNG is lossless only: remove --mode lossy or use another --format".into());
            }
            raw.settings.mode = Mode::Lossless;
        }
        Format::Jpeg => {
            if raw.mode_explicit && raw.settings.mode == Mode::Lossless {
                return Err("JPEG is lossy only: use --mode lossy or choose WebP, AVIF, JPEG XL or PNG for lossless".into());
            }
            raw.settings.mode = Mode::Lossy;
        }
        _ => {}
    }
    let mode = raw.settings.target_mode(target);

    // Global quality mapping.
    if let Some(q) = raw.quality {
        if mode == Mode::Lossless {
            return Err(format!(
                "--quality does not apply to lossless {} encoding (use --mode lossy or drop --quality)",
                target.label()
            ));
        }
        match target {
            Format::Jpeg => raw.settings.jpeg_quality = q,
            Format::WebP => raw.settings.webp_quality = q,
            Format::Avif => raw.settings.avif_quality = q,
            Format::Jxl => raw.settings.jxl_quality = q,
            Format::Png | Format::Auto => unreachable!("lossless or unresolved target"),
        }
    }

    // Option / format compatibility checks for explicitly set options.
    let has = |name: &str| raw.set.contains(name);
    if has("webp-method") && target != Format::WebP {
        return Err(format!(
            "--webp-method only applies to WebP output (current format: {}); add --format webp",
            target.label()
        ));
    }
    if has("webp-alpha-quality") {
        if target != Format::WebP {
            return Err(format!(
                "--webp-alpha-quality only applies to WebP output (current format: {}); add --format webp",
                target.label()
            ));
        }
        if mode != Mode::Lossy {
            return Err("--webp-alpha-quality only applies to lossy WebP (lossless WebP keeps alpha lossless)".into());
        }
    }
    if has("jpeg-subsampling") && target != Format::Jpeg {
        return Err(format!(
            "--jpeg-subsampling only applies to JPEG output (current format: {}); add --format jpeg",
            target.label()
        ));
    }
    if has("jpeg-progressive") && target != Format::Jpeg {
        return Err(format!(
            "--jpeg-progressive/--jpeg-baseline only apply to JPEG output (current format: {}); add --format jpeg",
            target.label()
        ));
    }
    if has("avif-speed") && target != Format::Avif {
        return Err(format!(
            "--avif-speed only applies to AVIF output (current format: {}); add --format avif",
            target.label()
        ));
    }
    if has("avif-subsampling") {
        if target != Format::Avif {
            return Err(format!(
                "--avif-subsampling only applies to AVIF output (current format: {}); add --format avif",
                target.label()
            ));
        }
        if mode != Mode::Lossy {
            return Err("--avif-subsampling only applies to lossy AVIF (lossless AVIF is always 4:4:4)".into());
        }
    }
    if has("jxl-effort") {
        if target != Format::Jxl {
            return Err(format!(
                "--jxl-effort only applies to JPEG XL output (current format: {}); add --format jxl",
                target.label()
            ));
        }
        if mode != Mode::Lossy {
            return Err("--jxl-effort applies to lossy JPEG XL; use --jxl-lossless-effort in lossless mode".into());
        }
    }
    if has("jxl-lossless-effort") {
        if target != Format::Jxl {
            return Err(format!(
                "--jxl-lossless-effort only applies to JPEG XL output (current format: {}); add --format jxl",
                target.label()
            ));
        }
        if mode != Mode::Lossless {
            return Err("--jxl-lossless-effort only applies in lossless mode; add --mode lossless (or use --jxl-effort)".into());
        }
    }
    if has("jxl-progressive") {
        if target != Format::Jxl {
            return Err(format!(
                "--jxl-progressive only applies to JPEG XL output (current format: {}); add --format jxl",
                target.label()
            ));
        }
        if mode != Mode::Lossless {
            return Err("--jxl-progressive only applies to lossy JPEG XL".into());
        }
    }
    if (has("png-level") || has("png-interlace") || has("png-optimise-alpha")) && target != Format::Png {
        return Err(format!(
            "PNG options (--png-level, --png-interlace, --png-optimise-alpha) only apply to PNG output (current format: {}); add --format png",
            target.label()
        ));
    }

    // Output directory sanity for multi-file / directory invocations.
    if let Some(output) = &raw.output {
        let single_file_input = raw.inputs.len() == 1 && !Path::new(&raw.inputs[0]).is_dir();
        let output_is_dir = output.dir_hint || output.path.is_dir();
        if !single_file_input && !output_is_dir && output.path.exists() {
            return Err(format!(
                "--output must be a directory when converting multiple inputs or a directory (got file '{}')",
                output.path.display()
            ));
        }
    }

    Ok(())
}

fn parse_format(value: &str) -> Result<Format, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(Format::Auto),
        "webp" => Ok(Format::WebP),
        "avif" => Ok(Format::Avif),
        "jxl" | "jpegxl" | "jpeg-xl" => Ok(Format::Jxl),
        "jpg" | "jpeg" => Ok(Format::Jpeg),
        "png" => Ok(Format::Png),
        other => Err(format!(
            "unknown format '{other}'; expected one of: auto, webp, avif, jxl, jpeg, png"
        )),
    }
}

fn parse_mode(value: &str) -> Result<Mode, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "lossy" => Ok(Mode::Lossy),
        "lossless" => Ok(Mode::Lossless),
        other => Err(format!(
            "unknown mode '{other}'; expected 'lossy' or 'lossless'"
        )),
    }
}

fn parse_fit(value: &str) -> Result<FitMode, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "crop" => Ok(FitMode::Crop),
        "contain" => Ok(FitMode::Contain),
        "skew" | "stretch" => Ok(FitMode::Skew),
        other => Err(format!(
            "unknown fit mode '{other}'; expected 'crop', 'contain' or 'skew'"
        )),
    }
}

fn parse_jpeg_subsample(value: &str) -> Result<JpegSubsample, String> {
    match value.trim().to_ascii_lowercase().replace(':', "").as_str() {
        "auto" => Ok(JpegSubsample::Auto),
        "444" => Ok(JpegSubsample::Color444),
        "420" => Ok(JpegSubsample::Color420),
        other => Err(format!(
            "unknown JPEG subsampling '{other}'; expected 'auto', '444' (4:4:4) or '420' (4:2:0)"
        )),
    }
}

fn parse_avif_subsample(value: &str) -> Result<AvifSubsample, String> {
    match value.trim().to_ascii_lowercase().replace(':', "").as_str() {
        "420" => Ok(AvifSubsample::Yuv420),
        "422" => Ok(AvifSubsample::Yuv422),
        "444" => Ok(AvifSubsample::Yuv444),
        other => Err(format!(
            "unknown AVIF subsampling '{other}'; expected '420' (4:2:0), '422' (4:2:2) or '444' (4:4:4)"
        )),
    }
}

fn parse_matte(value: &str) -> Result<[u8; 3], String> {
    let hex = value.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid matte colour '{value}'; expected a hex colour like #FFFFFF"
        ));
    }
    let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| format!("invalid matte colour '{value}'"))?;
    let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| format!("invalid matte colour '{value}'"))?;
    let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| format!("invalid matte colour '{value}'"))?;
    Ok([r, g, b])
}

fn parse_u8(value: &str, name: &str, min: u8, max: u8) -> Result<u8, String> {
    let parsed: u32 = value
        .trim()
        .parse()
        .map_err(|_| format!("invalid value '{value}' for {name}: expected an integer {min}-{max}"))?;
    if parsed < min as u32 || parsed > max as u32 {
        return Err(format!(
            "invalid value '{value}' for {name}: expected an integer {min}-{max}"
        ));
    }
    Ok(parsed as u8)
}

fn parse_u32(value: &str, name: &str, min: u32, max: u32) -> Result<u32, String> {
    let parsed: u32 = value
        .trim()
        .parse()
        .map_err(|_| format!("invalid value '{value}' for {name}: expected an integer {min}-{max}"))?;
    if parsed < min || parsed > max {
        return Err(format!(
            "invalid value '{value}' for {name}: expected an integer {min}-{max}"
        ));
    }
    Ok(parsed)
}

fn run_convert(args: ConvertArgs) -> i32 {
    // Parse errors for help are encoded as a sentinel so parse_convert can return early.
    if args.inputs.is_empty() {
        return 2;
    }

    let entries = expand_inputs(&args.inputs, args.recursive);
    let single_file_mode = args.inputs.len() == 1 && !Path::new(&args.inputs[0]).is_dir();
    let target = args.settings.resolved_format();
    let ext = target.ext();

    // Build jobs and take errors from directory expansion.
    let mut planned: Vec<Result<Job, Outcome>> = Vec::new();
    let mut taken: HashSet<PathBuf> = HashSet::new();

    for entry in entries {
        match entry {
            ExpandedInput::Error { input, message } => {
                planned.push(Err(Outcome::error(input, message)));
            }
            ExpandedInput::File(path) => {
                let input_str = path.to_string_lossy().into_owned();
                let Some(file_name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    planned.push(Err(Outcome::error(input_str, "input path has no file name")));
                    continue;
                };
                let stem = file_stem(&file_name);

                let output_path = if let Some(out) = &args.output {
                    let is_dir_target = out.dir_hint || out.path.is_dir();
                    if single_file_mode && !is_dir_target {
                        out.path.clone()
                    } else {
                        out.path.join(format!("{stem}.{ext}"))
                    }
                } else {
                    let parent = path.parent().unwrap_or_else(|| Path::new(""));
                    parent.join(format!("{stem}-min.{ext}"))
                };
                let output_path = unique_output_path(output_path, &mut taken);
                planned.push(Ok(Job {
                    input: path,
                    output: output_path,
                }));
            }
        }
    }

    let job_count = planned.iter().filter(|p| p.is_ok()).count();
    if job_count == 0 && !planned.is_empty() {
        // Only expansion errors; still report them in JSON/human form.
    }
    let workers = args.jobs.min(job_count.max(1));

    let results: Vec<Outcome> = if workers <= 1 {
        planned
            .into_iter()
            .map(|entry| match entry {
                Ok(job) => process_job(&job, &args.settings, args.overwrite),
                Err(outcome) => outcome,
            })
            .collect()
    } else {
        let items: Vec<Result<Job, Outcome>> = planned;
        let total = items.len();
        let slots: Mutex<Vec<Option<Outcome>>> = Mutex::new((0..total).map(|_| None).collect());
        let next = AtomicUsize::new(0);
        let items_ref = &items;
        let slots_ref = &slots;
        let next_ref = &next;
        let settings_ref = &args.settings;
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(move || loop {
                    let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    let outcome = match &items_ref[idx] {
                        Ok(job) => process_job(job, settings_ref, args.overwrite),
                        Err(outcome) => outcome.clone(),
                    };
                    if let Ok(mut guard) = slots_ref.lock() {
                        guard[idx] = Some(outcome);
                    }
                });
            }
        });
        let filled = slots.into_inner().unwrap_or_default();
        filled
            .into_iter()
            .enumerate()
            .map(|(idx, o)| {
                o.unwrap_or_else(|| Outcome::error(format!("item {idx}"), "worker did not return a result"))
            })
            .collect()
    };

    let has_failures = results.iter().any(|o| !o.ok);

    if args.json {
        print_json(&results);
    } else {
        print_human(&results, args.quiet);
    }

    if has_failures { 1 } else { 0 }
}

fn file_stem(file_name: &str) -> String {
    match file_name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => file_name.to_string(),
    }
}

fn unique_output_path(path: PathBuf, taken: &mut HashSet<PathBuf>) -> PathBuf {
    if taken.insert(path.clone()) {
        return path;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), Some(e.to_string())),
        _ => (file_name, None),
    };
    for n in 2u32.. {
        let name = match &ext {
            Some(e) => format!("{stem}-{n}.{e}"),
            None => format!("{stem}-{n}"),
        };
        let candidate = parent.join(name);
        if taken.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!("unbounded suffix loop always finds a free name")
}

const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "webp", "avif", "jxl", "gif", "bmp", "tif", "tiff", "ico", "qoi",
    "pnm", "pbm", "pgm", "ppm", "tga",
];

fn has_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .map(|e| IMAGE_EXTENSIONS.contains(&e.as_str()))
        .unwrap_or(false)
}

fn expand_inputs(raw_inputs: &[String], recursive: bool) -> Vec<ExpandedInput> {
    let mut entries = Vec::new();
    for raw_path in raw_inputs {
        let path = PathBuf::from(raw_path);
        match fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => {
                let mut files = Vec::new();
                collect_dir(&path, recursive, &mut files);
                if files.is_empty() {
                    let hint = if recursive { "" } else { " (try --recursive)" };
                    entries.push(ExpandedInput::Error {
                        input: raw_path.clone(),
                        message: format!(
                            "no supported image files found in directory{hint}"
                        ),
                    });
                } else {
                    for file in files {
                        entries.push(ExpandedInput::File(file));
                    }
                }
            }
            Ok(_) => entries.push(ExpandedInput::File(path)),
            Err(e) => entries.push(ExpandedInput::Error {
                input: raw_path.clone(),
                message: e.to_string(),
            }),
        }
    }
    entries
}

fn collect_dir(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = read
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    children.sort();
    for child in children {
        let Ok(meta) = fs::metadata(&child) else {
            continue;
        };
        if meta.is_dir() {
            if recursive {
                collect_dir(&child, true, out);
            }
        } else if meta.is_file() && has_image_ext(&child) {
            out.push(child);
        }
    }
}

fn process_job(job: &Job, settings: &Settings, overwrite: bool) -> Outcome {
    let input_str = job.input.to_string_lossy().into_owned();

    // Fail fast on an existing target when keep-original cannot skip writing anyway.
    if !settings.keep_original && job.output.exists() && !overwrite {
        return Outcome::error(
            input_str,
            format!(
                "output already exists: {} (pass --overwrite to replace it)",
                job.output.display()
            ),
        );
    }

    let bytes = match fs::read(&job.input) {
        Ok(b) => b,
        Err(e) => return Outcome::error(input_str, format!("could not read input: {e}")),
    };
    let file_name = job
        .input
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| input_str.clone());
    let source: SourceImage = match load_source(file_name, bytes) {
        Ok(s) => s,
        Err(e) => return Outcome::error(input_str, e),
    };

    let result = match encode_source(&source, settings) {
        Ok(r) => r,
        Err(e) => return Outcome::error(input_str, e),
    };

    let config = settings.config_summary(result.target_format, result.mode);

    if result.fallback {
        return Outcome {
            input: input_str,
            output: None,
            ok: true,
            error: None,
            target_format: Some(result.target_format.label().to_string()),
            actual_format: Some(result.actual_label.clone()),
            mode: Some(result.mode.label().to_string()),
            config: Some(config),
            source_bytes: source.size(),
            output_bytes: source.size(),
            source_width: source.width,
            source_height: source.height,
            output_width: source.width,
            output_height: source.height,
            delta_percent: 0,
            kept_original: true,
        };
    }

    if job.output.exists() && !overwrite {
        return Outcome::error(
            input_str,
            format!(
                "output already exists: {} (pass --overwrite to replace it)",
                job.output.display()
            ),
        );
    }
    if let Some(parent) = job.output.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(e) = fs::create_dir_all(parent) {
                return Outcome::error(
                    input_str,
                    format!("could not create output directory {}: {e}", parent.display()),
                );
            }
        }
    }
    if let Err(e) = fs::write(&job.output, result.bytes.as_slice()) {
        return Outcome::error(
            input_str,
            format!("could not write {}: {e}", job.output.display()),
        );
    }

    let output_bytes = result.size();
    let source_bytes = source.size();
    Outcome {
        input: input_str,
        output: Some(job.output.to_string_lossy().into_owned()),
        ok: true,
        error: None,
        target_format: Some(result.target_format.label().to_string()),
        actual_format: Some(result.actual_label.clone()),
        mode: Some(result.mode.label().to_string()),
        config: Some(config),
        source_bytes,
        output_bytes,
        source_width: source.width,
        source_height: source.height,
        output_width: result.width,
        output_height: result.height,
        delta_percent: delta_percent(output_bytes, source_bytes),
        kept_original: false,
    }
}

fn print_human(outcomes: &[Outcome], quiet: bool) {
    let mut written = 0usize;
    let mut kept = 0usize;
    let mut failed = 0usize;
    let mut total_before = 0u64;
    let mut total_after = 0u64;

    for o in outcomes {
        if !o.ok {
            failed += 1;
            eprintln!(
                "{}: error: {}",
                o.input,
                o.error.as_deref().unwrap_or("unknown error")
            );
            continue;
        }
        if o.kept_original {
            kept += 1;
            total_before += o.source_bytes;
            total_after += o.source_bytes;
            if !quiet {
                let fmt = o.actual_format.as_deref().unwrap_or("image");
                println!(
                    "{}: kept original ({} {}, {}; encoded {} would not be smaller, no output written)",
                    o.input,
                    fmt,
                    dims(o.source_width, o.source_height),
                    format_bytes(o.source_bytes),
                    o.target_format.as_deref().unwrap_or("output")
                );
            }
            continue;
        }
        written += 1;
        total_before += o.source_bytes;
        total_after += o.output_bytes;
        if !quiet {
            let out_path = o.output.as_deref().unwrap_or("?");
            let fmt_label = o.actual_format.as_deref().unwrap_or("image");
            let mode = o.mode.as_deref().unwrap_or("");
            let config = o.config.as_deref().unwrap_or("");
            println!(
                "{} -> {} | {} {} ({}) | {} | {} -> {} ({})",
                o.input,
                out_path,
                fmt_label,
                mode,
                config,
                dims_change(o.source_width, o.source_height, o.output_width, o.output_height),
                format_bytes(o.source_bytes),
                format_bytes(o.output_bytes),
                format_delta(o.output_bytes, o.source_bytes),
            );
        }
    }

    if !quiet && outcomes.len() > 1 {
        let delta = format_delta(total_after, total_before);
        println!(
            "Summary: {} written, {} kept original, {} failed | {} -> {} ({})",
            written,
            kept,
            failed,
            format_bytes(total_before),
            format_bytes(total_after),
            delta
        );
    }
}

fn dims(w: u32, h: u32) -> String {
    format!("{w}x{h}")
}

fn dims_change(sw: u32, sh: u32, ow: u32, oh: u32) -> String {
    if sw == ow && sh == oh {
        dims(ow, oh)
    } else {
        format!("{sw}x{sh} -> {ow}x{oh}")
    }
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt_string(value: Option<&str>) -> String {
    match value {
        Some(s) => json_string(s),
        None => "null".to_string(),
    }
}

fn outcome_json(o: &Outcome) -> String {
    format!(
        "{{\"input\":{},\"output\":{},\"ok\":{},\"error\":{},\"target_format\":{},\"actual_format\":{},\"mode\":{},\"config\":{},\"source_bytes\":{},\"output_bytes\":{},\"source_width\":{},\"source_height\":{},\"output_width\":{},\"output_height\":{},\"delta_percent\":{},\"kept_original\":{}}}",
        json_string(&o.input),
        json_opt_string(o.output.as_deref()),
        o.ok,
        json_opt_string(o.error.as_deref()),
        json_opt_string(o.target_format.as_deref()),
        json_opt_string(o.actual_format.as_deref()),
        json_opt_string(o.mode.as_deref()),
        json_opt_string(o.config.as_deref()),
        o.source_bytes,
        o.output_bytes,
        o.source_width,
        o.source_height,
        o.output_width,
        o.output_height,
        o.delta_percent,
        o.kept_original,
    )
}

fn print_json(outcomes: &[Outcome]) {
    println!("[");
    for (idx, o) in outcomes.iter().enumerate() {
        let comma = if idx + 1 == outcomes.len() { "" } else { "," };
        println!("  {}{}", outcome_json(o), comma);
    }
    println!("]");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn parse(list: &[&str]) -> Result<Command, String> {
        parse_command(&args(list))
    }

    fn temp_dir(label: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "squeeze-cli-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_sample_png(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[
                    ((x * 255) / w.max(1)) as u8,
                    ((y * 255) / h.max(1)) as u8,
                    ((x * 3 + y * 5) & 255) as u8,
                    if x < w / 4 { 128 } else { 255 },
                ]);
            }
        }
        let source = squeeze_codec::source_from_rgba(name.to_string(), w, h, rgba).unwrap();
        let path = dir.join(name);
        fs::write(&path, source.bytes.as_slice()).unwrap();
        path
    }

    #[test]
    fn parses_png_to_jxl_quality_recipe() {
        let cmd = parse(&[
            "convert",
            "in.png",
            "--format",
            "jxl",
            "--quality",
            "77",
            "--jxl-effort",
            "8",
            "-o",
            "out.jxl",
        ])
        .unwrap();
        match cmd {
            Command::Convert(c) => {
                assert_eq!(c.settings.resolved_format(), Format::Jxl);
                assert_eq!(c.settings.jxl_quality, 77);
                assert_eq!(c.settings.jxl_effort, 8);
                assert_eq!(c.settings.target_mode_resolved(), Mode::Lossy);
                assert_eq!(c.inputs, vec!["in.png".to_string()]);
                assert_eq!(c.output.unwrap().path, PathBuf::from("out.jxl"));
            }
            _ => panic!("expected convert command"),
        }
    }

    #[test]
    fn accepts_implicit_convert_and_aliases() {
        let cmd = parse(&["photo.png", "-f", "jpg", "-q=90", "--jpeg-subsampling", "4:4:4"]).unwrap();
        match cmd {
            Command::Convert(c) => {
                assert_eq!(c.settings.format, Format::Jpeg);
                assert_eq!(c.settings.jpeg_quality, 90);
                assert_eq!(c.settings.jpeg_subsample, JpegSubsample::Color444);
            }
            _ => panic!("expected convert command"),
        }
        let cmd = parse(&["convert", "scan.png", "-f", "jpeg-xl", "-m", "lossless", "--jxl-lossless-effort", "9"]).unwrap();
        match cmd {
            Command::Convert(c) => {
                assert_eq!(c.settings.resolved_format(), Format::Jxl);
                assert_eq!(c.settings.jxl_exact_effort, 9);
                assert_eq!(c.settings.target_mode_resolved(), Mode::Lossless);
            }
            _ => panic!("expected convert command"),
        }
    }

    #[test]
    fn help_and_version_are_recognised() {
        assert!(matches!(parse(&["--help"]), Ok(Command::Help)));
        assert!(matches!(parse(&["convert", "--help"]), Ok(Command::Help)));
        assert!(matches!(parse(&["convert", "a.png", "-h"]), Ok(Command::Help)));
        assert!(matches!(parse(&["--version"]), Ok(Command::Version)));
        assert!(matches!(parse(&[]), Ok(Command::Help)));
    }

    #[test]
    fn validates_mode_format_quality_combinations() {
        assert!(parse(&["convert", "a.png", "-f", "png", "-q", "80"]).is_err());
        assert!(parse(&["convert", "a.png", "-f", "jpeg", "-m", "lossless"]).is_err());
        assert!(parse(&["convert", "a.png", "-f", "png", "-m", "lossy"]).is_err());
        assert!(parse(&["convert", "a.png", "-f", "jxl", "--webp-method", "5"]).is_err());
        assert!(parse(&["convert", "a.png", "-f", "jxl", "-m", "lossless", "--jxl-effort", "8"]).is_err());
        assert!(parse(&["convert", "a.png", "-f", "avif", "-m", "lossless", "--avif-subsampling", "444"]).is_err());
        assert!(parse(&["convert", "a.png", "--resize-percent", "50", "--width", "100"]).is_err());
        assert!(parse(&["convert"]).is_err());

        // Format-specific mode inference is allowed when --mode is omitted.
        match parse(&["convert", "a.png", "-f", "png"]).unwrap() {
            Command::Convert(c) => assert_eq!(c.settings.target_mode_resolved(), Mode::Lossless),
            _ => panic!(),
        }
        match parse(&["convert", "a.png", "-f", "jpeg"]).unwrap() {
            Command::Convert(c) => assert_eq!(c.settings.target_mode_resolved(), Mode::Lossy),
            _ => panic!(),
        }
    }

    #[test]
    fn maybe_run_leaves_gui_launches_alone() {
        assert!(maybe_run(vec![]).is_none());
        assert!(maybe_run(args(&["--gui"])).is_none());
        assert!(maybe_run(args(&["-psn_0_12345"])).is_none());
        assert!(maybe_run(args(&["--version"])).is_some());
        assert!(maybe_run(args(&["convert", "a.png"])).is_some());
    }

    #[test]
    fn converts_png_to_jxl_and_respects_overwrite() {
        let dir = temp_dir("jxl");
        let input = write_sample_png(&dir, "sample.png", 64, 48);
        let output = dir.join("sample.jxl");
        let status = run_cli(&args(&[
            "convert",
            input.to_str().unwrap(),
            "-f",
            "jxl",
            "-q",
            "75",
            "--jxl-effort",
            "6",
            "-o",
            output.to_str().unwrap(),
            "--quiet",
        ]));
        assert_eq!(status, 0);
        let bytes = fs::read(&output).unwrap();
        assert_eq!(&bytes[..2], &[0xff, 0x0a], "output must be JPEG XL magic");
        let decoded = squeeze_codec::decode_any(&bytes).unwrap();
        assert_eq!(decoded.dimensions(), (64, 48));

        // Re-running without --overwrite must fail instead of clobbering.
        let status = run_cli(&args(&[
            "convert",
            input.to_str().unwrap(),
            "-f",
            "jxl",
            "-o",
            output.to_str().unwrap(),
            "--quiet",
        ]));
        assert_eq!(status, 1);

        let status = run_cli(&args(&[
            "convert",
            input.to_str().unwrap(),
            "-f",
            "jxl",
            "-o",
            output.to_str().unwrap(),
            "--overwrite",
            "--quiet",
        ]));
        assert_eq!(status, 0);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn resizes_and_parallel_converts_directory() {
        let dir = temp_dir("batch");
        let input_dir = dir.join("in");
        fs::create_dir_all(&input_dir).unwrap();
        write_sample_png(&input_dir, "a.png", 64, 48);
        write_sample_png(&input_dir, "b.png", 32, 32);
        let out_dir = dir.join("out");
        let status = run_cli(&args(&[
            "convert",
            input_dir.to_str().unwrap(),
            "-f",
            "webp",
            "-q",
            "70",
            "--width",
            "16",
            "--jobs",
            "2",
            "-o",
            out_dir.to_str().unwrap(),
            "--quiet",
        ]));
        assert_eq!(status, 0);
        for name in ["a.webp", "b.webp"] {
            let bytes = fs::read(out_dir.join(name)).unwrap();
            assert_eq!(&bytes[..4], b"RIFF");
        }
        let decoded_a = squeeze_codec::decode_any(&fs::read(out_dir.join("a.webp")).unwrap()).unwrap();
        assert_eq!(decoded_a.dimensions(), (16, 12));
        let decoded_b = squeeze_codec::decode_any(&fs::read(out_dir.join("b.webp")).unwrap()).unwrap();
        assert_eq!(decoded_b.dimensions(), (16, 16));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn json_escaping_handles_special_characters() {
        assert_eq!(json_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        assert_eq!(json_opt_string(None), "null");
    }
}
