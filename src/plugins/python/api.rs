//! The `rsimgv` module Python plugins import: host calls, notifications, UI helpers and reloads.

use std::cell::RefCell;
use std::time::Duration;

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyModule};
use serde_json::{json, Value};
#[derive(Clone)]
struct Context {
    plugin: String,
    generation: u64,
    action_token: Option<u64>,
}

thread_local! {
    static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) };
}

/// Sets the plugin the following Python calls belong to, and restores the previous context afterwards.
#[allow(dead_code)]
pub fn with_context<T>(plugin: &str, generation: u64, f: impl FnOnce() -> PyResult<T>) -> PyResult<T> {
    with_context_token(plugin, generation, None, f)
}

/// As `with_context`, also carrying the in-flight sync-action token (if any) so `rsimgv.action_done` without an
/// explicit token resolves to it on this thread.
pub fn with_context_token<T>(
    plugin: &str,
    generation: u64,
    action_token: Option<u64>,
    f: impl FnOnce() -> PyResult<T>,
) -> PyResult<T> {
    let previous = CONTEXT.with(|current| {
        current.replace(Some(Context { plugin: plugin.to_owned(), generation, action_token }))
    });
    let result = f();
    CONTEXT.with(|current| *current.borrow_mut() = previous);
    result
}

/// The plugin a sync action's token belongs to, as the plugin manager's `run_with_ctx` installs it.
pub fn run_with_ctx<T>(ctx: &crate::plugins::PluginCtx, f: impl FnOnce() -> PyResult<T>) -> PyResult<T> {
    with_context_token(&ctx.id, ctx.generation, ctx.action_token, f)
}

fn current() -> Option<Context> {
    CONTEXT.with(|current| current.borrow().clone())
}

/// The context the calling thread is running as, if any: captured where a callback is registered and restored
/// where it runs, so every entry point (`ui.connect`, timeouts, the idle pump, signal callbacks) sees `host`.
pub fn current_ctx() -> Option<crate::plugins::PluginCtx> {
    current().map(|context| {
        let mut ctx = crate::plugins::PluginCtx::new(&context.plugin, context.generation);
        ctx.action_token = context.action_token;
        ctx
    })
}

fn current_id() -> PyResult<String> {
    current().map(|context| context.plugin).ok_or_else(|| {
        PyRuntimeError::new_err("plugin context is missing; call this from a plugin callback")
    })
}

/// Creates and registers the `rsimgv` module in `sys.modules`. Idempotent.
pub fn install(py: Python<'_>) -> PyResult<()> {
    let modules = py.import("sys")?.getattr("modules")?.cast::<PyDict>().map_err(PyErr::from)?.clone();
    if modules.contains("rsimgv")? {
        return Ok(());
    }

    let module = PyModule::new(py, "rsimgv")?;
    module.add("__version__", env!("CARGO_PKG_VERSION"))?;
    module.add_class::<Host>()?;
    module.add_class::<Ui>()?;
    module.add("host", Py::new(py, Host)?)?;
    module.add("ui", Py::new(py, Ui)?)?;
    module.add_function(wrap_pyfunction!(notify, &module)?)?;
    module.add_function(wrap_pyfunction!(request_reload, &module)?)?;
    module.add_function(wrap_pyfunction!(action_done, &module)?)?;
    module.add_function(wrap_pyfunction!(call_with_context, &module)?)?;
    let filesystems = super::vfs::module(py)?;
    module.add("vfs", &filesystems)?;
    modules.set_item("rsimgv.vfs", &filesystems)?;
    // The wrapper `Ui::connect` hands to GTK in place of the plugin's own callable, so a signal callback runs
    // with its plugin's context installed.
    let dict = module.dict();
    py.run(
        c"def _make_wrapper(callback, plugin, generation, token):\n    def wrapped(*args, **kwargs):\n        return _call_with_context(plugin, generation, token, callback, args, kwargs)\n    return wrapped\n\ndef _invoke(callback, args, kwargs):\n    return callback(*args, **(kwargs or {}))\n",
        Some(&dict),
        None,
    )?;
    modules.set_item("rsimgv", &module)?;
    Ok(())
}

/// Runs `callback` with `(plugin, generation, token)` as the context. The machinery behind the wrapper
/// `Ui::connect` registers with GTK; not part of the documented plugin API.
#[pyfunction(name = "_call_with_context")]
#[pyo3(signature = (plugin, generation, token, callback, args, kwargs=None))]
fn call_with_context(
    py: Python<'_>,
    plugin: String,
    generation: u64,
    token: Option<u64>,
    callback: Py<PyAny>,
    args: Py<PyAny>,
    kwargs: Option<Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    with_context_token(&plugin, generation, token, || {
        let invoke = py.import("rsimgv")?.getattr("_invoke")?;
        let kwargs = match &kwargs {
            Some(kwargs) if !kwargs.bind(py).is_none() => kwargs.clone_ref(py),
            _ => py.None(),
        };
        invoke.call1((callback.clone_ref(py), args.clone_ref(py), kwargs)).map(|value| value.unbind())
    })
}

pub fn value_to_py(py: Python<'_>, value: &Value) -> PyResult<Py<PyAny>> {
    let json = py.import("json")?;
    Ok(json.call_method1("loads", (value.to_string(),))?.unbind())
}

pub fn py_to_value(object: &Bound<'_, PyAny>) -> PyResult<Value> {
    let json = object.py().import("json")?;
    let text: String = json.call_method1("dumps", (object,))?.extract()?;
    serde_json::from_str(&text).map_err(|err| PyValueError::new_err(err.to_string()))
}

/// The host object exposed as `rsimgv.host`.
#[pyclass]
pub struct Host;

#[pymethods]
impl Host {
    #[getter]
    fn plugin_id(&self) -> Option<String> {
        current().map(|context| context.plugin)
    }

    #[getter]
    fn generation(&self) -> u64 {
        current().map_or(0, |context| context.generation)
    }

    /// The token of the sync action this context is running for, if any. A plugin that finishes an action on
    /// its own worker thread passes it to `rsimgv.action_done(result, token=...)` (also in the action context
    /// as `action_token`); on the GTK thread the token is not needed.
    #[getter]
    fn action_token(&self) -> Option<u64> {
        current().and_then(|context| context.action_token)
    }

    #[pyo3(signature = (method, params=None))]
    fn call(&self, py: Python<'_>, method: String, params: Option<Py<PyAny>>) -> PyResult<Py<PyAny>> {
        if !gtk::glib::MainContext::default().is_owner() {
            return Err(PyRuntimeError::new_err("host.call must run on the GTK main thread"));
        }
        let params = match params {
            Some(params) => py_to_value(params.bind(py))?,
            None => Value::Object(serde_json::Map::new()),
        };
        let result = crate::plugins::host_call(&method, &params).map_err(PyRuntimeError::new_err)?;
        value_to_py(py, &result)
    }

    fn log(&self, level: String, message: String) {
        eprintln!("rsimgv: plugin {level}: {message}");
    }

    fn config_path(&self) -> PyResult<String> {
        Ok(crate::plugins::config_path(&current_id()?))
    }
}

/// The UI object exposed as `rsimgv.ui`.
#[pyclass]
pub struct Ui;

fn main_thread() -> PyResult<()> {
    if gtk::glib::MainContext::default().is_owner() {
        Ok(())
    } else {
        Err(PyRuntimeError::new_err("this rsimgv.ui call must run on the GTK main thread"))
    }
}

#[pymethods]
impl Ui {
    /// Connects a GTK signal and records it so a reload disconnects it. The callback runs with this plugin's
    /// context, so `host.config_path()`, `host.plugin_id` and friends work inside it.
    fn connect(&self, py: Python<'_>, widget: Py<PyAny>, signal: String, callback: Py<PyAny>) -> PyResult<u64> {
        main_thread()?;
        let ctx = current_ctx().ok_or_else(|| {
            PyRuntimeError::new_err("plugin context is missing; call this from a plugin callback")
        })?;
        let wrapped = match py.import("rsimgv") {
            Ok(module) => module
                .getattr("_make_wrapper")?
                .call1((callback.clone_ref(py), ctx.id.clone(), ctx.generation, ctx.action_token))?
                .unbind(),
            Err(_) => callback.clone_ref(py),
        };
        let id: u64 = widget.bind(py).call_method1("connect", (signal, wrapped))?.extract()?;
        crate::plugins::track_signal(&ctx, widget, id);
        Ok(id)
    }

    /// Queues a callable for the GTK main thread, capturing this thread's plugin context (if any) so the
    /// pump runs it as that plugin and drops it if the plugin has since reloaded or been disabled. Safe from
    /// a plugin worker thread; a worker has no context to capture and its callable runs context-free, as before.
    fn idle_add(&self, callback: Py<PyAny>) -> PyResult<u64> {
        crate::plugins::queue_idle_ctx(current_ctx(), callback);
        Ok(0)
    }

    /// Runs a callable every `ms` milliseconds until it returns false. The callback runs with this plugin's
    /// context, and its source id is untracked on removal and on natural expiry alike.
    fn timeout_add(&self, ms: u64, callback: Py<PyAny>) -> PyResult<u32> {
        main_thread()?;
        let ctx = current_ctx().ok_or_else(|| {
            PyRuntimeError::new_err("plugin context is missing; call this from a plugin callback")
        })?;
        let slot = std::rc::Rc::new(RefCell::new(None::<u32>));
        let expiry_slot = slot.clone();
        let tracked_ctx = ctx.clone();
        let source = gtk::glib::timeout_add_local(Duration::from_millis(ms.max(1)), move || {
            let callback_ctx = ctx.clone();
            let again = Python::attach(|py| {
                let call = |py: Python<'_>| match callback.bind(py).call0() {
                    Ok(value) => Ok(value.is_truthy().unwrap_or(false)),
                    Err(err) => Err(err),
                };
                match run_with_ctx(&callback_ctx, || call(py)) {
                    Ok(again) => again,
                    Err(err) => {
                        err.print(py);
                        false
                    }
                }
            });
            if again {
                gtk::glib::ControlFlow::Continue
            } else {
                // Natural expiry: forget the id before the source goes away, so an unload never removes a
                // stale (possibly recycled) id.
                if let Some(id) = *expiry_slot.borrow() {
                    crate::plugins::untrack_source(id);
                }
                gtk::glib::ControlFlow::Break
            }
        });
        let raw = source.as_raw();
        *slot.borrow_mut() = Some(raw);
        crate::plugins::track_source(&tracked_ctx, raw);
        Ok(raw)
    }

    fn source_remove(&self, id: u32) {
        crate::plugins::untrack_source(id);
        unsafe { gtk::glib::ffi::g_source_remove(id) };
    }

    fn disconnect_all(&self) -> PyResult<()> {
        main_thread()?;
        crate::plugins::disconnect_signals(&current_id()?);
        Ok(())
    }
}

/// Shows a message over the window.
#[pyfunction]
#[pyo3(signature = (text, level="info", seconds=4.0))]
fn notify(text: String, level: &str, seconds: f64) -> PyResult<()> {
    let params = json!({"text": text, "level": level, "seconds": seconds});
    crate::plugins::host_call("messages.show", &params).map_err(PyRuntimeError::new_err)?;
    Ok(())
}

/// Asks the host to reload the calling plugin after the current callback returns.
#[pyfunction]
fn request_reload() -> PyResult<()> {
    let id = current_id()?;
    crate::plugins::request_reload(&id);
    Ok(())
}

/// Reports the result of an action. An IPC `actions.run` waits for this and returns it to the caller.
/// A dictionary with an `error` key is returned as an error; any other value is returned as the result.
///
/// `token` (also spelled `action_token`) names the sync invocation being completed: pass the token captured
/// from the action context (`context["action_token"]`) or `rsimgv.host.action_token` when finishing from a
/// worker thread, where there is no context. Without a token, the call resolves to this thread's in-flight
/// sync action (the GTK-thread case), and failing that to the oldest still-pending action — the legacy
/// single-flight behaviour existing plugins rely on.
#[pyfunction]
#[pyo3(signature = (result=None, token=None, action_token=None))]
fn action_done(
    py: Python<'_>,
    result: Option<Py<PyAny>>,
    token: Option<u64>,
    action_token: Option<u64>,
) -> PyResult<()> {
    let value = match result {
        Some(result) => py_to_value(result.bind(py))?,
        None => Value::Null,
    };
    crate::plugins::action_done_token(value, token.or(action_token), current_ctx());
    Ok(())
}
