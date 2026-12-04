//! Lector mínimo de `.DS_Store` (formato «Bud1» del Finder): sólo lo necesario para saber de dónde
//! vino cada elemento de la Papelera de macOS. El Finder guarda, por cada nombre, la carpeta original
//! (`ptbL`, relativa a la raíz del volumen) y el nombre original (`ptbN`). Independiente del sistema:
//! se compila y se prueba en todos.
#![cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]

use std::collections::HashMap;

/// Origen de un elemento de la Papelera: carpeta (desde la raíz del volumen) y nombre original.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PutBack {
    pub folder: Option<String>,
    pub name: Option<String>,
}

struct Rd<'a> {
    d: &'a [u8],
}

impl Rd<'_> {
    fn u32(&self, at: usize) -> Option<u32> {
        self.d.get(at..at.checked_add(4)?).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn utf16(&self, at: usize, units: usize) -> Option<String> {
        let b = self.d.get(at..at.checked_add(units.checked_mul(2)?)?)?;
        Some(String::from_utf16_lossy(&b.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>()))
    }
}

/// Tope de registros y de bloques visitados: un archivo dañado o hostil no cuelga ni agota memoria.
const MAX_RECORDS: usize = 200_000;
const MAX_NODES: usize = 20_000;

/// Los orígenes guardados en un `.DS_Store`, por nombre del elemento (tal como está en la Papelera).
pub fn put_backs(data: &[u8]) -> HashMap<String, PutBack> {
    parse(data).unwrap_or_default()
}

fn parse(data: &[u8]) -> Option<HashMap<String, PutBack>> {
    if data.len() < 36 || data[..4] != [0, 0, 0, 1] || &data[4..8] != b"Bud1" {
        return None;
    }
    // todas las posiciones cuentan desde el byte 4
    let r = Rd { d: data.get(4..)? };
    let info = r.u32(4)? as usize;
    // asignador: número de bloques, sus direcciones (en tandas de 256) y el directorio de nombres
    let nblocks = r.u32(info)? as usize;
    if nblocks > 1 << 20 {
        return None;
    }
    let mut addrs = Vec::with_capacity(nblocks);
    for i in 0..nblocks {
        addrs.push(r.u32(info + 8 + i * 4)?);
    }
    let mut at = info + 8 + nblocks.div_ceil(256).max(1) * 256 * 4;
    let ndirs = r.u32(at)? as usize;
    at += 4;
    let mut dsdb = None;
    for _ in 0..ndirs.min(64) {
        let n = *r.d.get(at)? as usize;
        let name = r.d.get(at + 1..at + 1 + n)?;
        let id = r.u32(at + 1 + n)?;
        at += 1 + n + 4;
        if name == b"DSDB" {
            dsdb = Some(id);
        }
    }
    let block = |id: u32| -> Option<usize> {
        let a = *addrs.get(id as usize)?;
        Some((a & !0x1f) as usize)
    };
    let db = block(dsdb?)?;
    let root = r.u32(db)?;
    let mut out: HashMap<String, PutBack> = HashMap::new();
    let mut stack = vec![root];
    let mut nodes = 0;
    let mut records = 0;
    while let Some(id) = stack.pop() {
        nodes += 1;
        if nodes > MAX_NODES {
            break;
        }
        let mut p = block(id)?;
        let last = r.u32(p)?;
        let count = r.u32(p + 4)? as usize;
        p += 8;
        if last != 0 {
            stack.push(last);
        }
        for _ in 0..count {
            if last != 0 {
                stack.push(r.u32(p)?);
                p += 4;
            }
            records += 1;
            if records > MAX_RECORDS {
                return Some(out);
            }
            let units = r.u32(p)? as usize;
            if units > 1024 {
                return Some(out);
            }
            let name = r.utf16(p + 4, units)?;
            p += 4 + units * 2;
            let code = r.d.get(p..p + 4)?;
            let ty = r.d.get(p + 4..p + 8)?;
            p += 8;
            let mut ustr = None;
            p += match ty {
                b"long" | b"shor" | b"type" => 4,
                b"bool" => 1,
                b"comp" | b"dutc" => 8,
                b"blob" => 4 + r.u32(p)? as usize,
                b"ustr" => {
                    let n = r.u32(p)? as usize;
                    if n > 4096 {
                        return Some(out);
                    }
                    ustr = Some(r.utf16(p + 4, n)?);
                    4 + n * 2
                }
                _ => return Some(out),
            };
            match (code, ustr) {
                (b"ptbL", Some(s)) => out.entry(name).or_default().folder = Some(s),
                (b"ptbN", Some(s)) => out.entry(name).or_default().name = Some(s),
                _ => {}
            }
        }
    }
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn ustr(v: &mut Vec<u8>, s: &str) {
        let u: Vec<u16> = s.encode_utf16().collect();
        v.extend((u.len() as u32).to_be_bytes());
        for x in u {
            v.extend(x.to_be_bytes());
        }
    }

    /// Un `.DS_Store` con una hoja y los registros dados: (nombre, código, tipo, valor ustr o bytes).
    pub(crate) fn build(recs: &[(&str, &[u8; 4], &[u8; 4], Result<&str, &[u8]>)]) -> Vec<u8> {
        // bloques (desde el byte 4): 0x20 info del asignador, 0x800 DSDB, 0x1000 hoja
        let mut leaf = vec![0, 0, 0, 0];
        leaf.extend((recs.len() as u32).to_be_bytes());
        for (name, code, ty, val) in recs {
            ustr(&mut leaf, name);
            leaf.extend(*code);
            leaf.extend(*ty);
            match val {
                Ok(s) => ustr(&mut leaf, s),
                Err(b) => leaf.extend(*b),
            }
        }
        let mut info = Vec::new();
        info.extend(3u32.to_be_bytes());
        info.extend(0u32.to_be_bytes());
        let addrs = [0x20u32 | 5, 0x800 | 11, 0x1000 | 12];
        for i in 0..256 {
            info.extend(addrs.get(i).copied().unwrap_or(0).to_be_bytes());
        }
        info.extend(1u32.to_be_bytes());
        info.push(4);
        info.extend(b"DSDB");
        info.extend(1u32.to_be_bytes());
        let mut body = vec![0u8; 0x2000];
        body[0x20..0x20 + info.len()].copy_from_slice(&info);
        let db = [2u32, 0, recs.len() as u32, 1, 0x1000];
        for (i, v) in db.iter().enumerate() {
            body[0x800 + i * 4..0x804 + i * 4].copy_from_slice(&v.to_be_bytes());
        }
        body[0x1000..0x1000 + leaf.len()].copy_from_slice(&leaf);
        // cabecera: offset y tamaño del bloque de información
        body[0..4].copy_from_slice(b"Bud1");
        body[4..8].copy_from_slice(&0x20u32.to_be_bytes());
        body[8..12].copy_from_slice(&0x800u32.to_be_bytes());
        body[12..16].copy_from_slice(&0x20u32.to_be_bytes());
        let mut out = vec![0, 0, 0, 1];
        out.extend(body);
        out
    }

    #[test]
    fn lee_origenes_de_la_papelera() {
        let f = build(&[
            ("informe 10.22.33.pdf", b"ptbL", b"ustr", Ok("Users/ana/Documents/")),
            ("informe 10.22.33.pdf", b"ptbN", b"ustr", Ok("informe.pdf")),
            ("foto.jpg", b"Iloc", b"blob", Err(&[0, 0, 0, 2, 1, 2])),
            ("foto.jpg", b"ptbL", b"ustr", Ok("Users/ana/Desktop/")),
        ]);
        let m = put_backs(&f);
        assert_eq!(m["informe 10.22.33.pdf"], PutBack { folder: Some("Users/ana/Documents/".into()), name: Some("informe.pdf".into()) });
        assert_eq!(m["foto.jpg"].folder.as_deref(), Some("Users/ana/Desktop/"));
        // basura: nada, sin pánico
        assert!(put_backs(b"\0\0\0\x01Bud1garbage-garbage-garbage-garbage").is_empty());
        let mut cut = f.clone();
        cut.truncate(f.len() / 2 + 3000);
        let _ = put_backs(&cut);
    }
}
