//! Audio y vídeo en la versión web: un elemento `<audio>`/`<video>` del navegador, con sus propios
//! controles, colocado encima de la vista previa (el lienzo de egui no puede decodificar medios). Lee el
//! archivo directamente del servidor, con peticiones por rangos, sin pasar por la memoria del programa.
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, HtmlMediaElement};

pub struct WebMedia {
    pub path: std::path::PathBuf,
    el: HtmlMediaElement,
}

impl WebMedia {
    pub fn new(path: &std::path::Path, video: bool) -> Option<WebMedia> {
        let doc = web_sys::window()?.document()?;
        let el: HtmlMediaElement = doc.create_element(if video { "video" } else { "audio" }).ok()?.dyn_into().ok()?;
        el.set_src(&crate::vfs::net::file_url(&path.to_string_lossy()));
        el.set_controls(true);
        el.set_preload("metadata");
        let h: &HtmlElement = el.as_ref();
        let st = h.style();
        let _ = st.set_property("position", "fixed");
        let _ = st.set_property("z-index", "10");
        let _ = st.set_property("background", "#000");
        let _ = st.set_property("display", "none");
        doc.body()?.append_child(&el).ok()?;
        Some(WebMedia { path: path.to_path_buf(), el })
    }

    /// Coloca el elemento sobre `r` (en puntos de egui) y lo muestra.
    pub fn place(&self, ctx: &egui::Context, r: egui::Rect) {
        let z = ctx.zoom_factor();
        // el lienzo puede no empezar en la esquina de la página
        let (ox, oy) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.query_selector("canvas").ok().flatten())
            .map(|c| {
                let b = c.get_bounding_client_rect();
                (b.left() as f32, b.top() as f32)
            })
            .unwrap_or((0.0, 0.0));
        let h: &HtmlElement = self.el.as_ref();
        let st = h.style();
        let px = |v: f32| format!("{}px", v.round());
        let _ = st.set_property("left", &px(ox + r.left() * z));
        let _ = st.set_property("top", &px(oy + r.top() * z));
        let _ = st.set_property("width", &px(r.width() * z));
        let _ = st.set_property("height", &px(r.height() * z));
        let _ = st.set_property("display", "block");
    }

    pub fn hide(&self) {
        let h: &HtmlElement = self.el.as_ref();
        let _ = h.style().set_property("display", "none");
    }

    pub fn toggle(&self) {
        if self.el.paused() {
            let _ = self.el.play();
        } else {
            let _ = self.el.pause();
        }
    }

    pub fn playing(&self) -> bool {
        !self.el.paused() && !self.el.ended()
    }
}

impl Drop for WebMedia {
    fn drop(&mut self) {
        let _ = self.el.pause();
        self.el.remove();
    }
}
