//! Muestra de una fuente (TTF/OTF/TTC/OTC/WOFF) para la vista previa: nombre y texto de prueba
//! dibujados con la propia fuente, más sus datos. El texto se elige según los alfabetos que la
//! fuente tiene; una de iconos muestra sus glifos. Se dibuja en blanco sobre transparente: la
//! vista previa lo tiñe con el color del texto del tema (también en modo oscuro).
#[allow(unused_imports)]
use crate::vfs::{KindV as _, PathV as _};
use crate::i18n::t;
use crate::thumbs::Decoded;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::TableProvider;
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};
use std::path::Path;

pub fn is_font_ext(e: &str) -> bool {
    matches!(e.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc" | "woff" | "woff2")
}

/// Los bytes de la fuente como sfnt: un WOFF se descomprime (zlib) y un WOFF2 se reconstruye (Brotli
/// y tablas transformadas, con la biblioteca `wuff`).
fn sfnt(data: Vec<u8>) -> Result<Vec<u8>, String> {
    if data.starts_with(b"wOF2") {
        // el tamaño que dice tener ya reconstruida: una fuente no pasa de unas decenas de MB
        let total = data.get(16..20).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(u32::MAX);
        if total > 64 << 20 {
            return Err(t("No se pudo leer la fuente").into());
        }
        return crate::thumbs::guarded(|| wuff::decompress_woff2(&data).ok())
            .flatten()
            .ok_or_else(|| t("No se pudo leer la fuente").to_string());
    }
    if !data.starts_with(b"wOFF") {
        return Ok(data);
    }
    let bad = || t("No se pudo leer la fuente").to_string();
    let u32_at = |o: usize| data.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let flavor = u32_at(4).ok_or_else(bad)?;
    let n = data.get(12..14).map(|b| u16::from_be_bytes([b[0], b[1]])).ok_or_else(bad)? as usize;
    if n == 0 || n > 512 {
        return Err(bad());
    }
    let mut tables = Vec::with_capacity(n);
    let mut total = 0usize;
    for i in 0..n {
        let e = 44 + i * 20;
        let (tag, off, clen, olen, sum) = (u32_at(e), u32_at(e + 4), u32_at(e + 8), u32_at(e + 12), u32_at(e + 16));
        let (Some(tag), Some(off), Some(clen), Some(olen), Some(sum)) = (tag, off, clen, olen, sum) else { return Err(bad()) };
        let raw = data.get(off as usize..(off as usize).checked_add(clen as usize).ok_or_else(bad)?).ok_or_else(bad)?;
        total += olen as usize;
        if total > 64 << 20 {
            return Err(bad());
        }
        let body = if clen < olen {
            let mut v = Vec::with_capacity(olen as usize);
            use std::io::Read;
            flate2::read::ZlibDecoder::new(raw).take(olen as u64).read_to_end(&mut v).map_err(|_| bad())?;
            if v.len() != olen as usize {
                return Err(bad());
            }
            v
        } else {
            raw.to_vec()
        };
        tables.push((tag, sum, body));
    }
    // cabecera sfnt y directorio, luego cada tabla alineada a 4
    let mut out = Vec::with_capacity(total + 12 + 16 * n + 4 * n);
    let es = (n as f32).log2().floor() as u16;
    let sr = (1u16 << es) * 16;
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(n as u16).to_be_bytes());
    out.extend_from_slice(&sr.to_be_bytes());
    out.extend_from_slice(&es.to_be_bytes());
    out.extend_from_slice(&((n as u16) * 16 - sr).to_be_bytes());
    let mut at = 12 + 16 * n;
    for (tag, sum, body) in &tables {
        out.extend_from_slice(&tag.to_be_bytes());
        out.extend_from_slice(&sum.to_be_bytes());
        out.extend_from_slice(&(at as u32).to_be_bytes());
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        at += body.len().div_ceil(4) * 4;
    }
    for (_, _, body) in &tables {
        out.extend_from_slice(body);
        out.resize(out.len().div_ceil(4) * 4, 0);
    }
    Ok(out)
}

/// Caras de una colección (.ttc/.otc); 1 en una fuente suelta.
fn faces(data: &[u8]) -> u32 {
    match skrifa::raw::FileRef::new(data) {
        Ok(skrifa::raw::FileRef::Collection(c)) => c.len(),
        _ => 1,
    }
}

struct Pen {
    pb: tiny_skia::PathBuilder,
    x: f32,
    y: f32,
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.pb.move_to(self.x + x, self.y - y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.pb.line_to(self.x + x, self.y - y);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.pb.quad_to(self.x + cx0, self.y - cy0, self.x + x, self.y - y);
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.pb.cubic_to(self.x + cx0, self.y - cy0, self.x + cx1, self.y - cy1, self.x + x, self.y - y);
    }
    fn close(&mut self) {
        self.pb.close();
    }
}

fn open(data: &[u8]) -> Option<FontRef<'_>> {
    FontRef::from_index(data, 0).ok()
}

/// ¿Tiene la fuente glifo para todas las letras de `s` (sin contar espacios)?
fn covers(font: &FontRef, s: &str) -> bool {
    let cmap = font.charmap();
    s.chars().filter(|c| !c.is_whitespace()).all(|c| cmap.map(c).is_some())
}

/// Textos de muestra para los alfabetos que tiene la fuente (los latinos si los tiene).
fn samples(font: &FontRef) -> Vec<(String, f32)> {
    let latin: [(&str, f32); 7] = [
        ("ABCDEFGHIJKLMNOPQRSTUVWXYZ", 42.0),
        ("abcdefghijklmnopqrstuvwxyz", 42.0),
        ("0123456789  .,;:!?¿¡&@#%()[]{}+-=/*", 38.0),
        ("ÁÉÍÓÚ ÑÇ àèìòù äëïöü ß æ œ € £ ¥ © ®", 32.0),
        ("El veloz murciélago hindú comía feliz cardillo y kiwi. La cigüeña tocaba el saxofón detrás del palenque de paja.", 26.0),
        ("The quick brown fox jumps over the lazy dog. Pack my box with five dozen liquor jugs.", 20.0),
        ("Portez ce vieux whisky au juge blond qui fume. Falsches Üben von Xylophonmusik quält jeden größeren Zwerg.", 15.0),
    ];
    let scripts: [(&str, &str); 9] = [
        ("Съешь же ещё этих мягких французских булок, да выпей чаю.", "Жж"),
        ("Ξεσκεπάζω την ψυχοφθόρα βδελυγμία.", "Ψψ"),
        ("עטלף אבק נס דרך מזגן שהתפוצץ כי חם", "אב"),
        ("نص حكيم له سر قاطع وذو شأن عظيم مكتوب على ثوب أخضر", "نص"),
        ("ऋषियों को सताने वाले दुष्ट राक्षसों के राजा रावण का सर्वनाश करने वाले", "ऋष"),
        ("เป็นมนุษย์สุดประเสริฐเลิศคุณค่า", "เป"),
        ("天地玄黄 宇宙洪荒 日月盈昃 辰宿列张", "天地"),
        ("いろはにほへと ちりぬるを わかよたれそ", "いろ"),
        ("키스의 고유조건은 입술끼리 만나야 하고", "키스"),
    ];
    let mut out: Vec<(String, f32)> = Vec::new();
    if covers(font, "Aa0") {
        out.extend(latin.iter().filter(|(s, _)| covers(font, &s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>())).map(|(s, px)| (s.to_string(), *px)));
    }
    for (text, probe) in scripts.iter() {
        if covers(font, probe) {
            out.push((text.to_string(), 30.0));
        }
    }
    out
}

/// Fuente sin alfabetos conocidos (de iconos, símbolos…): sus primeros glifos, en filas.
fn glyph_rows(font: &FontRef) -> Vec<(String, f32)> {
    let chars: Vec<char> = font.charmap().mappings().filter_map(|(c, _)| char::from_u32(c)).filter(|c| !c.is_control() && !c.is_whitespace()).take(96).collect();
    chars.chunks(12).map(|r| (r.iter().map(|c| format!("{c} ")).collect::<String>(), 40.0)).collect()
}

/// Ancho de una línea de texto en píxeles al tamaño dado.
fn width(font: &FontRef, text: &str, px: f32) -> f32 {
    let cmap = font.charmap();
    let gm = font.glyph_metrics(Size::new(px), LocationRef::default());
    text.chars().filter_map(|c| cmap.map(c)).map(|g| gm.advance_width(g).unwrap_or(px * 0.5)).sum()
}

/// Dibuja `text` con la base en `y`; devuelve el ancho dibujado.
fn line(pix: &mut tiny_skia::Pixmap, font: &FontRef, text: &str, x: f32, y: f32, px: f32) -> f32 {
    let cmap = font.charmap();
    let gm = font.glyph_metrics(Size::new(px), LocationRef::default());
    let outlines = font.outline_glyphs();
    let mut pen = Pen { pb: tiny_skia::PathBuilder::new(), x, y };
    for c in text.chars() {
        let Some(g) = cmap.map(c) else {
            pen.x += px * 0.5;
            continue;
        };
        if let Some(o) = outlines.get(g) {
            let _ = o.draw(DrawSettings::unhinted(Size::new(px), LocationRef::default()), &mut pen);
        }
        pen.x += gm.advance_width(g).unwrap_or(px * 0.5);
    }
    let w = pen.x - x;
    if let Some(path) = pen.pb.finish() {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color_rgba8(255, 255, 255, 255);
        paint.anti_alias = true;
        pix.fill_path(&path, &paint, tiny_skia::FillRule::Winding, tiny_skia::Transform::identity(), None);
    }
    w
}

/// Parte `text` en líneas que quepan en `max` píxeles.
fn wrap(font: &FontRef, text: &str, px: f32, max: f32) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for w in text.split(' ') {
        let cand = if cur.is_empty() { w.to_string() } else { format!("{cur} {w}") };
        if !cur.is_empty() && width(font, &cand, px) > max {
            out.push(std::mem::take(&mut cur));
            cur = w.to_string();
        } else {
            cur = cand;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn specimen(path: &Path) -> Result<Decoded, String> {
    let fail = || t("No se pudo leer la fuente").to_string();
    if crate::vfs::fs::metadata(path).map(|m| m.len() > 64 << 20).unwrap_or(true) {
        return Err(t("La fuente es demasiado grande para mostrarla").into());
    }
    let data = sfnt(crate::vfs::fs::read(path).map_err(|_| fail())?)?;
    let font = open(&data).ok_or_else(fail)?;
    let w = 1100.0f32;
    let pad = 40.0;
    let inner = w - 2.0 * pad;
    let title_of = |f: &FontRef| {
        let name = f.localized_strings(StringId::FULL_NAME).english_or_first().map(|s| s.to_string()).unwrap_or_default();
        let t = if name.is_empty() { path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default() } else { name };
        // sólo caben dos líneas: un nombre larguísimo haría el ajuste de líneas cuadrático
        t.chars().take(200).collect::<String>()
    };
    // (texto, tamaño, cara de la colección)
    let mut lines: Vec<(String, f32, u32)> = Vec::new();
    for l in wrap(&font, &title_of(&font), 60.0, inner).into_iter().take(2) {
        lines.push((l, 60.0, 0));
    }
    // colección: el nombre de cada una de las demás caras, con su propia letra
    let n = faces(&data);
    for i in 1..n.min(12) {
        if let Ok(f) = FontRef::from_index(&data, i) {
            if let Some(l) = wrap(&f, &title_of(&f), 28.0, inner).into_iter().next() {
                lines.push((l, 28.0, i));
            }
        }
    }
    let mut body = samples(&font);
    if body.is_empty() {
        body = glyph_rows(&font);
    }
    for (txt, px) in body {
        for l in wrap(&font, &txt, px, inner).into_iter().take(if px > 30.0 { 2 } else { 4 }) {
            lines.push((l, px, 0));
        }
    }
    let h: f32 = lines.iter().map(|(_, px, _)| px * 1.45).sum::<f32>() + 2.0 * pad;
    let mut pix = tiny_skia::Pixmap::new(w as u32, h.ceil() as u32).ok_or_else(fail)?;
    let mut y = pad;
    let mut drew = 0.0f32;
    for (txt, px, face) in &lines {
        y += px * 1.1;
        let f = if *face == 0 { None } else { FontRef::from_index(&data, *face).ok() };
        drew += line(&mut pix, f.as_ref().unwrap_or(&font), txt, pad, y, *px);
        y += px * 0.35;
    }
    // fuente sin contornos (mapas de bits o emoji en color): nada que dibujar
    if pix.data().chunks_exact(4).all(|p| p[3] == 0) || drew <= 0.0 {
        return Err(t("Fuente de mapas de bits o de color: sin vista previa").into());
    }
    // tiny-skia da el color premultiplicado: blanco puro con su transparencia
    let mut rgba = pix.take();
    for p in rgba.chunks_exact_mut(4) {
        if p[3] > 0 {
            p[0] = 255;
            p[1] = 255;
            p[2] = 255;
        }
    }
    Ok(Decoded { w: w as usize, h: h.ceil() as usize, rgba })
}

/// Datos de la fuente como pares (etiqueta, valor).
pub fn info(path: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if crate::vfs::fs::metadata(path).map(|m| m.len() > 64 << 20).unwrap_or(true) {
        return out;
    }
    let Ok(data) = crate::vfs::fs::read(path) else { return out };
    let Ok(data) = sfnt(data) else { return out };
    let Some(font) = open(&data) else { return out };
    let s = |id: StringId| font.localized_strings(id).english_or_first().map(|x| x.to_string()).filter(|x| !x.is_empty());
    for (label, id) in [
        (t("Familia"), StringId::FAMILY_NAME),
        (t("Estilo"), StringId::SUBFAMILY_NAME),
        (t("Versión"), StringId::VERSION_STRING),
        (t("Diseñador"), StringId::DESIGNER),
        (t("Licencia"), StringId::LICENSE_DESCRIPTION),
        ("Copyright", StringId::COPYRIGHT_NOTICE),
    ] {
        if let Some(v) = s(id) {
            out.push((label.to_string(), v.chars().take(160).collect()));
        }
    }
    if let Ok(m) = font.maxp() {
        out.push((t("Glifos").into(), m.num_glyphs().to_string()));
    }
    let n = faces(&data);
    if n > 1 {
        out.push((t("Caras en la colección").into(), n.to_string()));
    }
    let axes = font.axes().len();
    if axes > 0 {
        out.push((t("Ejes variables").into(), axes.to_string()));
    }
    out
}
