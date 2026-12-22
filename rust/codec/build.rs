fn main() {
    println!("cargo:rerun-if-changed=csrc/codecs.c");
    println!("cargo:rerun-if-env-changed=HOMEBREW_PREFIX");

    // System libraries from Homebrew: libavif (with libaom/libdav1d) and libjxl.
    // pkg-config supplies the include paths and link flags.
    let mut includes = Vec::new();
    for lib in ["libavif", "libjxl", "libjxl_threads"] {
        let found = pkg_config::Config::new()
            .atleast_version(if lib == "libavif" { "1.0" } else { "0.10" })
            .probe(lib)
            .unwrap_or_else(|e| {
                panic!(
                    "Squeeze needs {lib} via pkg-config: {e}. On macOS: brew install libavif jpeg-xl"
                )
            });
        includes.extend(found.include_paths);
    }

    let mut build = cc::Build::new();
    build
        .file("csrc/codecs.c")
        .warnings(true)
        .flag_if_supported("-std=c11");
    for include in includes {
        build.include(include);
    }
    build.compile("squeeze_codecs");
}
