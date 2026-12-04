//! Dibujo del visor 3D con la GPU (OpenGL / OpenGL ES, el mismo contexto que usa egui).
//! La malla se sube una sola vez como búfer de vértices; el sombreado plano de dos luces se calcula en
//! el shader con las derivadas de la posición. Si el contexto no puede (shader no compatible, error de
//! compilación) el visor vuelve al rasterizador por software (`mesh3d::render`).
use crate::mesh3d::Mesh;
use eframe::egui_glow::{self, glow, glow::HasContext, ShaderVersion};
use std::sync::Arc;
use crate::vfs::sync::Mutex;

pub enum State {
    /// aún no se ha creado nada (se hace en la primera pasada de dibujo)
    Empty,
    Ready(Gpu),
    /// modelo glTF con materiales PBR y texturas
    Pbr(PbrGpu),
    /// la GPU no sirve: se usa el software
    Failed,
}

pub type Shared = Arc<Mutex<State>>;

pub fn shared() -> Shared {
    Arc::new(Mutex::new(State::Empty))
}

pub fn failed(s: &Shared) -> bool {
    matches!(*crate::thumbs::lock(s), State::Failed)
}

/// Objetos de GPU que ya no se usan, pendientes de borrar en su propio contexto.
#[derive(Clone, Copy)]
enum Dead {
    Program(glow::Program),
    Buffer(glow::Buffer),
    Array(glow::VertexArray),
    Texture(glow::Texture),
}

/// Lo soltado espera aquí, con el contexto al que pertenece: al cerrar la vista previa en su ventana
/// propia, el `Drop` puede ocurrir con otro contexto activo (el de la ventana principal) y borrar
/// ahí sería borrar objetos ajenos. Se borran en la siguiente pasada de dibujo de su contexto; si
/// éste ya no vuelve a dibujar (ventana cerrada), desaparecen con él.
static GRAVE: crate::vfs::sync::Mutex<Vec<(usize, Dead)>> = crate::vfs::sync::Mutex::new(Vec::new());

fn bury(gl: &Arc<glow::Context>, dead: &[Dead]) {
    let key = Arc::as_ptr(gl) as usize;
    let mut g = crate::thumbs::lock(&GRAVE);
    g.extend(dead.iter().map(|d| (key, *d)));
}

/// Borra lo pendiente de `gl` (llamada dentro de una pasada de dibujo, con ese contexto activo).
fn sweep(gl: &Arc<glow::Context>) {
    let key = Arc::as_ptr(gl) as usize;
    let mine: Vec<Dead> = {
        let mut g = crate::thumbs::lock(&GRAVE);
        let (mine, rest): (Vec<_>, Vec<_>) = g.drain(..).partition(|(k, _)| *k == key);
        *g = rest;
        mine.into_iter().map(|(_, d)| d).collect()
    };
    // SAFETY: objetos creados con este mismo contexto (la clave es su dirección), que está activo
    // durante la pasada de dibujo; cada uno se apuntó una sola vez, al soltar su dueño.
    unsafe {
        for d in mine {
            match d {
                Dead::Program(p) => gl.delete_program(p),
                Dead::Buffer(b) => gl.delete_buffer(b),
                Dead::Array(a) => gl.delete_vertex_array(a),
                Dead::Texture(t) => gl.delete_texture(t),
            }
        }
    }
}

/// ¿Aún no se ha intentado crear los recursos de GPU?
pub fn pending(s: &Shared) -> bool {
    matches!(*crate::thumbs::lock(s), State::Empty)
}

pub struct Gpu {
    gl: Arc<glow::Context>,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    /// colores por vértice (sólo si la malla los tiene)
    cbo: Option<glow::Buffer>,
    prog: glow::Program,
    n: i32,
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // no se borra aquí: el contexto activo puede ser otro (ver `GRAVE`)
        let mut dead = vec![Dead::Program(self.prog), Dead::Buffer(self.vbo), Dead::Array(self.vao)];
        dead.extend(self.cbo.map(Dead::Buffer));
        bury(&self.gl, &dead);
    }
}

const VS: &str = "
in vec3 a_pos;
in vec3 a_col;
uniform vec3 u_center;
uniform vec4 u_rot;
uniform vec2 u_scale;
uniform float u_inv;
uniform vec2 u_pan;
uniform float u_persp;
out vec3 v_pos;
out vec3 v_col;
void main() {
    vec3 p = a_pos - u_center;
    float x1 = p.x * u_rot.y - p.y * u_rot.x;
    float y1 = p.x * u_rot.x + p.y * u_rot.y;
    vec3 r = vec3(x1, p.z * u_rot.w + y1 * u_rot.z, y1 * u_rot.w - p.z * u_rot.z);
    v_pos = r;
    v_col = a_col;
    float w = max(1.0 + r.z * u_inv * u_persp, 0.05);
    gl_Position = vec4(r.x * u_scale.x + u_pan.x * w, r.y * u_scale.y + u_pan.y * w, r.z * u_inv, w);
}
";

const FS: &str = "
in vec3 v_pos;
in vec3 v_col;
uniform vec3 u_base;
uniform float u_vcol;
out vec4 o_color;
void main() {
    vec3 n = cross(dFdx(v_pos), dFdy(v_pos));
    float l = length(n);
    if (l < 1e-30) { discard; }
    n /= l;
    vec3 l1 = normalize(vec3(-0.35, 0.55, -0.75));
    vec3 l2 = normalize(vec3(0.6, -0.2, -0.4));
    float lit = min(abs(dot(n, l1)) * 0.75 + abs(dot(n, l2)) * 0.25, 1.0);
    o_color = vec4(mix(u_base, v_col, u_vcol) * (0.22 + 0.78 * lit), 1.0);
}
";

fn build(gl: &Arc<glow::Context>, m: &Mesh) -> Option<Gpu> {
    let (vs_head, fs_head) = match ShaderVersion::get(gl) {
        ShaderVersion::Gl140 => ("#version 140\n", "#version 140\n"),
        ShaderVersion::Es300 => (
            "#version 300 es\nprecision highp float;\n",
            "#version 300 es\n#ifdef GL_FRAGMENT_PRECISION_HIGH\nprecision highp float;\n#else\nprecision mediump float;\n#endif\n",
        ),
        // GL 2.x / ES 2: sin derivadas ni VAO, lo dejamos al software
        _ => return None,
    };
    // SAFETY: se llama desde la callback de pintado (contexto activo); los datos subidos son slices
    // de Rust con su longitud en bytes.
    unsafe {
        let prog = gl.create_program().ok()?;
        let mut shaders = Vec::new();
        for (kind, head, src) in [(glow::VERTEX_SHADER, vs_head, VS), (glow::FRAGMENT_SHADER, fs_head, FS)] {
            let sh = gl.create_shader(kind).ok()?;
            gl.shader_source(sh, &format!("{head}{src}"));
            gl.compile_shader(sh);
            if !gl.get_shader_compile_status(sh) {
                gl.delete_shader(sh);
                for s in shaders {
                    gl.delete_shader(s);
                }
                gl.delete_program(prog);
                return None;
            }
            gl.attach_shader(prog, sh);
            shaders.push(sh);
        }
        gl.bind_attrib_location(prog, 0, "a_pos");
        gl.bind_attrib_location(prog, 1, "a_col");
        gl.link_program(prog);
        let linked = gl.get_program_link_status(prog);
        for s in shaders {
            gl.detach_shader(prog, s);
            gl.delete_shader(s);
        }
        if !linked {
            gl.delete_program(prog);
            return None;
        }
        let vao = gl.create_vertex_array().ok()?;
        let vbo = gl.create_buffer().ok()?;
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        let bytes = std::slice::from_raw_parts(m.tris.as_ptr() as *const u8, m.tris.len() * 4);
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STATIC_DRAW);
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 12, 0);
        // color de cada vértice (el de su triángulo), si la malla lo tiene
        let cbo = match &m.colors {
            Some(cols) => {
                let cbo = gl.create_buffer().ok()?;
                let per_vertex: Vec<f32> = cols.iter().flat_map(|c| {
                    let v = [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0];
                    [v, v, v].into_iter().flatten()
                }).collect();
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(cbo));
                let bytes = std::slice::from_raw_parts(per_vertex.as_ptr() as *const u8, per_vertex.len() * 4);
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STATIC_DRAW);
                gl.enable_vertex_attrib_array(1);
                gl.vertex_attrib_pointer_f32(1, 3, glow::FLOAT, false, 12, 0);
                Some(cbo)
            }
            None => None,
        };
        gl.bind_vertex_array(None);
        gl.bind_buffer(glow::ARRAY_BUFFER, None);
        if gl.get_error() != glow::NO_ERROR {
            gl.delete_program(prog);
            gl.delete_buffer(vbo);
            if let Some(c) = cbo {
                gl.delete_buffer(c);
            }
            gl.delete_vertex_array(vao);
            return None;
        }
        Some(Gpu { gl: gl.clone(), vao, vbo, cbo, prog, n: (m.tris.len() / 3) as i32 })
    }
}

#[derive(Clone, Copy)]
pub struct Cam {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    /// color base de la malla (0..1)
    pub base: [f32; 3],
    /// desplazamiento de la vista (fracciones del lado menor) y perspectiva
    pub pan: [f32; 2],
    pub persp: bool,
    /// segundos de la animación del modelo (si tiene)
    pub time: f32,
}

/// Callback de dibujo para `egui::Shape::Callback`.
pub fn callback(rect: egui::Rect, mesh: Arc<Mesh>, state: Shared, cam: Cam) -> egui::PaintCallback {
    let cb = egui_glow::CallbackFn::new(move |info, painter| {
        let gl = painter.gl();
        sweep(gl);
        let mut st = crate::thumbs::lock(&state);
        if matches!(*st, State::Empty) {
            *st = match mesh.pbr.as_deref().and_then(|p| build_pbr(gl, p)) {
                Some(g) => State::Pbr(g),
                None => match build(gl, &mesh) {
                    Some(g) => State::Ready(g),
                    None => State::Failed,
                },
            };
            #[cfg(feature = "selftest")]
            if std::env::var_os("FB_SHOT").is_some() {
                eprintln!("[trace] visor 3D: {}", match &*st { State::Pbr(_) => "GPU (PBR)", State::Ready(_) => "GPU", _ => "software (GPU no disponible)" });
            }
        }
        let vp = info.viewport_in_pixels();
        let (w, h) = (vp.width_px.max(1) as f32, vp.height_px.max(1) as f32);
        let (sy, cy) = cam.yaw.sin_cos();
        let (sp, cp) = cam.pitch.sin_cos();
        let scale = 0.9 * w.min(h) / (2.0 * mesh.radius) * cam.zoom;
        if let State::Pbr(g) = &*st {
            g.draw(&mesh, (sy, cy, sp, cp), scale, (w, h), &cam);
            return;
        }
        let State::Ready(g) = &*st else { return };
        // SAFETY: dentro de la callback de pintado de egui_glow (contexto activo); programa, búfer y
        // VAO son de este contexto y el número de vértices dibujados es el que se subió en `build`.
        unsafe {
            gl.clear(glow::DEPTH_BUFFER_BIT);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LESS);
            gl.depth_mask(true);
            gl.disable(glow::BLEND);
            gl.disable(glow::CULL_FACE);
            gl.use_program(Some(g.prog));
            let loc = |n: &str| gl.get_uniform_location(g.prog, n);
            gl.uniform_3_f32(loc("u_center").as_ref(), mesh.center[0], mesh.center[1], mesh.center[2]);
            gl.uniform_4_f32(loc("u_rot").as_ref(), sy, cy, sp, cp);
            gl.uniform_2_f32(loc("u_scale").as_ref(), 2.0 * scale / w, 2.0 * scale / h);
            gl.uniform_1_f32(loc("u_inv").as_ref(), 1.0 / (1.5 * mesh.radius));
            gl.uniform_3_f32(loc("u_base").as_ref(), cam.base[0], cam.base[1], cam.base[2]);
            gl.uniform_1_f32(loc("u_vcol").as_ref(), if g.cbo.is_some() { 1.0 } else { 0.0 });
            let side = w.min(h);
            gl.uniform_2_f32(loc("u_pan").as_ref(), 2.0 * cam.pan[0] * side / w, 2.0 * cam.pan[1] * side / h);
            gl.uniform_1_f32(loc("u_persp").as_ref(), if cam.persp { 0.6 } else { 0.0 });
            gl.bind_vertex_array(Some(g.vao));
            gl.draw_arrays(glow::TRIANGLES, 0, g.n);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.disable(glow::DEPTH_TEST);
        }
    });
    egui::PaintCallback { rect, callback: Arc::new(cb) }
}

// ---------------------------------------------------------------------------
// PBR (glTF): metal/rugosidad de Cook-Torrance con entorno procedural y texturas
// ---------------------------------------------------------------------------

const PBR_VS: &str = "
in vec3 a_pos;
in vec3 a_nrm;
in vec2 a_uv;
in vec4 a_col;
uniform vec3 u_center;
uniform vec4 u_rot;
uniform vec2 u_scale;
uniform float u_inv;
uniform vec2 u_pan;
uniform float u_persp;
uniform mat4 u_model;
out vec3 v_pos;
out vec3 v_nrm;
out vec2 v_uv;
out vec4 v_col;
vec3 rot(vec3 p) {
    float x1 = p.x * u_rot.y - p.y * u_rot.x;
    float y1 = p.x * u_rot.x + p.y * u_rot.y;
    return vec3(x1, p.z * u_rot.w + y1 * u_rot.z, y1 * u_rot.w - p.z * u_rot.z);
}
void main() {
    vec3 r = rot((u_model * vec4(a_pos, 1.0)).xyz - u_center);
    v_pos = r;
    v_nrm = rot(normalize(mat3(u_model) * a_nrm + vec3(0.0, 0.0, 1e-20)));
    v_uv = a_uv;
    v_col = a_col;
    float w = max(1.0 + r.z * u_inv * u_persp, 0.05);
    gl_Position = vec4(r.x * u_scale.x + u_pan.x * w, r.y * u_scale.y + u_pan.y * w, r.z * u_inv, w);
}
";

const PBR_FS: &str = "
in vec3 v_pos;
in vec3 v_nrm;
in vec2 v_uv;
in vec4 v_col;
uniform vec4 u_rot;
uniform vec4 u_base;
uniform vec2 u_mr;
uniform vec3 u_emis;
uniform int u_flags;
uniform int u_mode;
uniform float u_cut;
uniform float u_nscale;
uniform float u_ostr;
uniform sampler2D u_t0;
uniform sampler2D u_t1;
uniform sampler2D u_t2;
uniform sampler2D u_t3;
uniform sampler2D u_t4;
out vec4 o_color;
const float PI = 3.14159265;
vec3 rot(vec3 p) {
    float x1 = p.x * u_rot.y - p.y * u_rot.x;
    float y1 = p.x * u_rot.x + p.y * u_rot.y;
    return vec3(x1, p.z * u_rot.w + y1 * u_rot.z, y1 * u_rot.w - p.z * u_rot.z);
}
vec3 srgb(vec3 c) { return pow(c, vec3(2.2)); }
// entorno procedural: cielo, horizonte, suelo y una caja de luz
vec3 env(vec3 d, float rough, vec3 up) {
    float h = dot(d, up);
    vec3 sky = mix(vec3(0.75, 0.82, 0.92), vec3(0.25, 0.42, 0.75), clamp(h, 0.0, 1.0));
    vec3 gnd = mix(vec3(0.42, 0.40, 0.38), vec3(0.14, 0.13, 0.12), clamp(-h, 0.0, 1.0));
    vec3 c = h > 0.0 ? sky : gnd;
    float soft = mix(smoothstep(-0.35, 0.35, h), 0.5, rough);
    c = mix(gnd, sky, soft);
    vec3 sun = normalize(vec3(-0.35, 0.55, -0.75));
    float s = max(dot(d, sun), 0.0);
    float k = mix(900.0, 6.0, rough * rough);
    c += vec3(1.0, 0.95, 0.85) * pow(s, k) * mix(6.0, 0.6, rough);
    return c;
}
float dist_ggx(float nh, float a) { float a2 = a * a; float d = nh * nh * (a2 - 1.0) + 1.0; return a2 / (PI * d * d + 1e-7); }
float vis_smith(float nl, float nv, float a) {
    float k = a * 0.5;
    return 0.25 / ((nl * (1.0 - k) + k) * (nv * (1.0 - k) + k) + 1e-7);
}
void main() {
    vec4 base = u_base * v_col;
    if ((u_flags & 1) != 0) { vec4 t = texture(u_t0, v_uv); base *= vec4(srgb(t.rgb), t.a); }
    if (u_mode == 1 && base.a < u_cut) { discard; }
    float alpha = u_mode == 2 ? base.a : 1.0;
    float metal = u_mr.x;
    float rough = u_mr.y;
    if ((u_flags & 2) != 0) { vec3 t = texture(u_t1, v_uv).rgb; rough *= t.g; metal *= t.b; }
    rough = clamp(rough, 0.045, 1.0);
    metal = clamp(metal, 0.0, 1.0);
    vec3 n = normalize(v_nrm);
    vec3 v = vec3(0.0, 0.0, -1.0);
    if ((u_flags & 4) != 0) {
        vec3 dp1 = dFdx(v_pos); vec3 dp2 = dFdy(v_pos);
        vec2 du1 = dFdx(v_uv); vec2 du2 = dFdy(v_uv);
        vec3 dp2p = cross(dp2, n); vec3 dp1p = cross(n, dp1);
        vec3 t = dp2p * du1.x + dp1p * du2.x;
        vec3 b = dp2p * du1.y + dp1p * du2.y;
        float inv = inversesqrt(max(max(dot(t, t), dot(b, b)), 1e-30));
        vec3 m = texture(u_t2, v_uv).xyz * 2.0 - 1.0;
        m.xy *= u_nscale;
        n = normalize(t * inv * m.x + b * inv * m.y + n * m.z);
    }
    if (dot(n, v) < 0.0) { n = -n; }
    vec3 up = rot(vec3(0.0, 0.0, 1.0));
    float ao = 1.0;
    if ((u_flags & 8) != 0) { ao = 1.0 + u_ostr * (texture(u_t3, v_uv).r - 1.0); }
    vec3 albedo = base.rgb;
    vec3 f0 = mix(vec3(0.04), albedo, metal);
    vec3 diff = albedo * (1.0 - metal);
    float nv = max(dot(n, v), 1e-3);
    float a = rough * rough;
    vec3 col = vec3(0.0);
    vec3 lights[2] = vec3[2](normalize(vec3(-0.35, 0.55, -0.75)), normalize(vec3(0.6, -0.2, -0.4)));
    float power[2] = float[2](3.2, 1.0);
    for (int i = 0; i < 2; i++) {
        vec3 l = lights[i];
        float nl = max(dot(n, l), 0.0);
        vec3 hh = normalize(l + v);
        float nh = max(dot(n, hh), 0.0);
        float vh = max(dot(v, hh), 0.0);
        vec3 f = f0 + (1.0 - f0) * pow(1.0 - vh, 5.0);
        vec3 spec = f * dist_ggx(nh, a) * vis_smith(nl, nv, a);
        col += (diff / PI * (1.0 - f) + spec) * nl * power[i] * PI * 0.35;
    }
    // luz ambiente del entorno
    vec3 irr = env(n, 1.0, up) * 0.55;
    vec3 r = reflect(-v, n);
    vec3 fe = f0 + (max(vec3(1.0 - rough), f0) - f0) * pow(1.0 - nv, 5.0);
    col += diff * irr * ao + env(r, rough, up) * fe * ao * 0.8;
    vec3 em = u_emis;
    if ((u_flags & 16) != 0) { em *= srgb(texture(u_t4, v_uv).rgb); }
    col += em;
    col = col / (col + vec3(1.0)) * 1.25;
    col = pow(clamp(col, 0.0, 1.0), vec3(1.0 / 2.2));
    o_color = vec4(col, alpha);
}
";

struct DrawRange {
    first: i32,
    count: i32,
    material: usize,
    /// primer vértice de la primitiva en el VBO (para subir sus vértices deformados)
    base: usize,
}

pub struct PbrGpu {
    gl: Arc<glow::Context>,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    ebo: glow::Buffer,
    prog: glow::Program,
    tex: Vec<Option<glow::Texture>>,
    white: glow::Texture,
    ranges: Vec<DrawRange>,
}

impl Drop for PbrGpu {
    fn drop(&mut self) {
        // como en `Gpu`: se apunta y se borra en la próxima pasada de su contexto
        let mut dead: Vec<Dead> = self.tex.iter().flatten().map(|t| Dead::Texture(*t)).collect();
        dead.extend([Dead::Texture(self.white), Dead::Program(self.prog), Dead::Buffer(self.vbo), Dead::Buffer(self.ebo), Dead::Array(self.vao)]);
        bury(&self.gl, &dead);
    }
}

fn shader_heads(gl: &glow::Context) -> Option<(&'static str, &'static str)> {
    match ShaderVersion::get(gl) {
        ShaderVersion::Gl140 => Some(("#version 140\n", "#version 140\n")),
        ShaderVersion::Es300 => Some((
            "#version 300 es\nprecision highp float;\n",
            "#version 300 es\n#ifdef GL_FRAGMENT_PRECISION_HIGH\nprecision highp float;\n#else\nprecision mediump float;\n#endif\n",
        )),
        _ => None,
    }
}

fn build_pbr(gl: &Arc<glow::Context>, p: &crate::pbr::Pbr) -> Option<PbrGpu> {
    use crate::pbr::STRIDE;
    let (vs_head, fs_head) = shader_heads(gl)?;
    let mut verts: Vec<f32> = Vec::new();
    let mut idx: Vec<u32> = Vec::new();
    let mut ranges = Vec::new();
    for pr in &p.prims {
        let base = (verts.len() / STRIDE) as u32;
        verts.extend_from_slice(&pr.verts);
        let first = idx.len() as i32;
        idx.extend(pr.indices.iter().map(|i| i + base));
        ranges.push(DrawRange { first, count: pr.indices.len() as i32, material: pr.material, base: base as usize });
    }
    if idx.is_empty() {
        return None;
    }
    // SAFETY: se llama desde la callback de pintado (contexto activo); los datos que se suben son
    // slices de Rust con su longitud en bytes, y los índices se comprueban contra los vértices al
    // construir la malla.
    unsafe {
        let prog = gl.create_program().ok()?;
        let mut shaders = Vec::new();
        for (kind, head, src) in [(glow::VERTEX_SHADER, vs_head, PBR_VS), (glow::FRAGMENT_SHADER, fs_head, PBR_FS)] {
            let sh = gl.create_shader(kind).ok()?;
            gl.shader_source(sh, &format!("{head}{src}"));
            gl.compile_shader(sh);
            if !gl.get_shader_compile_status(sh) {
                #[cfg(feature = "selftest")]
                if std::env::var_os("FB_SHOT").is_some() {
                    eprintln!("[trace] shader PBR: {}", gl.get_shader_info_log(sh));
                }
                gl.delete_shader(sh);
                for s in shaders {
                    gl.delete_shader(s);
                }
                gl.delete_program(prog);
                return None;
            }
            gl.attach_shader(prog, sh);
            shaders.push(sh);
        }
        for (i, n) in ["a_pos", "a_nrm", "a_uv", "a_col"].iter().enumerate() {
            gl.bind_attrib_location(prog, i as u32, n);
        }
        gl.link_program(prog);
        let linked = gl.get_program_link_status(prog);
        for s in shaders {
            gl.detach_shader(prog, s);
            gl.delete_shader(s);
        }
        if !linked {
            gl.delete_program(prog);
            return None;
        }
        let vao = gl.create_vertex_array().ok()?;
        let vbo = gl.create_buffer().ok()?;
        let ebo = gl.create_buffer().ok()?;
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        // con animación deformable los vértices se reescriben en cada fotograma
        let usage = if p.anim.is_some() { glow::DYNAMIC_DRAW } else { glow::STATIC_DRAW };
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, std::slice::from_raw_parts(verts.as_ptr() as *const u8, verts.len() * 4), usage);
        let stride = (STRIDE * 4) as i32;
        for (loc, size, off) in [(0u32, 3, 0), (1, 3, 12), (2, 2, 24), (3, 4, 32)] {
            gl.enable_vertex_attrib_array(loc);
            gl.vertex_attrib_pointer_f32(loc, size, glow::FLOAT, false, stride, off);
        }
        gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ebo));
        gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, std::slice::from_raw_parts(idx.as_ptr() as *const u8, idx.len() * 4), glow::STATIC_DRAW);
        gl.bind_vertex_array(None);
        gl.bind_buffer(glow::ARRAY_BUFFER, None);

        let upload = |w: i32, h: i32, px: &[u8], ws: u32, wt: u32, mips: bool| -> Option<glow::Texture> {
            let t = gl.create_texture().ok()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, w, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(px)));
            if mips {
                gl.generate_mipmap(glow::TEXTURE_2D);
            }
            let min = if mips { glow::LINEAR_MIPMAP_LINEAR } else { glow::LINEAR };
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, min as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, ws as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, wt as i32);
            Some(t)
        };
        let white = upload(1, 1, &[255, 255, 255, 255], glow::CLAMP_TO_EDGE, glow::CLAMP_TO_EDGE, false)?;
        // sólo las texturas que algún material usa
        let mut wanted = vec![false; p.textures.len()];
        for m in &p.materials {
            for t in [m.base_tex, m.mr_tex, m.normal_tex, m.occlusion_tex, m.emissive_tex].into_iter().flatten() {
                wanted[t] = true;
            }
        }
        let mut tex = Vec::new();
        for (i, t) in p.textures.iter().enumerate() {
            let img = p.images.get(t.image).filter(|_| wanted[i]);
            tex.push(img.and_then(|im| upload(im.w as i32, im.h as i32, &im.rgba, t.wrap_s, t.wrap_t, true)));
        }
        gl.bind_texture(glow::TEXTURE_2D, None);
        if gl.get_error() != glow::NO_ERROR {
            for t in tex.iter().flatten() {
                gl.delete_texture(*t);
            }
            gl.delete_texture(white);
            gl.delete_program(prog);
            gl.delete_buffer(vbo);
            gl.delete_buffer(ebo);
            gl.delete_vertex_array(vao);
            return None;
        }
        Some(PbrGpu { gl: gl.clone(), vao, vbo, ebo, prog, tex, white, ranges })
    }
}

impl PbrGpu {
    fn draw(&self, mesh: &Mesh, rot: (f32, f32, f32, f32), scale: f32, size: (f32, f32), cam: &Cam) {
        let Some(p) = mesh.pbr.as_deref() else { return };
        let gl = &*self.gl;
        let (w, h) = size;
        // SAFETY: dentro de la callback de pintado (contexto activo); los rangos dibujados son los
        // que se subieron en `build_pbr`.
        unsafe {
            gl.clear(glow::DEPTH_BUFFER_BIT);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LESS);
            gl.disable(glow::CULL_FACE);
            gl.use_program(Some(self.prog));
            let loc = |n: &str| gl.get_uniform_location(self.prog, n);
            gl.uniform_3_f32(loc("u_center").as_ref(), mesh.center[0], mesh.center[1], mesh.center[2]);
            gl.uniform_4_f32(loc("u_rot").as_ref(), rot.0, rot.1, rot.2, rot.3);
            gl.uniform_2_f32(loc("u_scale").as_ref(), 2.0 * scale / w, 2.0 * scale / h);
            gl.uniform_1_f32(loc("u_inv").as_ref(), 1.0 / (1.5 * mesh.radius));
            let side = w.min(h);
            gl.uniform_2_f32(loc("u_pan").as_ref(), 2.0 * cam.pan[0] * side / w, 2.0 * cam.pan[1] * side / h);
            gl.uniform_1_f32(loc("u_persp").as_ref(), if cam.persp { 0.6 } else { 0.0 });
            for i in 0..5 {
                gl.uniform_1_i32(loc(&format!("u_t{i}")).as_ref(), i);
            }
            let (l_base, l_mr, l_emis, l_flags, l_mode, l_cut, l_ns, l_os) =
                (loc("u_base"), loc("u_mr"), loc("u_emis"), loc("u_flags"), loc("u_mode"), loc("u_cut"), loc("u_nscale"), loc("u_ostr"));
            // pose del instante (animación de nodos) o la de reposo
            let l_model = loc("u_model");
            let poses = p.anim.as_ref().map(|a| a.poses(cam.time, &p.prims));
            // las deformadas (esqueleto, morph targets): sus vértices de este instante al VBO
            if let Some(ps) = &poses {
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
                for ((pose, pr), r) in ps.iter().zip(&p.prims).zip(&self.ranges) {
                    let crate::pbr::Pose::Verts(v) = pose else { continue };
                    let nv = v.len() / 6;
                    if pr.verts.len() != nv * crate::pbr::STRIDE {
                        continue;
                    }
                    let mut full = pr.verts.clone();
                    for i in 0..nv {
                        full[i * crate::pbr::STRIDE..i * crate::pbr::STRIDE + 6].copy_from_slice(&v[i * 6..i * 6 + 6]);
                    }
                    gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, (r.base * crate::pbr::STRIDE * 4) as i32, std::slice::from_raw_parts(full.as_ptr() as *const u8, full.len() * 4));
                }
                gl.bind_buffer(glow::ARRAY_BUFFER, None);
            }
            gl.bind_vertex_array(Some(self.vao));
            // primero opacos y recortes; luego los translúcidos sin escribir profundidad
            for pass in 0..2 {
                gl.depth_mask(pass == 0);
                if pass == 1 {
                    gl.enable(glow::BLEND);
                    gl.blend_func_separate(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA, glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
                } else {
                    gl.disable(glow::BLEND);
                }
                for (ri, r) in self.ranges.iter().enumerate() {
                    let Some(m) = p.materials.get(r.material) else { continue };
                    let model = match poses.as_ref().and_then(|d| d.get(ri)) {
                        Some(crate::pbr::Pose::Rigid(m)) => *m,
                        _ => crate::pbr::IDENT,
                    };
                    gl.uniform_matrix_4_f32_slice(l_model.as_ref(), false, &model);
                    if (m.alpha_mode == 2) != (pass == 1) {
                        continue;
                    }
                    let slots = [m.base_tex, m.mr_tex, m.normal_tex, m.occlusion_tex, m.emissive_tex];
                    let mut flags = 0;
                    for (u, s) in slots.iter().enumerate() {
                        let t = s.and_then(|i| self.tex.get(i).copied().flatten());
                        gl.active_texture(glow::TEXTURE0 + u as u32);
                        gl.bind_texture(glow::TEXTURE_2D, Some(t.unwrap_or(self.white)));
                        if t.is_some() {
                            flags |= 1 << u;
                        }
                    }
                    gl.uniform_4_f32(l_base.as_ref(), m.base[0], m.base[1], m.base[2], m.base[3]);
                    gl.uniform_2_f32(l_mr.as_ref(), m.metallic, m.roughness);
                    gl.uniform_3_f32(l_emis.as_ref(), m.emissive[0], m.emissive[1], m.emissive[2]);
                    gl.uniform_1_i32(l_flags.as_ref(), flags);
                    gl.uniform_1_i32(l_mode.as_ref(), m.alpha_mode as i32);
                    gl.uniform_1_f32(l_cut.as_ref(), m.cutoff);
                    gl.uniform_1_f32(l_ns.as_ref(), m.normal_scale);
                    gl.uniform_1_f32(l_os.as_ref(), m.occlusion_strength);
                    gl.draw_elements(glow::TRIANGLES, r.count, glow::UNSIGNED_INT, r.first * 4);
                }
            }
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.depth_mask(true);
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
        }
    }
}
