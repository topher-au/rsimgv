//! Compiles the GSettings backend's GObject subclass (native/backend.c) into the crate.
//!
//! The crate also embeds the GResource bundle and the SVP plugins, so both are generated into
//! `OUT_DIR` here and their paths are passed to the crate with `cargo:rustc-env`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Splits `pkg-config --cflags` output into flags. pkg-config joins flags with spaces and
/// backslash-escapes spaces inside paths (an include directory with a space in its name arrives as
/// `-I/home/me/my\ projects/include`), so a naive whitespace split would cut such paths in half.
fn split_cflags(text: &str) -> Vec<String> {
    let mut flags = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            ch if ch.is_whitespace() => {
                if !current.is_empty() {
                    flags.push(std::mem::take(&mut current));
                }
            }
            ch => current.push(ch),
        }
    }
    if !current.is_empty() {
        flags.push(current);
    }
    flags
}

/// Adds the compile flags from `pkg-config` for `package` to `build`: include paths, and other flags as they are.
fn pkg_config_cflags(build: &mut cc::Build, package: &str) {
    let output = Command::new("pkg-config")
        .args(["--cflags", package])
        .output()
        .unwrap_or_else(|_| panic!("pkg-config is needed for {package}"));
    if !output.status.success() {
        panic!(
            "pkg-config could not report the compile flags for {package}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    for flag in split_cflags(&String::from_utf8_lossy(&output.stdout)) {
        match flag.strip_prefix("-I") {
            Some(include) => {
                build.include(include);
            }
            None => {
                build.flag(&flag);
            }
        }
    }
}

/// The value of a variable Cargo always sets for build scripts (`CARGO_MANIFEST_DIR`, `OUT_DIR`).
fn build_script_path(name: &str) -> PathBuf {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("{name} is not set in the build script environment; Cargo sets it for every build script"))
}

/// Emits `cargo:rerun-if-changed` for `path`: for a file just that file, for a directory every
/// file under it, so additions as well as edits to the inputs of a generated artifact rerun this
/// script. `.git` and `target` directories are skipped; neither is an input of an artifact
/// generated here (the SVP build uses its own target directory under `OUT_DIR`).
fn rerun_if_changed_recursive(path: &Path) {
    if path.is_file() {
        println!("cargo:rerun-if-changed={}", path.display());
        return;
    }
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let entry_path = entry.path();
        if matches!(
            entry_path.file_name().and_then(|name| name.to_str()),
            Some(".git" | "target")
        ) {
            continue;
        }
        if entry_path.is_dir() {
            rerun_if_changed_recursive(&entry_path);
        } else {
            println!("cargo:rerun-if-changed={}", entry_path.display());
        }
    }
}

/// Runs `command` to completion, panicking with its output if it cannot be run or fails.
/// `description` names the program and what it is needed for, so a missing tool is reported as
/// such rather than as the cryptic failure that follows from the artifact it would have made.
fn run_command(command: &mut Command, description: &str) {
    let output = command
        .output()
        .unwrap_or_else(|err| panic!("could not run {description}: {err}"));
    if !output.status.success() {
        panic!(
            "{description} failed with {}:\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
}

/// Generates the embedded assets the crate embeds: the GResource bundle and the SVP plugins.
fn ensure_embedded_assets() {
    let manifest_dir = build_script_path("CARGO_MANIFEST_DIR");
    let out_dir = build_script_path("OUT_DIR");

    generate_gresource(&manifest_dir, &out_dir);
    generate_svp_plugins(&manifest_dir, &out_dir);
}

/// Compiles `data/style/main.scss` to the `style.css` the resource description aliases, then
/// bundles `data/rsimgv.gresource.xml` with `glib-compile-resources`, searching `data/` for the
/// UI files and icons and `OUT_DIR` for the stylesheet.
fn generate_gresource(manifest_dir: &Path, out_dir: &Path) {
    let xml = manifest_dir.join("data/rsimgv.gresource.xml");
    if !xml.is_file() {
        panic!(
            "no resource description was found at {}; \
             the build needs data/rsimgv.gresource.xml beside Cargo.toml",
            xml.display()
        );
    }
    rerun_if_changed_recursive(&xml);
    rerun_if_changed_recursive(&manifest_dir.join("data/ui"));
    rerun_if_changed_recursive(&manifest_dir.join("data/icons"));
    rerun_if_changed_recursive(&manifest_dir.join("data/style"));

    let main_scss = manifest_dir.join("data/style/main.scss");
    if !main_scss.is_file() {
        panic!(
            "no stylesheet entry point was found at {}; \
             the build needs data/style/main.scss beside Cargo.toml",
            main_scss.display()
        );
    }
    let style_css = out_dir.join("style.css");
    let mut command = Command::new("sassc");
    command.arg("--style=expanded").arg(&main_scss).arg(&style_css);
    run_command(&mut command, "sassc (to compile data/style/main.scss)");

    let bundle = out_dir.join("rsimgv.gresource");
    let mut command = Command::new("glib-compile-resources");
    command
        .arg("--generate")
        .arg(format!("--sourcedir={}", manifest_dir.join("data").display()))
        .arg(format!("--sourcedir={}", out_dir.display()))
        .arg(format!("--target={}", bundle.display()))
        .arg(&xml);
    run_command(
        &mut command,
        "glib-compile-resources (to bundle data/rsimgv.gresource.xml)",
    );
    if !bundle.is_file() {
        panic!("glib-compile-resources reported success but did not create {}", bundle.display());
    }
    println!("cargo:rustc-env=RSIMGV_GRESOURCE={}", bundle.display());
}

/// Builds open-svpflow's VapourSynth plugins from `third_party/open-svpflow` and copies the
/// libraries beside each other in `OUT_DIR`, for `include_bytes!` to embed. The inner Cargo
/// build runs with a target directory under `OUT_DIR`, separate from the outer build's, so the
/// two Cargo processes cannot contend for the lock on the outer target directory; clearing
/// `CARGO_ENCODED_RUSTFLAGS` keeps the outer build's encoded flags out of this one, leaving the
/// SSSE3 flag appended below in control.
fn generate_svp_plugins(manifest_dir: &Path, out_dir: &Path) {
    let source = manifest_dir.join("third_party/open-svpflow");
    let source_manifest = source.join("Cargo.toml");
    if !source_manifest.is_file() {
        panic!(
            "the open-svpflow submodule was not found at {} (expected {}); \
             run `git submodule update --init` to fetch it",
            source.display(),
            source_manifest.display()
        );
    }
    rerun_if_changed_recursive(&source);

    let plugins_dir = out_dir.join("svp-plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap_or_else(|err| {
        panic!("could not create {} for the SVP plugins: {err}", plugins_dir.display())
    });
    let target_dir = out_dir.join("svpflow-target");

    let cargo = std::env::var_os("CARGO")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| std::ffi::OsString::from("cargo"));
    // RUSTFLAGS replaces the target-cpu in open-svpflow's own Cargo config, and svpflow1 only
    // imports some SSE2 intrinsics with SSSE3 or AVX2 enabled.
    let mut rustflags = std::env::var_os("RUSTFLAGS").unwrap_or_default();
    if !rustflags.is_empty() {
        rustflags.push(" ");
    }
    rustflags.push("-C target-feature=+ssse3");

    let description = format!(
        "{} build --release --locked -p svpflow1 -p svpflow2 (open-svpflow in {})",
        cargo.to_string_lossy(),
        source.display()
    );
    let mut command = Command::new(&cargo);
    command
        .current_dir(&source)
        .args(["build", "--release", "--locked", "-p", "svpflow1", "-p", "svpflow2"])
        .env("CARGO_TARGET_DIR", &target_dir)
        .env("RUSTFLAGS", &rustflags)
        .env_remove("CARGO_ENCODED_RUSTFLAGS");
    run_command(&mut command, &description);

    for name in ["libsvpflow1_vs.so", "libsvpflow2_vs.so"] {
        let built = target_dir.join("release").join(name);
        if !built.is_file() {
            panic!("the open-svpflow build reported success but did not create {}", built.display());
        }
        let copied = plugins_dir.join(name);
        std::fs::copy(&built, &copied).unwrap_or_else(|err| {
            panic!("could not copy {} to {}: {err}", built.display(), copied.display())
        });
    }
    println!("cargo:rustc-env=RSIMGV_SVP_PLUGINS={}", plugins_dir.display());
}

/// Checks that the version Cargo.toml declares follows rsimgv's calendar scheme, YY.MM.R: the
/// two-digit year, the month, and the revision within the month starting at 0, so 26.12.0 is
/// December 2026's first release. Months 1-9 carry no leading zero, as Cargo versions must be
/// valid SemVer. Every consumer (`--version`, the preferences, plugins, the website, the
/// AppImage name and the release tag) derives the version from Cargo.toml, so this is the one
/// place the shape is enforced.
fn check_version() {
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| {
        panic!("CARGO_PKG_VERSION is not set in the build script environment; Cargo sets it for every build script")
    });
    let mut parts = version.split('.');
    let valid = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(year), Some(month), Some(revision), None) => {
            let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
            year.len() == 2
                && digits(year)
                && digits(month)
                && !month.starts_with('0')
                && month.parse::<u32>().is_ok_and(|month| (1..=12).contains(&month))
                && digits(revision)
        }
        _ => false,
    };
    if !valid {
        panic!(
            "rsimgv is versioned by calendar as YY.MM.R (two-digit year, month, revision within \
             the month starting at 0, e.g. 26.12.0 for December 2026's first release; months 1-9 \
             have no leading zero), but Cargo.toml's version is {version:?}"
        );
    }
}

fn main() {
    check_version();
    ensure_embedded_assets();
    println!("cargo:rerun-if-changed=native/backend.c");

    let mut build = cc::Build::new();
    build.file("native/backend.c");
    // The virtual methods take parameters they do not use, as GSettingsBackend defines them.
    build.warnings(false);
    pkg_config_cflags(&mut build, "gio-2.0");
    build.compile("rsimgv_settings_backend");

    if std::env::var_os("CARGO_FEATURE_PYTHON").is_some() {
        build_pygobject_bridge();
    }
}

/// Compiles the PyGObject bridge with the Python feature. The interpreter is chosen exactly as PyO3 chooses
/// it, so the headers and the linked libpython belong to the same Python installation.
fn build_pygobject_bridge() {
    println!("cargo:rerun-if-changed=native/pygobject_bridge.c");
    println!("cargo:rerun-if-env-changed=PYO3_PYTHON");

    let python = std::env::var("PYO3_PYTHON").unwrap_or_else(|_| "python3".to_owned());
    let output = Command::new(&python)
        .args(["-c", "import sysconfig; print(sysconfig.get_paths()['include'])"])
        .output()
        .unwrap_or_else(|err| panic!("could not run {python} to find its include directory: {err}"));
    if !output.status.success() {
        panic!("{python} could not report its include directory: {}", String::from_utf8_lossy(&output.stderr));
    }
    let include = String::from_utf8_lossy(&output.stdout).trim().to_owned();

    let mut build = cc::Build::new();
    build.file("native/pygobject_bridge.c");
    build.include(include);
    // PyGObject's API table is a process-wide pointer. Keeping this copy hidden stops it from clashing
    // with the table the gi extension modules hold.
    build.flag("-fvisibility=hidden");
    build.warnings(false);
    pkg_config_cflags(&mut build, "gtk4");
    pkg_config_cflags(&mut build, "pygobject-3.0");
    build.compile("rsimgv_pygobject_bridge");
}
