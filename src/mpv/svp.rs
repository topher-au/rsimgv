//! SVP (SmoothVideo Project) frame interpolation for videos played through libmpv, as svpctl does it: a VapourSynth
//! script interpolates the video to a target rate, and mpv loads it through its `vapoursynth` filter. The target
//! follows the playback speed in the display and variable modes, so slow motion and fast forward keep the output
//! rate in range.
//!
//! mpv reloads the script after every seek, as the filter drops VapourSynth when it is reset. So that skipping through a
//! video does not wait on that each time, the filter can be left out until the skipping has stopped.

use crate::settings::Settings;

use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::ffi::{c_char, c_int, c_void, CString};
use std::fs::{DirBuilder, Permissions};
use std::hash::{Hash, Hasher};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use gtk::glib;
use serde_json::{json, Value};

/// The whole frame rates the output is rounded to.
const ROUND_TO: f64 = 1.0;
/// The label of the filter in mpv's chain, and the frames the filter buffers.
pub const FILTER_LABEL: &str = "@svp";
const BUFFERED_FRAMES: u32 = 4;
const CONCURRENT_FRAMES: u32 = 8;

/// How the output rate is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The source's own rate, within the range.
    Default,
    /// The target rate, within the range.
    Fixed,
    /// The target rate divided by the speed, so faster playback does not raise the output past what can be made.
    Variable,
    /// The display's rate divided by the speed, so the frames shown a second match the display.
    Display,
}

impl Mode {
    pub fn from_name(name: &str) -> Self {
        match name {
            "fixed" => Mode::Fixed,
            "variable" => Mode::Variable,
            "display" => Mode::Display,
            _ => Mode::Default,
        }
    }
}

/// The output rate settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Rate {
    pub mode: Mode,
    /// The fixed and variable modes' rate, or 0 for the source's.
    pub target: f64,
    /// The output rate is kept within these.
    pub minimum: f64,
    pub maximum: f64,
}

/// The output rate for a video of `source` frames a second, played at `speed`, on a display of `display` hertz when
/// it is known. Without a display rate the display mode keeps the source's rate.
pub fn target_fps(rate: &Rate, source: f64, speed: f64, display: Option<f64>) -> f64 {
    let speed = speed.max(1e-6);
    let base = if rate.target > 0.0 { rate.target } else { source };
    let target = match rate.mode {
        Mode::Default => source,
        Mode::Fixed => base,
        Mode::Variable => base / speed,
        Mode::Display => display.map_or(source, |display| display / speed),
    };
    let rounded = (target / ROUND_TO + 0.5).floor() * ROUND_TO;
    // Settings can name the bounds in either order (or as non-finite values a hand-edited file could
    // hold); `clamp` panics on inverted or NaN bounds, so normalise first and treat NaN as no bound.
    let minimum = if rate.minimum.is_finite() { rate.minimum } else { 0.0 };
    let maximum = if rate.maximum.is_finite() { rate.maximum } else { f64::MAX };
    let (lo, hi) = (minimum.min(maximum), minimum.max(maximum));
    if rounded.is_nan() {
        lo
    } else {
        rounded.clamp(lo, hi)
    }
}

/// The plugin libraries of open-svpflow, which are built beside rsimgv and embedded in it, so the plugins used are always
/// these and never ones installed elsewhere on the system, unless the settings name a directory of SVP's own libraries.
static SVPFLOW1: &[u8] = include_bytes!(concat!(env!("RSIMGV_SVP_PLUGINS"), "/libsvpflow1_vs.so"));
static SVPFLOW2: &[u8] = include_bytes!(concat!(env!("RSIMGV_SVP_PLUGINS"), "/libsvpflow2_vs.so"));

/// The file names SVP's plugin libraries have, in the order they are looked for: the 64-bit builds first, then the plain
/// names, and then the name open-svpflow builds.
const SVP1_NAMES: [&str; 3] = ["libsvpflow1_vs64.so", "libsvpflow1.so", "libsvpflow1_vs.so"];
const SVP2_NAMES: [&str; 3] = ["libsvpflow2_vs64.so", "libsvpflow2.so", "libsvpflow2_vs.so"];

const RTLD_NOW: c_int = 2;
const RTLD_NODELETE: c_int = 0x1000;

unsafe extern "C" {
    fn dlopen(file: *const c_char, flags: c_int) -> *mut c_void;
}

/// The paths of the plugin libraries, which are in the script directory, or in SVP's own.
#[derive(Clone, Debug, PartialEq)]
pub struct Plugins {
    pub svp1: PathBuf,
    pub svp2: PathBuf,
}

impl Plugins {
    /// The plugin libraries in `directory`, under the names SVP installs them with.
    pub fn find(directory: &Path) -> Result<Self, String> {
        let find = |names: &[&str]| {
            names
                .iter()
                .map(|name| directory.join(name))
                .find(|path| path.is_file())
                .ok_or_else(|| format!("no {} in {}", names.join(", "), directory.display()))
        };
        Ok(Self { svp1: find(&SVP1_NAMES)?, svp2: find(&SVP2_NAMES)? })
    }
}

/// Keeps the plugin at `path` loaded for the rest of the process. VapourSynth unloads a plugin with its core, which goes
/// each time mpv reloads the script, and the plugins never release the OpenCL context and programs they keep in statics:
/// unloaded, those are lost in VRAM, and the plugin makes new ones when it is next loaded.
fn keep_loaded(path: &Path) {
    let Ok(file) = CString::new(path.as_os_str().as_bytes()) else { return };
    // SAFETY: the path is a valid string, and the plugins do nothing on being loaded but set up their own statics.
    if unsafe { dlopen(file.as_ptr(), RTLD_NOW | RTLD_NODELETE) }.is_null() {
        eprintln!("rsimgv: {} could not be kept loaded", path.display());
    }
}

/// Keeps each plugin loaded only once, so a plugin already loaded for an earlier script is not loaded again.
fn keep_loaded_once(path: &Path) {
    static KEPT: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let kept = KEPT.get_or_init(|| Mutex::new(HashSet::new()));
    let Ok(mut kept) = kept.lock() else { return };
    if kept.insert(path.to_path_buf()) {
        keep_loaded(path);
    }
}

/// The plugins: those in `directory` when it is not empty, so SVP's own libraries can replace the bundled ones, and the
/// embedded open-svpflow plugins otherwise. The embedded ones are written out to the script directory the first time they
/// are needed. Each is written under a name of its own and renamed into place, so a plugin that mpv has already loaded is
/// not changed under it.
pub fn plugins(directory: &Path) -> Result<Plugins, String> {
    if !directory.as_os_str().is_empty() {
        let plugins = Plugins::find(directory)?;
        keep_loaded_once(&plugins.svp1);
        keep_loaded_once(&plugins.svp2);
        return Ok(plugins);
    }
    embedded_plugins().cloned()
}

/// The open-svpflow plugins, written out to the script directory the first time they are needed.
fn embedded_plugins() -> Result<&'static Plugins, String> {
    // Only a successful write is cached. The write can fail transiently (a full or briefly unwritable
    // runtime directory), and caching that failure would strand SVP for the life of the process; the
    // lock, with the check repeated under it, keeps the write itself once-only, as the cache did.
    static PLUGINS: OnceLock<Plugins> = OnceLock::new();
    static PLUGINS_INIT: Mutex<()> = Mutex::new(());
    if let Some(plugins) = PLUGINS.get() {
        return Ok(plugins);
    }
    let _guard = PLUGINS_INIT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(plugins) = PLUGINS.get() {
        return Ok(plugins);
    }
    let plugins = write_embedded_plugins()?;
    let _ = PLUGINS.set(plugins);
    match PLUGINS.get() {
        Some(plugins) => Ok(plugins),
        None => Err("the embedded SVP plugins could not be stored".to_owned()),
    }
}

/// Writes the embedded plugins to the script directory, keeping each loaded once written.
fn write_embedded_plugins() -> Result<Plugins, String> {
    let directory = script_directory();
    create_private_directory(&directory).map_err(|err| err.to_string())?;
    let write = |name: &str, bytes: &[u8]| -> std::io::Result<PathBuf> {
        let temporary = directory.join(format!("{name}.{}", std::process::id()));
        let path = directory.join(name);
        std::fs::write(&temporary, bytes)?;
        std::fs::rename(&temporary, &path)?;
        keep_loaded(&path);
        Ok(path)
    };
    Ok(Plugins {
        svp1: write("libsvpflow1_vs.so", SVPFLOW1).map_err(|err| err.to_string())?,
        svp2: write("libsvpflow2_vs.so", SVPFLOW2).map_err(|err| err.to_string())?,
    })
}

/// The environment variables the generated script reads its plugin paths from. Setting them per process
/// (see `script`) keeps a path containing a quote — from a hand-set plugin directory, say — from breaking
/// out of the Python string it would otherwise be interpolated into.
const SVP1_ENV: &str = "RSIMGV_SVP1_PLUGIN";
const SVP2_ENV: &str = "RSIMGV_SVP2_PLUGIN";

/// SVP's parameter string: compact JSON, with no quotes or spaces, as SVP reads it.
fn serialize(params: &Value) -> String {
    params.to_string().chars().filter(|c| *c != '"' && !c.is_whitespace()).collect()
}

/// The VapourSynth script for a video of `source` frames a second, interpolated to `target`. It uses SVP's optical flow
/// on the NVIDIA GPU when `nvof` is set, and its CPU analysis otherwise.
pub fn script(plugins: &Plugins, source: f64, target: f64, nvof: bool) -> String {
    let smooth = serialize(&json!({
        "rate": {"num": (target * 10000.0).round() as i64, "den": 10000, "abs": true},
        "algo": 23,
        "gpuid": 0,
        "gpu_qn": 2,
        "mask": {"cover": 50, "area": 80},
        "scene": {"mode": 0, "blend": true},
    }));
    let analyse = serialize(&json!({
        "block": {"overlap": 0},
        "main": {"search": {"coarse": {"distance": -8, "width": 530}, "type": 2}},
        "refine": [{"thsad": 4000}],
    }));
    let supers = serialize(&json!({"scale": {"up": 0}, "gpu": 1, "rc": true}));
    let threads = std::thread::available_parallelism().map_or(4, |count| count.get());

    // The plugin paths travel as environment variables, which the script reads back (see `_plugin_path`
    // in it), and are never interpolated into its Python. `script` is called on the main thread, before
    // the filter holding the script is installed or reloaded; mpv reloads the script after every seek,
    // and reads the same variables each time. The script text carries a hash of the paths (below) so a
    // different plugin set still gives the script a different name, which is what makes mpv reload it.
    std::env::set_var(SVP1_ENV, plugins.svp1.as_os_str());
    std::env::set_var(SVP2_ENV, plugins.svp2.as_os_str());
    let mut plugin_set = DefaultHasher::new();
    plugins.svp1.hash(&mut plugin_set);
    plugins.svp2.hash(&mut plugin_set);
    let plugin_set = plugin_set.finish();

    let mut loads = String::new();
    for (name, variable) in [("svp1", SVP1_ENV), ("svp2", SVP2_ENV)] {
        loads.push_str(&format!(
            "if not hasattr(core, '{name}'):\n    core.std.LoadPlugin(_plugin_path('{variable}'))\n"
        ));
    }
    let interpolate = if nvof {
        format!(
            "    smooth = core.svp2.SmoothFps_NVOF(input_m, smoothfps_params, vec_src=input_m8, src=input_m, fps=src_fps)"
        )
    } else {
        format!(
            "    super = core.svp1.Super(input_m8, super_params)\n    vectors = core.svp1.Analyse(super['clip'], super['data'], input_m8, analyze_params)\n    smooth = core.svp2.SmoothFps(input_m, super['clip'], super['data'], vectors['clip'], vectors['data'], smoothfps_params, src=input_m, fps=src_fps)"
        )
    };
    format!(
        "import math\n\
         import os\n\
         import vapoursynth as vs\n\
         \n\
         core = vs.core\n\
         core.num_threads = {threads}\n\
         \n\
         # The plugin set for this script, hashed from the plugin paths rsimgv passes in its environment\n\
         # (RSIMGV_SVP1_PLUGIN and RSIMGV_SVP2_PLUGIN), so a different set reloads the script under a new name.\n\
         # Plugin set {plugin_set:016x}.\n\
         def _plugin_path(variable):\n\
         \x20   path = os.environ.get(variable)\n\
         \x20   if path is None:\n\
         \x20       # os.environ is a snapshot from when this interpreter started, which may predate rsimgv\n\
         \x20       # setting the variable in this process; ask libc, which sees the current value.\n\
         \x20       try:\n\
         \x20           import ctypes\n\
         \x20           libc = ctypes.CDLL(None)\n\
         \x20           libc.getenv.restype = ctypes.c_char_p\n\
         \x20           raw = libc.getenv(variable.encode())\n\
         \x20           path = raw.decode() if raw else None\n\
         \x20       except Exception:\n\
         \x20           path = None\n\
         \x20   if path is None:\n\
         \x20       raise RuntimeError('SVP plugin path not set: ' + variable)\n\
         \x20   return path\n\
         \n\
         src_fps = {source:.6}\n\
         nvof = {nvof}\n\
         nvof_block = 8\n\
         smoothfps_params = '{smooth}'\n\
         super_params = '{supers}'\n\
         analyze_params = '{analyse}'\n\
         \n\
         {loads}\
         clip = video_in.std.Trim(length=5000000)\n\
         \n\
         def interpolate(clip):\n\
         \x20   input_um = clip.resize.Point(format=vs.YUV420P8, dither_type='random')\n\
         \x20   # SVP's optical flow analyses a picture exactly half the size of the video, at least 160x128, so the video is\n\
         \x20   # made a whole number of 8 pixels across and high, and scaled up first if it is too small for that.\n\
         \x20   scale = max(1, 2 * 160 / input_um.width, 2 * 128 / input_um.height)\n\
         \x20   width = math.ceil(input_um.width * scale / nvof_block) * nvof_block\n\
         \x20   height = math.ceil(input_um.height * scale / nvof_block) * nvof_block\n\
         \x20   if scale > 1:\n\
         \x20       input_m = input_um.resize.Bicubic(width=width, height=height, format=vs.YUV420P8)\n\
         \x20   else:\n\
         \x20       width = input_um.width // nvof_block * nvof_block\n\
         \x20       height = input_um.height // nvof_block * nvof_block\n\
         \x20       input_m = input_um.std.Crop(right=input_um.width - width, bottom=input_um.height - height)\n\
         \x20   input_m8 = input_m.resize.Bicubic(width=width // 2, height=height // 2, format=vs.YUV420P8)\n\
         {interpolate}\n\
         \x20   return smooth\n\
         \n\
         smooth = interpolate(clip)\n\
         smooth.set_output()\n",
        nvof = i32::from(nvof),
    )
}

/// The file name for `script`, which differs with its text. mpv keeps a filter whose options have not changed, so a
/// script with new contents has to be at a new path for mpv to load it, and one with the same contents is not reloaded.
pub fn script_name(script: &str) -> String {
    let mut hasher = DefaultHasher::new();
    script.hash(&mut hasher);
    format!("video-{:016x}.py", hasher.finish())
}

/// The mpv filter that runs the script at `path`. The path has mpv's `%length%` quoting, as it can hold the `:` and `,`
/// that otherwise end a filter option.
pub fn filter(path: &Path) -> String {
    let path = path.display().to_string();
    format!(
        "{FILTER_LABEL}:vapoursynth=file=%{}%{path}:buffered-frames={BUFFERED_FRAMES}:concurrent-frames={CONCURRENT_FRAMES}",
        path.len()
    )
}

/// Where the scripts are written: in the user's runtime directory, as mpv runs them as Python and another user must not
/// be able to supply them.
pub fn script_directory() -> PathBuf {
    glib::user_runtime_dir().join("rsimgv").join("svp")
}

/// Creates `directory` for only the user to reach, along with any parents it lacks. One that already exists is closed
/// to others as well.
pub fn create_private_directory(directory: &Path) -> std::io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(directory)?;
    std::fs::set_permissions(directory, Permissions::from_mode(0o700))
}

/// The SVP settings: whether it is on and how the output rate is chosen.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub enabled: bool,
    /// A directory of SVP's own plugin libraries, which replace the bundled ones, or empty to use the bundled ones.
    pub plugin_directory: PathBuf,
    pub rate: Rate,
    pub nvof: bool,
    /// How long after a seek the filter stays out, or `None` to keep it in through seeks.
    pub seek_bypass: Option<Duration>,
}

impl Config {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            enabled: settings.boolean("video.svp.enabled"),
            plugin_directory: PathBuf::from(settings.string("video.svp.plugin-directory").as_str()),
            rate: Rate {
                mode: Mode::from_name(&settings.string("video.svp.fps.mode")),
                target: settings.double("video.svp.fps.target"),
                minimum: f64::from(settings.int("video.svp.fps.minimum")),
                maximum: f64::from(settings.int("video.svp.fps.maximum")),
            },
            nvof: settings.boolean("video.svp.nvof"),
            seek_bypass: settings
                .boolean("video.svp.seek-bypass.enabled")
                .then(|| Duration::from_secs_f64(settings.double("video.svp.seek-bypass.delay"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate(mode: Mode) -> Rate {
        Rate { mode, target: 0.0, minimum: 60.0, maximum: 240.0 }
    }

    #[test]
    fn display_mode_divides_the_display_rate_by_the_speed() {
        // 60 Hz at half speed outputs 120 fps, so 60 frames a second are shown.
        assert_eq!(target_fps(&rate(Mode::Display), 24.0, 0.5, Some(60.0)), 120.0);
        // Without a display rate the source's rate is used, within the range.
        assert_eq!(target_fps(&rate(Mode::Display), 24.0, 1.0, None), 60.0);
    }

    #[test]
    fn variable_mode_scales_the_target_by_the_inverse_speed() {
        let fixed = Rate { mode: Mode::Variable, target: 120.0, minimum: 60.0, maximum: 240.0 };
        assert_eq!(target_fps(&fixed, 30.0, 2.0, None), 60.0);
        assert_eq!(target_fps(&fixed, 30.0, 1.0, None), 120.0);
    }

    #[test]
    fn the_output_stays_in_range_and_whole() {
        assert_eq!(target_fps(&rate(Mode::Default), 300.0, 1.0, None), 240.0);
        assert_eq!(target_fps(&rate(Mode::Display), 24.0, 0.7, Some(60.0)), 86.0);
    }

    #[test]
    fn inverted_or_nonfinite_bounds_do_not_panic() {
        // minimum > maximum (a settings edit can do this): the bounds swap instead of panicking.
        let inverted = Rate { mode: Mode::Default, target: 0.0, minimum: 240.0, maximum: 60.0 };
        assert_eq!(target_fps(&inverted, 24.0, 1.0, None), 60.0);
        assert_eq!(target_fps(&inverted, 300.0, 1.0, None), 240.0);
        // NaN bounds are no bound, not a panic.
        let nan = Rate { mode: Mode::Default, target: 0.0, minimum: f64::NAN, maximum: f64::NAN };
        assert_eq!(target_fps(&nan, 24.0, 1.0, None), 24.0);
    }

    #[test]
    fn the_script_carries_the_rate_and_the_plugins() {
        let plugins = Plugins { svp1: PathBuf::from("/p/svp1.so"), svp2: PathBuf::from("/p/svp2.so") };
        let text = script(&plugins, 23.976, 120.0, false);
        assert!(text.contains("src_fps = 23.976000"));
        assert!(text.contains("\"num\":1200000") || text.contains("num:1200000"));
        // The paths are passed in the environment, never interpolated into the Python.
        assert!(!text.contains("/p/svp1.so") && !text.contains("/p/svp2.so"), "{text}");
        assert!(text.contains("_plugin_path('RSIMGV_SVP1_PLUGIN')") && text.contains("_plugin_path('RSIMGV_SVP2_PLUGIN')"));
        assert!(text.contains("core.svp1.Analyse"));
        let nvof = script(&plugins, 30.0, 60.0, true);
        assert!(nvof.contains("SmoothFps_NVOF"));
    }

    #[test]
    fn a_quote_in_a_plugin_path_cannot_break_out_of_the_script() {
        let plugins = Plugins { svp1: PathBuf::from("/p/evil'); import os; #.so"), svp2: PathBuf::from("/p/svp2.so") };
        let text = script(&plugins, 24.0, 60.0, false);
        assert!(!text.contains("evil"), "{text}");
        // A different plugin set must still name the script differently, or mpv would keep the old filter.
        let other = Plugins { svp1: PathBuf::from("/q/svp1.so"), svp2: PathBuf::from("/p/svp2.so") };
        assert_ne!(script_name(&text), script_name(&script(&other, 24.0, 60.0, false)));
    }

    #[test]
    fn the_filter_quotes_the_script_path_by_its_length_in_bytes() {
        let text = filter(Path::new("/home/é,a:b/video.py"));
        assert!(text.contains(":vapoursynth=file=%21%/home/é,a:b/video.py:buffered-frames="), "{text}");
    }

    #[test]
    fn scripts_are_kept_in_the_runtime_directory() {
        assert!(script_directory().starts_with(glib::user_runtime_dir()));
    }

    #[test]
    fn the_private_directory_is_only_open_to_the_user() {
        let root = std::env::temp_dir().join(format!("rsimgv-svp-private-{}", std::process::id()));
        let directory = root.join("a/b");
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

        create_private_directory(&directory).unwrap();
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&directory), 0o700);

        // One that was left open is closed.
        std::fs::set_permissions(&directory, Permissions::from_mode(0o755)).unwrap();
        create_private_directory(&directory).unwrap();
        assert_eq!(mode(&directory), 0o700);

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn external_plugins_are_found_under_the_names_svp_uses() {
        let root = std::env::temp_dir().join(format!("rsimgv-svp-plugins-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("libsvpflow1_vs64.so"), b"").unwrap();
        std::fs::write(root.join("libsvpflow2.so"), b"").unwrap();

        let plugins = Plugins::find(&root).unwrap();
        assert_eq!(plugins.svp1, root.join("libsvpflow1_vs64.so"));
        assert_eq!(plugins.svp2, root.join("libsvpflow2.so"));

        // Both plugins are needed, so a directory with only one is not used.
        std::fs::remove_file(root.join("libsvpflow2.so")).unwrap();
        assert!(Plugins::find(&root).is_err());

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn scripts_are_named_by_their_contents() {
        let plugins = Plugins { svp1: PathBuf::from("/p/svp1.so"), svp2: PathBuf::from("/p/svp2.so") };
        let name =|target| script_name(&script(&plugins, 24.0, target, false));
        assert_eq!(name(60.0), name(60.0));
        assert_ne!(name(60.0), name(120.0), "mpv only reloads a script at a new path");
    }

    #[test]
    fn parameters_have_no_quotes_or_spaces() {
        assert_eq!(serialize(&json!({"a": {"b": 1}})), "{a:{b:1}}");
    }
}
