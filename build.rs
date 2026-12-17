//! Compiles the GSettings backend's GObject subclass (native/backend.c) into the crate.
//!
//! The crate also embeds the GResource bundle and the SVP plugins. The Meson build produces the
//! bundle and passes its location through `RSIMGV_GRESOURCE`; a plain Cargo build has no Meson,
//! so when that variable is absent the bundle is generated into `OUT_DIR` here. The SVP plugins
//! are Cargo build dependencies (see `generate_svp_plugins`), built by Cargo itself and copied
//! into `OUT_DIR` here, so their location is passed with `cargo:rustc-env` in every build.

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

/// Whether the environment variable `name` is set to a non-empty value. An empty value cannot
/// name a bundle or a directory, so it is treated as absent and the fallback below replaces it.
fn env_is_set(name: &str) -> bool {
    std::env::var_os(name).map_or(false, |value| !value.is_empty())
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

/// Generates whichever embedded artifact the Meson environment has not already provided.
///
/// The GResource bundle is handled on its own: the Meson and `dev.sh` flows set
/// `RSIMGV_GRESOURCE` and are left untouched, while a plain `cargo build` does not and gets the
/// bundle from `OUT_DIR`. `rerun-if-env-changed` is emitted unconditionally so that switching
/// between the two flows reruns this script instead of reusing the other flow's
/// `cargo:rustc-env` lines. The SVP plugins are generated in every build (see
/// `generate_svp_plugins`).
fn ensure_embedded_assets() {
    println!("cargo:rerun-if-env-changed=RSIMGV_GRESOURCE");

    let manifest_dir = build_script_path("CARGO_MANIFEST_DIR");
    let out_dir = build_script_path("OUT_DIR");

    if !env_is_set("RSIMGV_GRESOURCE") {
        generate_gresource(&manifest_dir, &out_dir);
    }
    generate_svp_plugins(&out_dir);
}

/// Replicates Meson's `gnome.compile_resources(..., gresource_bundle: true)` step for a plain
/// Cargo build: compile `data/style/main.scss` to the `style.css` the resource description aliases,
/// then bundle `data/rsimgv.gresource.xml` with `glib-compile-resources`, searching `data/` for the
/// UI files and icons and `OUT_DIR` for the stylesheet, as Meson's `source_dir` does.
fn generate_gresource(manifest_dir: &Path, out_dir: &Path) {
    let xml = manifest_dir.join("data/rsimgv.gresource.xml");
    if !xml.is_file() {
        panic!(
            "RSIMGV_GRESOURCE is not set and no resource description was found at {}; \
             a plain Cargo build needs data/rsimgv.gresource.xml beside Cargo.toml",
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
            "RSIMGV_GRESOURCE is not set and no stylesheet entry point was found at {}; \
             a plain Cargo build needs data/style/main.scss beside Cargo.toml",
            main_scss.display()
        );
    }
    let style_css = out_dir.join("style.css");
    let mut command = Command::new("sassc");
    command.arg("--style=expanded").arg(&main_scss).arg(&style_css);
    run_command(&mut command, "sassc (to compile data/style/main.scss for a plain Cargo build)");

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
        "glib-compile-resources (to bundle data/rsimgv.gresource.xml for a plain Cargo build)",
    );
    if !bundle.is_file() {
        panic!("glib-compile-resources reported success but did not create {}", bundle.display());
    }
    println!("cargo:rustc-env=RSIMGV_GRESOURCE={}", bundle.display());
}

/// Copies open-svpflow's VapourSynth plugin libraries beside each other in `OUT_DIR`, for
/// `include_bytes!` to embed, and passes that directory to the crate with `cargo:rustc-env`.
///
/// svpflow1 and svpflow2 are build dependencies of this crate (see Cargo.toml), so Cargo has
/// already built their cdylibs before this script runs — in check builds as in full ones,
/// since a build script's dependencies are built either way. They sit in a profile directory's
/// `deps/` (see `built_svp_plugins`), and are copied from there. Were one missing, the build
/// would fail here rather than embed nothing, and building again would find it.
fn generate_svp_plugins(out_dir: &Path) {
    let plugins_dir = out_dir.join("svp-plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap_or_else(|err| {
        panic!("could not create {} for the SVP plugins: {err}", plugins_dir.display())
    });

    let (svp1, svp2) = built_svp_plugins(out_dir).unwrap_or_else(|| {
        panic!(
            "the SVP plugins Cargo built (libsvpflow1_vs.so, libsvpflow2_vs.so) were not found \
             in any deps/ directory above {}; they are build dependencies of this crate, so \
             building again should find them",
            out_dir.display()
        )
    });
    for (built, name) in [(svp1, "libsvpflow1_vs.so"), (svp2, "libsvpflow2_vs.so")] {
        println!("cargo:rerun-if-changed={}", built.display());
        let copied = plugins_dir.join(name);
        std::fs::copy(&built, &copied).unwrap_or_else(|err| {
            panic!("could not copy {} to {}: {err}", built.display(), copied.display())
        });
    }
    println!("cargo:rustc-env=RSIMGV_SVP_PLUGINS={}", plugins_dir.display());
}

/// The SVP plugin libraries Cargo built, svpflow1's then svpflow2's: whichever `deps/` of a
/// profile directory at or above this build's profile directory holds both — its own, or the
/// host's when `--target` names another platform, whose `OUT_DIR` sits under the target triple
/// (`<target>/<triple>/<profile>` rather than `<target>/<profile>`). This build's profile
/// directory is three levels above `OUT_DIR` (`.../<profile>/build/rsimgv-<hash>/out`).
fn built_svp_plugins(out_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let profile_dir = out_dir.ancestors().nth(3)?;
    let profile = profile_dir.file_name()?;
    // The profile directory itself is among `ancestors`, but what is looked for is a `deps/`
    // inside a directory named for the profile, so the walk starts above it: the target (or
    // triple) directory first, then its parent.
    for ancestor in profile_dir.ancestors().skip(1) {
        let deps_dir = ancestor.join(profile).join("deps");
        if let (Some(svp1), Some(svp2)) = (
            newest_library(&deps_dir, "libsvpflow1_vs"),
            newest_library(&deps_dir, "libsvpflow2_vs"),
        ) {
            return Some((svp1, svp2));
        }
    }
    None
}

/// The newest library named `library` in `deps_dir`: Cargo names a dependency's cdylib there
/// with a hash suffix (`libsvpflow1_vs-<hash>.so`), or without one, and builds it left behind
/// by earlier configurations remain beside the current one, which this build has just made —
/// Cargo rebuilds an artifact whose fingerprint changed, so the newest is the current one.
fn newest_library(deps_dir: &Path, library: &str) -> Option<PathBuf> {
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(deps_dir).ok()?.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(rest) = name.strip_prefix(library) else {
            continue;
        };
        if !(rest == ".so" || (rest.starts_with('-') && rest.ends_with(".so"))) {
            continue;
        }
        let modified = entry.metadata().and_then(|metadata| metadata.modified()).ok();
        if let Some(modified) = modified {
            if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
                newest = Some((modified, path));
            }
        }
    }
    newest.map(|(_, path)| path)
}

fn main() {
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
