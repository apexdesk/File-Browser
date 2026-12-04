//! Cómics en CBZ (zip), CBR (rar), CB7 (7z) y CBT (tar): una página por imagen, en orden natural
//! de nombre. Los que no son zip se extraen página a página, según se van viendo.
#[allow(unused_imports)]
use crate::vfs::{KindV as _, PathV as _};
use crate::docview::Pages;
use crate::thumbs::{decode_jpeg_from, Decoded};
use crate::vfs::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::{Path, PathBuf};

/// Una imagen mayor que esto no se decodifica.
const MAX_PAGE_BYTES: u64 = 96 << 20;

pub fn is_comic_ext(e: &str) -> bool {
    matches!(e.to_ascii_lowercase().as_str(), "cbz" | "cbr" | "cb7" | "cbt")
}

fn is_image_name(n: &str) -> bool {
    let n = n.to_ascii_lowercase();
    let base = n.rsplit(['/', '\\']).next().unwrap_or(&n);
    !base.starts_with('.')
        && !n.contains("__macosx")
        && matches!(base.rsplit_once('.').map(|x| x.1), Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tif" | "tiff"))
}

enum Src {
    Zip(zip::ZipArchive<BufReader<File>>),
    /// rar, 7z o tar (sin acceso directo cómodo): cada página se extrae al verla, a una carpeta temporal
    Lazy { archive: PathBuf, dir: PathBuf },
}

pub struct Comic {
    src: Src,
    names: Vec<String>,
}

impl Drop for Comic {
    fn drop(&mut self) {
        if let Src::Lazy { dir, .. } = &self.src {
            let _ = crate::vfs::fs::remove_dir_all(dir);
        }
    }
}

#[allow(dead_code)]
pub fn open(path: &Path) -> Result<Comic, String> {
    open_inner(path, false, &|| false)
}

/// Como `open`; `cancel` corta la extracción de un CBR cuando el visor ya no hace falta.
pub fn open_cancel(path: &Path, cancel: &dyn Fn() -> bool) -> Result<Comic, String> {
    open_inner(path, false, cancel)
}

fn open_inner(path: &Path, only_first: bool, cancel: &dyn Fn() -> bool) -> Result<Comic, String> {
    let t = crate::i18n::t;
    let _ = only_first;
    let fmt = crate::archive::detect_content(path);
    if fmt.is_some_and(|f| f != crate::archive::Format::Zip) {
        if cancel() {
            return Err(t("No se pudo mostrar el documento").into());
        }
        let l = crate::archive::list(path, 100_000, std::time::Duration::from_secs(20))?;
        let mut names: Vec<String> = l.items.into_iter().filter(|i| !i.dir && i.size <= MAX_PAGE_BYTES && is_image_name(&i.name)).map(|i| i.name).collect();
        names.sort_by(|a, b| crate::fsys::natural_cmp(a, b));
        names.dedup();
        if names.is_empty() {
            return Err(t("No se pudo mostrar el documento").into());
        }
        let stamp = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = dirs::cache_dir().unwrap_or_else(crate::vfs::temp_dir).join("filebrowser").join(format!("comic-{}-{stamp}", crate::vfs::pid()));
        return Ok(Comic { src: Src::Lazy { archive: path.to_path_buf(), dir }, names });
    }
    let f = File::open(path).map_err(|_| t("No se pudo abrir").to_string())?;
    let ar = zip::ZipArchive::new(BufReader::new(f)).map_err(|_| t("No se pudo mostrar el documento").to_string())?;
    let mut ar = ar;
    let mut names: Vec<String> = (0..ar.len()).filter_map(|i| ar.by_index_raw(i).ok().and_then(|f| f.name().ok().map(|n| n.into_owned()))).filter(|n| is_image_name(n)).collect();
    names.sort_by(|a, b| crate::fsys::natural_cmp(a, b));
    if names.is_empty() {
        return Err(t("No se pudo mostrar el documento").into());
    }
    Ok(Comic { src: Src::Zip(ar), names })
}

impl Comic {
    fn bytes(&mut self, page: usize) -> Result<Vec<u8>, String> {
        let t = crate::i18n::t;
        let name = self.names.get(page).ok_or_else(|| t("No se pudo mostrar el documento").to_string())?.clone();
        match &mut self.src {
            Src::Zip(ar) => {
                let f = ar.by_name(&name).map_err(|e| e.to_string())?;
                if f.size() > MAX_PAGE_BYTES {
                    return Err(t("El documento es demasiado grande para mostrarlo").into());
                }
                let mut v = Vec::with_capacity(f.size() as usize);
                f.take(MAX_PAGE_BYTES).read_to_end(&mut v).map_err(|e| e.to_string())?;
                Ok(v)
            }
            Src::Lazy { archive, dir } => {
                // ya extraída antes, o se extrae ahora (sólo esta página)
                let at = dir.join(&name);
                let at = if crate::archive::safe(Path::new(&name)) && crate::vfs::fs::metadata(&at).is_ok_and(|m| m.v_is_file()) {
                    at
                } else {
                    crate::archive::read_entry(archive, &name, dir, MAX_PAGE_BYTES)?
                };
                crate::vfs::fs::read(at).map_err(|e| e.to_string())
            }
        }
    }
}

/// Alto máximo de una página ya escalada (una tira larguísima no puede ser una textura enorme).
pub const PAGE_MAX_H: u32 = 8192;

/// Decodifica los bytes de una imagen con el lado mayor limitado a `width` de ancho.
pub fn decode_bytes(bytes: Vec<u8>, width: u32) -> Option<Decoded> {
    decode_fit(bytes, width, PAGE_MAX_H)
}

/// Decodifica los bytes de una imagen y la reduce para que quepa en `w`×`h`.
pub fn decode_fit(bytes: Vec<u8>, w: u32, h: u32) -> Option<Decoded> {
    let (w, h) = (w.max(1), h.max(1));
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let o = crate::thumbs::exif_orientation_in(&bytes[..bytes.len().min(65536)]);
        // el tope es del lado mayor: el que deja la imagen dentro de w×h (una tira de 800×4000 en
        // 1200×8192 se queda como está, no en 240×1200); girada 90°, el recuadro también
        let (bw, bh) = if o >= 5 { (h, w) } else { (w, h) };
        let mut probe = jpeg_decoder::Decoder::new(Cursor::new(&bytes));
        if let Some(info) = probe.read_info().ok().and_then(|_| probe.info()) {
            let (w0, h0) = (info.width as f32, info.height as f32);
            let s = (bw as f32 / w0).min(bh as f32 / h0).min(1.0);
            let max = (w0.max(h0) * s).round().max(1.0) as u32;
            if let Some(d) = decode_jpeg_from(Cursor::new(&bytes), max, o) {
                return Some(d);
            }
        }
    }
    let mut r = image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format().ok()?;
    let mut lim = image::Limits::default();
    lim.max_image_width = Some(32768);
    lim.max_image_height = Some(32768);
    lim.max_alloc = Some(256 << 20);
    r.limits(lim);
    let mut dec = r.into_decoder().ok()?;
    let o = image::ImageDecoder::orientation(&mut dec).unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(dec).ok()?;
    img.apply_orientation(o);
    let img = if img.width() > w || img.height() > h { img.resize(w, h, image::imageops::FilterType::Triangle) } else { img };
    let rgba = img.into_rgba8();
    Some(Decoded { w: rgba.width() as usize, h: rgba.height() as usize, rgba: rgba.into_raw() })
}

impl Pages for Comic {
    fn count(&self) -> usize {
        self.names.len()
    }

    fn render(&mut self, page: usize, width: u32, _cancel: &dyn Fn() -> bool) -> Result<Decoded, String> {
        let bytes = self.bytes(page)?;
        decode_bytes(bytes, width).ok_or_else(|| crate::i18n::t("No se pudo mostrar el documento").to_string())
    }
}

/// Miniatura: la primera página.
pub fn thumb(path: &Path, max: u32) -> Option<Decoded> {
    if crate::vfs::fs::metadata(path).ok()?.len() > 2 << 30 {
        return None;
    }
    let mut c = open_inner(path, true, &|| false).ok()?;
    let b = c.bytes(0).ok()?;
    decode_fit(b, max, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tall_strip_is_capped() {
        let img = image::RgbaImage::from_pixel(100, 20_000, image::Rgba([1, 2, 3, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img).write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let d = decode_bytes(png.clone(), 900).unwrap();
        assert!(d.h <= PAGE_MAX_H as usize && d.w <= 100);
        let t = decode_fit(png, 128, 128).unwrap();
        assert!(t.w <= 128 && t.h <= 128);
    }
}
