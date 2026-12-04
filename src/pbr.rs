//! Datos de un modelo glTF con materiales PBR (metal/rugosidad) y texturas, listos para subir a la GPU.
//! Los vértices ya están en el espacio del visor (Z arriba) con las transformaciones de los nodos aplicadas.

pub struct Image {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

/// Textura = imagen + modo de repetición (códigos de OpenGL).
pub struct Tex {
    pub image: usize,
    pub wrap_s: u32,
    pub wrap_t: u32,
}

pub struct Material {
    pub base: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: [f32; 3],
    pub base_tex: Option<usize>,
    pub mr_tex: Option<usize>,
    pub normal_tex: Option<usize>,
    pub occlusion_tex: Option<usize>,
    pub emissive_tex: Option<usize>,
    pub normal_scale: f32,
    pub occlusion_strength: f32,
    /// 0 opaco, 1 recorte por alfa, 2 mezcla
    pub alpha_mode: u8,
    pub cutoff: f32,
}

impl Default for Material {
    fn default() -> Self {
        Material {
            base: [1.0; 4],
            metallic: 0.0,
            roughness: 0.7,
            emissive: [0.0; 3],
            base_tex: None,
            mr_tex: None,
            normal_tex: None,
            occlusion_tex: None,
            emissive_tex: None,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            alpha_mode: 0,
            cutoff: 0.5,
        }
    }
}

/// Floats por vértice: posición (3), normal (3), uv (2), color (4).
pub const STRIDE: usize = 12;

pub struct Prim {
    pub verts: Vec<f32>,
    pub indices: Vec<u32>,
    pub material: usize,
    /// nodo glTF del que cuelga y la matriz (de mundo, espacio glTF) con que se hornearon sus vértices
    pub node: Option<usize>,
    pub world: [f32; 16],
    /// deformación en la CPU: esqueleto y/o morph targets (con los vértices locales para rehacerlos)
    pub deform: Option<Box<Deform>>,
}

/// Lo que hace falta para deformar una primitiva en cada fotograma.
pub struct Deform {
    /// posición y normal locales (6 floats por vértice)
    pub local: Vec<f32>,
    /// esqueleto (índice en `Anim::skins`) con 4 huesos y pesos por vértice
    pub skin: Option<usize>,
    pub joints: Vec<[u16; 4]>,
    pub weights: Vec<[f32; 4]>,
    /// morph targets: desplazamientos de posición (3 por vértice) y pesos por defecto de la malla
    pub targets: Vec<Vec<f32>>,
    pub default_weights: Vec<f32>,
}

/// Un esqueleto: sus huesos (nodos) y la inversa de su pose de enlace.
pub struct Skin {
    pub joints: Vec<usize>,
    pub inv_bind: Vec<M4>,
}

/// Pose de una primitiva en un instante: una matriz (sólido) o sus vértices ya deformados
/// (posición y normal, 6 floats por vértice, en el espacio del visor).
pub enum Pose {
    Rigid(M4),
    Verts(Vec<f32>),
}

#[derive(Default)]
pub struct Pbr {
    pub images: Vec<Image>,
    pub textures: Vec<Tex>,
    pub materials: Vec<Material>,
    pub prims: Vec<Prim>,
    /// animación de los nodos (la primera del archivo), si la hay
    pub anim: Option<Anim>,
}

pub type M4 = [f32; 16];
pub const IDENT: M4 = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];

/// Translación, rotación (cuaternión x, y, z, w) y escala de un nodo; o su matriz fija.
#[derive(Clone, Copy)]
pub struct Trs {
    pub t: [f32; 3],
    pub r: [f32; 4],
    pub s: [f32; 3],
    pub mat: Option<M4>,
}

/// Una pista: qué propiedad de qué nodo (0 traslación, 1 rotación, 2 escala, 3 pesos de morph), sus
/// tiempos y sus valores (3, 4 o tantos como morph targets por fotograma clave); `step`: sin interpolar.
pub struct Channel {
    pub node: usize,
    pub path: u8,
    pub times: Vec<f32>,
    pub values: Vec<f32>,
    pub step: bool,
}

/// Animación de nodos (TRS) de un glTF. Los vértices están horneados con la pose de reposo; en cada
/// fotograma cada primitiva se mueve con `Z·W(t)·W₀⁻¹·Z⁻¹` (Z: de Y arriba a Z arriba).
pub struct Anim {
    pub duration: f32,
    pub parent: Vec<Option<usize>>,
    pub rest: Vec<Trs>,
    pub channels: Vec<Channel>,
    pub skins: Vec<Skin>,
}

const Z: M4 = [1., 0., 0., 0., 0., 0., 1., 0., 0., -1., 0., 0., 0., 0., 0., 1.];
const ZI: M4 = [1., 0., 0., 0., 0., 0., -1., 0., 0., 1., 0., 0., 0., 0., 0., 1.];

fn xform(m: &M4, p: [f32; 3], w: f32) -> [f32; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12] * w,
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13] * w,
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14] * w,
    ]
}

pub fn mul(a: &M4, b: &M4) -> M4 {
    let mut r = [0f32; 16];
    for c in 0..4 {
        for row in 0..4 {
            r[c * 4 + row] = (0..4).map(|k| a[k * 4 + row] * b[c * 4 + k]).sum();
        }
    }
    r
}

pub fn trs_matrix(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> M4 {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    [
        (1.0 - 2.0 * (y * y + z * z)) * s[0], (2.0 * (x * y + z * w)) * s[0], (2.0 * (x * z - y * w)) * s[0], 0.0,
        (2.0 * (x * y - z * w)) * s[1], (1.0 - 2.0 * (x * x + z * z)) * s[1], (2.0 * (y * z + x * w)) * s[1], 0.0,
        (2.0 * (x * z + y * w)) * s[2], (2.0 * (y * z - x * w)) * s[2], (1.0 - 2.0 * (x * x + y * y)) * s[2], 0.0,
        t[0], t[1], t[2], 1.0,
    ]
}

/// Inversa de una matriz 4×4 (cofactores); la identidad si no tiene.
pub fn invert(m: &M4) -> M4 {
    let mut inv = [0f32; 16];
    inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15] + m[9] * m[7] * m[14] + m[13] * m[6] * m[11] - m[13] * m[7] * m[10];
    inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15] - m[8] * m[7] * m[14] - m[12] * m[6] * m[11] + m[12] * m[7] * m[10];
    inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15] + m[8] * m[7] * m[13] + m[12] * m[5] * m[11] - m[12] * m[7] * m[9];
    inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14] - m[8] * m[6] * m[13] - m[12] * m[5] * m[10] + m[12] * m[6] * m[9];
    inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15] - m[9] * m[3] * m[14] - m[13] * m[2] * m[11] + m[13] * m[3] * m[10];
    inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15] + m[8] * m[3] * m[14] + m[12] * m[2] * m[11] - m[12] * m[3] * m[10];
    inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15] - m[8] * m[3] * m[13] - m[12] * m[1] * m[11] + m[12] * m[3] * m[9];
    inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14] + m[8] * m[2] * m[13] + m[12] * m[1] * m[10] - m[12] * m[2] * m[9];
    inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15] + m[5] * m[3] * m[14] + m[13] * m[2] * m[7] - m[13] * m[3] * m[6];
    inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15] - m[4] * m[3] * m[14] - m[12] * m[2] * m[7] + m[12] * m[3] * m[6];
    inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15] + m[4] * m[3] * m[13] + m[12] * m[1] * m[7] - m[12] * m[3] * m[5];
    inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14] - m[4] * m[2] * m[13] - m[12] * m[1] * m[6] + m[12] * m[2] * m[5];
    inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11] - m[5] * m[3] * m[10] - m[9] * m[2] * m[7] + m[9] * m[3] * m[6];
    inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11] + m[4] * m[3] * m[10] + m[8] * m[2] * m[7] - m[8] * m[3] * m[6];
    inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11] - m[4] * m[3] * m[9] - m[8] * m[1] * m[7] + m[8] * m[3] * m[5];
    inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10] + m[4] * m[2] * m[9] + m[8] * m[1] * m[6] - m[8] * m[2] * m[5];
    let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
    if det.abs() < 1e-30 || !det.is_finite() {
        return IDENT;
    }
    inv.map(|x| x / det)
}

impl Anim {
    /// Valor de una pista en el instante `t` (dentro de la duración).
    fn sample(c: &Channel, t: f32, out: &mut [f32]) {
        let n = out.len();
        let k = c.times.len();
        if k == 0 || c.values.len() < k * n {
            return;
        }
        let i = c.times.partition_point(|&x| x <= t);
        if i == 0 || i >= k || c.step {
            let j = if i == 0 { 0 } else { i - 1 };
            out.copy_from_slice(&c.values[j * n..j * n + n]);
            return;
        }
        let (t0, t1) = (c.times[i - 1], c.times[i]);
        let f = if t1 > t0 { ((t - t0) / (t1 - t0)).clamp(0.0, 1.0) } else { 0.0 };
        let (a, b) = (&c.values[(i - 1) * n..i * n], &c.values[i * n..(i + 1) * n]);
        if c.path == 1 && n == 4 {
            // rotación: interpolación normalizada por el camino corto
            let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            let sgn = if dot < 0.0 { -1.0 } else { 1.0 };
            let mut l = 0.0;
            for j in 0..4 {
                out[j] = a[j] * (1.0 - f) + b[j] * sgn * f;
                l += out[j] * out[j];
            }
            let l = l.sqrt().max(1e-12);
            out.iter_mut().for_each(|x| *x /= l);
        } else {
            for j in 0..n {
                out[j] = a[j] * (1.0 - f) + b[j] * f;
            }
        }
    }

    /// Matriz que lleva cada primitiva de su pose horneada a la del instante `time` (segundos, en bucle),
    /// en el espacio del visor (Z arriba). Las deformables quedan en su pose de reposo: ver `poses`.
    pub fn deltas(&self, time: f32, prims: &[Prim]) -> Vec<M4> {
        let (world, _) = self.state(time);
        prims
            .iter()
            .map(|pr| match pr.node.and_then(|n| world.get(n)) {
                Some(w) => mul(&mul(&Z, &mul(w, &invert(&pr.world))), &ZI),
                None => IDENT,
            })
            .collect()
    }

    /// La pose de cada primitiva en el instante `time`: las sólidas, una matriz; las que tienen
    /// esqueleto o morph targets, sus vértices deformados.
    pub fn poses(&self, time: f32, prims: &[Prim]) -> Vec<Pose> {
        let (world, weights) = self.state(time);
        prims
            .iter()
            .map(|pr| {
                let Some(d) = pr.deform.as_deref() else {
                    return Pose::Rigid(match pr.node.and_then(|n| world.get(n)) {
                        Some(w) => mul(&mul(&Z, &mul(w, &invert(&pr.world))), &ZI),
                        None => IDENT,
                    });
                };
                let nv = d.local.len() / 6;
                let mut local = d.local.clone();
                // morph targets: pesos animados del nodo o, si no, los de la malla
                let w = pr.node.and_then(|n| weights.get(n).cloned().flatten()).unwrap_or_else(|| d.default_weights.clone());
                for (k, tg) in d.targets.iter().enumerate() {
                    let wk = w.get(k).copied().unwrap_or(0.0);
                    if wk == 0.0 || tg.len() < nv * 3 {
                        continue;
                    }
                    for i in 0..nv {
                        for j in 0..3 {
                            local[i * 6 + j] += wk * tg[i * 3 + j];
                        }
                    }
                }
                let mut out = vec![0f32; nv * 6];
                let skin = d.skin.and_then(|s| self.skins.get(s));
                // las matrices de los huesos: mundo del hueso × inversa de enlace (en glTF, sin la del nodo)
                let jm: Vec<M4> = skin.map(|s| s.joints.iter().enumerate().map(|(i, &j)| mul(world.get(j).unwrap_or(&IDENT), s.inv_bind.get(i).unwrap_or(&IDENT))).collect()).unwrap_or_default();
                let node_m = pr.node.and_then(|n| world.get(n)).copied().unwrap_or(pr.world);
                for i in 0..nv {
                    let p = [local[i * 6], local[i * 6 + 1], local[i * 6 + 2]];
                    let n = [local[i * 6 + 3], local[i * 6 + 4], local[i * 6 + 5]];
                    let (wp, wn) = if !jm.is_empty() {
                        let (js, ws) = (d.joints.get(i).copied().unwrap_or([0; 4]), d.weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]));
                        let mut m = [0f32; 16];
                        let mut total = 0.0;
                        for k in 0..4 {
                            if ws[k] == 0.0 {
                                continue;
                            }
                            let Some(jmk) = jm.get(js[k] as usize) else { continue };
                            for e in 0..16 {
                                m[e] += ws[k] * jmk[e];
                            }
                            total += ws[k];
                        }
                        if total <= 0.0 {
                            m = node_m;
                        }
                        (xform(&m, p, 1.0), xform(&m, n, 0.0))
                    } else {
                        (xform(&node_m, p, 1.0), xform(&node_m, n, 0.0))
                    };
                    // a Z arriba
                    let l = (wn[0] * wn[0] + wn[1] * wn[1] + wn[2] * wn[2]).sqrt().max(1e-20);
                    out[i * 6..i * 6 + 6].copy_from_slice(&[wp[0], -wp[2], wp[1], wn[0] / l, -wn[2] / l, wn[1] / l]);
                }
                Pose::Verts(out)
            })
            .collect()
    }

    /// Matriz de mundo de cada nodo y pesos de morph animados de cada nodo, en el instante `time`.
    fn state(&self, time: f32) -> (Vec<M4>, Vec<Option<Vec<f32>>>) {
        let t = if self.duration > 0.0 { time.rem_euclid(self.duration) } else { 0.0 };
        let mut pose = self.rest.clone();
        let mut weights: Vec<Option<Vec<f32>>> = vec![None; pose.len()];
        for c in &self.channels {
            let Some(p) = pose.get_mut(c.node) else { continue };
            match c.path {
                0 => Self::sample(c, t, &mut p.t),
                1 => Self::sample(c, t, &mut p.r),
                2 => Self::sample(c, t, &mut p.s),
                _ => {
                    let n = if c.times.is_empty() { 0 } else { c.values.len() / c.times.len() };
                    let mut w = vec![0f32; n.min(256)];
                    if n > 0 && n <= 256 {
                        Self::sample(c, t, &mut w);
                    }
                    weights[c.node] = Some(w);
                    continue;
                }
            }
            p.mat = None;
        }
        let local = |n: usize| -> M4 {
            let p = &pose[n];
            p.mat.unwrap_or_else(|| trs_matrix(p.t, p.r, p.s))
        };
        let mut world: Vec<Option<M4>> = vec![None; pose.len()];
        let mut world_of = |n: usize| -> M4 {
            if let Some(m) = world[n] {
                return m;
            }
            // la cadena hasta la raíz (con tope, por si hubiera ciclos)
            let mut chain = vec![n];
            let mut cur = n;
            while let Some(p) = self.parent.get(cur).copied().flatten() {
                if chain.len() > 64 {
                    break;
                }
                chain.push(p);
                cur = p;
            }
            let mut m = IDENT;
            for &k in chain.iter().rev() {
                m = mul(&m, &local(k));
            }
            world[n] = Some(m);
            m
        };
        let all: Vec<M4> = (0..pose.len()).map(&mut world_of).collect();
        (all, weights)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &M4, b: &M4) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn invierte_matrices() {
        let m = mul(&trs_matrix([1.0, 2.0, 3.0], [0.0, 0.0, 0.38268343, 0.9238795], [2.0, 2.0, 2.0]), &IDENT);
        assert!(close(&mul(&m, &invert(&m)), &IDENT));
    }

    /// Un nodo que sube (Y de glTF) de 0 a 2 en un segundo: a media animación la primitiva sube 1 en
    /// la Z del visor; el hijo se mueve con el padre.
    #[test]
    fn anima_nodos_con_sus_padres() {
        let rest = Trs { t: [0.0; 3], r: [0.0, 0.0, 0.0, 1.0], s: [1.0; 3], mat: None };
        let child = Trs { t: [1.0, 0.0, 0.0], ..rest };
        let anim = Anim {
            duration: 1.0,
            parent: vec![None, Some(0)],
            rest: vec![rest, child],
            channels: vec![Channel { node: 0, path: 0, times: vec![0.0, 1.0], values: vec![0.0, 0.0, 0.0, 0.0, 2.0, 0.0], step: false }],
            skins: vec![],
        };
        let prim = |node: usize, world: M4| Prim { verts: vec![], indices: vec![], material: 0, node: Some(node), world, deform: None };
        let child_world = trs_matrix([1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
        let d = anim.deltas(0.5, &[prim(0, IDENT), prim(1, child_world)]);
        for m in &d {
            assert!((m[12]).abs() < 1e-5 && (m[13]).abs() < 1e-5 && (m[14] - 1.0).abs() < 1e-5, "{m:?}");
        }
        // en bucle: 1,5 s es lo mismo que 0,5 s
        assert!(close(&anim.deltas(1.5, &[prim(0, IDENT)])[0], &d[0]));
    }

    /// Un vértice atado a un hueso que sube 2 (Y de glTF) y un morph target que lo desplaza en X: a
    /// media animación sube 1 en la Z del visor y se desplaza 0,5 en X.
    #[test]
    fn deforma_con_esqueleto_y_morph() {
        let rest = Trs { t: [0.0; 3], r: [0.0, 0.0, 0.0, 1.0], s: [1.0; 3], mat: None };
        let anim = Anim {
            duration: 1.0,
            parent: vec![None, None],
            rest: vec![rest, rest],
            channels: vec![
                Channel { node: 1, path: 0, times: vec![0.0, 1.0], values: vec![0.0, 0.0, 0.0, 0.0, 2.0, 0.0], step: false },
                Channel { node: 0, path: 3, times: vec![0.0, 1.0], values: vec![0.0, 1.0], step: false },
            ],
            skins: vec![Skin { joints: vec![1], inv_bind: vec![IDENT] }],
        };
        let deform = Deform {
            local: vec![0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            skin: Some(0),
            joints: vec![[0, 0, 0, 0]],
            weights: vec![[1.0, 0.0, 0.0, 0.0]],
            targets: vec![vec![1.0, 0.0, 0.0]],
            default_weights: vec![],
        };
        let pr = Prim { verts: vec![0.0; STRIDE], indices: vec![], material: 0, node: Some(0), world: IDENT, deform: Some(Box::new(deform)) };
        let Pose::Verts(v) = &anim.poses(0.5, std::slice::from_ref(&pr))[0] else { panic!("sin deformar") };
        assert!((v[0] - 0.5).abs() < 1e-5 && v[1].abs() < 1e-5 && (v[2] - 1.0).abs() < 1e-5, "{v:?}");
        // la normal (Y de glTF) apunta a Z en el visor
        assert!((v[5] - 1.0).abs() < 1e-5, "{v:?}");
    }
}
