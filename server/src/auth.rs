//! Usuario y contraseña opcionales (`--user`): HTTP Basic además del token del enlace.
use std::io::{self, BufRead, Write};

pub struct Creds {
    user: String,
    pass: String,
}

impl Creds {
    pub fn new(user: String, pass: String) -> Creds {
        Creds { user, pass }
    }

    /// ¿Es válida la cabecera `Authorization`? Compara en tiempo constante.
    pub fn check(&self, header: Option<&str>) -> bool {
        let Some(h) = header else { return false };
        let Some((scheme, b64)) = h.split_once(' ') else { return false };
        if !scheme.eq_ignore_ascii_case("basic") {
            return false;
        }
        let Some(raw) = b64_decode(b64.trim()) else { return false };
        let Ok(raw) = String::from_utf8(raw) else { return false };
        let Some((u, p)) = raw.split_once(':') else { return false };
        let a = crate::server::ct_eq(u, &self.user);
        let b = crate::server::ct_eq(p, &self.pass);
        a & b
    }
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Contraseña: variable `FB_PASSWORD`, o archivo (`--password-file`), o se pregunta sin eco.
/// Nunca por la línea de órdenes (se vería en `ps`).
pub fn read_password(file: Option<&str>) -> Result<String, String> {
    let p = if let Some(f) = file {
        std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?
    } else if let Ok(v) = std::env::var("FB_PASSWORD") {
        scrub_env();
        v
    } else {
        prompt()?
    };
    let p = p.trim_end_matches(['\r', '\n']).to_string();
    if p.len() < 8 {
        return Err("la contraseña debe tener al menos 8 caracteres".into());
    }
    Ok(p)
}

/// Saca `FB_PASSWORD` del entorno una vez leída: no la heredan procesos hijos ni la ve quien lea el
/// entorno del proceso. Se llama al arrancar, con un solo hilo.
fn scrub_env() {
    // En Linux `/proc/<pid>/environ` lee el bloque original de la pila, que `remove_var` no toca: se
    // sobrescribe antes el valor en su sitio (getenv devuelve un puntero a ese bloque).
    #[cfg(target_os = "linux")]
    // SAFETY: un solo hilo; se sobrescriben exactamente los `strlen` bytes del valor, sin cambiar su tamaño
    unsafe {
        let v = libc::getenv(c"FB_PASSWORD".as_ptr());
        if !v.is_null() {
            std::ptr::write_bytes(v.cast::<u8>(), b'x', libc::strlen(v));
        }
    }
    // SAFETY: al arrancar, antes de crear ningún hilo
    unsafe { std::env::remove_var("FB_PASSWORD") };
}

fn prompt() -> Result<String, String> {
    eprint!("Contraseña para entrar por web: ");
    let _ = io::stderr().flush();
    #[cfg(unix)]
    let _echo = NoEcho::new();
    #[cfg(windows)]
    let _echo = crate::win::NoEcho::new();
    let mut l = String::new();
    io::stdin().lock().read_line(&mut l).map_err(|e| e.to_string())?;
    eprintln!();
    Ok(l)
}

#[cfg(unix)]
struct NoEcho(Option<libc::termios>);

#[cfg(unix)]
impl NoEcho {
    fn new() -> NoEcho {
        // SAFETY: termios sobre la entrada estándar; si no es un terminal, falla y no se toca nada
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return NoEcho(None);
            }
            let old = t;
            t.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &t);
            NoEcho(Some(old))
        }
    }
}

#[cfg(unix)]
impl Drop for NoEcho {
    fn drop(&mut self) {
        if let Some(t) = &self.0 {
            // SAFETY: restaura lo guardado en `new`
            unsafe { libc::tcsetattr(0, libc::TCSANOW, t) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic() {
        let c = Creds::new("ana".into(), "s3cret:pass".into());
        // ana:s3cret:pass
        assert!(c.check(Some("Basic YW5hOnMzY3JldDpwYXNz")));
        assert!(!c.check(Some("Basic YW5hOnMzY3JldA==")));
        assert!(c.check(Some("BASIC YW5hOnMzY3JldDpwYXNz")));
        assert!(!c.check(Some("Bearer x")));
        assert!(!c.check(None));
    }

    /// Cambiar el entorno con otros hilos de prueba en marcha no es seguro (`set_var`/`remove_var`
    /// mientras otro hilo lee una variable): la prueba se repite en un proceso hijo que ya arranca con
    /// `FB_PASSWORD` y ejecuta solo esta prueba, en un único hilo.
    #[test]
    fn la_variable_de_la_contrasena_no_se_queda_en_el_entorno() {
        const NAME: &str = "auth::tests::la_variable_de_la_contrasena_no_se_queda_en_el_entorno";
        if std::env::var_os("FB_TEST_CHILD").is_some() {
            assert_eq!(read_password(None).unwrap(), "una-clave-larga");
            assert!(std::env::var_os("FB_PASSWORD").is_none());
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--test-threads=1", "--nocapture"])
            .env("FB_TEST_CHILD", "1")
            .env("FB_PASSWORD", "una-clave-larga")
            .output()
            .unwrap();
        let txt = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && txt.contains("1 passed"), "{txt}{}", String::from_utf8_lossy(&out.stderr));
    }
}
