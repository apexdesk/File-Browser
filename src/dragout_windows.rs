//! Arrastre hacia fuera en Windows: `DoDragDrop` con un objeto de datos del shell (CF_HDROP/HIDA).
use raw_window_handle as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{implement, HRESULT, PCWSTR};
use windows::Win32::Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, S_OK};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, OleUninitialize, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{ILFree, SHCreateDataObject, SHParseDisplayName};

#[implement(IDropSource)]
struct Source;

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: windows::core::BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            DRAGDROP_S_CANCEL
        } else if keys.0 & MK_LBUTTON.0 == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

pub struct Imp {
    /// el arrastre en curso (en su propio hilo) y si ha terminado
    running: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    ctx: egui::Context,
}

impl Imp {
    pub fn new(_: &eframe::Frame, ctx: &egui::Context) -> Option<Imp> {
        Some(Imp { running: Arc::new(AtomicBool::new(false)), finished: Arc::new(AtomicBool::new(false)), ctx: ctx.clone() })
    }

    pub fn pump(&mut self) {}

    pub fn active(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn take_done(&mut self) -> bool {
        self.finished.swap(false, Ordering::AcqRel)
    }

    pub fn take_dropped(&mut self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Empieza el arrastre en un hilo propio (STA con OLE): el bucle modal de `DoDragDrop` no para la
    /// ventana, que sigue dibujándose mientras tanto. Al terminar, `take_done` lo dice.
    pub fn start(&mut self, paths: &[PathBuf]) -> bool {
        if self.running.swap(true, Ordering::AcqRel) {
            return false;
        }
        let (paths, running, finished, ctx) = (paths.to_vec(), self.running.clone(), self.finished.clone(), self.ctx.clone());
        let spawned = std::thread::Builder::new().name("drag-out".into()).spawn(move || {
            // SAFETY: OLE se inicia en este hilo (apartamento STA) y se cierra al acabar.
            unsafe {
                let _ = OleInitialize(None);
            }
            let ok = drag(&paths);
            unsafe {
                OleUninitialize();
            }
            finished.store(ok, Ordering::Release);
            running.store(false, Ordering::Release);
            ctx.request_repaint();
        });
        if spawned.is_err() {
            self.running.store(false, Ordering::Release);
            return false;
        }
        true
    }
}

/// `DoDragDrop` con los elementos de `paths`. Bloquea este hilo hasta soltar o cancelar.
fn drag(paths: &[PathBuf]) -> bool {
    use std::os::windows::ffi::OsStrExt;
    // SAFETY: cadenas anchas terminadas en NUL que viven durante la llamada; cada PIDL no nulo de
    // SHParseDisplayName se libera una vez con ILFree después de DoDragDrop (SHCreateDataObject
    // copia los que necesita); DoDragDrop corre en este hilo, iniciado con OLE.
    unsafe {
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
        for p in paths {
            let w: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None).is_ok() && !pidl.is_null() {
                pidls.push(pidl);
            }
        }
        if pidls.is_empty() {
            return false;
        }
        let consts: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
        let data: windows::core::Result<windows::Win32::System::Com::IDataObject> = SHCreateDataObject(None, Some(&consts), None);
        let ok = match data {
            Ok(d) => {
                let src: IDropSource = Source.into();
                let mut effect = DROPEFFECT(0);
                let _ = DoDragDrop(&d, &src, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK, &mut effect);
                true
            }
            Err(_) => false,
        };
        for p in pidls {
            ILFree(Some(p));
        }
        ok
    }
}
