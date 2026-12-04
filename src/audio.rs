//! Reproductor de audio integrado: `symphonia` decodifica (MP3, WAV, AIFF, OGG/Vorbis, FLAC, AAC/M4A,
//! ALAC, MKA/WebM con esos códecs, ADPCM) en un hilo y `cpal` saca el sonido por el dispositivo
//! predeterminado (AAudio en Android). Lo que `symphonia` no decodifica (Opus, WMA, WavPack, APE,
//! AC-3, AMR…) lo decodifica `ffmpeg` si está instalado. En la web no hay salida de sonido.
#[allow(unused_imports)]
use crate::vfs::{KindV as _, PathV as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use crate::vfs::sync::Mutex;
use crate::thumbs::lock;
use web_time::Instant;

use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymErr;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTagKey};
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

/// ¿Se puede reproducir audio aquí? En la web no hay salida de sonido: sin controles que siempre fallan.
pub fn supported() -> bool {
    !cfg!(target_arch = "wasm32")
}

/// Datos de cabecera: duración, etiquetas y carátula.
#[derive(Default)]
struct Meta {
    duration: f64,
    title: String,
    artist: String,
    album: String,
    cover: Option<egui::ColorImage>,
}

fn open_format(path: &Path) -> Result<Box<dyn FormatReader>, String> {
    // sólo archivos normales (un FIFO bloquearía el hilo)
    let file = crate::thumbs::open_regular(path).ok_or_else(|| crate::i18n::t("No se pudo abrir").to_string())?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(e) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(e);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| e.to_string())?;
    Ok(probed.format)
}

fn cover_image(data: &[u8]) -> Option<egui::ColorImage> {
    if data.len() > 16 * 1024 * 1024 {
        return None;
    }
    let img = if data.starts_with(&[0xFF, 0xD8]) {
        let mut d = jpeg_decoder::Decoder::new(std::io::Cursor::new(data));
        d.read_info().ok()?;
        let i = d.info()?;
        if i.width as u64 * i.height as u64 > 100_000_000 {
            return None;
        }
        let px = d.decode().ok()?;
        let rgb: Vec<u8> = match i.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 => px,
            jpeg_decoder::PixelFormat::L8 => px.iter().flat_map(|&v| [v, v, v]).collect(),
            _ => return None,
        };
        image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(i.width as u32, i.height as u32, rgb)?)
    } else {
        let r = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().ok()?;
        let (w, h) = r.into_dimensions().ok()?;
        if w as u64 * h as u64 > 100_000_000 {
            return None;
        }
        image::load_from_memory(data).ok()?
    };
    let img = if img.width() > 640 || img.height() > 640 { img.thumbnail(640, 640) } else { img };
    let rgba = img.into_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

#[cfg_attr(any(target_arch = "wasm32", target_os = "android"), allow(unused_mut))]
fn read_meta(path: &Path) -> Meta {
    let mut m = read_meta_symphonia(path);
    // lo que `symphonia` no abre (Opus, WMA…): al menos la duración, de `ffmpeg`
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    if m.duration <= 0.0 && crate::thumbs::have_ffmpeg() {
        m.duration = crate::video::probe_duration(path);
    }
    m
}

fn read_meta_symphonia(path: &Path) -> Meta {
    let mut m = Meta::default();
    let Some(file) = crate::thumbs::open_regular(path) else { return m };
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(e) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(e);
    }
    let Ok(mut probed) = symphonia::default::get_probe().format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default()) else {
        return m;
    };
    if let Some(t) = probed.format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL) {
        let p = &t.codec_params;
        if let (Some(n), Some(sr)) = (p.n_frames, p.sample_rate) {
            if sr > 0 {
                m.duration = n as f64 / sr as f64;
            }
        }
    }
    let mut take = |rev: &symphonia::core::meta::MetadataRevision| {
        for tag in rev.tags() {
            let v = tag.value.to_string();
            match tag.std_key {
                Some(StandardTagKey::TrackTitle) if m.title.is_empty() => m.title = v,
                Some(StandardTagKey::Artist) | Some(StandardTagKey::AlbumArtist) if m.artist.is_empty() => m.artist = v,
                Some(StandardTagKey::Album) if m.album.is_empty() => m.album = v,
                _ => {}
            }
        }
        if m.cover.is_none() {
            if let Some(v) = rev.visuals().first() {
                m.cover = cover_image(&v.data);
            }
        }
    };
    if let Some(md) = probed.metadata.get() {
        if let Some(rev) = md.current() {
            take(rev);
        }
    }
    if let Some(rev) = probed.format.metadata().current() {
        take(rev);
    }
    m
}

/// Estado de una sesión de reproducción (cada arranque o salto crea una nueva).
struct Session {
    /// fotogramas realmente entregados al dispositivo
    played: AtomicU64,
    rate: AtomicU32,
    ended: AtomicBool,
    error: Mutex<Option<String>>,
    /// segundo real donde empezó la sesión tras el salto (bits de f64; NaN = aún no se sabe)
    from: AtomicU64,
}

impl Session {
    fn new() -> Session {
        Session { played: AtomicU64::new(0), rate: AtomicU32::new(0), ended: AtomicBool::new(false), error: Mutex::new(None), from: AtomicU64::new(f64::NAN.to_bits()) }
    }

    /// Inicio real de la sesión, si ya se conoce.
    fn from(&self) -> Option<f64> {
        Some(f64::from_bits(self.from.load(Ordering::Relaxed))).filter(|v| v.is_finite())
    }
}

/// Segundo al que ha llegado de verdad un salto (`None` si falló: se empieza desde el principio).
fn seeked_secs(r: Result<symphonia::core::formats::SeekedTo, SymErr>, tb: Option<symphonia::core::units::TimeBase>, asked: f64) -> f64 {
    match (r, tb) {
        (Ok(s), Some(tb)) => {
            let t = tb.calc_time(s.actual_ts);
            let v = t.seconds as f64 + t.frac;
            if v.is_finite() { v } else { asked }
        }
        (Ok(_), None) => asked,
        (Err(_), _) => 0.0,
    }
}

pub struct AudioPlayer {
    path: PathBuf,
    ctx: egui::Context,
    pub duration: f64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub tex: Option<egui::TextureHandle>,
    pub error: Option<String>,
    meta: Arc<Mutex<Option<Meta>>>,
    epoch: Arc<AtomicU64>,
    sess: Arc<Session>,
    base: f64,
    started: Option<Instant>,
    /// volumen (0..=1, bits de un f32): se aplica al decodificar, sin reiniciar la pista
    volume: Arc<AtomicU32>,
}

impl AudioPlayer {
    pub fn new(ctx: &egui::Context, path: &Path) -> AudioPlayer {
        let meta = Arc::new(Mutex::new(None));
        {
            let (meta, p, ctx) = (meta.clone(), path.to_path_buf(), crate::vfs::bg(ctx));
            crate::thumbs::spawn_decoder("etiquetas de audio", move || {
                let m = crate::thumbs::guarded(|| read_meta(&p)).unwrap_or_default();
                *lock(&meta) = Some(m);
                ctx.request_repaint();
            });
        }
        AudioPlayer {
            path: path.to_path_buf(),
            ctx: ctx.clone(),
            duration: 0.0,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            tex: None,
            error: None,
            meta,
            epoch: Arc::new(AtomicU64::new(0)),
            sess: Arc::new(Session::new()),
            base: 0.0,
            started: None,
            volume: Arc::new(AtomicU32::new(1f32.to_bits())),
        }
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub fn set_volume(&self, v: f32) {
        self.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn playing(&self) -> bool {
        self.started.is_some()
    }

    pub fn position(&self) -> f64 {
        let rate = self.sess.rate.load(Ordering::Relaxed);
        // si el salto no llegó donde se pidió, cuenta desde donde de verdad empezó
        let base = if self.started.is_some() { self.sess.from().unwrap_or(self.base) } else { self.base };
        let p = if self.started.is_some() && rate > 0 { base + self.sess.played.load(Ordering::Relaxed) as f64 / rate as f64 } else { base };
        if self.duration > 0.0 { p.min(self.duration) } else { p }
    }

    fn stop(&mut self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn start(&mut self, pos: f64) {
        self.stop();
        self.error = None;
        let sess = Arc::new(Session::new());
        self.sess = sess.clone();
        let my = self.epoch.load(Ordering::SeqCst);
        let (epoch, path, ctx, vol) = (self.epoch.clone(), self.path.clone(), crate::vfs::bg(&self.ctx), self.volume.clone());
        crate::thumbs::spawn_decoder("audio", move || {
            // un pánico del decodificador (p. ej. un FLAC roto) se muestra como error, no cierra la app
            let r = crate::thumbs::guarded(|| run(&path, pos, &sess, &epoch, my, &vol))
                .unwrap_or_else(|| Err(crate::i18n::t("No se pudo reproducir el audio").to_string()));
            if let Err(e) = r {
                *lock(&sess.error) = Some(e);
            }
            sess.ended.store(true, Ordering::SeqCst);
            ctx.request_repaint();
        });
        self.base = pos;
        self.started = Some(Instant::now());
    }

    pub fn toggle(&mut self) {
        if !supported() {
            return;
        }
        if self.playing() {
            self.base = self.position();
            self.started = None;
            self.stop();
        } else {
            let at = if self.duration > 0.0 && self.base >= self.duration - 0.2 { 0.0 } else { self.base };
            self.start(at);
        }
    }

    pub fn seek_to(&mut self, secs: f64) {
        if !supported() {
            return;
        }
        let max = if self.duration > 0.5 { self.duration - 0.3 } else { f64::MAX };
        self.start(secs.clamp(0.0, max));
    }

    pub fn seek_by(&mut self, d: f64) {
        let p = self.position();
        self.seek_to(p + d);
    }

    /// Recoge las etiquetas y detecta el final de la pista o un error.
    pub fn poll(&mut self) {
        let m = lock(&self.meta).take();
        if let Some(m) = m {
            self.duration = m.duration;
            self.title = m.title;
            self.artist = m.artist;
            self.album = m.album;
            if let Some(img) = m.cover {
                self.tex = Some(self.ctx.load_texture("cover", img, egui::TextureOptions::LINEAR));
            }
        }
        if self.started.is_some() && self.sess.ended.load(Ordering::SeqCst) {
            if let Some(e) = lock(&self.sess.error).take() {
                self.error = Some(e);
                self.base = self.position();
            } else {
                self.base = if self.duration > 0.0 { self.duration } else { self.position() };
            }
            self.started = None;
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Remuestreo con sinc enventanado (filtro paso bajo incluido al bajar la frecuencia: sin el
/// solapamiento del lineal). Guarda los fotogramas que aún necesita entre un paquete y otro.
struct Resampler {
    ch: usize,
    step: f64,
    /// corte relativo a la frecuencia de entrada (≤ 0,5)
    cut: f64,
    pending: Vec<f32>,
    pos: f64,
}

const TAPS: usize = 12;

impl Resampler {
    fn new(rate_in: u32, rate_out: u32, ch: usize) -> Resampler {
        let step = rate_in as f64 / rate_out as f64;
        // al bajar, el corte va a la mitad de la frecuencia de salida (algo por debajo)
        let cut = 0.5 * (1.0 / step).min(1.0) * 0.94;
        // ceros delante: el primer fotograma tiene «pasado»
        Resampler { ch, step, cut, pending: vec![0.0; TAPS * ch], pos: TAPS as f64 }
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.ch;
        self.pending.extend_from_slice(input);
        let n = self.pending.len() / ch;
        let mut acc = vec![0.0f32; ch];
        while (self.pos.floor() as usize) + TAPS < n {
            let i0 = self.pos.floor() as isize;
            let frac = self.pos - i0 as f64;
            acc.iter_mut().for_each(|a| *a = 0.0);
            let mut wsum = 0.0f64;
            for k in -(TAPS as isize) + 1..=TAPS as isize {
                let x = k as f64 - frac;
                // sinc con ventana de Hann
                let arg = 2.0 * self.cut * x;
                let sinc = if arg.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * arg).sin() / (std::f64::consts::PI * arg) };
                let win = 0.5 + 0.5 * (std::f64::consts::PI * x / TAPS as f64).cos();
                let w = sinc * win;
                wsum += w;
                let at = (i0 + k) as usize * ch;
                for c in 0..ch {
                    acc[c] += self.pending[at + c] * w as f32;
                }
            }
            let g = if wsum.abs() > 1e-9 { (1.0 / wsum) as f32 } else { 1.0 };
            out.extend(acc.iter().map(|a| a * g));
            self.pos += self.step;
        }
        // se descarta lo que ya no hará falta
        let drop = (self.pos.floor() as usize).saturating_sub(TAPS).min(n);
        if drop > 0 {
            self.pending.drain(..drop * ch);
            self.pos -= drop as f64;
        }
    }
}

fn run(path: &Path, start: f64, sess: &Session, epoch: &AtomicU64, my: u64, volume: &AtomicU32) -> Result<(), String> {
    use std::collections::VecDeque;
    use symphonia::core::audio::SampleBuffer;

    let alive = || epoch.load(Ordering::SeqCst) == my;
    // formato o códec que `symphonia` no conoce: `ffmpeg`, si está
    let fallback = |e: String| run_ffmpeg(path, start, sess, epoch, my, volume).map_err(|f| f.unwrap_or(e));
    let mut format = match open_format(path) {
        Ok(f) => f,
        Err(e) => return fallback(e),
    };
    let Some(track) = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL) else {
        return fallback(crate::i18n::t("sin pista de audio").to_string());
    };
    let (id, params) = (track.id, track.codec_params.clone());
    let mut decoder = match symphonia::default::get_codecs().make(&params, &DecoderOptions::default()) {
        Ok(d) => d,
        Err(e) => return fallback(e.to_string()),
    };
    if start > 0.1 {
        let r = format.seek(SeekMode::Coarse, SeekTo::Time { time: Time::from(start), track_id: Some(id) });
        sess.from.store(seeked_secs(r, params.time_base, start).to_bits(), Ordering::Relaxed);
        decoder.reset();
    } else {
        sess.from.store(0f64.to_bits(), Ordering::Relaxed);
    }

    // dispositivo de salida
    let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
    let played = Arc::new(AtomicU64::new(0));
    let (stream, rate_out, ch_out) = open_out(&ring, &played)?;
    sess.rate.store(rate_out, Ordering::Relaxed);
    let high = rate_out as usize * ch_out / 2; // ~0,5 s de audio en cola

    let mut sbuf: Option<(SampleBuffer<f32>, symphonia::core::audio::SignalSpec)> = None;
    let mut rs: Option<(u32, Resampler)> = None;
    let mut eof = false;
    while alive() {
        // mantiene `played` de la sesión al día con el contador del dispositivo
        sess.played.store(played.load(Ordering::Relaxed), Ordering::Relaxed);
        if ring.lock().map(|q| q.len()).unwrap_or(0) > high {
            crate::vfs::thread::sleep(std::time::Duration::from_millis(15));
            continue;
        }
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymErr::ResetRequired) => break,
            Err(_) => {
                eof = true;
                break;
            }
        };
        if packet.track_id() != id {
            continue;
        }
        let buf = match decoder.decode(&packet) {
            Ok(b) => b,
            Err(SymErr::DecodeError(_)) => continue,
            Err(_) => break,
        };
        let spec = *buf.spec();
        let (rate_in, ch_in) = (spec.rate, spec.channels.count().max(1));
        // un paquete mayor que el primero (o con otro formato) necesita un búfer nuevo: con el de
        // antes `copy_interleaved_ref` entraría en pánico
        let need = buf.capacity() * ch_in;
        if sbuf.as_ref().is_none_or(|(sb, sp)| sb.capacity() < need || *sp != spec) {
            sbuf = Some((SampleBuffer::<f32>::new(buf.capacity() as u64, spec), spec));
        }
        let sb = &mut sbuf.as_mut().unwrap().0;
        sb.copy_interleaved_ref(buf);
        // canales de entrada -> canales de salida, con el volumen
        let vol = f32::from_bits(volume.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        let src = sb.samples();
        let mut frames: Vec<f32> = Vec::with_capacity(src.len() / ch_in * ch_out);
        for f in src.chunks_exact(ch_in) {
            for o in 0..ch_out {
                frames.push(map_channel(f, o, ch_out) * vol);
            }
        }
        if frames.is_empty() {
            continue;
        }
        let out: Vec<f32> = if rate_in == rate_out {
            frames
        } else {
            if rate_in < 1000 {
                continue;
            }
            // la frecuencia de la pista puede cambiar (raro): remuestreador nuevo
            if rs.as_ref().is_none_or(|(r, _)| *r != rate_in) {
                rs = Some((rate_in, Resampler::new(rate_in, rate_out, ch_out)));
            }
            let mut o = Vec::with_capacity(frames.len() * rate_out as usize / rate_in as usize + 64);
            rs.as_mut().unwrap().1.process(&frames, &mut o);
            o
        };
        if let Ok(mut q) = ring.lock() {
            q.extend(out);
        }
    }
    // vaciar la cola antes de dar la pista por terminada
    if eof {
        while alive() && ring.lock().map(|q| !q.is_empty()).unwrap_or(false) {
            sess.played.store(played.load(Ordering::Relaxed), Ordering::Relaxed);
            crate::vfs::thread::sleep(std::time::Duration::from_millis(20));
        }
        if alive() {
            crate::vfs::thread::sleep(std::time::Duration::from_millis(150));
        }
    }
    sess.played.store(played.load(Ordering::Relaxed), Ordering::Relaxed);
    drop(stream);
    Ok(())
}

/// Audio de un vídeo (decodificado por `ffmpeg`, sonando por `cpal`) que hace de reloj maestro:
/// el vídeo enseña el fotograma que toca según lo que ya ha sonado, así imagen y sonido no se separan.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) struct AvClock {
    sess: Arc<Session>,
    epoch: Arc<AtomicU64>,
    volume: Arc<AtomicU32>,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
impl AvClock {
    /// Empieza a sonar desde `start`; `None` si no hay salida de audio posible.
    pub(crate) fn start(ctx: &egui::Context, path: &Path, start: f64, volume: f32) -> Option<AvClock> {
        if !supported() || cfg!(target_os = "android") {
            return None;
        }
        let sess = Arc::new(Session::new());
        let epoch = Arc::new(AtomicU64::new(0));
        let vol = Arc::new(AtomicU32::new(volume.clamp(0.0, 1.0).to_bits()));
        let (s2, e2, v2, p, ctx) = (sess.clone(), epoch.clone(), vol.clone(), path.to_path_buf(), crate::vfs::bg(ctx));
        crate::thumbs::spawn_decoder("audio del vídeo", move || {
            let r = crate::thumbs::guarded(|| run_ffmpeg(&p, start, &s2, &e2, 0, &v2)).unwrap_or(Err(None));
            if let Err(e) = r {
                *lock(&s2.error) = e.or_else(|| Some(String::new()));
            }
            s2.ended.store(true, Ordering::SeqCst);
            ctx.request_repaint();
        });
        Some(AvClock { sess, epoch, volume: vol })
    }

    /// Segundos que ya han sonado desde el arranque; `None` mientras aún no suena nada.
    pub(crate) fn elapsed(&self) -> Option<f64> {
        let (n, rate) = (self.sess.played.load(Ordering::Relaxed), self.sess.rate.load(Ordering::Relaxed));
        (n > 0 && rate > 0).then(|| n as f64 / rate as f64)
    }

    /// El audio ya no avanza (terminó, falló o el archivo no tiene sonido).
    pub(crate) fn ended(&self) -> bool {
        self.sess.ended.load(Ordering::SeqCst)
    }

    pub(crate) fn set_volume(&self, v: f32) {
        self.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
}

impl Drop for AvClock {
    fn drop(&mut self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }
}

/// Reproduce con `ffmpeg` decodificando a PCM (f32, ya a la frecuencia y canales del dispositivo).
/// `Err(None)`: no hay `ffmpeg` (vale el error de `symphonia`).
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn run_ffmpeg(path: &Path, start: f64, sess: &Session, epoch: &AtomicU64, my: u64, volume: &AtomicU32) -> Result<(), Option<String>> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    if !crate::thumbs::have_ffmpeg() {
        return Err(None);
    }
    let alive = || epoch.load(Ordering::SeqCst) == my;
    let ring: Arc<Mutex<std::collections::VecDeque<f32>>> = Arc::new(Mutex::new(std::collections::VecDeque::new()));
    let played = Arc::new(AtomicU64::new(0));
    let (stream, rate_out, ch_out) = open_out(&ring, &played).map_err(Some)?;
    sess.rate.store(rate_out, Ordering::Relaxed);
    sess.from.store(start.max(0.0).to_bits(), Ordering::Relaxed);
    let mut c = Command::new("ffmpeg");
    crate::video::quiet(&mut c).args(["-v", "error", "-nostdin", "-protocol_whitelist", "file,pipe"]);
    if start > 0.1 {
        c.args(["-ss", &format!("{start:.3}")]);
    }
    c.arg("-i").arg(path);
    c.args(["-vn", "-f", "f32le", "-acodec", "pcm_f32le", "-ac", &ch_out.to_string(), "-ar", &rate_out.to_string(), "-"]);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| Some(e.to_string()))?;
    let mut out = child.stdout.take().ok_or(None)?;
    let err_pipe = child.stderr.take();
    // los errores de ffmpeg, para mostrarlos si no sale nada
    let errs = std::thread::spawn(move || {
        let mut v = Vec::new();
        if let Some(mut e) = err_pipe {
            let _ = (&mut e).take(64 * 1024).read_to_end(&mut v);
        }
        v
    });
    let high = rate_out as usize * ch_out / 2;
    let mut buf = vec![0u8; 16 * 1024];
    let mut carry: Vec<u8> = Vec::new();
    let mut got_any = false;
    let mut eof = false;
    while alive() {
        sess.played.store(played.load(Ordering::Relaxed), Ordering::Relaxed);
        if ring.lock().map(|q| q.len()).unwrap_or(0) > high {
            crate::vfs::thread::sleep(std::time::Duration::from_millis(15));
            continue;
        }
        let n = match out.read(&mut buf) {
            Ok(0) | Err(_) => {
                eof = true;
                break;
            }
            Ok(n) => n,
        };
        got_any = true;
        carry.extend_from_slice(&buf[..n]);
        let whole = carry.len() / 4 * 4;
        let vol = f32::from_bits(volume.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        let samples: Vec<f32> = carry[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]) * vol).collect();
        carry.drain(..whole);
        if let Ok(mut q) = ring.lock() {
            q.extend(samples);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let msg = String::from_utf8_lossy(&errs.join().unwrap_or_default()).trim().lines().last().unwrap_or("").to_string();
    if eof && !got_any {
        return Err(Some(if msg.is_empty() { crate::i18n::t("No se pudo reproducir el audio").to_string() } else { msg }));
    }
    if eof {
        while alive() && ring.lock().map(|q| !q.is_empty()).unwrap_or(false) {
            sess.played.store(played.load(Ordering::Relaxed), Ordering::Relaxed);
            crate::vfs::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    sess.played.store(played.load(Ordering::Relaxed), Ordering::Relaxed);
    drop(stream);
    Ok(())
}

#[cfg(any(target_arch = "wasm32", target_os = "android"))]
fn run_ffmpeg(_: &Path, _: f64, _: &Session, _: &AtomicU64, _: u64, _: &AtomicU32) -> Result<(), Option<String>> {
    Err(None)
}

/// Muestra del canal de salida `o` a partir de un fotograma de entrada.
fn map_channel(f: &[f32], o: usize, ch_out: usize) -> f32 {
    let ch_in = f.len();
    if ch_in == ch_out {
        f[o]
    } else if ch_in == 1 {
        f[0]
    } else if ch_out == 1 {
        f.iter().sum::<f32>() / ch_in as f32
    } else if o < ch_in {
        f[o]
    } else {
        0.0
    }
}

/// Abre la salida de sonido (cpal en escritorio, AAudio en Android). El valor devuelto mantiene
/// el flujo abierto mientras viva.
#[cfg(target_arch = "wasm32")]
fn open_out(_ring: &Arc<Mutex<std::collections::VecDeque<f32>>>, _played: &Arc<AtomicU64>) -> Result<(Box<dyn std::any::Any>, u32, usize), String> {
    Err(crate::i18n::t("sin audio en la web").into())
}

#[cfg(target_os = "android")]
fn open_out(ring: &Arc<Mutex<std::collections::VecDeque<f32>>>, played: &Arc<AtomicU64>) -> Result<(Box<dyn std::any::Any>, u32, usize), String> {
    let s = crate::droid::Sink::open(0, 2, ring.clone(), played.clone())?;
    let (r, c) = (s.rate, s.ch);
    Ok((Box::new(s), r, c))
}

#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
fn open_out(ring: &Arc<Mutex<std::collections::VecDeque<f32>>>, played: &Arc<AtomicU64>) -> Result<(Box<dyn std::any::Any>, u32, usize), String> {
    use cpal::traits::StreamTrait;
    let (dev, cfg) = output_device()?;
    let stream = build_stream(&dev, &cfg, ring.clone(), played.clone())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((Box::new(stream), cfg.sample_rate().0, cfg.channels() as usize))
}

#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
fn output_device() -> Result<(cpal::Device, cpal::SupportedStreamConfig), String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let dev = cpal::default_host().default_output_device().ok_or(crate::i18n::t("no hay dispositivo de audio"))?;
    let cfg = dev.default_output_config().map_err(|e| e.to_string())?;
    Ok((dev, cfg))
}

#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
fn build_stream(
    dev: &cpal::Device,
    cfg: &cpal::SupportedStreamConfig,
    ring: Arc<Mutex<std::collections::VecDeque<f32>>>,
    played: Arc<AtomicU64>,
) -> Result<cpal::Stream, String> {
    use cpal::SampleFormat as F;
    let conf = cfg.config();
    let ch = conf.channels as usize;
    match cfg.sample_format() {
        F::F32 => build::<f32>(dev, &conf, ring, played, ch),
        F::I16 => build::<i16>(dev, &conf, ring, played, ch),
        F::U16 => build::<u16>(dev, &conf, ring, played, ch),
        F::I32 => build::<i32>(dev, &conf, ring, played, ch),
        other => Err(crate::i18n::tf("formato de muestra no admitido: {}", &[&format!("{other:?}")])),
    }
}

#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
fn build<T>(
    dev: &cpal::Device,
    conf: &cpal::StreamConfig,
    ring: Arc<Mutex<std::collections::VecDeque<f32>>>,
    played: Arc<AtomicU64>,
    ch: usize,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    use cpal::traits::DeviceTrait;
    dev.build_output_stream(
        conf,
        move |data: &mut [T], _| {
            // el decodificador sólo retiene la cola lo que tarda en añadir un paquete ya preparado
            // (microsegundos): esperar ese momento es mejor que dar un hueco de silencio
            let mut q = ring.lock().unwrap_or_else(|e| e.into_inner());
            let n = data.len().min(q.len());
            for (o, s) in data.iter_mut().zip(q.drain(..n)) {
                *o = T::from_sample(s);
            }
            drop(q);
            for o in &mut data[n..] {
                *o = T::EQUILIBRIUM;
            }
            played.fetch_add((n / ch.max(1)) as u64, Ordering::Relaxed);
        },
        |e| eprintln!("audio: {e}"),
        None,
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use symphonia::core::formats::SeekedTo;
    use symphonia::core::units::TimeBase;

    #[test]
    fn failed_seek_reports_real_start() {
        let tb = Some(TimeBase::new(1, 44_100));
        assert_eq!(seeked_secs(Err(SymErr::SeekError(symphonia::core::errors::SeekErrorKind::Unseekable)), tb, 42.0), 0.0);
        let s = SeekedTo { track_id: 0, required_ts: 44_100 * 42, actual_ts: 44_100 * 40 };
        assert!((seeked_secs(Ok(s), tb, 42.0) - 40.0).abs() < 1e-9);
        let s = SeekedTo { track_id: 0, required_ts: 1, actual_ts: 1 };
        assert_eq!(seeked_secs(Ok(s), None, 42.0), 42.0);
        assert_eq!(Session::new().from(), None);
    }

    #[cfg(all(unix, not(target_arch = "wasm32")))]
    #[test]
    fn audio_on_fifo_fails_fast() {
        let dir = std::env::temp_dir().join(format!("fb-audio-fifo-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("x.flac");
        let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(open_format(&p).is_err());
        assert!(read_meta(&p).title.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
