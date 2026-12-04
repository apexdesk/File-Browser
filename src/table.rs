//! Tablas en la vista previa: CSV/TSV y bases SQLite. Cabecera fija, desplazamiento en ambos ejes
//! y sólo se dibujan las filas visibles.
use crate::theme::Pal;
use egui::{pos2, vec2, Align2, CornerRadius, FontId, Rect, Stroke};

const MAX_ROWS: usize = 50_000;
const MAX_COLS: usize = 200;
/// bytes como mucho en una celda de CSV
const MAX_FIELD: usize = 2000;
/// celdas como mucho en una tabla CSV (filas × columnas)
const MAX_CELLS: usize = 2_000_000;
const ROW_H: f32 = 24.0;
const HEAD_H: f32 = 28.0;

#[derive(Default)]
pub struct Table {
    pub head: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub truncated: bool,
    /// número (desde 0) de la primera fila mostrada: la tabla puede ser una página de otra mayor
    pub offset: usize,
    /// se puede pedir otra página (`TableView::pager`)
    pub paged: bool,
}

/// Lee otra página de una tabla: (nombre de la tabla, primera fila) → filas.
pub type Pager = std::sync::Arc<dyn Fn(&str, usize) -> Result<Table, String> + Send + Sync>;

/// Separador más probable según las primeras líneas.
fn delimiter(text: &str) -> char {
    let lines: Vec<&str> = text.lines().take(8).collect();
    [',', ';', '\t', '|']
        .into_iter()
        .max_by_key(|d| {
            let counts: Vec<usize> = lines.iter().map(|l| l.matches(*d).count()).collect();
            let first = counts.first().copied().unwrap_or(0);
            if first > 0 && counts.iter().all(|c| *c == first) { first * 10 + 5 } else { counts.iter().min().copied().unwrap_or(0) }
        })
        .unwrap_or(',')
}

pub fn csv(text: &str) -> Table {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let d = delimiter(text);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    let mut truncated = false;
    // topes: letras por celda, celdas por fila y celdas en total (una fila de sólo comas no debe
    // convertirse en millones de cadenas vacías)
    let mut wide = 0usize;
    let push_field = |row: &mut Vec<String>, field: &mut String, truncated: &mut bool| {
        if row.len() < MAX_COLS {
            row.push(std::mem::take(field));
        } else {
            *truncated = true;
            field.clear();
        }
    };
    let push_char = |field: &mut String, c: char, truncated: &mut bool| {
        if field.len() < MAX_FIELD {
            field.push(c);
        } else {
            *truncated = true;
        }
    };
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    push_char(&mut field, '"', &mut truncated);
                } else {
                    quoted = false;
                }
            } else {
                push_char(&mut field, if c == '\n' || c == '\r' { ' ' } else { c }, &mut truncated);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            c if c == d => push_field(&mut row, &mut field, &mut truncated),
            '\r' => {}
            '\n' => {
                push_field(&mut row, &mut field, &mut truncated);
                wide = wide.max(row.len());
                rows.push(std::mem::take(&mut row));
                if rows.len() >= MAX_ROWS || rows.len().saturating_mul(wide) >= MAX_CELLS {
                    truncated = true;
                    break;
                }
            }
            c => push_char(&mut field, c, &mut truncated),
        }
    }
    if rows.len() < MAX_ROWS && rows.len().saturating_mul(wide) < MAX_CELLS && (!field.is_empty() || !row.is_empty()) {
        push_field(&mut row, &mut field, &mut truncated);
        rows.push(row);
    }
    let width = rows.iter().map(|r| r.len()).max().unwrap_or(0).min(MAX_COLS);
    for r in &mut rows {
        r.truncate(width);
        r.resize(width, String::new());
    }
    let head = if rows.is_empty() { Vec::new() } else { rows.remove(0) };
    Table { head, rows, truncated, ..Default::default() }
}

pub struct TableView {
    pub tables: Vec<(String, Table)>,
    cur: usize,
    pub scroll: f32,
    pub scroll_x: f32,
    list_scroll: f32,
    widths: Vec<Vec<f32>>,
    /// filas que se ven, en orden (índices de la tabla): filtradas y ordenadas
    order: Vec<usize>,
    /// orden por una columna (columna, descendente)
    sort: Option<(usize, bool)>,
    /// filtro (búsqueda con Ctrl+F), en minúsculas
    filter: String,
    /// celda seleccionada (fila de la tabla, columna): Ctrl+C la copia
    pub cell: Option<(usize, usize)>,
    /// cómo leer otra página (bases de datos)
    pub pager: Option<Pager>,
    /// página pedida y aún sin llegar: (tabla, respuesta)
    paging: Option<(usize, std::sync::mpsc::Receiver<Result<Table, String>>)>,
    page_err: Option<String>,
}

impl TableView {
    pub fn new(tables: Vec<(String, Table)>) -> TableView {
        let widths = tables
            .iter()
            .map(|(_, t)| {
                (0..t.head.len())
                    .map(|c| {
                        let mut m = t.head[c].chars().count();
                        for r in t.rows.iter().take(150) {
                            m = m.max(r[c].chars().count());
                        }
                        (m as f32 * 7.4 + 22.0).clamp(54.0, 340.0)
                    })
                    .collect()
            })
            .collect();
        let mut tv = TableView { tables, cur: 0, scroll: 0.0, scroll_x: 0.0, list_scroll: 0.0, widths, order: Vec::new(), sort: None, filter: String::new(), cell: None, pager: None, paging: None, page_err: None };
        tv.rebuild();
        tv
    }

    /// Filtra las filas por `q` (en cualquier columna, sin distinguir mayúsculas).
    pub fn set_filter(&mut self, q: &str) {
        self.filter = q.to_lowercase();
        self.scroll = 0.0;
        self.rebuild();
    }

    /// (0, filas que pasan el filtro, terminado), para el cuadro de búsqueda.
    pub fn filter_info(&self) -> (usize, usize, bool) {
        (0, self.order.len(), true)
    }

    /// Vuelve a calcular qué filas se ven y en qué orden.
    fn rebuild(&mut self) {
        let Some((_, t)) = self.tables.get(self.cur) else {
            self.order.clear();
            return;
        };
        let q = &self.filter;
        self.order = (0..t.rows.len()).filter(|&i| q.is_empty() || t.rows[i].iter().any(|c| c.to_lowercase().contains(q.as_str()))).collect();
        if let Some((c, desc)) = self.sort {
            let key = |i: &usize| t.rows[*i].get(c).map(|s| s.as_str()).unwrap_or("");
            // números como números; si no, texto en orden natural
            self.order.sort_by(|a, b| {
                let (x, y) = (key(a), key(b));
                let o = match (x.trim().parse::<f64>(), y.trim().parse::<f64>()) {
                    (Ok(p), Ok(q)) => p.partial_cmp(&q).unwrap_or(std::cmp::Ordering::Equal),
                    (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                    (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                    _ => crate::fsys::natural_cmp(x, y),
                };
                if desc { o.reverse() } else { o }
            });
        }
    }

    /// Pide la página de la tabla actual que empieza en la fila `offset` (en otro hilo).
    fn request_page(&mut self, ctx: &egui::Context, offset: usize) {
        let (Some(pager), Some((name, _))) = (self.pager.clone(), self.tables.get(self.cur)) else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let (name, ctx) = (name.clone(), crate::vfs::bg(ctx));
        crate::vfs::thread::spawn(move || {
            let r = crate::thumbs::guarded(|| pager(&name, offset)).unwrap_or_else(|| Err(crate::i18n::t("No se pudo mostrar el documento").to_string()));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.page_err = None;
        self.paging = Some((self.cur, rx));
    }

    /// Recoge la página pedida, si ya llegó.
    fn poll_page(&mut self) {
        let Some((idx, rx)) = &self.paging else { return };
        let idx = *idx;
        match rx.try_recv() {
            Ok(Ok(t)) => {
                self.paging = None;
                if let Some(slot) = self.tables.get_mut(idx) {
                    // los anchos se conservan si las columnas son las mismas
                    if slot.1.head.len() != t.head.len() {
                        if let Some(w) = self.widths.get_mut(idx) {
                            *w = vec![120.0; t.head.len()];
                        }
                    }
                    slot.1 = t;
                }
                if idx == self.cur {
                    self.scroll = 0.0;
                    self.cell = None;
                    self.rebuild();
                }
            }
            Ok(Err(e)) => {
                self.paging = None;
                self.page_err = Some(e);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.paging = None,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }

    /// Texto de la celda seleccionada (lo que copia Ctrl+C).
    pub fn cell_text(&self) -> Option<String> {
        let (r, c) = self.cell?;
        self.tables.get(self.cur)?.1.rows.get(r)?.get(c).cloned()
    }

    /// `hot`: puntero encima; `active`: acepta el ratón; `keys`: el teclado es suyo.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, ctx: &egui::Context, p: &egui::Painter, area: Rect, pal: &Pal, hot: bool, pointer: Option<egui::Pos2>, clicked: bool, active: bool, keys: bool) {
        self.poll_page();
        p.rect_filled(area, CornerRadius::same(10), pal.bg);
        let mut main = area;
        // lista de tablas (bases de datos)
        if self.tables.len() > 1 {
            let lw = 190.0f32.min(area.width() * 0.35);
            let list = Rect::from_min_max(area.min, pos2(area.left() + lw, area.bottom()));
            main = Rect::from_min_max(pos2(list.right(), area.top()), area.max);
            let lp = p.with_clip_rect(list);
            lp.rect_filled(list, CornerRadius::same(10), pal.surface);
            let in_list = pointer.map(|q| list.contains(q)).unwrap_or(false);
            let total = self.tables.len() as f32 * 28.0 + 16.0;
            if hot && in_list {
                self.list_scroll = (self.list_scroll - ctx.input(|i| i.smooth_scroll_delta.y)).clamp(0.0, (total - list.height()).max(0.0));
            }
            let mut pick = None;
            for (i, (name, _)) in self.tables.iter().enumerate() {
                let r = Rect::from_min_size(pos2(list.left() + 6.0, list.top() + 8.0 + i as f32 * 28.0 - self.list_scroll), vec2(lw - 12.0, 26.0));
                if r.bottom() < list.top() || r.top() > list.bottom() {
                    continue;
                }
                let over = pointer.map(|q| r.contains(q) && list.contains(q)).unwrap_or(false);
                if i == self.cur {
                    lp.rect_filled(r, CornerRadius::same(7), pal.sel);
                } else if over {
                    lp.rect_filled(r, CornerRadius::same(7), pal.hover);
                }
                let mut n = name.clone();
                if n.chars().count() > 24 {
                    n = n.chars().take(23).collect::<String>() + "…";
                }
                lp.text(pos2(r.left() + 8.0, r.center().y), Align2::LEFT_CENTER, n, FontId::proportional(13.0), if i == self.cur { pal.accent } else { pal.text });
                if over && clicked && i != self.cur {
                    pick = Some(i);
                }
            }
            if let Some(i) = pick {
                self.cur = i;
                self.scroll = 0.0;
                self.scroll_x = 0.0;
                self.sort = None;
                self.cell = None;
                self.rebuild();
            }
        }
        // Ctrl+C: la celda seleccionada
        if keys && self.cell.is_some() && ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
            if let Some(v) = self.cell_text() {
                ctx.copy_text(v);
            }
        }
        // clic en una cabecera: ordenar por esa columna (otra vez: al revés; la tercera: sin orden)
        let head_click = pointer.filter(|q| clicked && active && q.y >= main.top() && q.y < main.top() + HEAD_H && q.x > main.left() + 46.0);
        if let (Some(q), Some((_, t))) = (head_click, self.tables.get(self.cur)) {
            let widths = &self.widths[self.cur];
            let mut x = main.left() + 46.0 - self.scroll_x;
            let col = (0..t.head.len()).find(|&c| {
                let hit = q.x >= x && q.x < x + widths[c];
                x += widths[c];
                hit
            });
            if let Some(c) = col {
                self.sort = match self.sort {
                    Some((s, false)) if s == c => Some((c, true)),
                    Some((s, true)) if s == c => None,
                    _ => Some((c, false)),
                };
                self.rebuild();
            }
        }
        let Some((_, t)) = self.tables.get(self.cur) else { return };
        let widths = &self.widths[self.cur];
        let gutter = 46.0;
        let total_w: f32 = gutter + widths.iter().sum::<f32>();
        let total_h = self.order.len() as f32 * ROW_H;
        let body = Rect::from_min_max(pos2(main.left(), main.top() + HEAD_H), main.max);
        let in_main = pointer.map(|q| main.contains(q)).unwrap_or(false);
        let (dx, dy, shift) = ctx.input(|i| (i.smooth_scroll_delta.x, i.smooth_scroll_delta.y, i.modifiers.shift));
        if hot && in_main {
            let (ax, ay) = if shift { (dx + dy, 0.0) } else { (dx, dy) };
            // con el dedo, arrastrar desplaza en los dos ejes
            let drag = ctx.input(|i| {
                let touch = cfg!(target_os = "android") || i.any_touches();
                let ok = touch && i.pointer.primary_down() && !crate::preview::edge_start(i) && i.pointer.press_origin().is_some_and(|o| main.contains(o) && o.x < main.right() - 16.0);
                if ok { i.pointer.delta() } else { egui::Vec2::ZERO }
            });
            self.scroll_x = (self.scroll_x - ax - drag.x).clamp(0.0, (total_w - main.width()).max(0.0));
            self.scroll = (self.scroll - ay - drag.y).clamp(0.0, (total_h - body.height()).max(0.0));
        }
        self.scroll_x = self.scroll_x.clamp(0.0, (total_w - main.width()).max(0.0));
        crate::rich::scroll_input(ctx, body, total_h, &mut self.scroll, false, keys);
        let cp = p.with_clip_rect(main);
        let font = FontId::proportional(13.0);
        // columnas visibles
        let mut xs = Vec::with_capacity(widths.len());
        let mut x = main.left() + gutter - self.scroll_x;
        for w in widths {
            xs.push(x);
            x += w;
        }
        let first = (self.scroll / ROW_H) as usize;
        let n = (body.height() / ROW_H) as usize + 2;
        // celda recortada bajo el puntero: su valor completo va en un globo
        let mut tip: Option<(usize, usize, &str)> = None;
        let over = pointer.filter(|q| active && body.contains(*q) && q.x > main.left() + gutter && q.x < main.right() - 14.0);
        let mut pick = None;
        for (k, &ri) in self.order.iter().enumerate().skip(first).take(n) {
            let row = &t.rows[ri];
            let y = body.top() + k as f32 * ROW_H - self.scroll;
            if k % 2 == 1 {
                cp.rect_filled(Rect::from_min_size(pos2(main.left(), y), vec2(main.width(), ROW_H)), 0.0, pal.surface.gamma_multiply(0.55));
            }
            // el número de la fila en el archivo (también con orden o filtro)
            cp.text(pos2(main.left() + gutter - 8.0, y + ROW_H / 2.0), Align2::RIGHT_CENTER, ri + 1 + t.offset, FontId::monospace(11.0), pal.subtle.gamma_multiply(0.7));
            for (c, cell) in row.iter().enumerate() {
                let (cx, w) = (xs[c], widths[c]);
                let hit = over.is_some_and(|q| q.x >= cx && q.x < cx + w && q.y >= y && q.y < y + ROW_H);
                if hit && clicked {
                    pick = Some((ri, c));
                }
                if self.cell == Some((ri, c)) {
                    let r = Rect::from_min_size(pos2(cx, y), vec2(w, ROW_H));
                    cp.rect_filled(r, 0.0, pal.sel);
                    cp.rect_stroke(r, 0.0, Stroke::new(1.0, pal.accent), egui::StrokeKind::Inside);
                }
                if cx + w < main.left() + gutter || cx > main.right() || cell.is_empty() {
                    continue;
                }
                let maxc = ((w - 14.0) / 7.2).max(1.0) as usize;
                let cut = cell.chars().count() > maxc;
                let txt: String = if cut { cell.chars().take(maxc.saturating_sub(1)).collect::<String>() + "…" } else { cell.clone() };
                if cut && over.is_some_and(|q| q.x >= cx && q.x < cx + w && q.y >= y && q.y < y + ROW_H) {
                    tip = Some((k, c, cell.as_str()));
                }
                let num = cell.parse::<f64>().is_ok();
                let (pos, al) = if num { (pos2(cx + w - 8.0, y + ROW_H / 2.0), Align2::RIGHT_CENTER) } else { (pos2(cx + 8.0, y + ROW_H / 2.0), Align2::LEFT_CENTER) };
                cp.with_clip_rect(Rect::from_min_max(pos2((main.left() + gutter).max(cx), y), pos2((cx + w).min(main.right()), y + ROW_H))).text(pos, al, txt, font.clone(), pal.text);
            }
        }
        // cabecera fija
        cp.rect_filled(Rect::from_min_size(main.min, vec2(main.width(), HEAD_H)), CornerRadius::ZERO, pal.panel);
        for (c, h) in t.head.iter().enumerate() {
            let (cx, w) = (xs[c], widths[c]);
            if cx + w < main.left() + gutter || cx > main.right() {
                continue;
            }
            let maxc = ((w - 26.0) / 7.6).max(1.0) as usize;
            let mut txt: String = if h.chars().count() > maxc { h.chars().take(maxc.saturating_sub(1)).collect::<String>() + "…" } else { h.clone() };
            if let Some((_, desc)) = self.sort.filter(|s| s.0 == c) {
                txt.push_str(if desc { " ▼" } else { " ▲" });
            }
            cp.with_clip_rect(Rect::from_min_max(pos2((main.left() + gutter).max(cx), main.top()), pos2((cx + w).min(main.right()), main.top() + HEAD_H)))
                .text(pos2(cx + 8.0, main.top() + HEAD_H / 2.0), Align2::LEFT_CENTER, txt, FontId::proportional(13.0), pal.accent);
        }
        cp.line_segment([pos2(main.left(), main.top() + HEAD_H), pos2(main.right(), main.top() + HEAD_H)], Stroke::new(1.0, pal.border));
        if t.rows.is_empty() {
            cp.text(body.center(), Align2::CENTER_CENTER, crate::i18n::t("Sin datos"), FontId::proportional(14.0), pal.subtle);
        } else if self.order.is_empty() {
            cp.text(body.center(), Align2::CENTER_CENTER, crate::i18n::t("Sin resultados"), FontId::proportional(14.0), pal.subtle);
        }
        // tabla mayor que una página: anterior / siguiente (bases de datos); si no, sólo el aviso
        let mut page_to = None;
        if t.paged && self.pager.is_some() && (t.truncated || t.offset > 0) {
            let label = if self.paging.is_some() {
                crate::i18n::t("Cargando…").to_string()
            } else {
                crate::i18n::tf("Filas {}–{}", &[&(t.offset + 1), &(t.offset + t.rows.len())])
            };
            let y = main.bottom() - 16.0;
            let bw = 26.0;
            let next = Rect::from_center_size(pos2(main.right() - 26.0, y), vec2(bw, 22.0));
            let lab_w = 150.0;
            let prev = Rect::from_center_size(pos2(next.left() - lab_w - 4.0 - bw / 2.0, y), vec2(bw, 22.0));
            let lab = Rect::from_min_max(pos2(prev.right() + 2.0, y - 11.0), pos2(next.left() - 2.0, y + 11.0));
            cp.rect_filled(Rect::from_min_max(prev.min - vec2(4.0, 3.0), next.max + vec2(4.0, 3.0)), CornerRadius::same(8), pal.panel);
            cp.text(lab.center(), Align2::CENTER_CENTER, label, FontId::proportional(12.0), pal.subtle);
            let idle = self.paging.is_none();
            for (r, glyph, ok, to) in [(prev, "◀", t.offset > 0, t.offset.saturating_sub(crate::sqlite::PAGE_ROWS)), (next, "▶", t.truncated, t.offset + t.rows.len())] {
                let on = ok && idle;
                let hov = on && pointer.is_some_and(|q| r.contains(q));
                if hov {
                    cp.rect_filled(r, CornerRadius::same(6), pal.hover);
                }
                cp.text(r.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(13.0), if on { pal.accent } else { pal.subtle.gamma_multiply(0.5) });
                if hov && clicked && active {
                    page_to = Some(to);
                }
            }
            if let Some(e) = &self.page_err {
                cp.text(pos2(prev.left() - 8.0, y), Align2::RIGHT_CENTER, e, FontId::proportional(11.5), pal.subtle);
            }
        } else if t.truncated {
            cp.text(pos2(main.right() - 12.0, main.bottom() - 8.0), Align2::RIGHT_BOTTOM, crate::i18n::t("(vista parcial)"), FontId::proportional(11.5), pal.subtle);
        }
        crate::rich::scrollbar(ctx, &cp, body, total_h + 0.0, &mut self.scroll, pal, active);
        if total_w > main.width() {
            let track = Rect::from_min_max(pos2(main.left() + gutter, main.bottom() - 11.0), pos2(main.right() - 16.0, main.bottom() - 1.0));
            crate::rich::scrollbar_track(ctx, &cp, track, main.width(), total_w, &mut self.scroll_x, pal, active, false);
        }
        if clicked && over.is_some() && page_to.is_none() {
            self.cell = pick;
        }
        if let Some((r, c, val)) = tip {
            if !ctx.input(|i| i.pointer.any_down()) {
                egui::Tooltip::always_open(ctx.clone(), p.layer_id(), egui::Id::new(("fb_cell_tip", r, c)), egui::PopupAnchor::Pointer).show(|ui| {
                    ui.set_max_width(420.0);
                    ui.label(val);
                });
            }
        }
        if let Some(to) = page_to {
            self.request_page(ctx, to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_quotes_and_delimiters() {
        let t = csv("a;b;c\n1;\"x;y\";3\n4;\"he said \"\"hi\"\"\";6\n");
        assert_eq!(t.head, ["a", "b", "c"]);
        assert_eq!(t.rows[0], ["1", "x;y", "3"]);
        assert_eq!(t.rows[1][1], "he said \"hi\"");
        let t = csv("x\ty\n1\t2");
        assert_eq!(t.rows[0], ["1", "2"]);
    }

    #[test]
    fn csv_amplification_is_bounded() {
        // una sola fila de millones de comas
        let t = csv(&",".repeat(3_000_000));
        assert!(t.truncated && t.head.len() <= MAX_COLS);
        // una celda enorme
        let t = csv(&format!("a,b\n{},1\n", "x".repeat(1_000_000)));
        assert!(t.truncated && t.rows[0][0].len() <= MAX_FIELD + 4);
        // muchas filas anchas: el total de celdas queda acotado
        let line = format!("{}\n", ",".repeat(MAX_COLS - 1));
        let t = csv(&line.repeat(40_000));
        assert!(t.truncated);
        assert!((t.rows.len() + 1) * t.head.len() <= MAX_CELLS + MAX_COLS);
    }
}
