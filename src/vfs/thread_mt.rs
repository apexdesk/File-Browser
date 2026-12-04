//! Hilos de verdad en el navegador (variante `web_mt`): cada hilo es un Web Worker que comparte la
//! memoria del programa. `std::thread` no sabe crearlos en wasm32-unknown-unknown; esto da la misma
//! interfaz.
//!
//! El hilo de la página no puede quedarse esperando (el navegador lo aborta): ahí `join` y `sleep`
//! no bloquean de verdad y `scope` ejecuta su trabajo en el momento, como la variante sin hilos.
//! Los Workers se reutilizan: el que termina su trabajo vuelve a la reserva del hilo de la página.
use std::cell::RefCell;
use std::io;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

pub use std::thread::{Result, Thread, ThreadId, current, panicking, yield_now};

/// Pila de un hilo normal y de uno de decodificación (los que piden más con `stack_size`).
const STACK: usize = 2 << 20;
const BIG_STACK: usize = crate::thumbs::DECODE_STACK;

/// Lo que se da a un Worker: la función, ya en la memoria compartida.
type Task = Box<dyn FnOnce() + Send + 'static>;

/// Punto de entrada de un Worker (`fb_worker.js`): ejecuta la tarea `ptr`.
#[wasm_bindgen]
pub fn fb_thread_run(ptr: u32) {
    // SAFETY: `ptr` sale de `Box::into_raw` en `dispatch` y sólo se usa una vez.
    let task = unsafe { Box::from_raw(ptr as usize as *mut Task) };
    (*task)();
}

thread_local! {
    /// Workers libres del hilo de la página: (Worker, pila grande).
    static IDLE: RefCell<Vec<(web_sys::Worker, bool)>> = const { RefCell::new(Vec::new()) };
}

/// Tareas lanzadas desde otro hilo, a la espera de que la página les dé un Worker: un Worker creado
/// desde otro no arranca mientras su padre esté esperando (y el padre suele esperar a sus hijos).
static QUEUE: Mutex<Vec<(usize, bool)>> = Mutex::new(Vec::new());

fn new_worker(big: bool) -> io::Result<web_sys::Worker> {
    let opts = web_sys::WorkerOptions::new();
    opts.set_type(web_sys::WorkerType::Module);
    opts.set_name(if big { "fb-big" } else { "fb" });
    let w = web_sys::Worker::new_with_options("./fb_worker.js", &opts).map_err(|e| io::Error::other(format!("{e:?}")))?;
    // al acabar, el Worker avisa y vuelve a la reserva
    let wc = w.clone();
    let cb = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |_e: web_sys::MessageEvent| {
        IDLE.with_borrow_mut(|v| v.push((wc.clone(), big)));
    });
    w.set_onmessage(Some(cb.as_ref().unchecked_ref()));
    cb.forget();
    let onerr = Closure::<dyn FnMut(web_sys::ErrorEvent)>::new(move |e: web_sys::ErrorEvent| {
        web_sys::console::error_1(&format!("File Browser: un hilo falló: {}", e.message()).into());
    });
    w.set_onerror(Some(onerr.as_ref().unchecked_ref()));
    onerr.forget();
    // la primera vez: el módulo compilado, la memoria compartida y la pila del hilo
    let init = js_sys::Object::new();
    let set = |k: &str, v: &JsValue| {
        let _ = js_sys::Reflect::set(&init, &k.into(), v);
    };
    set("module", &wasm_bindgen::module());
    set("memory", &wasm_bindgen::memory());
    set("stack", &JsValue::from_f64((if big { BIG_STACK } else { STACK }) as f64));
    w.post_message(&init).map_err(|e| io::Error::other(format!("{e:?}")))?;
    Ok(w)
}

/// En la página: da la tarea `ptr` a un Worker libre (o a uno nuevo).
fn run_on_worker(ptr: usize, big: bool) -> io::Result<()> {
    let w = match IDLE.with_borrow_mut(|v| v.iter().position(|(_, b)| *b == big).map(|i| v.swap_remove(i).0)) {
        Some(w) => w,
        None => new_worker(big)?,
    };
    w.post_message(&JsValue::from_f64(ptr as f64)).map_err(|e| io::Error::other(format!("{e:?}")))
}

fn dispatch(task: Task, big: bool) -> io::Result<()> {
    let ptr = Box::into_raw(Box::new(task)) as usize;
    if !crate::vfs::is_main() {
        // la página la recoge en su próximo ciclo (`install_ticker`, cada 25 ms)
        QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push((ptr, big));
        return Ok(());
    }
    run_on_worker(ptr, big).inspect_err(|_| {
        // SAFETY: la tarea no llegó a ningún Worker
        drop(unsafe { Box::from_raw(ptr as *mut Task) });
    })
}

/// En la página, a menudo: reparte las tareas que lanzaron otros hilos.
pub fn drain_queue() {
    let items = match QUEUE.try_lock() {
        Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
        _ => return,
    };
    for (ptr, big) in items {
        if let Err(e) = run_on_worker(ptr, big) {
            // sin Worker no hay dónde ejecutarla (ni aquí: podría esperar a otro hilo y la página no
            // puede esperar); se avisa y se suelta
            web_sys::console::error_1(&format!("File Browser: no se pudo crear un hilo: {e}").into());
            // SAFETY: la tarea no llegó a ningún Worker
            drop(unsafe { Box::from_raw(ptr as *mut Task) });
        }
    }
}

/// El resultado de un hilo.
struct Packet<T> {
    result: Mutex<Option<T>>,
    done: AtomicBool,
    cv: Condvar,
}

impl<T> Packet<T> {
    fn new() -> Arc<Self> {
        Arc::new(Packet { result: Mutex::new(None), done: AtomicBool::new(false), cv: Condvar::new() })
    }

    fn put(&self, v: T) {
        *self.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
        self.done.store(true, Ordering::Release);
        self.cv.notify_all();
    }

    fn take(&self) -> Option<T> {
        if crate::vfs::is_main() {
            // la página no puede dormir: espera activa (sólo pasa con trabajos breves)
            while !self.done.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            return self.result.try_lock().ok().and_then(|mut r| r.take());
        }
        let mut r = self.result.lock().unwrap_or_else(|e| e.into_inner());
        while !self.done.load(Ordering::Acquire) {
            r = self.cv.wait(r).unwrap_or_else(|e| e.into_inner());
        }
        r.take()
    }
}

pub struct JoinHandle<T> {
    packet: Arc<Packet<T>>,
}

impl<T> JoinHandle<T> {
    pub fn join(self) -> Result<T> {
        // sin resultado: el hilo abortó (en wasm un pánico no se desenrolla)
        self.packet.take().ok_or_else(|| Box::new("el hilo terminó sin resultado") as Box<dyn std::any::Any + Send>)
    }

    pub fn is_finished(&self) -> bool {
        self.packet.done.load(Ordering::Acquire)
    }
}

fn spawn_inner<F, T>(f: F, big: bool) -> io::Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let packet = Packet::new();
    let p = packet.clone();
    dispatch(Box::new(move || p.put(f())), big)?;
    Ok(JoinHandle { packet })
}

pub fn spawn<F, T>(f: F) -> JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    spawn_inner(f, false).expect("no se pudo crear un Worker")
}

/// Dormir: en un Worker, de verdad; en la página no se puede (los fotogramas siguen su curso).
/// `std::thread::sleep` no sirve aquí: la biblioteca estándar del navegador no sabe la hora.
pub fn sleep(d: Duration) {
    if crate::vfs::is_main() || d.is_zero() {
        return;
    }
    thread_local! {
        static CELL: js_sys::Int32Array = js_sys::Int32Array::new(&js_sys::SharedArrayBuffer::new(4));
    }
    // nadie escribe en la celda: espera el plazo entero
    CELL.with(|c| {
        let _ = js_sys::Atomics::wait_with_timeout(c, 0, 0, d.as_secs_f64() * 1000.0);
    });
}

/// `Receiver::recv_timeout` (que en el navegador pide la hora a `std` y falla): mira el canal cada
/// poco hasta que llega algo o vence el plazo.
pub fn recv_timeout<T>(rx: &std::sync::mpsc::Receiver<T>, d: Duration) -> std::result::Result<T, std::sync::mpsc::RecvTimeoutError> {
    use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
    let end = web_time::Instant::now() + d;
    loop {
        match rx.try_recv() {
            Ok(v) => return Ok(v),
            Err(TryRecvError::Disconnected) => return Err(RecvTimeoutError::Disconnected),
            Err(TryRecvError::Empty) => {}
        }
        let now = web_time::Instant::now();
        if now >= end {
            return Err(RecvTimeoutError::Timeout);
        }
        sleep((end - now).min(Duration::from_millis(50)));
    }
}

/// Núcleos del equipo según el navegador (tope 8: cada hilo es un Worker con su copia del módulo).
pub fn available_parallelism() -> io::Result<std::num::NonZeroUsize> {
    let n = js_sys::Reflect::get(&js_sys::global(), &"navigator".into())
        .and_then(|nav| js_sys::Reflect::get(&nav, &"hardwareConcurrency".into()))
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(4.0) as usize;
    Ok(std::num::NonZeroUsize::new(n.clamp(1, 8)).unwrap_or(std::num::NonZeroUsize::MIN))
}

#[derive(Debug, Default)]
pub struct Builder {
    big: bool,
}

impl Builder {
    pub fn new() -> Builder {
        Builder::default()
    }

    pub fn name(self, _name: String) -> Builder {
        self
    }

    pub fn stack_size(self, size: usize) -> Builder {
        Builder { big: size > STACK }
    }

    pub fn spawn<F, T>(self, f: F) -> io::Result<JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        spawn_inner(f, self.big)
    }
}

// ---------- hilos con ámbito ----------

pub struct Scope<'scope, 'env: 'scope> {
    /// hilos aún en marcha
    pending: Arc<(Mutex<usize>, Condvar)>,
    /// en la página: todo se hace en el momento
    inline: bool,
    scope: PhantomData<&'scope mut &'scope ()>,
    env: PhantomData<&'env mut &'env ()>,
}

pub struct ScopedJoinHandle<'scope, T> {
    packet: Arc<Packet<T>>,
    scope: PhantomData<&'scope ()>,
}

impl<T> ScopedJoinHandle<'_, T> {
    pub fn join(self) -> Result<T> {
        self.packet.take().ok_or_else(|| Box::new("el hilo terminó sin resultado") as Box<dyn std::any::Any + Send>)
    }
}

impl<'scope> Scope<'scope, '_> {
    pub fn spawn<F, T>(&'scope self, f: F) -> ScopedJoinHandle<'scope, T>
    where
        F: FnOnce() -> T + Send + 'scope,
        T: Send + 'scope,
    {
        let packet = Packet::new();
        if self.inline {
            packet.put(f());
            return ScopedJoinHandle { packet, scope: PhantomData };
        }
        let p = packet.clone();
        let pending = self.pending.clone();
        *pending.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        let task: Box<dyn FnOnce() + Send + 'scope> = Box::new(move || {
            p.put(f());
            drop(p);
            let mut n = pending.0.lock().unwrap_or_else(|e| e.into_inner());
            *n -= 1;
            pending.1.notify_all();
        });
        // SAFETY: `scope` no vuelve hasta que todas las tareas han terminado (`pending` a cero), así
        // que lo prestado con vida 'scope sigue vivo mientras la tarea corre.
        let task: Task = unsafe { std::mem::transmute::<Box<dyn FnOnce() + Send + 'scope>, Task>(task) };
        if let Err(task) = dispatch_or_back(task) {
            // sin Workers: aquí mismo
            task();
        }
        ScopedJoinHandle { packet, scope: PhantomData }
    }
}

/// Como `dispatch`, pero devuelve la tarea si no se pudo lanzar.
fn dispatch_or_back(task: Task) -> std::result::Result<(), Task> {
    let slot = Arc::new(Mutex::new(Some(task)));
    let s2 = slot.clone();
    let wrapped: Task = Box::new(move || {
        if let Some(t) = s2.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t();
        }
    });
    match dispatch(wrapped, false) {
        Ok(()) => Ok(()),
        Err(_) => Err(slot.lock().unwrap_or_else(|e| e.into_inner()).take().expect("tarea sin lanzar")),
    }
}

pub fn scope<'env, F, T>(f: F) -> T
where
    F: for<'scope> FnOnce(&'scope Scope<'scope, 'env>) -> T,
{
    let s = Scope { pending: Arc::new((Mutex::new(0), Condvar::new())), inline: crate::vfs::is_main(), scope: PhantomData, env: PhantomData };
    let r = f(&s);
    let (m, cv) = &*s.pending;
    let mut n = m.lock().unwrap_or_else(|e| e.into_inner());
    while *n > 0 {
        n = cv.wait(n).unwrap_or_else(|e| e.into_inner());
    }
    r
}
