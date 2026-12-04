//! Documentos paginados en la vista previa y las miniaturas: oficina y PDF (biblioteca `apex-view`)
//! y cómics (CBZ/CBR). Cada visor abre el archivo en un hilo propio y dibuja la página pedida; sólo se
//! atiende la última petición. Un segundo hilo da el texto de las páginas (búsqueda y selección).
#[allow(unused_imports)]
use crate::vfs::{KindV as _, PathV as _};
use crate::thumbs::Decoded;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// Máximo ancho (en píxeles) al que se dibuja una página.
const MAX_W: u32 = 2800;
/// Los documentos grandes no se abren para las miniaturas.
const THUMB_MAX_BYTES: u64 = 30 << 20;
/// plazo para dibujar una miniatura de documento
const THUMB_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
/// Coincidencias que se guardan como máximo en una búsqueda.
const MAX_HITS: usize = 5000;

pub fn is_doc_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "pdf" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" | "rtf" | "doc" | "xls" | "ppt"
            // con macros, plantillas y presentaciones de pase: el mismo formato por dentro (`apex-view`
            // lo reconoce por el contenido)
            | "docm" | "dotx" | "dotm" | "xlsm" | "xltx" | "xltm" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" | "pps" | "pot" | "dot" | "xlt" | "odg" | "ott" | "ots" | "otp"
    )
}

pub fn is_doc_path(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).map(is_doc_ext).unwrap_or(false)
}

/// ¿Se abre con el visor de páginas (documento de oficina, PDF o cómic)?
pub fn is_paged_path(p: &Path) -> bool {
    is_doc_path(p) || p.extension().and_then(|e| e.to_str()).map(crate::comic::is_comic_ext).unwrap_or(false)
}

fn err_text(e: &apex_view::Error) -> String {
    match e {
        apex_view::Error::Encrypted => crate::i18n::t("Documento protegido con contraseña").to_string(),
        apex_view::Error::TooLarge => crate::i18n::t("El documento es demasiado grande para mostrarlo").to_string(),
        _ => crate::i18n::t("No se pudo mostrar el documento").to_string(),
    }
}

/// Texto de una página: caja como fracciones del ancho y el alto de la página.
#[derive(Clone)]
pub struct Run {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Fuente de páginas de un documento.
pub trait Pages: Send {
    fn count(&self) -> usize;
    fn render(&mut self, page: usize, width: u32, cancel: &dyn Fn() -> bool) -> Result<Decoded, String>;
    fn runs(&mut self, _page: usize) -> Vec<Run> {
        Vec::new()
    }
    /// Nombre de la página si lo tiene (la pestaña de una hoja de cálculo).
    fn name(&self, _page: usize) -> Option<String> {
        None
    }
    /// ¿Es una hoja recortada (tiene más filas o columnas de las que se dibujan)?
    fn clipped(&mut self, _page: usize) -> bool {
        false
    }
    /// Índice del documento (marcadores de un PDF).
    fn outline(&self) -> Vec<apex_view::OutlineItem> {
        Vec::new()
    }
    /// Enlaces de la página.
    fn links(&self, _page: usize) -> Vec<apex_view::Link> {
        Vec::new()
    }
}

/// Por qué no se abrió un documento.
pub enum OpenErr {
    Msg(String),
    /// PDF protegido: hace falta su contraseña (`wrong`: la que se dio no es)
    Password { wrong: bool },
}

/// Abre el documento; el argumento dice si ya no hace falta (se abandona lo que se pueda).
type Opener = Arc<dyn Fn(&dyn Fn() -> bool) -> Result<Box<dyn Pages>, OpenErr> + Send + Sync>;

struct ApexPages(apex_view::Document);

impl Pages for ApexPages {
    fn count(&self) -> usize {
        self.0.page_count()
    }

    fn render(&mut self, page: usize, width: u32, cancel: &dyn Fn() -> bool) -> Result<Decoded, String> {
        match self.0.render_page(page, width, cancel) {
            Ok(img) => Ok(Decoded { w: img.width as usize, h: img.height as usize, rgba: img.rgba }),
            Err(apex_view::Error::Cancelled) => Err(String::new()),
            Err(e) => Err(err_text(&e)),
        }
    }

    fn runs(&mut self, page: usize) -> Vec<Run> {
        self.0.page_runs(page).unwrap_or_default().into_iter().map(|r| Run { text: r.text, x: r.x, y: r.y, w: r.width, h: r.height }).collect()
    }
    fn name(&self, page: usize) -> Option<String> {
        self.0.page_name(page)
    }
    fn clipped(&mut self, page: usize) -> bool {
        self.0.page_clipped(page)
    }
    fn outline(&self) -> Vec<apex_view::OutlineItem> {
        self.0.outline()
    }
    fn links(&self, page: usize) -> Vec<apex_view::Link> {
        self.0.page_links(page)
    }
}

/// Abre un documento de oficina o PDF; en la web los bytes vienen del servidor (la biblioteca lee del disco real).
pub fn open_doc(p: &Path) -> Result<apex_view::Document, apex_view::Error> {
    open_doc_pw(p, None)
}

/// Como `open_doc`, con la contraseña de un PDF protegido.
fn open_doc_pw(p: &Path, pw: Option<&str>) -> Result<apex_view::Document, apex_view::Error> {
    #[cfg(not(target_arch = "wasm32"))]
    return match pw {
        Some(pw) => apex_view::Document::open_path_with_password(p, apex_view::Limits::default(), shared_fonts(), pw),
        None => apex_view::Document::open_path_with(p, apex_view::Limits::default(), shared_fonts()),
    };
    #[cfg(target_arch = "wasm32")]
    {
        let len = crate::vfs::fs::metadata(p)?.len();
        if len > 64 << 20 {
            return Err(apex_view::Error::TooLarge);
        }
        let data = crate::vfs::fs::read(p)?;
        match pw {
            Some(pw) => apex_view::Document::open_with_password(data, apex_view::Limits::default(), apex_view::Fonts::system(), pw),
            None => apex_view::Document::open_bytes(data),
        }
    }
}

/// Las fuentes del sistema, buscadas una sola vez y compartidas por todos los documentos y las
/// miniaturas (buscarlas es recorrer miles de archivos de fuentes).
#[cfg(not(target_arch = "wasm32"))]
fn shared_fonts() -> apex_view::Fonts {
    static FONTS: std::sync::OnceLock<apex_view::Fonts> = std::sync::OnceLock::new();
    FONTS.get_or_init(apex_view::Fonts::system).clone()
}

fn opener_for(path: &Path, password: Option<String>) -> Opener {
    let p = path.to_path_buf();
    if p.extension().and_then(|e| e.to_str()).map(crate::comic::is_comic_ext).unwrap_or(false) {
        return Arc::new(move |cancel: &dyn Fn() -> bool| crate::comic::open_cancel(&p, cancel).map(|c| Box::new(c) as Box<dyn Pages>).map_err(OpenErr::Msg));
    }
    Arc::new(move |_: &dyn Fn() -> bool| {
        open_doc_pw(&p, password.as_deref()).map(|d| Box::new(ApexPages(d)) as Box<dyn Pages>).map_err(|e| match e {
            // PDF y documentos de Office protegidos: se pide la contraseña
            apex_view::Error::Encrypted => OpenErr::Password { wrong: false },
            apex_view::Error::WrongPassword => OpenErr::Password { wrong: true },
            e => OpenErr::Msg(err_text(&e)),
        })
    })
}

/// Miniatura de la primera página.
pub fn thumb(path: &Path, max: u32) -> Option<Decoded> {
    thumb_cancel(path, max, &|| false)
}

/// Como `thumb`, pero se abandona cuando `cancel` dice que sí o se pasa del plazo.
pub fn thumb_cancel(path: &Path, max: u32, cancel: &dyn Fn() -> bool) -> Option<Decoded> {
    if crate::vfs::fs::metadata(path).ok()?.len() > THUMB_MAX_BYTES {
        return None;
    }
    let end = web_time::Instant::now() + THUMB_DEADLINE;
    let stop = || cancel() || web_time::Instant::now() >= end;
    let mut doc = open_doc(path).ok()?;
    if stop() {
        return None;
    }
    let (w, h) = doc.page_size(0).ok()?;
    if !(w > 0.0 && h > 0.0) {
        return None;
    }
    let width = if h > w { (max as f32 * w / h).round().clamp(8.0, max.max(8) as f32) as u32 } else { max };
    let img = doc.render_page(0, width, &stop).ok()?;
    Some(Decoded { w: img.width as usize, h: img.height as usize, rgba: img.rgba })
}

/// Respuesta vacía a una petición de texto cuando el hilo ya no puede atenderla.
#[cfg_attr(web_st, allow(dead_code))]
fn text_empty(req: &TextReq) -> Resp {
    match req {
        TextReq::Runs { page } => Resp::Runs { page: *page, runs: Vec::new() },
        TextReq::Search { id, .. } => Resp::Hits { id: *id, hits: Vec::new(), scanned: 0, done: true },
        TextReq::Thumb { page } => Resp::Thumb { page: *page, img: None },
    }
}

enum Req {
    Render { id: u64, page: usize, width: u32 },
}

/// El documento abierto, compartido por el hilo que dibuja y el del texto: se abre una sola vez (abrir
/// un documento de oficina es maquetarlo entero) y cada uno lo toma por turnos, página a página.
#[cfg_attr(web_st, allow(dead_code))]
enum Slot {
    Opening,
    Ready(Box<dyn Pages>),
    Gone,
}

type Shared = Arc<(crate::vfs::sync::Mutex<Slot>, std::sync::Condvar)>;

/// El documento para `text_one`: propio (web, sin hilos) o compartido (se toma en cada paso).
enum DocRef<'a> {
    #[cfg_attr(not(web_st), allow(dead_code))]
    Local(&'a mut dyn Pages),
    #[cfg_attr(web_st, allow(dead_code))]
    Shared(&'a crate::vfs::sync::Mutex<Slot>),
}

impl DocRef<'_> {
    /// `None` si el documento no está (no abrió o se rompió).
    fn with<R>(&mut self, f: impl FnOnce(&mut dyn Pages) -> R) -> Option<R> {
        match self {
            DocRef::Local(d) => Some(f(&mut **d)),
            DocRef::Shared(m) => match &mut *crate::thumbs::lock(m) {
                Slot::Ready(d) => Some(f(&mut **d)),
                _ => None,
            },
        }
    }
}

/// Cajas de cada coincidencia de `q` (ya en minúsculas) en el texto de una página. Los trozos de
/// texto seguidos en la misma línea se unen (en un PDF una palabra puede venir partida en varios por
/// el formato o el espaciado), así que una coincidencia puede abarcar varios trozos: una caja por
/// trozo que toca. Devuelve las cajas agrupadas por coincidencia.
fn page_hits(runs: &[Run], q: &[char], page: usize) -> Vec<Vec<Hit>> {
    if q.is_empty() {
        return Vec::new();
    }
    // texto de la página en minúsculas; por cada letra, (trozo, posición de la letra en el trozo)
    let mut text: Vec<char> = Vec::new();
    let mut owner: Vec<Option<(usize, usize)>> = Vec::new();
    let mut lens: Vec<usize> = Vec::with_capacity(runs.len());
    for (ri, r) in runs.iter().enumerate() {
        if ri > 0 {
            let pr = &runs[ri - 1];
            let same_line = (r.y - pr.y).abs() < pr.h.max(r.h) * 0.5;
            let gap = r.x - (pr.x + pr.w);
            let joined = same_line && gap.abs() < pr.h.max(r.h) * 0.25;
            if !joined {
                text.push(' ');
                owner.push(None);
            }
        }
        let mut n = 0;
        for (ci, ch) in r.text.chars().enumerate() {
            for lc in ch.to_lowercase() {
                text.push(lc);
                owner.push(Some((ri, ci)));
            }
            n = ci + 1;
        }
        lens.push(n);
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + q.len() <= text.len() {
        if text[i..i + q.len()] != *q {
            i += 1;
            continue;
        }
        // una caja por trozo: de la primera a la última letra que le tocan
        let mut boxes: Vec<(usize, usize, usize)> = Vec::new();
        for o in owner[i..i + q.len()].iter().flatten() {
            match boxes.last_mut() {
                Some((ri, _, b)) if *ri == o.0 => *b = o.1,
                _ => boxes.push((o.0, o.1, o.1)),
            }
        }
        let hits: Vec<Hit> = boxes
            .into_iter()
            .map(|(ri, a, b)| {
                let r = &runs[ri];
                let len = lens[ri].max(1) as f32;
                Hit { page, x: r.x + r.w * a as f32 / len, y: r.y, w: r.w * (b + 1 - a) as f32 / len, h: r.h }
            })
            .collect();
        if !hits.is_empty() {
            out.push(hits);
        }
        i += q.len();
    }
    out
}

enum TextReq {
    Runs { page: usize },
    Search { id: u64, query: String },
    /// miniatura de una página (la tira de miniaturas)
    Thumb { page: usize },
}

/// Ancho de las miniaturas de página.
pub const THUMB_W: u32 = 120;

/// Coincidencia de una búsqueda: página y caja (fracciones de la página).
#[derive(Clone, Copy)]
pub struct Hit {
    pub page: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

enum Resp {
    Opened { count: usize, names: Vec<Option<String>>, outline: Vec<apex_view::OutlineItem> },
    Thumb { page: usize, img: Option<Decoded> },
    NeedPassword { wrong: bool },
    Failed(String),
    Page { id: u64, page: usize, width: u32, img: Decoded, clipped: bool, links: Vec<apex_view::Link> },
    PageFailed { id: u64, msg: String },
    Runs { page: usize, runs: Vec<Run> },
    Hits { id: u64, hits: Vec<Hit>, scanned: usize, done: bool },
}

/// Búsqueda de texto en curso o terminada.
pub struct Find {
    pub query: String,
    id: u64,
    pub hits: Vec<Hit>,
    pub cur: usize,
    pub scanned: usize,
    pub done: bool,
}

/// Documento abierto en la vista previa.
pub struct DocView {
    #[cfg(web_st)]
    w_render: Option<(Box<dyn Pages>, Receiver<Req>)>,
    /// peticiones de texto pendientes (se atienden con el mismo documento que se dibuja)
    #[cfg(web_st)]
    w_text: Option<Receiver<TextReq>>,
    /// el documento abierto, compartido con el hilo del texto
    #[cfg_attr(web_st, allow(dead_code))]
    shared: Shared,
    tx: Sender<Req>,
    text_tx: Option<Sender<TextReq>>,
    rx: Receiver<Resp>,
    resp_tx: Sender<Resp>,
    ctx: egui::Context,
    latest: Arc<AtomicU64>,
    latest_find: Arc<AtomicU64>,
    next_id: u64,
    find_seq: u64,
    pub count: usize,
    pub page: usize,
    /// nombre de cada página, si lo tiene (hojas de cálculo)
    pub names: Vec<Option<String>>,
    /// la página que se ve es una hoja recortada
    pub clipped: bool,
    /// PDF protegido: se pide la contraseña (`true`: la que se dio no era)
    pub need_password: Option<bool>,
    /// índice del documento (marcadores de un PDF)
    pub outline: Vec<apex_view::OutlineItem>,
    /// enlaces de la página dibujada (la de `tex`)
    pub links: Vec<apex_view::Link>,
    /// miniaturas de páginas ya dibujadas, y las pedidas
    thumbs: std::collections::HashMap<usize, egui::TextureHandle>,
    thumb_pending: std::collections::HashSet<usize>,
    /// no se pudo abrir el documento
    pub error: Option<String>,
    /// no se pudo dibujar una página (otra página puede salir bien)
    page_error: Option<(usize, String)>,
    /// se suelta el visor: el hilo deja de abrir/extraer en cuanto puede
    cancel: Arc<std::sync::atomic::AtomicBool>,
    /// cómic: sus páginas no tienen texto (no se abre un segundo hilo que lo vuelva a extraer)
    no_text: bool,
    opened: bool,
    tex: Option<(egui::TextureHandle, usize, u32)>,
    /// (página, ancho) que se está dibujando ahora
    pending: Option<(usize, u32)>,
    /// texto de la página actual (se pide sólo cuando hace falta)
    runs: Option<(usize, Vec<Run>)>,
    runs_pending: Option<usize>,
    pub find: Option<Find>,
}

/// Dibuja la página pedida y la envía; `false` si ya no hay nadie al otro lado.
fn render_one(doc: &mut dyn Pages, req: Req, l: &Arc<AtomicU64>, rt: &Sender<Resp>, ctx: &crate::vfs::Ctx) -> bool {
    let Req::Render { id, page, width } = req;
    let l2 = l.clone();
    let msg = match doc.render(page, width, &move || l2.load(Ordering::Relaxed) != id) {
        Ok(img) => Resp::Page { id, page, width, img, clipped: doc.clipped(page), links: doc.links(page) },
        Err(m) if m.is_empty() => return true,
        Err(msg) => Resp::PageFailed { id, msg },
    };
    if rt.send(msg).is_err() {
        return false;
    }
    ctx.request_repaint();
    true
}

/// Atiende una petición de texto (páginas o búsqueda); `false` si ya no hay nadie al otro lado.
fn text_one(mut doc: DocRef, req: TextReq, rt: &Sender<Resp>, ctx: &crate::vfs::Ctx, lf: &AtomicU64) -> bool {
    match req {
        TextReq::Thumb { page } => {
            let img = doc.with(|d| d.render(page, THUMB_W, &|| false).ok()).flatten();
            if rt.send(Resp::Thumb { page, img }).is_err() {
                return false;
            }
            ctx.request_repaint();
        }
        TextReq::Runs { page } => {
            let runs = doc.with(|d| d.runs(page)).unwrap_or_default();
            if rt.send(Resp::Runs { page, runs }).is_err() {
                return false;
            }
            ctx.request_repaint();
        }
        TextReq::Search { id, query } => {
            let q: Vec<char> = query.to_lowercase().chars().collect();
            let n = doc.with(|d| d.count()).unwrap_or(0);
            let mut batch: Vec<Hit> = Vec::new();
            let mut total = 0usize;
            for page in 0..n {
                if lf.load(Ordering::Relaxed) != id {
                    break;
                }
                // el documento se toma página a página: entre medias puede dibujar el otro hilo
                let runs = doc.with(|d| d.runs(page)).unwrap_or_default();
                for m in page_hits(&runs, &q, page) {
                    if total >= MAX_HITS {
                        break;
                    }
                    batch.extend(m);
                    total += 1;
                }
                // al llegar al tope no se sigue recorriendo el documento
                let last = page + 1 == n || total >= MAX_HITS;
                if !batch.is_empty() || last || page % 8 == 7 {
                    let hits = std::mem::take(&mut batch);
                    if rt.send(Resp::Hits { id, hits, scanned: page + 1, done: last }).is_err() {
                        return false;
                    }
                    ctx.request_repaint();
                }
                if last {
                    break;
                }
            }
            if n == 0 {
                let _ = rt.send(Resp::Hits { id, hits: Vec::new(), scanned: 0, done: true });
                ctx.request_repaint();
            }
        }
    }
    true
}

impl DocView {
    pub fn new(ctx: &egui::Context, path: &PathBuf) -> DocView {
        DocView::new_with(ctx, path, None)
    }

    /// Como `new`, con la contraseña de un PDF protegido.
    pub fn new_with(ctx: &egui::Context, path: &PathBuf, password: Option<String>) -> DocView {
        let opener = opener_for(path, password);
        let (tx, req_rx) = channel::<Req>();
        let (resp_tx, rx) = channel::<Resp>();
        let latest = Arc::new(AtomicU64::new(0));
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (l, ctx2, op, rt, cn) = (latest.clone(), crate::vfs::bg(ctx), opener.clone(), resp_tx.clone(), cancel.clone());
        let _ = &l;
        let start = move || -> Option<Box<dyn Pages>> {
            let doc = match op(&|| cn.load(Ordering::Relaxed)) {
                Ok(d) => d,
                Err(e) => {
                    let _ = rt.send(match e {
                        OpenErr::Msg(m) => Resp::Failed(m),
                        OpenErr::Password { wrong } => Resp::NeedPassword { wrong },
                    });
                    ctx2.request_repaint();
                    return None;
                }
            };
            let names = (0..doc.count()).map(|i| doc.name(i)).collect();
            let _ = rt.send(Resp::Opened { count: doc.count(), names, outline: doc.outline() });
            ctx2.request_repaint();
            Some(doc)
        };
        let shared: Shared = Arc::new((crate::vfs::sync::Mutex::new(Slot::Opening), std::sync::Condvar::new()));
        #[cfg(not(web_st))]
        {
            let (l, rt, ctx2, sh) = (l.clone(), resp_tx.clone(), crate::vfs::bg(ctx), shared.clone());
            crate::thumbs::spawn_decoder("documento", move || {
                // un pánico del lector deja el documento a medias: se avisa y se termina el hilo
                let broken = |rt: &Sender<Resp>| {
                    let _ = rt.send(Resp::Failed(crate::i18n::t("No se pudo mostrar el documento").to_string()));
                    ctx2.request_repaint();
                };
                let set = |v: Slot| {
                    *crate::thumbs::lock(&sh.0) = v;
                    sh.1.notify_all();
                };
                let doc = crate::thumbs::guarded(start).unwrap_or_else(|| {
                    broken(&rt);
                    None
                });
                match doc {
                    Some(d) => set(Slot::Ready(d)),
                    None => return set(Slot::Gone),
                }
                while let Ok(mut req) = req_rx.recv() {
                    // sólo importa la última petición
                    while let Ok(r) = req_rx.try_recv() {
                        req = r;
                    }
                    let r = crate::thumbs::guarded(|| match &mut *crate::thumbs::lock(&sh.0) {
                        Slot::Ready(d) => Some(render_one(&mut **d, req, &l, &rt, &ctx2)),
                        _ => None,
                    });
                    match r {
                        Some(Some(true)) => {}
                        Some(Some(false)) | Some(None) => return,
                        None => {
                            set(Slot::Gone);
                            return broken(&rt);
                        }
                    }
                }
                // ya no se dibuja más: el documento se suelta (el hilo del texto deja de usarlo)
                set(Slot::Gone);
            });
        }
        // sin hilos: el documento se abre ya y las peticiones se atienden en `poll`
        #[cfg(web_st)]
        let w_render = start().map(|d| (d, req_rx));
        DocView {
            #[cfg(web_st)]
            w_render,
            #[cfg(web_st)]
            w_text: None,
            shared,
            tx,
            text_tx: None,
            rx,
            resp_tx,
            ctx: ctx.clone(),
            latest,
            latest_find: Arc::new(AtomicU64::new(0)),
            next_id: 0,
            find_seq: 0,
            count: 0,
            page: 0,
            names: Vec::new(),
            clipped: false,
            need_password: None,
            outline: Vec::new(),
            links: Vec::new(),
            thumbs: std::collections::HashMap::new(),
            thumb_pending: std::collections::HashSet::new(),
            error: None,
            page_error: None,
            cancel,
            no_text: path.extension().and_then(|e| e.to_str()).map(crate::comic::is_comic_ext).unwrap_or(false),
            opened: false,
            tex: None,
            pending: None,
            runs: None,
            runs_pending: None,
            find: None,
        }
    }

    /// Hilo del texto: se crea la primera vez que se pide. Usa el documento que ya abrió el hilo que
    /// dibuja (no lo vuelve a abrir), tomándolo en cada paso.
    fn text_sender(&mut self) -> &Sender<TextReq> {
        if self.text_tx.is_none() {
            let (tx, rx) = channel::<TextReq>();
            #[cfg(not(web_st))]
            {
                let (sh, rt, ctx, lf) = (self.shared.clone(), self.resp_tx.clone(), crate::vfs::bg(&self.ctx), self.latest_find.clone());
                crate::thumbs::spawn_decoder("texto", move || {
                    // hasta que el documento esté abierto (o no se haya podido abrir)
                    {
                        let mut g = crate::thumbs::lock(&sh.0);
                        while matches!(*g, Slot::Opening) {
                            g = sh.1.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                    }
                    while let Ok(req) = rx.recv() {
                        let empty = text_empty(&req);
                        // tras un pánico se contesta vacío para que la vista no espere siempre
                        let ok = match crate::thumbs::guarded(|| text_one(DocRef::Shared(&sh.0), req, &rt, &ctx, &lf)) {
                            Some(ok) => ok,
                            None => {
                                *crate::thumbs::lock(&sh.0) = Slot::Gone;
                                rt.send(empty).is_ok()
                            }
                        };
                        if !ok {
                            return;
                        }
                        ctx.request_repaint();
                    }
                });
            }
            #[cfg(web_st)]
            {
                self.w_text = Some(rx);
            }
            self.text_tx = Some(tx);
        }
        self.text_tx.as_ref().unwrap()
    }

    /// Sin hilos (web) las peticiones se atienden aquí, una por fotograma.
    #[cfg(web_st)]
    fn pump(&mut self) {
        if let Some((doc, rx)) = &mut self.w_render {
            if let Some(mut req) = rx.try_recv().ok() {
                while let Ok(r) = rx.try_recv() {
                    req = r;
                }
                render_one(&mut **doc, req, &self.latest, &self.resp_tx, &self.ctx);
            }
        }
        if let Some(rx) = &self.w_text {
            if let Ok(req) = rx.try_recv() {
                match &mut self.w_render {
                    Some((doc, _)) => {
                        text_one(DocRef::Local(&mut **doc), req, &self.resp_tx, &self.ctx, &self.latest_find);
                    }
                    None => {
                        let _ = self.resp_tx.send(text_empty(&req));
                    }
                }
            }
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        #[cfg(web_st)]
        self.pump();
        while let Ok(r) = self.rx.try_recv() {
            match r {
                Resp::Opened { count, names, outline } => {
                    self.count = count;
                    self.names = names;
                    self.outline = outline;
                    self.opened = true;
                }
                Resp::Failed(m) => self.error = Some(m),
                Resp::NeedPassword { wrong } => {
                    self.need_password = Some(wrong);
                    self.error = Some(if wrong { crate::i18n::t("La contraseña no es correcta") } else { crate::i18n::t("Documento protegido con contraseña") }.to_string());
                }
                Resp::Thumb { page, img } => {
                    self.thumb_pending.remove(&page);
                    if let Some(img) = img {
                        let ci = crate::thumbs::color_image(ctx, img.w, img.h, &img.rgba);
                        self.thumbs.insert(page, ctx.load_texture(format!("docthumb{page}"), ci, egui::TextureOptions::LINEAR));
                    }
                }
                Resp::Page { id, page, width, img, clipped, links } => {
                    if id == self.next_id {
                        self.pending = None;
                    }
                    self.clipped = clipped;
                    self.links = links;
                    let ci = crate::thumbs::color_image(ctx, img.w, img.h, &img.rgba);
                    match &mut self.tex {
                        Some((t, p, w)) => {
                            t.set(ci, egui::TextureOptions::LINEAR);
                            *p = page;
                            *w = width;
                        }
                        None => self.tex = Some((ctx.load_texture("docpage", ci, egui::TextureOptions::LINEAR), page, width)),
                    }
                }
                Resp::PageFailed { id, msg } => {
                    if id == self.next_id {
                        // sólo esa página: las demás se siguen pudiendo ver
                        if let Some((page, _)) = self.pending.take() {
                            self.page_error = Some((page, msg));
                        }
                    }
                }
                Resp::Runs { page, runs } => {
                    if self.runs_pending == Some(page) {
                        self.runs_pending = None;
                    }
                    self.runs = Some((page, runs));
                }
                Resp::Hits { id, hits, scanned, done } => {
                    if let Some(f) = self.find.as_mut().filter(|f| f.id == id) {
                        let first = f.hits.is_empty();
                        f.hits.extend(hits);
                        f.scanned = scanned;
                        f.done = done;
                        // la primera coincidencia a partir de la página actual
                        if first && !f.hits.is_empty() {
                            f.cur = f.hits.iter().position(|h| h.page >= self.page).unwrap_or(0);
                            let p = f.hits[f.cur].page;
                            self.page = p.min(self.count.saturating_sub(1));
                        }
                    }
                }
            }
        }
    }

    pub fn ready(&self) -> bool {
        self.opened
    }

    pub fn goto(&mut self, page: usize) {
        if self.count > 0 {
            self.page = page.min(self.count - 1);
        }
        // al cambiar de página se vuelve a intentar
        if self.page_error.as_ref().is_some_and(|e| e.0 != self.page) {
            self.page_error = None;
        }
    }

    /// Error que hay que mostrar ahora: el del documento o el de la página actual.
    pub fn shown_error(&self) -> Option<String> {
        self.error.clone().or_else(|| self.page_error.as_ref().filter(|e| e.0 == self.page).map(|e| e.1.clone()))
    }

    pub fn step(&mut self, d: isize) {
        self.goto((self.page as isize + d).clamp(0, self.count.max(1) as isize - 1) as usize);
    }

    /// Pide la página actual al ancho dado si aún no la tenemos (o no se está dibujando ya).
    pub fn want(&mut self, width_px: f32) {
        if !self.opened || self.count == 0 || self.error.is_some() || self.page_error.as_ref().is_some_and(|e| e.0 == self.page) {
            return;
        }
        let width = ((width_px / 200.0).ceil() as u32 * 200).clamp(400, MAX_W);
        let have = self.tex.as_ref().map(|(_, p, w)| *p == self.page && *w >= width).unwrap_or(false);
        if have || self.pending == Some((self.page, width)) {
            return;
        }
        self.next_id += 1;
        self.latest.store(self.next_id, Ordering::Relaxed);
        self.pending = Some((self.page, width));
        let _ = self.tx.send(Req::Render { id: self.next_id, page: self.page, width });
    }

    /// Textura de la última página dibujada (puede ser de otra página mientras se prepara la nueva).
    pub fn texture(&self) -> Option<&egui::TextureHandle> {
        self.tex.as_ref().map(|(t, _, _)| t)
    }

    /// Página a la que corresponde la textura actual.
    pub fn tex_page(&self) -> Option<usize> {
        self.tex.as_ref().map(|(_, p, _)| *p)
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some() || self.runs_pending.is_some() || !self.opened && self.error.is_none()
    }

    /// Miniatura de la página `page` (la pide si aún no está; unas pocas a la vez).
    pub fn thumb(&mut self, page: usize) -> Option<egui::TextureHandle> {
        if let Some(t) = self.thumbs.get(&page) {
            return Some(t.clone());
        }
        if self.opened && page < self.count && !self.thumb_pending.contains(&page) && self.thumb_pending.len() < 4 {
            self.thumb_pending.insert(page);
            let _ = self.text_sender().send(TextReq::Thumb { page });
        }
        None
    }

    /// Texto de la página actual, si ya llegó (lo pide la primera vez).
    pub fn runs(&mut self) -> Option<&[Run]> {
        if !self.opened || self.count == 0 || self.no_text {
            return None;
        }
        let page = self.page;
        if self.runs.as_ref().map(|r| r.0) != Some(page) && self.runs_pending != Some(page) {
            self.runs_pending = Some(page);
            let _ = self.text_sender().send(TextReq::Runs { page });
        }
        self.runs.as_ref().filter(|r| r.0 == page).map(|r| &r.1[..])
    }

    /// Empieza (o reinicia) la búsqueda de `query` en todo el documento.
    pub fn search(&mut self, query: &str) {
        self.find_seq += 1;
        let id = self.find_seq;
        self.latest_find.store(id, Ordering::Relaxed);
        if query.trim().is_empty() || self.no_text {
            self.find = Some(Find { query: query.to_string(), id, hits: Vec::new(), cur: 0, scanned: 0, done: true });
            return;
        }
        self.find = Some(Find { query: query.to_string(), id, hits: Vec::new(), cur: 0, scanned: 0, done: false });
        let _ = self.text_sender().send(TextReq::Search { id, query: query.to_string() });
    }

    pub fn close_find(&mut self) {
        self.latest_find.store(0, Ordering::Relaxed);
        self.find = None;
    }

    /// Salta a la coincidencia siguiente (+1) o anterior (-1).
    pub fn next_hit(&mut self, d: isize) {
        let Some(f) = self.find.as_mut() else { return };
        if f.hits.is_empty() {
            return;
        }
        let n = f.hits.len() as isize;
        f.cur = (f.cur as isize + d).rem_euclid(n) as usize;
        let p = f.hits[f.cur].page;
        self.goto(p);
    }

    /// Texto completo de la página actual (para copiar).
    pub fn page_text(&mut self) -> String {
        let Some(runs) = self.runs() else { return String::new() };
        join_runs(runs.iter(), None)
    }
}

impl Drop for DocView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        // que el dibujo en curso también se abandone
        self.latest.store(u64::MAX, Ordering::Relaxed);
        self.latest_find.store(0, Ordering::Relaxed);
    }
}

/// Une trozos de texto: espacio dentro de una línea, salto de línea al cambiar de línea.
/// `clip` recorta el primer y el último trozo (índices de carácter).
pub fn join_runs<'a>(runs: impl Iterator<Item = &'a Run>, clip: Option<(usize, usize)>) -> String {
    let rs: Vec<&Run> = runs.collect();
    let mut out = String::new();
    for (k, r) in rs.iter().enumerate() {
        let chars: Vec<char> = r.text.chars().collect();
        let (a, b) = match clip {
            Some((a, b)) => (if k == 0 { a.min(chars.len()) } else { 0 }, if k + 1 == rs.len() { b.min(chars.len()) } else { chars.len() }),
            None => (0, chars.len()),
        };
        if k > 0 {
            let p = rs[k - 1];
            out.push(if (r.y - p.y).abs() > r.h.max(p.h) * 0.5 { '\n' } else { ' ' });
        }
        out.extend(&chars[a.min(b)..b]);
    }
    out
}

