//! Candados que sirven en todas partes. En escritorio y en la web sin hilos son los de `std`. En la
//! web con hilos (`web_mt`), el hilo de la página no puede dormirse esperando un candado (el navegador
//! aborta el programa): ahí `lock`, `read` y `write` esperan activamente, lo que sólo dura lo que otro
//! hilo tarde en soltarlo (los candados compartidos con la interfaz se sueltan enseguida).
#[cfg(not(web_mt))]
pub use std::sync::{Mutex, RwLock};

#[cfg(web_mt)]
pub use mt::{Mutex, RwLock};

#[cfg(web_mt)]
mod mt {
    use std::sync::{LockResult, MutexGuard, RwLockReadGuard, RwLockWriteGuard, TryLockError, TryLockResult};

    fn spin<G>(mut f: impl FnMut() -> TryLockResult<G>) -> LockResult<G> {
        loop {
            match f() {
                Ok(g) => return Ok(g),
                Err(TryLockError::Poisoned(p)) => return Err(p),
                Err(TryLockError::WouldBlock) => std::hint::spin_loop(),
            }
        }
    }

    #[derive(Default, Debug)]
    pub struct Mutex<T: ?Sized>(std::sync::Mutex<T>);

    impl<T> Mutex<T> {
        pub const fn new(t: T) -> Self {
            Mutex(std::sync::Mutex::new(t))
        }

        pub fn into_inner(self) -> LockResult<T> {
            self.0.into_inner()
        }
    }

    impl<T: ?Sized> Mutex<T> {
        pub fn lock(&self) -> LockResult<MutexGuard<'_, T>> {
            if crate::vfs::is_main() { spin(|| self.0.try_lock()) } else { self.0.lock() }
        }

        pub fn try_lock(&self) -> TryLockResult<MutexGuard<'_, T>> {
            self.0.try_lock()
        }

        pub fn get_mut(&mut self) -> LockResult<&mut T> {
            self.0.get_mut()
        }

        pub fn is_poisoned(&self) -> bool {
            self.0.is_poisoned()
        }
    }

    impl<T> From<T> for Mutex<T> {
        fn from(t: T) -> Self {
            Mutex::new(t)
        }
    }

    #[derive(Default, Debug)]
    pub struct RwLock<T: ?Sized>(std::sync::RwLock<T>);

    impl<T> RwLock<T> {
        pub const fn new(t: T) -> Self {
            RwLock(std::sync::RwLock::new(t))
        }

        pub fn into_inner(self) -> LockResult<T> {
            self.0.into_inner()
        }
    }

    impl<T: ?Sized> RwLock<T> {
        pub fn read(&self) -> LockResult<RwLockReadGuard<'_, T>> {
            if crate::vfs::is_main() { spin(|| self.0.try_read()) } else { self.0.read() }
        }

        pub fn write(&self) -> LockResult<RwLockWriteGuard<'_, T>> {
            if crate::vfs::is_main() { spin(|| self.0.try_write()) } else { self.0.write() }
        }

        pub fn try_read(&self) -> TryLockResult<RwLockReadGuard<'_, T>> {
            self.0.try_read()
        }

        pub fn try_write(&self) -> TryLockResult<RwLockWriteGuard<'_, T>> {
            self.0.try_write()
        }

        pub fn get_mut(&mut self) -> LockResult<&mut T> {
            self.0.get_mut()
        }
    }
}
