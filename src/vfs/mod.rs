//! Acceso a archivos y a hilos que sirve igual en escritorio y en el navegador.
//!
//! En escritorio son `std::fs` y `std::thread` sin más. En WebAssembly no hay disco: los archivos son
//! los del equipo que sirve la página (`filebrowser-server`, preguntándole por XHR síncrono). Hilos
//! hay en la variante `web_mt` (Web Workers con memoria compartida, si la página está aislada: HTTPS
//! o localhost); en la `web_st` el trabajo que iría a otro hilo se hace en el momento.
/// ¿Corre en el navegador? (sin terminal, papelera, servidores SFTP ni ventanas propias)
pub const WEB: bool = cfg!(target_arch = "wasm32");

/// ¿Pantalla táctil en el navegador (móvil, tableta)? Ahí la interfaz empieza en modo táctil y sin la
/// barra lateral en pantallas estrechas, como en Android. Fuera de la web, siempre `false`.
pub fn touch_web() -> bool {
    #[cfg(target_arch = "wasm32")]
    return web_sys::window().map(|w| w.navigator().max_touch_points() > 0).unwrap_or(false);
    #[cfg(not(target_arch = "wasm32"))]
    false
}

use std::io;
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
pub use std::{fs, thread};

#[cfg(target_arch = "wasm32")]
pub mod fs;
#[cfg(target_arch = "wasm32")]
pub mod net;
#[cfg(web_st)]
pub mod thread;
#[cfg(web_mt)]
#[path = "thread_mt.rs"]
pub mod thread;
pub mod sync;

/// `Receiver::recv_timeout` que también sirve en un Worker (`web_mt`).
#[cfg(not(web_mt))]
pub fn recv_timeout<T>(rx: &std::sync::mpsc::Receiver<T>, d: std::time::Duration) -> Result<T, std::sync::mpsc::RecvTimeoutError> {
    rx.recv_timeout(d)
}
#[cfg(web_mt)]
pub use thread::recv_timeout;

/// ¿Hay hilos de verdad? (escritorio y la web `web_mt`)
pub const THREADS: bool = cfg!(not(web_st));

/// ¿Es el hilo de la interfaz? En la web con hilos, ése no puede dormirse ni esperar un candado.
#[cfg(web_mt)]
pub fn is_main() -> bool {
    thread_local! {
        static MAIN: bool = web_sys::window().is_some();
    }
    MAIN.with(|m| *m)
}
#[cfg(not(web_mt))]
pub fn is_main() -> bool {
    true
}

/// Lo que un hilo de fondo necesita de la interfaz: pedir que se repinte. En escritorio es el propio
/// `egui::Context`. En la web con hilos el contexto no puede salir del hilo de la página (lleva
/// objetos del navegador): los hilos dejan el aviso y la página lo recoge (`install_ticker`).
#[cfg(not(web_mt))]
pub type Ctx = egui::Context;

#[cfg(not(web_mt))]
pub fn bg(ctx: &egui::Context) -> Ctx {
    ctx.clone()
}

#[cfg(web_mt)]
pub use mt_ctx::{Ctx, bg, install_ticker, post_notice};

#[cfg(web_mt)]
mod mt_ctx {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    static WANT: AtomicBool = AtomicBool::new(false);
    /// Repintado pedido para más tarde: instante (ms de `Date.now()`), `u64::MAX` si ninguno.
    static AFTER: AtomicU64 = AtomicU64::new(u64::MAX);
    /// Avisos que un hilo quiere mostrar sobre la página.
    static NOTICES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    #[derive(Clone, Debug, Default)]
    pub struct Ctx;

    impl Ctx {
        pub fn request_repaint(&self) {
            WANT.store(true, Ordering::Release);
        }

        pub fn request_repaint_after(&self, d: Duration) {
            let at = (js_sys::Date::now() as u64).saturating_add(d.as_millis().min(u64::MAX as u128) as u64);
            AFTER.fetch_min(at, Ordering::AcqRel);
        }
    }

    pub fn bg<C: ?Sized>(_ctx: &C) -> Ctx {
        Ctx
    }

    /// Aviso pedido desde un hilo (sólo la página puede mostrarlo).
    pub fn post_notice(text: String) {
        NOTICES.lock().unwrap_or_else(|e| e.into_inner()).push(text);
        WANT.store(true, Ordering::Release);
    }

    /// En la página, cada 25 ms: los hilos que lanzaron otros hilos y los repintados y avisos que
    /// pidieron.
    pub fn install_ticker(ctx: egui::Context) {
        use wasm_bindgen::JsCast;
        let Some(w) = web_sys::window() else { return };
        let cb = wasm_bindgen::closure::Closure::<dyn FnMut()>::new(move || {
            super::thread::drain_queue();
            let now = js_sys::Date::now() as u64;
            let due = AFTER.load(Ordering::Acquire) <= now;
            if due {
                AFTER.store(u64::MAX, Ordering::Release);
            }
            if WANT.swap(false, Ordering::AcqRel) || due {
                ctx.request_repaint();
            }
            let notes = NOTICES.try_lock().map(|mut n| std::mem::take(&mut *n)).unwrap_or_default();
            for n in notes {
                super::net::notice(&n);
            }
        });
        let _ = w.set_interval_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), 25);
        // vive lo que la página
        cb.forget();
    }
}

/// Trabajo largo en segundo plano (búsquedas, duplicados, tamaños, copias): un hilo en escritorio y
/// en la web con hilos. En la web sin hilos se aplaza a cuando el navegador haya pintado el fotograma
/// en curso, de modo que la ventana muestre primero el estado «trabajando…» en vez de congelarse antes
/// de dibujarlo.
#[cfg(not(web_st))]
pub fn spawn_bg<F: FnOnce() + Send + 'static>(f: F) {
    thread::spawn(f);
}

#[cfg(web_st)]
pub fn spawn_bg<F: FnOnce() + 'static>(f: F) {
    use wasm_bindgen::JsCast;
    let Some(w) = web_sys::window() else {
        f();
        return;
    };
    let cb = wasm_bindgen::closure::Closure::once_into_js(f);
    let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), 16);
}

/// Carpeta de temporales.
#[cfg(not(target_arch = "wasm32"))]
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir()
}
#[cfg(target_arch = "wasm32")]
pub use fs::temp_dir;

/// Las carpetas de una variable como PATH (en el navegador no hay: `std` se niega a trocearla).
#[cfg(not(target_arch = "wasm32"))]
pub fn split_paths(v: &std::ffi::OsStr) -> std::env::SplitPaths<'_> {
    std::env::split_paths(v)
}
#[cfg(target_arch = "wasm32")]
pub fn split_paths(_v: &std::ffi::OsStr) -> std::vec::IntoIter<PathBuf> {
    Vec::new().into_iter()
}

/// Número de proceso (en el navegador no hay: uno al azar por pestaña, para que dos pestañas no
/// elijan los mismos nombres temporales).
#[cfg(not(target_arch = "wasm32"))]
pub fn pid() -> u32 {
    std::process::id()
}
#[cfg(target_arch = "wasm32")]
pub fn pid() -> u32 {
    thread_local! {
        static PID: u32 = (js_sys::Math::random() * f64::from(u32::MAX)) as u32 | 1;
    }
    PID.with(|p| *p)
}

/// Primer carácter de los nombres temporales junto a los archivos (reemplazar, renombrar en lote).
/// En escritorio, «.» (ocultos). En el navegador, «~»: el servidor no deja crear ni mover nombres que
/// empiecen por «.» (salvo `--hidden`), y así no hace falta abrirle ninguna excepción.
pub const TMP_LEAD: &str = if WEB { "~" } else { "." };

/// Los métodos de `Path` que tocan el disco, con nombre propio para no caer en los de `std`
/// (que en el navegador siempre fallan).
pub trait PathV {
    fn v_exists(&self) -> bool;
    fn v_metadata(&self) -> io::Result<fs::Metadata>;
    fn v_symlink_metadata(&self) -> io::Result<fs::Metadata>;
    fn v_read_dir(&self) -> io::Result<fs::ReadDir>;
    fn v_canonicalize(&self) -> io::Result<PathBuf>;
}

impl PathV for Path {
    fn v_exists(&self) -> bool {
        fs::metadata(self).is_ok()
    }
    fn v_metadata(&self) -> io::Result<fs::Metadata> {
        fs::metadata(self)
    }
    fn v_symlink_metadata(&self) -> io::Result<fs::Metadata> {
        fs::symlink_metadata(self)
    }
    fn v_read_dir(&self) -> io::Result<fs::ReadDir> {
        fs::read_dir(self)
    }
    fn v_canonicalize(&self) -> io::Result<PathBuf> {
        fs::canonicalize(self)
    }
}

impl PathV for PathBuf {
    fn v_exists(&self) -> bool {
        self.as_path().v_exists()
    }
    fn v_metadata(&self) -> io::Result<fs::Metadata> {
        self.as_path().v_metadata()
    }
    fn v_symlink_metadata(&self) -> io::Result<fs::Metadata> {
        self.as_path().v_symlink_metadata()
    }
    fn v_read_dir(&self) -> io::Result<fs::ReadDir> {
        self.as_path().v_read_dir()
    }
    fn v_canonicalize(&self) -> io::Result<PathBuf> {
        self.as_path().v_canonicalize()
    }
}

/// `is_dir`, `is_file` e `is_symlink` de rutas y de lo que devuelve el sistema de archivos.
pub trait KindV {
    fn v_is_dir(&self) -> bool;
    fn v_is_file(&self) -> bool;
    fn v_is_symlink(&self) -> bool;
}

impl KindV for Path {
    fn v_is_dir(&self) -> bool {
        fs::metadata(self).is_ok_and(|m| m.is_dir())
    }
    fn v_is_file(&self) -> bool {
        fs::metadata(self).is_ok_and(|m| m.is_file())
    }
    fn v_is_symlink(&self) -> bool {
        fs::symlink_metadata(self).is_ok_and(|m| m.is_symlink())
    }
}

impl KindV for PathBuf {
    fn v_is_dir(&self) -> bool {
        self.as_path().v_is_dir()
    }
    fn v_is_file(&self) -> bool {
        self.as_path().v_is_file()
    }
    fn v_is_symlink(&self) -> bool {
        self.as_path().v_is_symlink()
    }
}

impl KindV for fs::Metadata {
    fn v_is_dir(&self) -> bool {
        self.is_dir()
    }
    fn v_is_file(&self) -> bool {
        self.is_file()
    }
    fn v_is_symlink(&self) -> bool {
        self.is_symlink()
    }
}

impl KindV for fs::FileType {
    fn v_is_dir(&self) -> bool {
        self.is_dir()
    }
    fn v_is_file(&self) -> bool {
        self.is_file()
    }
    fn v_is_symlink(&self) -> bool {
        self.is_symlink()
    }
}
