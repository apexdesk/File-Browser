//! Visor 3D mínimo: lee STL (binario y ASCII) y OBJ y los dibuja con un rasterizador por software
//! (z-buffer, proyección ortogonal, sombreado plano de dos caras). Sin GPU ni dependencias.
#[allow(unused_imports)]
use crate::vfs::{KindV as _, PathV as _};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

/// Límite de triángulos admitidos (memoria: 36 bytes por triángulo).
const MAX_TRIS: usize = 3_000_000;
const MAX_BYTES: u64 = 400 << 20;
/// vértices como mucho (12 bytes cada uno)
const MAX_VERTS: usize = 10_000_000;

pub struct Mesh {
    /// 9 floats por triángulo (x, y, z de cada vértice)
    pub tris: Vec<f32>,
    pub center: [f32; 3],
    pub radius: f32,
    pub size: [f32; 3],
    /// materiales y texturas (sólo glTF); el visor por GPU los usa, el software dibuja `tris` en plano
    pub pbr: Option<std::sync::Arc<crate::pbr::Pbr>>,
    /// color de cada triángulo (OBJ con materiales o colores de vértice, PLY con color), si lo tiene
    pub colors: Option<Vec<[u8; 3]>>,
}

impl Mesh {
    pub fn count(&self) -> usize {
        self.tris.len() / 9
    }

    /// ¿Tiene animación (glTF)?
    pub fn animated(&self) -> bool {
        self.pbr.as_ref().is_some_and(|p| p.anim.is_some())
    }

    /// La malla en el instante `time` de su animación, para el dibujo por software (triángulos planos,
    /// con el mismo centro y tamaño que en reposo para que la vista no salte). `None` si no se anima.
    pub fn posed(&self, time: f32) -> Option<Mesh> {
        use crate::pbr::{Pose, STRIDE};
        let p = self.pbr.as_deref()?;
        let anim = p.anim.as_ref()?;
        let mut tris = Vec::with_capacity(self.tris.len());
        for (pose, pr) in anim.poses(time, &p.prims).iter().zip(&p.prims) {
            let pos = |i: usize| -> [f32; 3] {
                match pose {
                    Pose::Verts(v) => [v[i * 6], v[i * 6 + 1], v[i * 6 + 2]],
                    Pose::Rigid(m) => {
                        let q = &pr.verts[i * STRIDE..i * STRIDE + 3];
                        [
                            m[0] * q[0] + m[4] * q[1] + m[8] * q[2] + m[12],
                            m[1] * q[0] + m[5] * q[1] + m[9] * q[2] + m[13],
                            m[2] * q[0] + m[6] * q[1] + m[10] * q[2] + m[14],
                        ]
                    }
                }
            };
            let nv = pr.verts.len() / STRIDE;
            for t in pr.indices.chunks_exact(3) {
                if t.iter().any(|&i| i as usize >= nv) {
                    continue;
                }
                for &i in t {
                    tris.extend_from_slice(&pos(i as usize));
                }
            }
        }
        Some(Mesh { tris, center: self.center, radius: self.radius, size: self.size, pbr: None, colors: None })
    }

    fn finish(tris: Vec<f32>) -> Result<Mesh, String> {
        Mesh::finish_c(tris, Vec::new())
    }

    /// Como `finish`, con el color de cada triángulo (vacío o todos iguales al neutro: sin color).
    fn finish_c(tris: Vec<f32>, colors: Vec<[u8; 3]>) -> Result<Mesh, String> {
        let mut m = Mesh::finish_raw(tris)?;
        if colors.len() == m.count() && colors.iter().any(|c| *c != colors[0] || *c != NEUTRAL) {
            m.colors = Some(colors);
        }
        Ok(m)
    }

    fn finish_raw(tris: Vec<f32>) -> Result<Mesh, String> {
        if tris.len() < 9 {
            return Err(crate::i18n::t("sin geometría").into());
        }
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for v in tris.chunks_exact(3) {
            for k in 0..3 {
                if !v[k].is_finite() {
                    return Err(crate::i18n::t("coordenadas no válidas").into());
                }
                lo[k] = lo[k].min(v[k]);
                hi[k] = hi[k].max(v[k]);
            }
        }
        let center = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, (lo[2] + hi[2]) / 2.0];
        let size = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
        let radius = ((size[0] * size[0] + size[1] * size[1] + size[2] * size[2]).sqrt() / 2.0).max(1e-6);
        Ok(Mesh { tris, center, radius, size, pbr: None, colors: None })
    }
}

/// Color de un triángulo sin color propio (gris claro: el tema pone el suyo si nada lo tiene).
const NEUTRAL: [u8; 3] = [200, 200, 200];

fn rgb01(r: f32, g: f32, b: f32) -> [u8; 3] {
    [(r.clamp(0.0, 1.0) * 255.0).round() as u8, (g.clamp(0.0, 1.0) * 255.0).round() as u8, (b.clamp(0.0, 1.0) * 255.0).round() as u8]
}

/// Colores difusos (`Kd`) de los materiales de un .mtl.
fn read_mtl(path: &Path) -> std::collections::HashMap<String, [u8; 3]> {
    let mut out = std::collections::HashMap::new();
    let Some(f) = crate::thumbs::open_regular(path) else { return out };
    let mut cur: Option<String> = None;
    for line in BufReader::new(f.take(16 << 20)).lines().map_while(Result::ok) {
        let l = line.trim();
        if let Some(n) = l.strip_prefix("newmtl ") {
            cur = Some(n.trim().to_string());
        } else if let (Some(rest), Some(name)) = (l.strip_prefix("Kd "), &cur) {
            let v: Vec<f32> = rest.split_whitespace().take(3).filter_map(|x| x.parse().ok()).collect();
            if v.len() == 3 && out.len() < 10_000 {
                out.insert(name.clone(), rgb01(v[0], v[1], v[2]));
            }
        }
    }
    out
}

pub fn is_mesh_ext(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "stl" | "obj" | "ply" | "glb" | "gltf" | "3mf")
}

pub fn load(path: &Path) -> Result<Mesh, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let len = crate::vfs::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > MAX_BYTES {
        return Err(crate::i18n::t("archivo demasiado grande").into());
    }
    let f = crate::thumbs::open_regular(path).ok_or(crate::i18n::t("no es un archivo normal"))?;
    match ext.as_str() {
        "stl" => load_stl(f, len),
        "obj" => load_obj(f, path.parent()),
        "ply" => load_ply(f),
        "glb" | "gltf" => load_gltf(path),
        "3mf" => load_3mf(path),
        _ => Err(crate::i18n::t("formato no admitido").into()),
    }
}

fn load_stl(f: crate::vfs::fs::File, len: u64) -> Result<Mesh, String> {
    let mut r = BufReader::with_capacity(1 << 20, f);
    let mut head = [0u8; 84];
    let n = r.read(&mut head).map_err(|e| e.to_string())?;
    if n == 84 {
        let count = u32::from_le_bytes([head[80], head[81], head[82], head[83]]) as u64;
        if 84 + 50 * count == len {
            if count as usize > MAX_TRIS {
                return Err(crate::i18n::t("demasiados triángulos").into());
            }
            let mut tris = Vec::with_capacity(count as usize * 9);
            let mut rec = [0u8; 50];
            for _ in 0..count {
                r.read_exact(&mut rec).map_err(|e| e.to_string())?;
                for k in 0..9 {
                    let o = 12 + k * 4;
                    tris.push(f32::from_le_bytes([rec[o], rec[o + 1], rec[o + 2], rec[o + 3]]));
                }
            }
            return Mesh::finish(tris);
        }
    }
    // ASCII: cada «vertex x y z»; tres seguidos forman un triángulo
    let mut text = String::from_utf8_lossy(&head[..n]).into_owned();
    text.push('\n');
    let mut tris: Vec<f32> = Vec::new();
    let parse = |line: &str, tris: &mut Vec<f32>| {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("vertex") {
            let v: Vec<f32> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if v.len() >= 3 {
                tris.extend_from_slice(&v[..3]);
            }
        }
    };
    // la cabecera leída puede cortar una línea: se junta con la primera del resto
    let mut rest_lines = r.lines();
    let first_tail = rest_lines.next().and_then(|l| l.ok()).unwrap_or_default();
    text.pop();
    text.push_str(&first_tail);
    for l in text.lines() {
        parse(l, &mut tris);
    }
    for l in rest_lines {
        let Ok(l) = l else { break };
        parse(&l, &mut tris);
        if tris.len() / 9 > MAX_TRIS {
            return Err(crate::i18n::t("demasiados triángulos").into());
        }
    }
    tris.truncate(tris.len() / 9 * 9);
    Mesh::finish(tris)
}

fn load_obj(f: crate::vfs::fs::File, dir: Option<&Path>) -> Result<Mesh, String> {
    let r = BufReader::with_capacity(1 << 20, f);
    let mut verts: Vec<[f32; 3]> = Vec::new();
    // color de vértice («v x y z r g b», extensión muy extendida)
    let mut vcols: Vec<Option<[u8; 3]>> = Vec::new();
    let mut tris: Vec<f32> = Vec::new();
    let mut colors: Vec<[u8; 3]> = Vec::new();
    let mut mats: std::collections::HashMap<String, [u8; 3]> = std::collections::HashMap::new();
    let mut cur: Option<[u8; 3]> = None;
    for line in r.lines() {
        let Ok(line) = line else { break };
        let l = line.trim_start();
        if let Some(rest) = l.strip_prefix("v ") {
            let v: Vec<f32> = rest.split_whitespace().take(6).filter_map(|x| x.parse().ok()).collect();
            if v.len() >= 3 {
                if verts.len() >= MAX_VERTS {
                    return Err(crate::i18n::t("demasiados vértices").into());
                }
                verts.push([v[0], v[1], v[2]]);
                vcols.push((v.len() == 6).then(|| rgb01(v[3], v[4], v[5])));
            }
        } else if let Some(rest) = l.strip_prefix("mtllib ") {
            // materiales junto al .obj (sólo su color difuso)
            if let Some(d) = dir {
                let name = rest.trim();
                if !name.contains("..") {
                    mats.extend(read_mtl(&d.join(name)));
                }
            }
        } else if let Some(rest) = l.strip_prefix("usemtl ") {
            cur = mats.get(rest.trim()).copied();
        } else if let Some(rest) = l.strip_prefix("f ") {
            let idx: Vec<usize> = rest
                .split_whitespace()
                .take(1000)
                .filter_map(|t| {
                    let i: i64 = t.split('/').next()?.parse().ok()?;
                    let n = verts.len() as i64;
                    let k = if i > 0 { i - 1 } else { n + i };
                    if k >= 0 && k < n { Some(k as usize) } else { None }
                })
                .collect();
            for w in 1..idx.len().saturating_sub(1) {
                let tri = [idx[0], idx[w], idx[w + 1]];
                for &i in &tri {
                    tris.extend_from_slice(&verts[i]);
                }
                // el del material; si no, la media de los colores de sus vértices
                let vc: Vec<[u8; 3]> = tri.iter().filter_map(|&i| vcols[i]).collect();
                let c = cur.or_else(|| (vc.len() == 3).then(|| [0, 1, 2].map(|k| ((vc[0][k] as u16 + vc[1][k] as u16 + vc[2][k] as u16) / 3) as u8)));
                colors.push(c.unwrap_or(NEUTRAL));
            }
            if tris.len() / 9 > MAX_TRIS {
                return Err(crate::i18n::t("demasiados triángulos").into());
            }
        }
    }
    Mesh::finish_c(tris, colors)
}

/// Dibuja el modelo en un búfer RGBA de `w`×`h`. `full` = todos los triángulos (si no, se aligera
/// mientras se arrastra).
/// `pan`: desplazamiento de la vista en fracciones del lado menor; `persp`: con perspectiva.
#[allow(clippy::too_many_arguments)]
pub fn render(m: &Mesh, yaw: f32, pitch: f32, zoom: f32, pan: [f32; 2], persp: bool, w: usize, h: usize, bg: [u8; 3], base: [u8; 3], full: bool) -> Vec<u8> {
    let n_tris = m.count();
    let ss = if n_tris < 60_000 && w * h <= 700_000 { 2 } else { 1 };
    let (rw, rh) = (w * ss, h * ss);
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let scale = 0.9 * (rw.min(rh) as f32) / (2.0 * m.radius) * zoom;
    let side = rw.min(rh) as f32;
    let (cx, cyy) = (rw as f32 / 2.0 + pan[0] * side, rh as f32 / 2.0 - pan[1] * side);
    // perspectiva: lo lejano (profundidad positiva) se encoge
    let k_persp = if persp { 0.6 / (1.5 * m.radius) } else { 0.0 };
    // rotación: guiñada alrededor de Z y luego inclinación; (x, arriba, profundidad)
    let rot = |p: [f32; 3]| -> [f32; 3] {
        let (x, y, zz) = (p[0] - m.center[0], p[1] - m.center[1], p[2] - m.center[2]);
        let x1 = x * cy - y * sy;
        let y1 = x * sy + y * cy;
        [x1, zz * cp + y1 * sp, y1 * cp - zz * sp]
    };
    let l1 = norm([-0.35, 0.55, -0.75]);
    let l2 = norm([0.6, -0.2, -0.4]);
    let step = if full || n_tris <= 400_000 { 1 } else { n_tris / 400_000 + 1 };
    let threads = if n_tris >= 20_000 { crate::vfs::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(8) } else { 1 };
    let raster = |first: usize| -> (Vec<f32>, Vec<[u8; 3]>) {
    let mut z = vec![f32::INFINITY; rw * rh];
    let mut col = vec![[bg[0], bg[1], bg[2]]; rw * rh];
    let mut t = first * step;
    while t < n_tris {
        let d = &m.tris[t * 9..t * 9 + 9];
        let ti = t;
        t += step * threads;
        let a = rot([d[0], d[1], d[2]]);
        let b = rot([d[3], d[4], d[5]]);
        let c = rot([d[6], d[7], d[8]]);
        let mut nrm = cross(sub(b, a), sub(c, a));
        let len = (nrm[0] * nrm[0] + nrm[1] * nrm[1] + nrm[2] * nrm[2]).sqrt();
        if len < 1e-12 {
            continue;
        }
        nrm = [nrm[0] / len, nrm[1] / len, nrm[2] / len];
        let lit = (dot(nrm, l1).abs() * 0.75 + dot(nrm, l2).abs() * 0.25).min(1.0);
        let k = 0.22 + 0.78 * lit;
        let base = m.colors.as_ref().and_then(|c| c.get(ti)).copied().unwrap_or(base);
        let shade = [(base[0] as f32 * k) as u8, (base[1] as f32 * k) as u8, (base[2] as f32 * k) as u8];
        let p = |v: [f32; 3]| {
            let wv = (1.0 + v[2] * k_persp).max(0.05);
            (cx + v[0] * scale / wv, cyy - v[1] * scale / wv, v[2])
        };
        let (x0, y0, z0) = p(a);
        let (x1, y1, z1) = p(b);
        let (x2, y2, z2) = p(c);
        let area = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
        if area.abs() < 1e-9 {
            continue;
        }
        let minx = x0.min(x1).min(x2).floor().max(0.0) as usize;
        let maxx = (x0.max(x1).max(x2).ceil().min(rw as f32 - 1.0)).max(0.0) as usize;
        let miny = y0.min(y1).min(y2).floor().max(0.0) as usize;
        let maxy = (y0.max(y1).max(y2).ceil().min(rh as f32 - 1.0)).max(0.0) as usize;
        if x0.max(x1).max(x2) < 0.0 || y0.max(y1).max(y2) < 0.0 || x0.min(x1).min(x2) >= rw as f32 || y0.min(y1).min(y2) >= rh as f32 {
            continue;
        }
        let inv = 1.0 / area;
        for py in miny..=maxy {
            let fy = py as f32 + 0.5;
            for px in minx..=maxx {
                let fx = px as f32 + 0.5;
                let w0 = ((x1 - fx) * (y2 - fy) - (x2 - fx) * (y1 - fy)) * inv;
                let w1 = ((x2 - fx) * (y0 - fy) - (x0 - fx) * (y2 - fy)) * inv;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let zz = w0 * z0 + w1 * z1 + w2 * z2;
                let i = py * rw + px;
                if zz < z[i] {
                    z[i] = zz;
                    col[i] = shade;
                }
            }
        }
    }
    (z, col)
    };
    let col = if threads == 1 {
        raster(0).1
    } else {
        let parts: Vec<(Vec<f32>, Vec<[u8; 3]>)> = crate::vfs::thread::scope(|sc| {
            let hs: Vec<_> = (0..threads).map(|k| sc.spawn(move || raster(k))).collect();
            hs.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        let mut it = parts.into_iter();
        let (mut z, mut col) = it.next().unwrap();
        for (z2, c2) in it {
            for i in 0..z.len() {
                if z2[i] < z[i] {
                    z[i] = z2[i];
                    col[i] = c2[i];
                }
            }
        }
        col
    };
    let mut out = vec![255u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for dy in 0..ss {
                for dx in 0..ss {
                    let c = col[(y * ss + dy) * rw + x * ss + dx];
                    r += c[0] as u32;
                    g += c[1] as u32;
                    b += c[2] as u32;
                }
            }
            let n = (ss * ss) as u32;
            let o = (y * w + x) * 4;
            out[o] = (r / n) as u8;
            out[o + 1] = (g / n) as u8;
            out[o + 2] = (b / n) as u8;
        }
    }
    out
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: [f32; 3]) -> [f32; 3] {
    let l = dot(a, a).sqrt();
    [a[0] / l, a[1] / l, a[2] / l]
}

#[cfg(test)]
mod tests {

    /// Textura KTX2 sin comprimir (RGBA8, 2×2): se lee tal cual.
    #[test]
    fn lee_ktx2_rgba() {
        let px: Vec<u8> = (0..16).collect();
        let mut f = vec![0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A];
        for v in [37u32, 1, 2, 2, 0, 0, 1, 1, 0] {
            f.extend(v.to_le_bytes());
        }
        // índice: DFD (sólo su tamaño), KVD y SGD vacíos; luego el nivel 0
        let dfd_at = 12 + 9 * 4 + 4 * 4 + 2 * 8 + 3 * 8;
        let data_at = dfd_at + 4;
        for v in [dfd_at as u32, 4, 0, 0] {
            f.extend(v.to_le_bytes());
        }
        for v in [0u64, 0, data_at as u64, 16, 16] {
            f.extend(v.to_le_bytes());
        }
        assert_eq!(f.len(), dfd_at);
        f.extend(4u32.to_le_bytes());
        f.extend(&px);
        let im = decode_ktx2(&f).expect("KTX2");
        assert_eq!((im.w, im.h), (2, 2));
        assert_eq!(im.rgba, px);
    }

    use super::*;

    #[test]
    fn parses_ascii_stl_and_obj() {
        let d = crate::vfs::temp_dir().join(format!("fbmesh{}", crate::vfs::pid()));
        crate::vfs::fs::create_dir_all(&d).unwrap();
        let stl = d.join("a.stl");
        crate::vfs::fs::write(&stl, "solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid t\n").unwrap();
        let m = load(&stl).unwrap();
        assert_eq!(m.count(), 1);
        let obj = d.join("a.obj");
        crate::vfs::fs::write(&obj, "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3 4\n").unwrap();
        let m = load(&obj).unwrap();
        assert_eq!(m.count(), 2);
        let img = render(&m, 0.3, 0.4, 1.0, [0.0, 0.0], false, 64, 64, [0, 0, 0], [200, 200, 255], true);
        assert!(img.chunks_exact(4).any(|p| p[2] > 20));
        let _ = crate::vfs::fs::remove_dir_all(&d);
    }

    #[test]
    #[ignore]
    fn bench_render() {
        let m = load(std::path::Path::new(&std::env::var("MESH").unwrap())).unwrap();
        for full in [true, false] {
            let t = web_time::Instant::now();
            for k in 0..5 {
                render(&m, k as f32 * 0.1, 0.5, 1.0, [0.0, 0.0], k % 2 == 0, 800, 600, [20, 20, 30], [150, 185, 255], full);
            }
            println!("full={full}: {:?} por imagen", t.elapsed() / 5);
        }
    }

    #[test]
    fn parses_binary_stl() {
        let d = crate::vfs::temp_dir().join(format!("fbmeshb{}", crate::vfs::pid()));
        crate::vfs::fs::create_dir_all(&d).unwrap();
        let p = d.join("b.stl");
        let mut v = vec![0u8; 80];
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&[0u8; 12]);
        for f in [0f32, 0., 0., 1., 0., 0., 0., 1., 0.] {
            v.extend_from_slice(&f.to_le_bytes());
        }
        v.extend_from_slice(&[0u8; 2]);
        crate::vfs::fs::write(&p, v).unwrap();
        assert_eq!(load(&p).unwrap().count(), 1);
        let _ = crate::vfs::fs::remove_dir_all(&d);
    }
}

// ---------------------------------------------------------------------------
// PLY (ASCII y binario)
// ---------------------------------------------------------------------------

fn load_ply(f: crate::vfs::fs::File) -> Result<Mesh, String> {
    let mut r = BufReader::with_capacity(1 << 20, f);
    let mut line = String::new();
    let read_line = |r: &mut BufReader<crate::vfs::fs::File>, line: &mut String| -> Result<bool, String> {
        line.clear();
        Ok(r.read_line(line).map_err(|e| e.to_string())? > 0)
    };
    read_line(&mut r, &mut line)?;
    if line.trim() != "ply" {
        return Err(crate::i18n::t("no es un PLY").into());
    }
    // (nombre, cuenta, propiedades (nombre, tipo, tipo del contador si es lista, tipo de elemento))
    struct Prop {
        name: String,
        ty: String,
        list: Option<String>,
    }
    let mut format = String::new();
    let mut elems: Vec<(String, usize, Vec<Prop>)> = Vec::new();
    loop {
        if !read_line(&mut r, &mut line)? {
            return Err(crate::i18n::t("cabecera incompleta").into());
        }
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.as_slice() {
            ["format", f, ..] => format = f.to_string(),
            ["element", n, c] => elems.push((n.to_string(), c.parse().map_err(|_| crate::i18n::t("cuenta no válida"))?, Vec::new())),
            ["property", "list", ct, it, n] => {
                if let Some(e) = elems.last_mut() {
                    e.2.push(Prop { name: n.to_string(), ty: it.to_string(), list: Some(ct.to_string()) });
                }
            }
            ["property", t, n] => {
                if let Some(e) = elems.last_mut() {
                    e.2.push(Prop { name: n.to_string(), ty: t.to_string(), list: None });
                }
            }
            ["end_header"] => break,
            _ => {}
        }
    }
    let size = |t: &str| match t {
        "char" | "uchar" | "int8" | "uint8" => 1,
        "short" | "ushort" | "int16" | "uint16" => 2,
        "int" | "uint" | "float" | "int32" | "uint32" | "float32" => 4,
        _ => 8,
    };
    let be = format == "binary_big_endian";
    let ascii = format == "ascii";
    let mut verts: Vec<[f32; 3]> = Vec::new();
    let mut vcols: Vec<[u8; 3]> = Vec::new();
    let mut tris: Vec<f32> = Vec::new();
    let mut colors: Vec<[u8; 3]> = Vec::new();
    // lector de valores numéricos como f64
    let mut toks: Vec<String> = Vec::new();
    let mut tok_i = 0usize;
    let mut next_val = |r: &mut BufReader<crate::vfs::fs::File>, ty: &str| -> Result<f64, String> {
        if ascii {
            while tok_i >= toks.len() {
                let mut l = String::new();
                if r.read_line(&mut l).map_err(|e| e.to_string())? == 0 {
                    return Err(crate::i18n::t("datos incompletos").into());
                }
                toks = l.split_whitespace().map(|s| s.to_string()).collect();
                tok_i = 0;
            }
            tok_i += 1;
            return toks[tok_i - 1].parse().map_err(|_| crate::i18n::t("número no válido").into());
        }
        let mut b = [0u8; 8];
        let n = size(ty);
        r.read_exact(&mut b[..n]).map_err(|e| e.to_string())?;
        if be {
            b[..n].reverse();
        }
        Ok(match ty {
            "char" | "int8" => b[0] as i8 as f64,
            "uchar" | "uint8" => b[0] as f64,
            "short" | "int16" => i16::from_le_bytes([b[0], b[1]]) as f64,
            "ushort" | "uint16" => u16::from_le_bytes([b[0], b[1]]) as f64,
            "int" | "int32" => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            "uint" | "uint32" => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            "float" | "float32" => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            _ => f64::from_le_bytes(b),
        })
    };
    for (name, count, props) in &elems {
        if *count > 20_000_000 {
            return Err(crate::i18n::t("demasiado grande").into());
        }
        for _ in 0..*count {
            let mut xyz = [0f32; 3];
            let mut rgb: Option<[f64; 3]> = None;
            let mut face_rgb: Option<[f64; 3]> = None;
            let mut idx: Vec<usize> = Vec::new();
            for p in props {
                if let Some(ct) = &p.list {
                    let n = next_val(&mut r, ct)? as usize;
                    if n > 1000 {
                        return Err(crate::i18n::t("polígono no válido").into());
                    }
                    let mut v = Vec::with_capacity(n);
                    for _ in 0..n {
                        v.push(next_val(&mut r, &p.ty)? as usize);
                    }
                    if name == "face" && (p.name == "vertex_indices" || p.name == "vertex_index") {
                        idx = v;
                    }
                } else {
                    let v = next_val(&mut r, &p.ty)?;
                    // color: 0–255 en enteros, 0–1 en reales
                    let c = if p.ty.starts_with("float") || p.ty == "double" { v * 255.0 } else { v };
                    let chan = match p.name.as_str() {
                        "red" | "diffuse_red" | "r" => Some(0),
                        "green" | "diffuse_green" | "g" => Some(1),
                        "blue" | "diffuse_blue" | "b" => Some(2),
                        _ => None,
                    };
                    if name == "vertex" {
                        match p.name.as_str() {
                            "x" => xyz[0] = v as f32,
                            "y" => xyz[1] = v as f32,
                            "z" => xyz[2] = v as f32,
                            _ => {}
                        }
                        if let Some(k) = chan {
                            rgb.get_or_insert([200.0; 3])[k] = c;
                        }
                    } else if name == "face" {
                        if let Some(k) = chan {
                            face_rgb.get_or_insert([200.0; 3])[k] = c;
                        }
                    }
                }
            }
            if name == "vertex" {
                // tope global: elementos sin propiedades agotarían la memoria sin leer ni un byte
                if verts.len() >= MAX_VERTS {
                    return Err(crate::i18n::t("demasiados vértices").into());
                }
                verts.push(xyz);
                let to8 = |c: [f64; 3]| c.map(|v| v.clamp(0.0, 255.0) as u8);
                vcols.push(rgb.map(to8).unwrap_or(NEUTRAL));
            } else if name == "face" {
                for w in 1..idx.len().saturating_sub(1) {
                    let tri = [idx[0], idx[w], idx[w + 1]];
                    for &i in &tri {
                        tris.extend_from_slice(verts.get(i).ok_or(crate::i18n::t("índice fuera de rango"))?);
                    }
                    let c = match face_rgb {
                        Some(c) => c.map(|v| v.clamp(0.0, 255.0) as u8),
                        None => [0, 1, 2].map(|k| tri.iter().map(|&i| vcols.get(i).map(|c| c[k] as u16).unwrap_or(200)).sum::<u16>().div_ceil(3).min(255) as u8),
                    };
                    colors.push(c);
                }
                if tris.len() / 9 > MAX_TRIS {
                    return Err(crate::i18n::t("demasiados triángulos").into());
                }
            }
        }
    }
    Mesh::finish_c(tris, colors)
}

// ---------------------------------------------------------------------------
// 3MF (zip con XML)
// ---------------------------------------------------------------------------

fn load_3mf(path: &Path) -> Result<Mesh, String> {
    use crate::markup::{self, Tok};
    let f = crate::vfs::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut ar = zip::ZipArchive::new(BufReader::new(f)).map_err(|e| e.to_string())?;
    let mut name = None;
    for i in 0..ar.len() {
        if let Ok(z) = ar.by_index_raw(i) {
            if let Ok(n) = z.name() {
                if n.to_ascii_lowercase().ends_with(".model") {
                    name = Some(n.into_owned());
                    break;
                }
            }
        }
    }
    let name = name.ok_or(crate::i18n::t("sin modelo"))?;
    let mut text = String::new();
    ar.by_name(&name).map_err(|e| e.to_string())?.take(MAX_BYTES).read_to_string(&mut text).map_err(|e| e.to_string())?;
    // matriz 3×4 de 3MF («m00 m01 m02 m10 … m32»): fila por vector, la última es la traslación
    type T = [f32; 12];
    const ID: T = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
    let parse_t = |s: Option<String>| -> T {
        let v: Vec<f32> = s.as_deref().unwrap_or("").split_whitespace().filter_map(|x| x.parse().ok()).collect();
        if v.len() == 12 { v.try_into().unwrap_or(ID) } else { ID }
    };
    let apply = |t: &T, p: [f32; 3]| [p[0] * t[0] + p[1] * t[3] + p[2] * t[6] + t[9], p[0] * t[1] + p[1] * t[4] + p[2] * t[7] + t[10], p[0] * t[2] + p[1] * t[5] + p[2] * t[8] + t[11]];
    // b después de a: primero a, luego b
    let compose = |a: &T, b: &T| -> T {
        let mut o = [0f32; 12];
        for r in 0..4 {
            for c in 0..3 {
                o[r * 3 + c] = a[r * 3] * b[c] + a[r * 3 + 1] * b[3 + c] + a[r * 3 + 2] * b[6 + c] + if r == 3 { b[9 + c] } else { 0.0 };
            }
        }
        o
    };
    // objetos: su malla (vértices y triángulos) o sus componentes (otro objeto con su transformación)
    struct Obj {
        verts: Vec<[f32; 3]>,
        tris: Vec<[usize; 3]>,
        comps: Vec<(String, T)>,
    }
    let mut objs: std::collections::HashMap<String, Obj> = std::collections::HashMap::new();
    let mut items: Vec<(String, T)> = Vec::new();
    let mut cur: Option<String> = None;
    let mut nverts = 0usize;
    for t in markup::iter_tokens(&text, false) {
        let Tok::Open { name, attrs, .. } = t else { continue };
        let num = |k: &str| markup::attr(&attrs, k).and_then(|v| v.parse::<f32>().ok());
        let s = |k: &str| markup::attr(&attrs, k).map(|v| v.to_string());
        match markup::local(&name) {
            "object" => {
                let id = s("id").unwrap_or_default();
                objs.insert(id.clone(), Obj { verts: Vec::new(), tris: Vec::new(), comps: Vec::new() });
                cur = Some(id);
            }
            "vertex" => {
                nverts += 1;
                if nverts > MAX_VERTS {
                    return Err(crate::i18n::t("demasiados vértices").into());
                }
                if let Some(o) = cur.as_ref().and_then(|c| objs.get_mut(c)) {
                    o.verts.push([num("x").unwrap_or(0.0), num("y").unwrap_or(0.0), num("z").unwrap_or(0.0)]);
                }
            }
            "triangle" => {
                let mut tri = [0usize; 3];
                for (k, key) in ["v1", "v2", "v3"].into_iter().enumerate() {
                    tri[k] = num(key).ok_or(crate::i18n::t("triángulo no válido"))? as usize;
                }
                if let Some(o) = cur.as_ref().and_then(|c| objs.get_mut(c)) {
                    o.tris.push(tri);
                }
            }
            "component" => {
                if let (Some(o), Some(id)) = (cur.as_ref().and_then(|c| objs.get_mut(c)), s("objectid")) {
                    o.comps.push((id, parse_t(s("transform"))));
                }
            }
            "item" => {
                if let Some(id) = s("objectid") {
                    items.push((id, parse_t(s("transform"))));
                }
            }
            _ => {}
        }
    }
    // sin <build>, todos los objetos con malla tal cual
    if items.is_empty() {
        items = objs.iter().filter(|(_, o)| !o.tris.is_empty()).map(|(id, _)| (id.clone(), ID)).collect();
    }
    let mut tris: Vec<f32> = Vec::new();
    // se recorren los componentes con su transformación acumulada (sin ciclos: profundidad tope)
    let mut stack: Vec<(String, T, u32)> = items.into_iter().map(|(id, t)| (id, t, 0)).collect();
    while let Some((id, t, depth)) = stack.pop() {
        let Some(o) = objs.get(&id) else { continue };
        for tri in &o.tris {
            for &i in tri {
                tris.extend_from_slice(&apply(&t, *o.verts.get(i).ok_or(crate::i18n::t("índice fuera de rango"))?));
            }
            if tris.len() / 9 > MAX_TRIS {
                return Err(crate::i18n::t("demasiados triángulos").into());
            }
        }
        if depth < 16 {
            for (cid, ct) in &o.comps {
                stack.push((cid.clone(), compose(ct, &t), depth + 1));
            }
        }
    }
    Mesh::finish(tris)
}

// ---------------------------------------------------------------------------
// glTF / GLB (mallas y transformaciones; sin texturas ni compresión Draco)
// ---------------------------------------------------------------------------

fn b64(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

type M4 = [f32; 16];

fn mul(a: &M4, b: &M4) -> M4 {
    // matrices en columnas (como glTF): r = a * b
    let mut r = [0f32; 16];
    for c in 0..4 {
        for row in 0..4 {
            r[c * 4 + row] = (0..4).map(|k| a[k * 4 + row] * b[c * 4 + k]).sum();
        }
    }
    r
}

fn node_matrix(n: &crate::markup::Json) -> M4 {
    let ident: M4 = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];
    if let Some(m) = n.get("matrix") {
        let v: Vec<f32> = m.arr().iter().filter_map(|x| x.num()).map(|x| x as f32).collect();
        if v.len() == 16 {
            let mut o = ident;
            o.copy_from_slice(&v);
            return o;
        }
    }
    let f = |k: &str, d: &[f32]| -> Vec<f32> {
        let v: Vec<f32> = n.get(k).map(|a| a.arr().iter().filter_map(|x| x.num()).map(|x| x as f32).collect()).unwrap_or_default();
        if v.len() == d.len() { v } else { d.to_vec() }
    };
    let (t, q, s) = (f("translation", &[0., 0., 0.]), f("rotation", &[0., 0., 0., 1.]), f("scale", &[1., 1., 1.]));
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    [
        (1.0 - 2.0 * (y * y + z * z)) * s[0], (2.0 * (x * y + z * w)) * s[0], (2.0 * (x * z - y * w)) * s[0], 0.0,
        (2.0 * (x * y - z * w)) * s[1], (1.0 - 2.0 * (x * x + z * z)) * s[1], (2.0 * (y * z + x * w)) * s[1], 0.0,
        (2.0 * (x * z + y * w)) * s[2], (2.0 * (y * z - x * w)) * s[2], (1.0 - 2.0 * (x * x + y * y)) * s[2], 0.0,
        t[0], t[1], t[2], 1.0,
    ]
}

struct Gltf {
    json: crate::markup::Json,
    buffers: Vec<Vec<u8>>,
    /// Nodos visitados: un grafo con hijos repetidos explotaría de forma exponencial.
    visits: std::cell::Cell<u32>,
    /// accessors ya descomprimidos (primitivas con KHR_draco_mesh_compression): ganan a sus bufferViews
    decoded: std::collections::HashMap<usize, (Vec<f64>, usize)>,
}

impl Gltf {
    /// Elementos de un accessor como `Vec<f64>` por elemento (1 o 3 componentes).
    fn accessor(&self, idx: usize) -> Option<(Vec<f64>, usize)> {
        if let Some(d) = self.decoded.get(&idx) {
            return Some(d.clone());
        }
        let a = self.json.get("accessors")?.at(idx)?;
        let view = self.json.get("bufferViews")?.at(a.get("bufferView")?.num()? as usize)?;
        let buf = self.buffers.get(view.get("buffer")?.num()? as usize)?;
        let count = a.get("count")?.num()? as usize;
        let ncomp = match a.get("type")?.str()? {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            "MAT4" => 16,
            _ => return None,
        };
        let ct = a.get("componentType")?.num()? as u32;
        let csz = match ct {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            _ => 4,
        };
        let base = (view.get("byteOffset").and_then(|x| x.num()).unwrap_or(0.0) as usize).saturating_add(a.get("byteOffset").and_then(|x| x.num()).unwrap_or(0.0) as usize);
        let stride = view.get("byteStride").and_then(|x| x.num()).map(|x| x as usize).filter(|s| *s > 0).unwrap_or(csz * ncomp);
        if count > 20_000_000 {
            return None;
        }
        let normalized = matches!(a.get("normalized"), Some(crate::markup::Json::Bool(true)));
        let mut out = Vec::with_capacity((count * ncomp).min(buf.len()));
        for i in 0..count {
            for c in 0..ncomp {
                let o = base.checked_add(i.checked_mul(stride)?)?.checked_add(c * csz)?;
                let d = buf.get(o..o.checked_add(csz)?)?;
                out.push(match ct {
                    5120 => d[0] as i8 as f64 / if normalized { 127.0 } else { 1.0 },
                    5121 => d[0] as f64 / if normalized { 255.0 } else { 1.0 },
                    5122 => i16::from_le_bytes([d[0], d[1]]) as f64 / if normalized { 32767.0 } else { 1.0 },
                    5123 => u16::from_le_bytes([d[0], d[1]]) as f64 / if normalized { 65535.0 } else { 1.0 },
                    5125 => u32::from_le_bytes([d[0], d[1], d[2], d[3]]) as f64,
                    5126 => f32::from_le_bytes([d[0], d[1], d[2], d[3]]) as f64,
                    _ => return None,
                });
            }
        }
        Some((out, ncomp))
    }

    fn mesh_into(&self, mesh: usize, m: &M4, tris: &mut Vec<f32>) -> Option<()> {
        for prim in self.json.get("meshes")?.at(mesh)?.get("primitives")?.arr() {
            let mode = prim.get("mode").and_then(|x| x.num()).unwrap_or(4.0) as u32;
            let pos_idx = prim.get("attributes")?.get("POSITION")?.num()? as usize;
            let (pos, _) = self.accessor(pos_idx)?;
            let idx: Vec<usize> = match prim.get("indices").and_then(|x| x.num()) {
                Some(i) => self.accessor(i as usize)?.0.into_iter().map(|v| v as usize).collect(),
                None => (0..pos.len() / 3).collect(),
            };
            let order: Vec<[usize; 3]> = match mode {
                4 => idx.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect(),
                5 => (0..idx.len().saturating_sub(2)).map(|i| if i % 2 == 0 { [idx[i], idx[i + 1], idx[i + 2]] } else { [idx[i + 1], idx[i], idx[i + 2]] }).collect(),
                6 => (1..idx.len().saturating_sub(1)).map(|i| [idx[0], idx[i], idx[i + 1]]).collect(),
                _ => continue,
            };
            for t in order {
                for i in t {
                    let b3 = i.checked_mul(3)?;
                    let p = pos.get(b3..b3.checked_add(3)?)?;
                    let (x, y, z) = (p[0] as f32, p[1] as f32, p[2] as f32);
                    let wx = m[0] * x + m[4] * y + m[8] * z + m[12];
                    let wy = m[1] * x + m[5] * y + m[9] * z + m[13];
                    let wz = m[2] * x + m[6] * y + m[10] * z + m[14];
                    // glTF es Y arriba; el visor, Z arriba
                    tris.extend_from_slice(&[wx, -wz, wy]);
                }
                if tris.len() / 9 > MAX_TRIS {
                    return None;
                }
            }
        }
        Some(())
    }

    fn walk(&self, node: usize, parent: &M4, tris: &mut Vec<f32>, depth: u32) -> Option<()> {
        if depth > 64 {
            return Some(());
        }
        self.visits.set(self.visits.get() + 1);
        if self.visits.get() > 100_000 {
            return None;
        }
        let n = self.json.get("nodes")?.at(node)?;
        let m = mul(parent, &node_matrix(n));
        if let Some(mesh) = n.get("mesh").and_then(|x| x.num()) {
            self.mesh_into(mesh as usize, &m, tris)?;
        }
        for c in n.get("children").map(|c| c.arr()).unwrap_or(&[]) {
            if let Some(i) = c.num() {
                self.walk(i as usize, &m, tris, depth + 1)?;
            }
        }
        Some(())
    }
}

impl Gltf {
    /// Primitivas comprimidas con Draco: se descomprimen y sus atributos e índices quedan en `decoded`
    /// con el número de su accessor, de modo que el resto del cargador no nota la diferencia.
    fn decode_draco(&mut self) -> Result<(), String> {
        let mut out = std::collections::HashMap::new();
        let mut total = 0usize;
        for m in self.json.get("meshes").map(|m| m.arr()).unwrap_or(&[]) {
            for prim in m.get("primitives").map(|p| p.arr()).unwrap_or(&[]) {
                let Some(ext) = prim.get("extensions").and_then(|e| e.get("KHR_draco_mesh_compression")) else { continue };
                let bytes = (|| {
                    let view = self.json.get("bufferViews")?.at(ext.get("bufferView")?.num()? as usize)?;
                    let buf = self.buffers.get(view.get("buffer")?.num()? as usize)?;
                    let off = view.get("byteOffset").and_then(|x| x.num()).unwrap_or(0.0) as usize;
                    let len = view.get("byteLength")?.num()? as usize;
                    buf.get(off..off.checked_add(len)?)
                })()
                .ok_or(crate::i18n::t("compresión Draco no válida"))?;
                total += bytes.len();
                if total > 256 << 20 {
                    return Err(crate::i18n::t("buffers demasiado grandes").into());
                }
                let mesh = crate::thumbs::guarded(|| {
                    let mut buf = draco_core::DecoderBuffer::new(bytes);
                    let mut mesh = draco_core::Mesh::new();
                    draco_core::MeshDecoder::new().decode(&mut buf, &mut mesh).ok().map(|_| mesh)
                })
                .flatten()
                .ok_or(crate::i18n::t("compresión Draco no válida"))?;
                let np = mesh.num_points();
                if np > 20_000_000 || mesh.num_faces() > 20_000_000 {
                    return Err(crate::i18n::t("malla no válida").into());
                }
                // índices: los de las caras, si la primitiva dice dónde ponerlos
                if let Some(ix) = prim.get("indices").and_then(|x| x.num()) {
                    let mut v = Vec::with_capacity(mesh.num_faces() * 3);
                    for f in 0..mesh.num_faces() {
                        let face = mesh.face(draco_core::FaceIndex(f as u32));
                        v.extend(face.iter().map(|p| p.0 as f64));
                    }
                    out.insert(ix as usize, (v, 1));
                }
                // cada atributo glTF dice qué atributo Draco (por su id único) lo contiene
                let (Some(attrs), Some(map)) = (prim.get("attributes"), ext.get("attributes")) else { continue };
                if let crate::markup::Json::Obj(pairs) = map {
                    for (name, id) in pairs {
                        let (Some(acc), Some(id)) = (attrs.get(name).and_then(|a| a.num()), id.num()) else { continue };
                        let Some(a) = mesh.attribute_by_unique_id(id as u32) else { continue };
                        let nc = a.num_components() as usize;
                        if nc == 0 || nc > 4 {
                            continue;
                        }
                        let vals = a.read_f32s(np, nc);
                        // atributos normalizados (colores en enteros): a 0..1 como haría el accessor
                        let norm = matches!(self.json.get("accessors").and_then(|x| x.at(acc as usize)).and_then(|x| x.get("normalized")), Some(crate::markup::Json::Bool(true)));
                        let ct = self.json.get("accessors").and_then(|x| x.at(acc as usize)).and_then(|x| x.get("componentType")).and_then(|x| x.num()).unwrap_or(5126.0) as u32;
                        let div = match (norm, ct) {
                            (true, 5121) => 255.0,
                            (true, 5123) => 65535.0,
                            (true, 5120) => 127.0,
                            (true, 5122) => 32767.0,
                            _ => 1.0,
                        };
                        out.insert(acc as usize, (vals.into_iter().map(|x| x as f64 / div).collect(), nc));
                    }
                }
            }
        }
        self.decoded = out;
        Ok(())
    }
}

fn load_gltf(path: &Path) -> Result<Mesh, String> {
    use crate::markup::parse_json;
    let data = crate::vfs::fs::read(path).map_err(|e| e.to_string())?;
    let (json_text, glb_bin): (String, Option<Vec<u8>>) = if data.starts_with(b"glTF") {
        let mut json = None;
        let mut bin = None;
        let mut p = 12;
        while p + 8 <= data.len() {
            let len = u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]) as usize;
            let ty = &data[p + 4..p + 8];
            let body = data.get(p + 8..p + 8 + len).ok_or(crate::i18n::t("trozo incompleto"))?;
            if ty == b"JSON" {
                json = Some(String::from_utf8_lossy(body).into_owned());
            } else if ty == b"BIN\0" {
                bin = Some(body.to_vec());
            }
            p += 8 + len.next_multiple_of(4);
        }
        (json.ok_or(crate::i18n::t("sin JSON"))?, bin)
    } else {
        (String::from_utf8_lossy(&data).into_owned(), None)
    };
    let json = parse_json(&json_text).ok_or(crate::i18n::t("JSON no válido"))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut buffers: Vec<Vec<u8>> = Vec::new();
    let mut budget: usize = 512 << 20;
    for (i, b) in json.get("buffers").map(|b| b.arr()).unwrap_or(&[]).iter().enumerate() {
        buffers.push(match b.get("uri").and_then(|u| u.str()) {
            Some(u) if u.starts_with("data:") => b64(u.split_once(',').map(|x| x.1).unwrap_or("")),
            Some(u) => {
                let rel = u.replace("%20", " ");
                // sólo dentro de la carpeta del modelo
                if rel.contains("..") || rel.starts_with('/') || rel.contains([':', '\\']) {
                    return Err(crate::i18n::t("ruta no permitida").into());
                }
                // solo archivos normales y de tamaño razonable (una FIFO o /dev/zero colgaría el hilo)
                let bp = dir.join(rel);
                match crate::vfs::fs::metadata(&bp) {
                    Ok(m) if m.v_is_file() && m.len() <= 512 << 20 => {}
                    _ => return Err(crate::i18n::t("buffer no válido").into()),
                }
                // presupuesto total: el mismo archivo grande repetido en cientos de buffers no se lee cientos de veces
                let sz = crate::vfs::fs::metadata(&bp).map(|m| m.len() as usize).unwrap_or(0);
                budget = budget.checked_sub(sz).ok_or(crate::i18n::t("buffers demasiado grandes"))?;
                crate::vfs::fs::read(bp).map_err(|e| e.to_string())?
            }
            None if i == 0 => glb_bin.clone().ok_or(crate::i18n::t("sin datos binarios"))?,
            None => Vec::new(),
        });
    }
    let mut g = Gltf { json, buffers, visits: std::cell::Cell::new(0), decoded: Default::default() };
    g.decode_draco()?;
    let ident: M4 = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];
    let mut tris = Vec::new();
    let scene = g.json.get("scene").and_then(|s| s.num()).unwrap_or(0.0) as usize;
    let roots: Vec<usize> = g.json.get("scenes").and_then(|s| s.at(scene)).and_then(|s| s.get("nodes")).map(|n| n.arr().iter().filter_map(|x| x.num()).map(|x| x as usize).collect()).unwrap_or_default();
    if roots.is_empty() {
        // sin escena: todas las mallas tal cual
        for i in 0..g.json.get("meshes").map(|m| m.arr().len()).unwrap_or(0) {
            g.mesh_into(i, &ident, &mut tris).ok_or(crate::i18n::t("malla no válida"))?;
        }
    } else {
        for &r in &roots {
            g.walk(r, &ident, &mut tris, 0).ok_or(crate::i18n::t("malla no válida"))?;
        }
    }
    let mut mesh = Mesh::finish(tris)?;
    mesh.pbr = g.load_pbr(&roots, &ident, dir).map(std::sync::Arc::new);
    Ok(mesh)
}

// ---------------------------------------------------------------------------
// glTF: materiales PBR y texturas para el visor por GPU
// ---------------------------------------------------------------------------

const MAX_PBR_VERTS: usize = 5_000_000;
const MAX_TEX_SIDE: u32 = 2048;
/// Tope de bytes RGBA de todas las texturas de un modelo juntas (96 de 2048² serían 1,5 GiB).
const MAX_TEX_BYTES: usize = 512 << 20;

/// Primer nivel de una textura KTX2: sin comprimir (RGBA8) o en bloques BC1/BC3/BC7, ETC2 o ASTC 4×4,
/// con o sin supercompresión Zstandard/zlib. BasisLZ/UASTC (que requieren transcodificar) no se leen.
fn decode_ktx2(bytes: &[u8]) -> Option<crate::pbr::Image> {
    use ktx2::{Format, SupercompressionScheme};
    use std::io::Read;
    let r = ktx2::Reader::new(bytes).ok()?;
    let h = r.header();
    let (w, hh) = (h.pixel_width as usize, (h.pixel_height as usize).max(1));
    if w == 0 || w > 16384 || hh > 16384 {
        return None;
    }
    let level = r.levels().next()?;
    let raw: Vec<u8> = match h.supercompression_scheme {
        None => level.data.to_vec(),
        Some(SupercompressionScheme::Zstandard) => {
            let mut out = Vec::new();
            ruzstd::decoding::StreamingDecoder::new(level.data).ok()?.take(256 << 20).read_to_end(&mut out).ok()?;
            out
        }
        Some(SupercompressionScheme::ZLIB) => {
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(level.data).take(256 << 20).read_to_end(&mut out).ok()?;
            out
        }
        _ => return None,
    };
    let f = h.format?;
    let rgba = if matches!(f, Format::R8G8B8A8_UNORM | Format::R8G8B8A8_SRGB) {
        raw.get(..w * hh * 4)?.to_vec()
    } else {
        let mut px = vec![0u32; w * hh];
        let ok = match f {
            Format::BC1_RGB_UNORM_BLOCK | Format::BC1_RGB_SRGB_BLOCK | Format::BC1_RGBA_UNORM_BLOCK | Format::BC1_RGBA_SRGB_BLOCK => texture2ddecoder::decode_bc1(&raw, w, hh, &mut px),
            Format::BC3_UNORM_BLOCK | Format::BC3_SRGB_BLOCK => texture2ddecoder::decode_bc3(&raw, w, hh, &mut px),
            Format::BC7_UNORM_BLOCK | Format::BC7_SRGB_BLOCK => texture2ddecoder::decode_bc7(&raw, w, hh, &mut px),
            Format::ETC2_R8G8B8_UNORM_BLOCK | Format::ETC2_R8G8B8_SRGB_BLOCK => texture2ddecoder::decode_etc2_rgb(&raw, w, hh, &mut px),
            Format::ETC2_R8G8B8A8_UNORM_BLOCK | Format::ETC2_R8G8B8A8_SRGB_BLOCK => texture2ddecoder::decode_etc2_rgba8(&raw, w, hh, &mut px),
            Format::ASTC_4x4_UNORM_BLOCK | Format::ASTC_4x4_SRGB_BLOCK => texture2ddecoder::decode_astc(&raw, w, hh, 4, 4, &mut px),
            _ => return None,
        };
        ok.ok()?;
        // 0xAARRGGBB -> RGBA
        px.iter().flat_map(|p| { let [b, g, r, a] = p.to_le_bytes(); [r, g, b, a] }).collect()
    };
    let mut img = image::RgbaImage::from_raw(w as u32, hh as u32, rgba)?;
    if img.width() > MAX_TEX_SIDE || img.height() > MAX_TEX_SIDE {
        img = image::DynamicImage::ImageRgba8(img).thumbnail(MAX_TEX_SIDE, MAX_TEX_SIDE).into_rgba8();
    }
    Some(crate::pbr::Image { w: img.width() as usize, h: img.height() as usize, rgba: img.into_raw() })
}

fn jnum(j: Option<&crate::markup::Json>, d: f32) -> f32 {
    j.and_then(|x| x.num()).map(|x| x as f32).unwrap_or(d)
}

fn jvec<const N: usize>(j: Option<&crate::markup::Json>, d: [f32; N]) -> [f32; N] {
    let mut o = d;
    if let Some(a) = j {
        let v: Vec<f32> = a.arr().iter().filter_map(|x| x.num()).map(|x| x as f32).collect();
        if v.len() >= N {
            o.copy_from_slice(&v[..N]);
        }
    }
    o
}

fn wrap_code(w: Option<f64>) -> u32 {
    match w.map(|x| x as u32) {
        Some(33071) => 0x812F, // CLAMP_TO_EDGE
        Some(33648) => 0x8370, // MIRRORED_REPEAT
        _ => 0x2901,           // REPEAT
    }
}

impl Gltf {
    /// Bytes de una imagen: URI de datos, archivo junto al modelo o vista de búfer.
    fn image_bytes(&self, img: &crate::markup::Json, dir: &Path) -> Option<Vec<u8>> {
        if let Some(u) = img.get("uri").and_then(|u| u.str()) {
            if u.starts_with("data:") {
                return Some(b64(u.split_once(',')?.1));
            }
            let rel = u.replace("%20", " ");
            if rel.contains("..") || rel.starts_with('/') || rel.starts_with('\\') || rel.contains(':') {
                return None;
            }
            let p = dir.join(rel);
            // nada de tuberías ni dispositivos, y con tope de tamaño
            if !crate::vfs::fs::metadata(&p).map(|m| m.v_is_file() && m.len() <= 256 << 20).unwrap_or(false) {
                return None;
            }
            return crate::vfs::fs::read(p).ok();
        }
        let view = self.json.get("bufferViews")?.at(img.get("bufferView")?.num()? as usize)?;
        let buf = self.buffers.get(view.get("buffer")?.num()? as usize)?;
        let off = view.get("byteOffset").and_then(|x| x.num()).unwrap_or(0.0) as usize;
        let len = view.get("byteLength")?.num()? as usize;
        // off y len salen de un f64 saturado: la suma sin comprobar abortaría la app
        buf.get(off..off.checked_add(len)?).map(|b| b.to_vec())
    }

    fn decode_image(bytes: &[u8]) -> Option<crate::pbr::Image> {
        if bytes.starts_with(&[0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB]) {
            return crate::thumbs::guarded(|| decode_ktx2(bytes)).flatten();
        }
        let d = if bytes.starts_with(&[0xFF, 0xD8]) {
            crate::thumbs::decode_jpeg_from(std::io::Cursor::new(bytes), MAX_TEX_SIDE, 1)?
        } else {
            // límites explícitos (como en comic.rs): una cabecera que declara medidas enormes no reserva nada
            let mut r = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
            let mut lim = image::Limits::default();
            lim.max_image_width = Some(32768);
            lim.max_image_height = Some(32768);
            lim.max_alloc = Some(256 << 20);
            r.limits(lim);
            let img = r.decode().ok()?;
            let img = if img.width() > MAX_TEX_SIDE || img.height() > MAX_TEX_SIDE { img.thumbnail(MAX_TEX_SIDE, MAX_TEX_SIDE) } else { img };
            let rgba = img.into_rgba8();
            crate::thumbs::Decoded { w: rgba.width() as usize, h: rgba.height() as usize, rgba: rgba.into_raw() }
        };
        Some(crate::pbr::Image { w: d.w, h: d.h, rgba: d.rgba })
    }

    /// Materiales, texturas y geometría con transformaciones. `None` si no hay nada que mostrar con PBR.
    fn load_pbr(&self, roots: &[usize], ident: &M4, dir: &Path) -> Option<crate::pbr::Pbr> {
        use crate::pbr::*;
        let mut pbr = Pbr::default();
        // texturas del archivo; las imágenes se decodifican sólo si alguna se usa
        let jtex = self.json.get("textures").map(|t| t.arr()).unwrap_or(&[]);
        let jimg = self.json.get("images").map(|t| t.arr()).unwrap_or(&[]);
        let jsmp = self.json.get("samplers").map(|t| t.arr()).unwrap_or(&[]);
        let mut used: Vec<bool> = vec![false; jtex.len()];
        let tref = |t: Option<&crate::markup::Json>, used: &mut Vec<bool>| -> Option<usize> {
            let i = t?.get("index")?.num()? as usize;
            if i < used.len() {
                used[i] = true;
                Some(i)
            } else {
                None
            }
        };
        for m in self.json.get("materials").map(|m| m.arr()).unwrap_or(&[]) {
            let mut mat = Material::default();
            // valores por defecto de glTF cuando el material existe
            mat.metallic = 1.0;
            mat.roughness = 1.0;
            if let Some(p) = m.get("pbrMetallicRoughness") {
                mat.base = jvec(p.get("baseColorFactor"), [1.0; 4]);
                mat.metallic = jnum(p.get("metallicFactor"), 1.0);
                mat.roughness = jnum(p.get("roughnessFactor"), 1.0);
                mat.base_tex = tref(p.get("baseColorTexture"), &mut used);
                mat.mr_tex = tref(p.get("metallicRoughnessTexture"), &mut used);
            }
            if let Some(sg) = m.get("extensions").and_then(|e| e.get("KHR_materials_pbrSpecularGlossiness")) {
                // aproximación: difuso como color base, sin metal y rugosidad = 1 - brillo
                let d = jvec(sg.get("diffuseFactor"), [1.0; 4]);
                mat.base = d;
                mat.metallic = 0.0;
                mat.roughness = 1.0 - jnum(sg.get("glossinessFactor"), 1.0);
                mat.base_tex = tref(sg.get("diffuseTexture"), &mut used);
                mat.mr_tex = None;
            }
            if let Some(n) = m.get("normalTexture") {
                mat.normal_tex = tref(Some(n), &mut used);
                mat.normal_scale = jnum(n.get("scale"), 1.0);
            }
            if let Some(o) = m.get("occlusionTexture") {
                mat.occlusion_tex = tref(Some(o), &mut used);
                mat.occlusion_strength = jnum(o.get("strength"), 1.0);
            }
            mat.emissive_tex = tref(m.get("emissiveTexture"), &mut used);
            mat.emissive = jvec(m.get("emissiveFactor"), [0.0; 3]);
            if let Some(s) = m.get("extensions").and_then(|e| e.get("KHR_materials_emissive_strength")) {
                let k = jnum(s.get("emissiveStrength"), 1.0);
                for c in &mut mat.emissive {
                    *c *= k;
                }
            }
            mat.alpha_mode = match m.get("alphaMode").and_then(|a| a.str()) {
                Some("MASK") => 1,
                Some("BLEND") => 2,
                _ => 0,
            };
            mat.cutoff = jnum(m.get("alphaCutoff"), 0.5);
            pbr.materials.push(mat);
        }
        // imágenes usadas
        let mut img_of: Vec<Option<usize>> = vec![None; jimg.len()];
        let mut tex_bytes = 0usize;
        for (ti, t) in jtex.iter().enumerate() {
            if !used[ti] {
                pbr.textures.push(Tex { image: 0, wrap_s: 0x2901, wrap_t: 0x2901 });
                continue;
            }
            // EXT_texture_webp / basisu: se prefiere la fuente que sepamos leer
            // (KTX2 de KHR_texture_basisu, al final: si es BasisLZ no se puede leer)
            let ext_src = |name: &str| t.get("extensions").and_then(|e| e.get(name)).and_then(|w| w.get("source"));
            let src = ext_src("EXT_texture_webp").or_else(|| t.get("source")).or_else(|| ext_src("KHR_texture_basisu")).and_then(|x| x.num()).map(|x| x as usize);
            let smp = t.get("sampler").and_then(|x| x.num()).and_then(|i| jsmp.get(i as usize));
            let (ws, wt) = (wrap_code(smp.and_then(|s| s.get("wrapS")).and_then(|x| x.num())), wrap_code(smp.and_then(|s| s.get("wrapT")).and_then(|x| x.num())));
            let mut image = 0;
            if let Some(si) = src.filter(|i| *i < jimg.len()) {
                if img_of[si].is_none() && pbr.images.len() < 96 && tex_bytes < MAX_TEX_BYTES {
                    if let Some(im) = self.image_bytes(&jimg[si], dir).and_then(|b| Self::decode_image(&b)) {
                        // pasado el tope conjunto, el resto de texturas quedan sin imagen
                        tex_bytes = tex_bytes.saturating_add(im.rgba.len());
                        if tex_bytes <= MAX_TEX_BYTES {
                            img_of[si] = Some(pbr.images.len());
                            pbr.images.push(im);
                        }
                    }
                }
                if let Some(k) = img_of[si] {
                    image = k;
                    pbr.textures.push(Tex { image, wrap_s: ws, wrap_t: wt });
                    continue;
                }
            }
            // imagen ilegible: sin textura
            pbr.textures.push(Tex { image: usize::MAX, wrap_s: ws, wrap_t: wt });
            let _ = image;
        }
        // las texturas ilegibles se anulan en los materiales
        let bad = |t: &mut Option<usize>, tex: &[Tex]| {
            if let Some(i) = *t {
                if tex.get(i).map(|x| x.image == usize::MAX).unwrap_or(true) {
                    *t = None;
                }
            }
        };
        for m in &mut pbr.materials {
            bad(&mut m.base_tex, &pbr.textures);
            bad(&mut m.mr_tex, &pbr.textures);
            bad(&mut m.normal_tex, &pbr.textures);
            bad(&mut m.occlusion_tex, &pbr.textures);
            bad(&mut m.emissive_tex, &pbr.textures);
        }
        // geometría
        let mut total = 0usize;
        if roots.is_empty() {
            for i in 0..self.json.get("meshes").map(|m| m.arr().len()).unwrap_or(0) {
                self.prims_of(i, ident, &mut pbr, &mut total, None)?;
            }
        } else {
            for &r in roots {
                self.walk_pbr(r, ident, &mut pbr, &mut total, 0)?;
            }
        }
        if pbr.prims.is_empty() {
            return None;
        }
        pbr.anim = self.load_anim();
        Some(pbr)
    }

    /// Datos para deformar una primitiva con esqueleto (nodo con `skin`, JOINTS_0/WEIGHTS_0) o morph
    /// targets (desplazamientos POSITION). `None` si es sólida.
    #[allow(clippy::too_many_arguments)]
    fn deform_of(&self, prim: &crate::markup::Json, mesh: usize, node: Option<usize>, nv: usize, pos: &[f64], verts: &[f32], m: &M4) -> Option<crate::pbr::Deform> {
        use crate::pbr::{Deform, STRIDE};
        let attrs = prim.get("attributes")?;
        let skin = node.and_then(|n| self.json.get("nodes")?.at(n)?.get("skin")?.num()).map(|s| s as usize);
        let acc = |name: &str, nc: usize| attrs.get(name).and_then(|a| a.num()).and_then(|i| self.accessor(i as usize)).filter(|x| x.1 == nc && x.0.len() == nv * nc).map(|x| x.0);
        let (joints, weights) = match (skin, acc("JOINTS_0", 4), acc("WEIGHTS_0", 4)) {
            (Some(_), Some(j), Some(w)) => (
                j.chunks_exact(4).map(|c| [c[0] as u16, c[1] as u16, c[2] as u16, c[3] as u16]).collect::<Vec<_>>(),
                w.chunks_exact(4).map(|c| [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32]).collect::<Vec<_>>(),
            ),
            _ => (Vec::new(), Vec::new()),
        };
        let skin = skin.filter(|_| !joints.is_empty());
        let targets: Vec<Vec<f32>> = prim
            .get("targets")
            .map(|t| t.arr())
            .unwrap_or(&[])
            .iter()
            .take(64)
            .map(|t| t.get("POSITION").and_then(|a| a.num()).and_then(|i| self.accessor(i as usize)).filter(|x| x.1 == 3 && x.0.len() == nv * 3).map(|x| x.0.iter().map(|&v| v as f32).collect()).unwrap_or_default())
            .collect();
        if skin.is_none() && targets.iter().all(|t| t.is_empty()) {
            return None;
        }
        // normales locales: las del visor llevadas de vuelta (sin Z arriba y sin la matriz del nodo)
        let inv = crate::pbr::invert(m);
        let mut local = Vec::with_capacity(nv * 6);
        for i in 0..nv {
            let v = &verts[i * STRIDE..i * STRIDE + 6];
            let n = [v[3], v[5], -v[4]];
            let ln = [inv[0] * n[0] + inv[4] * n[1] + inv[8] * n[2], inv[1] * n[0] + inv[5] * n[1] + inv[9] * n[2], inv[2] * n[0] + inv[6] * n[1] + inv[10] * n[2]];
            local.extend_from_slice(&[pos[i * 3] as f32, pos[i * 3 + 1] as f32, pos[i * 3 + 2] as f32, ln[0], ln[1], ln[2]]);
        }
        let default_weights = self.json.get("meshes").and_then(|x| x.at(mesh)).and_then(|x| x.get("weights")).map(|w| w.arr().iter().filter_map(|x| x.num()).map(|x| x as f32).collect()).unwrap_or_default();
        Some(Deform { local, skin, joints, weights, targets, default_weights })
    }

    /// La primera animación del archivo: pistas de traslación, rotación, escala y pesos de morph de los
    /// nodos, y los esqueletos que mueven.
    fn load_anim(&self) -> Option<crate::pbr::Anim> {
        use crate::pbr::*;
        let nodes = self.json.get("nodes")?.arr();
        let a = self.json.get("animations")?.at(0)?;
        let samplers = a.get("samplers")?.arr();
        let mut channels = Vec::new();
        let mut keys = 0usize;
        let mut duration = 0f32;
        for c in a.get("channels")?.arr().iter().take(10_000) {
            let tg = c.get("target")?;
            let Some(node) = tg.get("node").and_then(|x| x.num()).map(|x| x as usize).filter(|&n| n < nodes.len()) else { continue };
            let path = match tg.get("path").and_then(|x| x.str()) {
                Some("translation") => 0u8,
                Some("rotation") => 1,
                Some("scale") => 2,
                Some("weights") => 3,
                _ => continue,
            };
            let Some(s) = c.get("sampler").and_then(|x| x.num()).and_then(|i| samplers.get(i as usize)) else { continue };
            let Some((times, _)) = s.get("input").and_then(|x| x.num()).and_then(|i| self.accessor(i as usize)) else { continue };
            let Some((vals, nc)) = s.get("output").and_then(|x| x.num()).and_then(|i| self.accessor(i as usize)) else { continue };
            let want = match path {
                1 => 4,
                3 => 1,
                _ => 3,
            };
            if nc != want || times.is_empty() {
                continue;
            }
            // pesos: un escalar por morph target en cada fotograma clave
            let per_key = if path == 3 { vals.len() / times.len().max(1) / if s.get("interpolation").and_then(|x| x.str()) == Some("CUBICSPLINE") { 3 } else { 1 } } else { nc };
            let nc = per_key.max(1);
            keys += times.len();
            if keys > 2_000_000 {
                break;
            }
            let interp = s.get("interpolation").and_then(|x| x.str()).unwrap_or("LINEAR");
            // CUBICSPLINE: tangente de entrada, valor, tangente de salida; se queda el valor
            let values: Vec<f32> = if interp == "CUBICSPLINE" {
                vals.chunks(nc * 3).filter(|ch| ch.len() == nc * 3).flat_map(|ch| ch[nc..2 * nc].iter().map(|&x| x as f32)).collect()
            } else {
                vals.iter().map(|&x| x as f32).collect()
            };
            let times: Vec<f32> = times.iter().map(|&x| x as f32).collect();
            duration = duration.max(times.last().copied().unwrap_or(0.0));
            channels.push(Channel { node, path, times, values, step: interp == "STEP" });
        }
        if channels.is_empty() || !duration.is_finite() || duration <= 0.0 {
            return None;
        }
        let mut parent = vec![None; nodes.len()];
        for (i, n) in nodes.iter().enumerate() {
            for c in n.get("children").map(|c| c.arr()).unwrap_or(&[]) {
                if let Some(k) = c.num().map(|x| x as usize).filter(|&k| k < nodes.len() && k != i) {
                    parent[k] = Some(i);
                }
            }
        }
        let rest = nodes
            .iter()
            .map(|n| {
                let v = |k: &str, d: &[f32]| -> Vec<f32> {
                    let v: Vec<f32> = n.get(k).map(|a| a.arr().iter().filter_map(|x| x.num()).map(|x| x as f32).collect()).unwrap_or_default();
                    if v.len() == d.len() { v } else { d.to_vec() }
                };
                let (t, r, s) = (v("translation", &[0., 0., 0.]), v("rotation", &[0., 0., 0., 1.]), v("scale", &[1., 1., 1.]));
                Trs { t: [t[0], t[1], t[2]], r: [r[0], r[1], r[2], r[3]], s: [s[0], s[1], s[2]], mat: n.get("matrix").map(|_| node_matrix(n)) }
            })
            .collect();
        let skins = self
            .json
            .get("skins")
            .map(|s| s.arr())
            .unwrap_or(&[])
            .iter()
            .take(1024)
            .map(|sk| {
                let joints: Vec<usize> = sk.get("joints").map(|j| j.arr().iter().filter_map(|x| x.num()).map(|x| x as usize).filter(|&j| j < nodes.len()).collect()).unwrap_or_default();
                let ibm = sk.get("inverseBindMatrices").and_then(|a| a.num()).and_then(|i| self.accessor(i as usize)).filter(|x| x.1 == 16).map(|x| x.0).unwrap_or_default();
                let inv_bind = (0..joints.len())
                    .map(|i| {
                        let mut m = crate::pbr::IDENT;
                        if let Some(c) = ibm.get(i * 16..i * 16 + 16) {
                            for (d, s) in m.iter_mut().zip(c) {
                                *d = *s as f32;
                            }
                        }
                        m
                    })
                    .collect();
                crate::pbr::Skin { joints, inv_bind }
            })
            .collect();
        Some(Anim { duration, parent, rest, channels, skins })
    }

    fn walk_pbr(&self, node: usize, parent: &M4, pbr: &mut crate::pbr::Pbr, total: &mut usize, depth: u32) -> Option<()> {
        if depth > 64 {
            return Some(());
        }
        self.visits.set(self.visits.get() + 1);
        if self.visits.get() > 100_000 {
            return None;
        }
        let n = self.json.get("nodes")?.at(node)?;
        let m = mul(parent, &node_matrix(n));
        if let Some(mesh) = n.get("mesh").and_then(|x| x.num()) {
            self.prims_of(mesh as usize, &m, pbr, total, Some(node))?;
        }
        for c in n.get("children").map(|c| c.arr()).unwrap_or(&[]) {
            if let Some(i) = c.num() {
                self.walk_pbr(i as usize, &m, pbr, total, depth + 1)?;
            }
        }
        Some(())
    }

    fn prims_of(&self, mesh: usize, m: &M4, pbr: &mut crate::pbr::Pbr, total: &mut usize, node: Option<usize>) -> Option<()> {
        use crate::pbr::*;
        let det = m[0] * (m[5] * m[10] - m[6] * m[9]) - m[4] * (m[1] * m[10] - m[2] * m[9]) + m[8] * (m[1] * m[6] - m[2] * m[5]);
        let mirrored = det < 0.0;
        for prim in self.json.get("meshes")?.at(mesh)?.get("primitives")?.arr() {
            let mode = prim.get("mode").and_then(|x| x.num()).unwrap_or(4.0) as u32;
            let attrs = prim.get("attributes")?;
            let (pos, _) = self.accessor(attrs.get("POSITION")?.num()? as usize)?;
            let nv = pos.len() / 3;
            *total += nv;
            if *total > MAX_PBR_VERTS {
                return None;
            }
            let idx: Vec<usize> = match prim.get("indices").and_then(|x| x.num()) {
                Some(i) => self.accessor(i as usize)?.0.into_iter().map(|v| v as usize).collect(),
                None => (0..nv).collect(),
            };
            let tris: Vec<[usize; 3]> = match mode {
                4 => idx.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect(),
                5 => (0..idx.len().saturating_sub(2)).map(|i| if i % 2 == 0 { [idx[i], idx[i + 1], idx[i + 2]] } else { [idx[i + 1], idx[i], idx[i + 2]] }).collect(),
                6 => (1..idx.len().saturating_sub(1)).map(|i| [idx[0], idx[i], idx[i + 1]]).collect(),
                _ => continue,
            };
            let nrm = attrs.get("NORMAL").and_then(|a| a.num()).and_then(|i| self.accessor(i as usize)).map(|x| x.0).filter(|n| n.len() == nv * 3);
            let uv = attrs.get("TEXCOORD_0").and_then(|a| a.num()).and_then(|i| self.accessor(i as usize)).filter(|x| x.1 == 2 && x.0.len() == nv * 2).map(|x| x.0);
            let col = attrs.get("COLOR_0").and_then(|a| a.num()).and_then(|i| self.accessor(i as usize)).filter(|x| (x.1 == 3 || x.1 == 4) && x.0.len() == nv * x.1);
            let mut verts = vec![0f32; nv * STRIDE];
            // a espacio del visor: Y arriba -> Z arriba
            let zup = |x: f32, y: f32, z: f32| [x, -z, y];
            for i in 0..nv {
                let (x, y, z) = (pos[i * 3] as f32, pos[i * 3 + 1] as f32, pos[i * 3 + 2] as f32);
                let w = [m[0] * x + m[4] * y + m[8] * z + m[12], m[1] * x + m[5] * y + m[9] * z + m[13], m[2] * x + m[6] * y + m[10] * z + m[14]];
                let p = zup(w[0], w[1], w[2]);
                let v = &mut verts[i * STRIDE..(i + 1) * STRIDE];
                v[0..3].copy_from_slice(&p);
                if let Some(n) = &nrm {
                    let (nx, ny, nz) = (n[i * 3] as f32, n[i * 3 + 1] as f32, n[i * 3 + 2] as f32);
                    let w = [m[0] * nx + m[4] * ny + m[8] * nz, m[1] * nx + m[5] * ny + m[9] * nz, m[2] * nx + m[6] * ny + m[10] * nz];
                    let q = zup(w[0], w[1], w[2]);
                    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2]).sqrt().max(1e-20);
                    v[3..6].copy_from_slice(&[q[0] / l, q[1] / l, q[2] / l]);
                }
                if let Some(t) = &uv {
                    v[6] = t[i * 2] as f32;
                    v[7] = t[i * 2 + 1] as f32;
                }
                match &col {
                    Some((c, k)) => {
                        for j in 0..*k {
                            v[8 + j] = c[i * k + j] as f32;
                        }
                        if *k == 3 {
                            v[11] = 1.0;
                        }
                    }
                    None => v[8..12].copy_from_slice(&[1.0; 4]),
                }
            }
            let mut indices: Vec<u32> = Vec::with_capacity(tris.len() * 3);
            for t in &tris {
                if t.iter().any(|&i| i >= nv) {
                    continue;
                }
                let o = if mirrored { [t[0], t[2], t[1]] } else { *t };
                indices.extend(o.iter().map(|&i| i as u32));
            }
            if nrm.is_none() {
                // normales suaves a partir de las caras
                let mut acc = vec![[0f32; 3]; nv];
                for t in indices.chunks_exact(3) {
                    let p = |k: u32| [verts[k as usize * STRIDE], verts[k as usize * STRIDE + 1], verts[k as usize * STRIDE + 2]];
                    let (a, b, c) = (p(t[0]), p(t[1]), p(t[2]));
                    let n = cross(sub(b, a), sub(c, a));
                    for &k in t {
                        for j in 0..3 {
                            acc[k as usize][j] += n[j];
                        }
                    }
                }
                for (i, a) in acc.iter().enumerate() {
                    let l = (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt().max(1e-20);
                    verts[i * STRIDE + 3..i * STRIDE + 6].copy_from_slice(&[a[0] / l, a[1] / l, a[2] / l]);
                }
            }
            let nmat = pbr.materials.len();
            let material = prim.get("material").and_then(|x| x.num()).map(|x| x as usize).filter(|i| *i < nmat).unwrap_or_else(|| {
                pbr.materials.push(Material::default());
                pbr.materials.len() - 1
            });
            let deform = self.deform_of(prim, mesh, node, nv, &pos, &verts, m).map(Box::new);
            pbr.prims.push(Prim { verts, indices, material, node, world: *m, deform });
        }
        Some(())
    }
}

