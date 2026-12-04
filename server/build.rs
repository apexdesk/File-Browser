//! Embebe en el binario los ficheros de `webui/` (cliente web) si existen.

use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=webui");
    let mut files: Vec<_> = fs::read_dir("webui").map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect()).unwrap_or_default();
    files.sort();
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR");
    // (nombre, tipo, contenido, contenido en gzip, ETag): se comprime aquí una vez, no en cada petición
    let mut out = String::from("#[allow(clippy::type_complexity)]\npub static FILES: &[(&str, &str, &[u8], &[u8], &str)] = &[\n");
    for p in files {
        let Some(name) = p.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
        let ctype = match p.extension().and_then(|e| e.to_str()) {
            Some("html") => "text/html; charset=utf-8",
            Some("js") => "text/javascript; charset=utf-8",
            Some("wasm") => "application/wasm",
            Some("css") => "text/css; charset=utf-8",
            Some("png") => "image/png",
            _ => continue,
        };
        let Ok(abs) = fs::canonicalize(&p) else { continue };
        let Ok(data) = fs::read(&abs) else { continue };
        let gz_path = Path::new(&out_dir).join(format!("{name}.gz"));
        let gz = {
            use std::io::Write;
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
            e.write_all(&data).expect("gzip");
            e.finish().expect("gzip")
        };
        // sólo si ahorra algo (una PNG ya va comprimida)
        let gz = if gz.len() + 64 < data.len() { gz } else { Vec::new() };
        fs::write(&gz_path, &gz).expect("escribir .gz");
        // ETag: FNV-1a de 64 bits del contenido
        let mut h: u64 = 0xcbf29ce484222325;
        for b in &data {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        out.push_str(&format!(
            "    ({name:?}, {ctype:?}, include_bytes!({:?}), include_bytes!({:?}), \"\\\"{h:016x}\\\"\"),\n",
            abs.to_string_lossy(),
            gz_path.to_string_lossy()
        ));
    }
    out.push_str("];\n");
    let dest = Path::new(&out_dir).join("webui.rs");
    fs::write(dest, out).expect("escribir webui.rs");
}
