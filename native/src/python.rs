use pyo3::prelude::*;
use std::collections::HashMap;
use std::ffi::CString;
use std::sync::{Arc, LazyLock, RwLock};

pub struct PythonManager {
    // 存 Arc<PyObject> 而不是裸 PyObject：Py<T> 在 PyO3 0.24 不实现 Clone
    // （引用计数要 GIL），而 Arc::clone 是纯原子操作，可以在持锁时安全调用。
    functions: Arc<RwLock<HashMap<String, Arc<PyObject>>>>,
}

static INSTANCE: LazyLock<PythonManager> = LazyLock::new(PythonManager::new);

impl PythonManager {
    pub fn new() -> Self {
        Self {
            functions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn instance() -> &'static Self {
        &INSTANCE
    }

    fn register_fn(&self, key: &str, function: PyObject) -> PyResult<()> {
        let mut functions = self.functions.write().unwrap();
        functions.insert(key.to_string(), Arc::new(function));
        Ok(())
    }

    fn unregister_fn(&self, key: &str) -> PyResult<()> {
        let mut functions = self.functions.write().unwrap();
        functions.remove(key);
        Ok(())
    }

    pub fn call_fn(&self, key: &str, arg: Option<PyObject>) -> PyResult<PyObject> {
        // 克隆必须发生在锁作用域内、调用必须发生在锁作用域外。
        //
        // 反面教材（2026-11-20 实测死锁）：原来把 `function.call0(py)` 写在
        // `functions.read()` 的保护范围里。回调执行期间读锁不释放，而 PyO3 被
        // Python 调用时又握着 GIL。于是：
        //   线程 B（数据线程）：持读锁 → 要 GIL 才能跑回调
        //   线程 A（HTTP 线程）：持 GIL → 调 unregister_fn 要写锁
        // 两边各持一把、各等一把，整个解释器冻住，HTTP 服务再也不响应。
        //
        // 锁内只做 `Arc::clone`（原子引用计数 +1），不执行任何用户代码，安全。
        let function = {
            let functions = self.functions.read().unwrap();
            functions.get(key).map(Arc::clone)
        };
        match function {
            Some(function) => Python::with_gil(|py| match arg {
                None => function.call0(py),
                Some(arg) => function.call1(py, (arg,)),
            }),
            None => Err(pyo3::exceptions::PyKeyError::new_err(format!(
                "未找到函数: {}",
                key
            ))),
        }
    }

    pub fn log(&self, text: String) {
        Python::with_gil(|py| {
            let result: PyResult<()> = (|| {
                let module = py.import("core.utils.logger")?;
                let logger = module.getattr("logger")?;
                logger.call_method1("info", (text.as_str(),))?;
                Ok(())
            })();
            let _ = result;
        });
    }

    pub fn log_error(&self, text: String) {
        Python::with_gil(|py| {
            let result: PyResult<()> = (|| {
                let module = py.import("core.utils.logger")?;
                let logger = module.getattr("logger")?;
                logger.call_method1("error", (text.as_str(),))?;
                Ok(())
            })();
            let _ = result;
        });
    }

    pub fn eval(&self, script: &str) -> PyResult<()> {
        Python::with_gil(|py| {
            let c_script = CString::new(script)?;
            py.run(&c_script, None, None)?;
            Ok(())
        })
    }
}

#[pyfunction]
fn register_fn(key: &str, function: PyObject) -> PyResult<()> {
    PythonManager::instance().register_fn(key, function)
}

#[pyfunction]
fn unregister_fn(key: &str) -> PyResult<()> {
    PythonManager::instance().unregister_fn(key)
}

pub fn init_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(register_fn, m)?)?;
    m.add_function(wrap_pyfunction!(unregister_fn, m)?)?;
    Ok(())
}
