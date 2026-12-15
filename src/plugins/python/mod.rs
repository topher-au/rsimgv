//! The Python backend: embeds CPython, imports plugin modules, and routes callbacks.

use std::path::Path;

use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyList};
use serde_json::Value;

use gtk::glib::translate::ToGlibPtr;

use super::manifest::Manifest;
use super::bridge;

pub(crate) mod api;
pub mod vfs;

use super::PluginCtx;

pub struct PythonPlugin {
    pub generation: u64,
    pub module_name: String,
    /// The `sys.path` entry inserted for this plugin, removed on purge.
    pub sys_path: Option<String>,
    pub instance: Py<PyAny>,
}

/// The module name a plugin is imported under. It is prefixed so a plugin cannot shadow a normal module and so a
/// reload can remove exactly its modules from `sys.modules`. `-` and `.` are escaped unambiguously
/// (`_dash_`, `_dot_`), so `a-b` and `a.b` name distinct module trees.
pub fn module_name(id: &str) -> String {
    let suffix: String = id
        .chars()
        .map(|c| match c {
            '-' => "_dash_".to_owned(),
            '.' => "_dot_".to_owned(),
            '_' => "__".to_owned(),
            c if c.is_ascii_alphanumeric() => c.to_string(),
            _ => "_".to_owned(),
        })
        .collect();
    format!("rsimgv_plugin_{suffix}")
}

/// The pre-escaping module name, kept so a purge during the transition removes modules imported under the old
/// scheme as well as the new one.
pub fn legacy_module_name(id: &str) -> String {
    let suffix: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("rsimgv_plugin_{suffix}")
}

pub fn init() -> Result<(), String> {
    Python::attach(|py| {
        api::install(py).map_err(|err| err.to_string())?;
        unsafe { bridge::init() }.map_err(|err| format!("PyGObject is unavailable: {err}"))
    })
}

pub fn load_plugin(manifest: &Manifest, dir: &Path, generation: u64) -> Result<PythonPlugin, String> {
    Python::attach(|py| load_inner(py, manifest, dir, generation)).map_err(|err| err.to_string())
}

fn load_inner(py: Python<'_>, manifest: &Manifest, dir: &Path, generation: u64) -> PyResult<PythonPlugin> {
    api::install(py)?;
    let module_name = module_name(&manifest.id);
    let sys_path = add_sys_path(py, dir)?;
    remove_modules(py, &module_name)?;
    remove_modules(py, &legacy_module_name(&manifest.id))?;

    let entry = manifest.entry_path(dir);
    let importlib = py.import("importlib.util")?;
    let spec = importlib
        .getattr("spec_from_file_location")?
        .call1((&module_name, entry.to_string_lossy().into_owned()))?;
    let module = importlib.getattr("module_from_spec")?.call1((&spec,))?;
    sys_modules(py)?.bind(py).set_item(&module_name, &module)?;
    spec.getattr("loader")?.call_method1("exec_module", (&module,))?;

    let instance: Py<PyAny> = if module.hasattr("create_plugin")? {
        module.getattr("create_plugin")?.call0()?.unbind()
    } else {
        module.getattr("Plugin")?.call0()?.unbind()
    };

    let ctx = PluginCtx::new(&manifest.id, generation);
    super::run_with_ctx(&ctx, || {
        instance.bind(py).call_method1("activate", (py.None(),))?;
        Ok(())
    })?;

    Ok(PythonPlugin { generation, module_name, sys_path, instance })
}

/// Inserts `dir` at the front of `sys.path` and returns the entry inserted, or `None` if it was already there
/// (recorded on the plugin so a purge removes exactly what loading added).
fn add_sys_path(py: Python<'_>, dir: &Path) -> PyResult<Option<String>> {
    let path = py.import("sys")?.getattr("path")?.cast::<PyList>()?.clone();
    let text = dir.to_string_lossy().into_owned();
    if path.iter().any(|item| item.extract::<String>().is_ok_and(|item| item == text)) {
        return Ok(None);
    }
    path.insert(0, &text)?;
    Ok(Some(text))
}

fn remove_sys_path(py: Python<'_>, text: &str) {
    if let Ok(sys) = py.import("sys") {
        if let Ok(path) = sys.getattr("path") {
            if let Ok(path) = path.cast::<PyList>() {
                let _ = path.call_method1("remove", (text,));
            }
        }
    }
}

fn sys_modules(py: Python<'_>) -> PyResult<Py<PyDict>> {
    Ok(py.import("sys")?.getattr("modules")?.cast::<PyDict>().map_err(PyErr::from)?.clone().unbind())
}

fn remove_modules(py: Python<'_>, module_name: &str) -> PyResult<()> {
    let modules = sys_modules(py)?;
    let modules = modules.bind(py);
    let keys: Vec<String> = modules
        .keys()
        .iter()
        .filter_map(|key| key.extract::<String>().ok())
        .filter(|key| key == module_name || key.starts_with(&format!("{module_name}.")))
        .collect();
    for key in keys {
        modules.del_item(key)?;
    }
    py.import("importlib")?.call_method0("invalidate_caches")?;
    Ok(())
}

/// Removes a plugin's modules after `deactivate`, so the next reload imports fresh code: both the current and
/// the legacy module names, and the `sys.path` entry its loading inserted.
pub fn purge(module_name: &str, legacy_name: &str, sys_path: Option<&str>) {
    Python::attach(|py| {
        let _ = remove_modules(py, module_name);
        if legacy_name != module_name {
            let _ = remove_modules(py, legacy_name);
        }
        if let Some(text) = sys_path {
            remove_sys_path(py, text);
        }
        let _ = py.import("gc").and_then(|gc| gc.call_method0("collect"));
    });
}

/// The provider that serves `scheme` with what the plugin's `create_filesystem(scheme)` returns.
pub fn create_filesystem(
    instance: &Py<PyAny>,
    ctx: &PluginCtx,
    scheme: &str,
) -> Result<vfs::PythonProvider, String> {
    Python::attach(|py| {
        super::run_with_ctx(ctx, || {
            let object = instance.bind(py).call_method1("create_filesystem", (scheme,))?.unbind();
            vfs::PythonProvider::new(py, &ctx.id, ctx.generation, object)
        })
        .map_err(|err: PyErr| {
            err.print(py);
            err.to_string()
        })
    })
}

pub fn deactivate(instance: &Py<PyAny>, ctx: &PluginCtx) -> Result<(), String> {
    Python::attach(|py| {
        super::run_with_ctx(ctx, || {
            instance.bind(py).call_method0("deactivate")?;
            Ok(())
        })
        .map_err(|err: PyErr| {
            err.print(py);
            err.to_string()
        })
    })
}

pub fn invoke_action(
    instance: &Py<PyAny>,
    ctx: &PluginCtx,
    action: &str,
    context: &Value,
) -> Result<(), String> {
    Python::attach(|py| {
        super::run_with_ctx(ctx, || {
            let context = api::value_to_py(py, context)?;
            instance.bind(py).call_method1("invoke_action", (action, context))?;
            Ok(())
        })
        .map_err(|err: PyErr| {
            err.print(py);
            err.to_string()
        })
    })
}

pub fn on_event(
    instance: &Py<PyAny>,
    ctx: &PluginCtx,
    name: &str,
    data: &Value,
) -> Result<(), String> {
    Python::attach(|py| {
        super::run_with_ctx(ctx, || {
            let data = api::value_to_py(py, data)?;
            instance.bind(py).call_method1("on_event", (name, data))?;
            Ok(())
        })
        .map_err(|err: PyErr| {
            err.print(py);
            err.to_string()
        })
    })
}

pub fn create_panel(
    instance: &Py<PyAny>,
    ctx: &PluginCtx,
    panel_id: &str,
    instance_id: u64,
    container: &gtk::Box,
    context: &Value,
) -> Result<(), String> {
    Python::attach(|py| {
        super::run_with_ctx(ctx, || {
            let pointer =
                <gtk::Box as ToGlibPtr<*mut gtk::ffi::GtkBox>>::to_glib_none(container).0 as *mut std::ffi::c_void;
            let object = unsafe { bridge::widget_to_py(pointer) };
            if object.is_null() {
                return Err(pyo3::exceptions::PyRuntimeError::new_err("could not wrap the panel container"));
            }
            let container = unsafe { pyo3::Bound::<PyAny>::from_owned_ptr(py, object).unbind() };
            let context = api::value_to_py(py, context)?;
            instance
                .bind(py)
                .call_method1("create_panel", (panel_id, instance_id, container, context))?;
            Ok(())
        })
        .map_err(|err: PyErr| {
            err.print(py);
            err.to_string()
        })
    })
}

pub fn panel_destroyed(instance: &Py<PyAny>, ctx: &PluginCtx, panel_id: &str, instance_id: u64) -> Result<(), String> {
    Python::attach(|py| {
        super::run_with_ctx(ctx, || {
            instance.bind(py).call_method1("panel_destroyed", (panel_id, instance_id))?;
            Ok(())
        })
        .map_err(|err: PyErr| {
            err.print(py);
            err.to_string()
        })
    })
}

/// Runs an idle-queued callback. With a context, the callback runs as its plugin (the pump has already dropped
/// stale generations); without one (a worker thread queued it with none captured) it runs as before.
pub fn run_idle(callback: Py<PyAny>, ctx: Option<&PluginCtx>) {
    Python::attach(|py| {
        let run = |py: Python<'_>| match callback.bind(py).call0() {
            Ok(_) => Ok(()),
            Err(err) => Err(err),
        };
        let result = match ctx {
            Some(ctx) => super::run_with_ctx(ctx, || run(py)),
            None => run(py),
        };
        if let Err(err) = result {
            err.print(py);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_names_escape_dashes_and_dots_unambiguously() {
        assert_eq!(module_name("a-b"), "rsimgv_plugin_a_dash_b");
        assert_eq!(module_name("a.b"), "rsimgv_plugin_a_dot_b");
        assert_ne!(module_name("a-b"), module_name("a.b"));
        assert_ne!(module_name("a-b"), module_name("a_b"));
        assert_eq!(legacy_module_name("a-b"), "rsimgv_plugin_a_b");
        assert_eq!(legacy_module_name("a.b"), "rsimgv_plugin_a_b");
    }
}
