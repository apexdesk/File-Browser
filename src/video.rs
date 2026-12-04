//! Reproductor integrado. `ffmpeg` decodifica la imagen a PPM por tubería (30 por segundo) y otro
//! `ffmpeg` el sonido a PCM, que suena por `cpal` (`audio::AvClock`). El sonido es el reloj: cada
//! fotograma se enseña cuando le toca según lo que ya ha sonado (los atrasados se saltan), así imagen
//! y sonido no se separan aunque la decodificación vaya a tirones. Sin sonido (o sin pista de audio)
//! manda el reloj de pared. Sin ffmpeg no hay reproducción (la vista previa sigue mostrando el fotograma).
#[allow(unused_imports)]
use crate::vfs::{KindV as _, PathV as _};
use egui::ColorImage;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use crate::vfs::sync::Mutex;
use web_time::Instant;

fn which(bin: &str) -> bool {
    let exe = if cfg!(windows) { format!("{bin}.exe") } else { bin.to_string() };
    std::env::var_os("PATH").map(|p| crate::vfs::split_paths(&p).any(|d| d.join(&exe).v_is_file())).unwrap_or(false)
}

pub fn have_ffmpeg() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| which("ffmpeg"))
}

pub(crate) fn quiet(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

#[derive(Default)]
struct Shared {
    epoch: AtomicU64,
    ended: AtomicU64,
    frame: Mutex<Option<ColorImage>>,
    /// fotogramas recibidos desde el último arranque (30 por segundo: el reloj del vídeo)
    frames: AtomicU64,
    /// lo último que dijo ffmpeg por su salida de errores (códec no soportado, archivo dañado…)
    err: Mutex<Option<String>>,
}

pub struct Player {
    path: PathBuf,
    ctx: egui::Context,
    /// Duración (bits de un f64): se lee en un hilo para no bloquear la interfaz.
    duration_bits: Arc<AtomicU64>,
    shared: Arc<Shared>,
    video: Option<Child>,
    /// el sonido, que marca el ritmo
    clock: Option<Arc<crate::audio::AvClock>>,
    base: f64,
    started: Option<Instant>,
    pub tex: Option<egui::TextureHandle>,
    pub has_audio: bool,
    pub error: Option<String>,
    /// volumen (0..=100); se cambia en marcha
    pub volume: u8,
}

/// Duración en segundos leída de la cabecera de `ffmpeg -i`.
pub(crate) fn probe_duration(path: &Path) -> f64 {
    let mut c = Command::new("ffmpeg");
    quiet(&mut c).args(["-hide_banner", "-protocol_whitelist", "file,pipe", "-i"]).arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let Some(err) = capture_stderr(c, PROBE_TIMEOUT) else { return 0.0 };
    parse_duration(&String::from_utf8_lossy(&err))
}

/// plazo para `ffmpeg -i` (un FIFO o un archivo de red raro lo dejarían colgado)
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Lanza la orden y recoge su salida de errores (como mucho 1 MB); si se pasa del plazo se mata.
fn capture_stderr(mut c: Command, limit: std::time::Duration) -> Option<Vec<u8>> {
    let mut child = c.spawn().ok()?;
    let mut err = child.stderr.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    crate::vfs::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = (&mut err).take(1 << 20).read_to_end(&mut b);
        // el resto se descarta para que el proceso no se quede esperando
        let _ = std::io::copy(&mut err, &mut std::io::sink());
        let _ = tx.send(b);
    });
    let r = rx.recv_timeout(limit).ok();
    if r.is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
    r
}

fn parse_duration(s: &str) -> f64 {
    let Some(i) = s.find("Duration: ") else { return 0.0 };
    let t: String = s[i + 10..].chars().take_while(|c| c.is_ascii_digit() || *c == ':' || *c == '.').collect();
    let mut secs = 0.0;
    for part in t.split(':') {
        secs = secs * 60.0 + part.parse::<f64>().unwrap_or(0.0);
    }
    secs
}

impl Player {
    pub fn duration(&self) -> f64 {
        f64::from_bits(self.duration_bits.load(Ordering::Relaxed))
    }

    pub fn new(ctx: &egui::Context, path: &Path) -> Player {
        Player {
            path: path.to_path_buf(),
            ctx: ctx.clone(),
            duration_bits: {
                let bits = Arc::new(AtomicU64::new(0f64.to_bits()));
                let (b, p, c) = (bits.clone(), path.to_path_buf(), crate::vfs::bg(ctx));
                crate::vfs::thread::spawn(move || {
                    b.store(probe_duration(&p).to_bits(), Ordering::Relaxed);
                    c.request_repaint();
                });
                bits
            },
            shared: Arc::new(Shared::default()),
            video: None,
            clock: None,
            base: 0.0,
            started: None,
            tex: None,
            has_audio: crate::audio::supported(),
            error: None,
            volume: 100,
        }
    }

    /// Aviso para mostrar junto a los controles (ya no hace falta ffplay: el sonido va por el propio
    /// reproductor).
    pub fn note(&self) -> Option<String> {
        let _ = self.has_audio;
        None
    }

    /// Cambia el volumen en marcha.
    pub fn set_volume(&mut self, v: u8) {
        self.volume = v.min(100);
        if let Some(c) = &self.clock {
            c.set_volume(self.volume as f32 / 100.0);
        }
    }

    pub fn playing(&self) -> bool {
        self.started.is_some()
    }

    pub fn position(&self) -> f64 {
        // el reloj es el del sonido (lo que ya ha sonado); sin sonido, el de los fotogramas enseñados
        let wall = self.started.map(|s| s.elapsed().as_secs_f64()).unwrap_or(0.0);
        let shown = self.shared.frames.load(Ordering::Relaxed) as f64 / 30.0;
        let heard = self.clock.as_ref().filter(|c| !c.ended()).and_then(|c| c.elapsed());
        let p = self.base
            + if self.started.is_none() {
                0.0
            } else if let Some(h) = heard {
                h
            } else if shown > 0.0 || wall < 2.0 {
                shown.min(wall)
            } else {
                wall
            };
        if self.duration() > 0.0 { p.min(self.duration()) } else { p }
    }

    fn stop_procs(&mut self) {
        self.shared.epoch.fetch_add(1, Ordering::SeqCst);
        self.clock = None;
        if let Some(mut c) = self.video.take() {
            let _ = c.kill();
            crate::vfs::thread::spawn(move || {
                let _ = c.wait();
            });
        }
    }

    fn start(&mut self, pos: f64) {
        self.stop_procs();
        let g = self.shared.epoch.load(Ordering::SeqCst);
        let mut v = Command::new("ffmpeg");
        quiet(&mut v)
            .args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{pos:.3}"), "-protocol_whitelist", "file,pipe", "-i"])
            .arg(&self.path)
            .args(["-an", "-sn", "-vf", "scale='min(1280,iw)':-2:flags=fast_bilinear,fps=30", "-f", "image2pipe", "-vcodec", "ppm", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match v.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let Some(out) = child.stdout.take() else { return };
        // los errores de ffmpeg se guardan (la última línea) para decir por qué se paró el vídeo
        if let Some(err) = child.stderr.take() {
            let shared = self.shared.clone();
            crate::vfs::thread::spawn(move || {
                let r = BufReader::new(err.take(1 << 20));
                for l in r.lines().map_while(Result::ok) {
                    let l = l.trim().to_string();
                    if !l.is_empty() && shared.epoch.load(Ordering::SeqCst) == g {
                        *crate::thumbs::lock(&shared.err) = Some(l.chars().take(200).collect());
                    }
                }
            });
        }
        *crate::thumbs::lock(&self.shared.err) = None;
        self.shared.frames.store(0, Ordering::Relaxed);
        self.video = Some(child);
        // el sonido arranca a la vez y marca el ritmo
        self.clock = if self.has_audio { crate::audio::AvClock::start(&self.ctx, &self.path, pos, self.volume as f32 / 100.0).map(Arc::new) } else { None };
        let (shared, ctx, clock) = (self.shared.clone(), crate::vfs::bg(&self.ctx), self.clock.clone());
        crate::vfs::thread::spawn(move || {
            let t0 = Instant::now();
            // segundos desde el arranque según el reloj que mande: el sonido si suena; si aún no ha
            // empezado se espera (hasta 1,5 s); si no hay o se acabó, el de pared desde donde iba
            let mut wall_from: Option<(Instant, f64)> = None;
            let mut last_heard = 0.0f64;
            let mut now = move || -> Option<f64> {
                if let Some(c) = clock.as_ref().filter(|c| !c.ended()) {
                    match c.elapsed() {
                        Some(h) => {
                            last_heard = h;
                            return Some(h);
                        }
                        None if t0.elapsed().as_secs_f64() < 1.5 => return None,
                        None => {}
                    }
                }
                let (w0, off) = *wall_from.get_or_insert((Instant::now(), last_heard));
                Some(off + w0.elapsed().as_secs_f64())
            };
            let mut k: u64 = 0;
            let mut r = BufReader::with_capacity(1 << 20, out);
            let mut line = String::new();
            loop {
                line.clear();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if !line.starts_with("P6") {
                    break;
                }
                line.clear();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let mut it = line.split_whitespace().map(|x| x.parse::<usize>().unwrap_or(0));
                let (w, h) = (it.next().unwrap_or(0), it.next().unwrap_or(0));
                line.clear();
                let _ = r.read_line(&mut line); // maxval
                if w == 0 || h == 0 || w > 8192 || h > 8192 {
                    break;
                }
                let mut buf = vec![0u8; w * h * 3];
                if r.read_exact(&mut buf).is_err() {
                    break;
                }
                // espera a que le toque (o se salta si ya va tarde)
                let ts = k as f64 / 30.0;
                k += 1;
                let late = loop {
                    if shared.epoch.load(Ordering::SeqCst) != g {
                        return;
                    }
                    match now() {
                        None => crate::vfs::thread::sleep(std::time::Duration::from_millis(5)),
                        Some(t) if ts > t + 0.004 => crate::vfs::thread::sleep(std::time::Duration::from_secs_f64((ts - t).min(0.05))),
                        Some(t) => break t - ts > 0.1,
                    }
                };
                shared.frames.fetch_add(1, Ordering::Relaxed);
                if late {
                    continue;
                }
                *crate::thumbs::lock(&shared.frame) = Some(ColorImage::from_rgb([w, h], &buf));
                ctx.request_repaint();
            }
            if shared.epoch.load(Ordering::SeqCst) == g {
                shared.ended.store(g, Ordering::SeqCst);
            }
            ctx.request_repaint();
        });
        self.base = pos;
        self.started = Some(Instant::now());
    }

    /// Tras volver de otra ventana: si estaba reproduciendo, reinicia la tubería en la posición actual
    /// (las tuberías de ffmpeg/ffplay pueden haberse quedado desfasadas o bloqueadas mientras la ventana no se dibujaba).
    pub fn resync(&mut self) {
        if self.playing() {
            let p = self.position();
            self.seek_to(p);
        }
    }

    pub fn toggle(&mut self) {
        if self.playing() {
            self.base = self.position();
            self.started = None;
            self.stop_procs();
        } else {
            let at = if self.duration() > 0.0 && self.base >= self.duration() - 0.2 { 0.0 } else { self.base };
            self.start(at);
        }
    }

    pub fn seek_to(&mut self, secs: f64) {
        let max = if self.duration() > 0.5 { self.duration() - 0.3 } else { f64::MAX };
        self.start(secs.clamp(0.0, max));
    }

    pub fn seek_by(&mut self, d: f64) {
        let p = self.position();
        self.seek_to(p + d);
    }

    /// Sube el último fotograma recibido y detecta el final del vídeo.
    pub fn poll(&mut self) {
        let f = crate::thumbs::lock(&self.shared.frame).take();
        if let Some(img) = f {
            match &mut self.tex {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => self.tex = Some(self.ctx.load_texture("video", img, egui::TextureOptions::LINEAR)),
            }
        }
        let g = self.shared.epoch.load(Ordering::SeqCst);
        if self.started.is_some() && self.shared.ended.load(Ordering::SeqCst) == g {
            // terminó antes de tiempo y ffmpeg dijo algo: ese es el motivo
            let early = self.duration() <= 0.0 || self.position() < self.duration() - 1.0;
            if early {
                if let Some(e) = crate::thumbs::lock(&self.shared.err).take() {
                    self.error = Some(e);
                }
            }
            self.base = if self.duration() > 0.0 && !early { self.duration() } else { self.position() };
            self.started = None;
            self.stop_procs();
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop_procs();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_is_parsed() {
        assert!((parse_duration("  Duration: 01:02:03.50, start") - 3723.5).abs() < 1e-9);
        assert_eq!(parse_duration("nada"), 0.0);
    }

    #[cfg(all(unix, not(target_arch = "wasm32")))]
    #[test]
    fn stuck_probe_is_killed() {
        let mut c = Command::new("sleep");
        c.arg("30").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let t = std::time::Instant::now();
        assert!(capture_stderr(c, std::time::Duration::from_millis(300)).is_none());
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
    }
}
