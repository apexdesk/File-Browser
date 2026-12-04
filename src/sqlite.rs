//! Lector mínimo de bases SQLite (sólo lectura): lista las tablas y las primeras filas de cada una.
//! No ejecuta SQL; recorre directamente los árboles B de las tablas (con clave de fila y `WITHOUT
//! ROWID`), lee lo que aún está en el diario `-wal` y muestra el contenido de las tablas FTS.
#[allow(unused_imports)]
use crate::vfs::{KindV as _, PathV as _};
use crate::table::Table;
use crate::vfs::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use crate::i18n::{t, tf};

const MAX_ROWS: usize = 5000;
const MAX_TABLES: usize = 400;
const MAX_COLS: usize = 120;
/// Lectura total de una base (todas las tablas): celdas que se repiten o cadenas de
/// desbordamiento circulares no pueden hacer leer gigas.
const MAX_READ_BYTES: u64 = 128 << 20;
/// Páginas visitadas en total (todas las tablas).
const MAX_VISITS: u32 = 100_000;
/// Bytes de registros que se guardan en un recorrido.
const MAX_KEEP_BYTES: usize = 32 << 20;

struct Db {
    f: File,
    visits: u32,
    page: usize,
    usable: usize,
    pages: u64,
    enc: u32,
    /// bytes leídos hasta ahora
    read: u64,
    /// páginas visitadas en todos los recorridos
    visits_all: u32,
    /// bytes de registros guardados en el recorrido actual
    kept: usize,
    /// diario WAL: el archivo y dónde está la versión más reciente (confirmada) de cada página
    wal: Option<(File, std::collections::HashMap<u64, u64>)>,
    /// filas que el recorrido salta antes de guardar ninguna (páginas siguientes de una tabla): sólo se
    /// cuentan, sin leer su contenido
    skip: usize,
    /// páginas que puede visitar un recorrido (más al ir a una página lejana)
    visit_cap: u32,
}

/// Suma de comprobación de SQLite para el WAL (palabras de 32 bits en el orden del diario).
fn wal_sum(data: &[u8], big: bool, s: (u32, u32)) -> (u32, u32) {
    let (mut s0, mut s1) = s;
    for c in data.chunks_exact(8) {
        let w = |b: &[u8]| if big { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) };
        s0 = s0.wrapping_add(w(&c[..4])).wrapping_add(s1);
        s1 = s1.wrapping_add(w(&c[4..])).wrapping_add(s0);
    }
    (s0, s1)
}

/// Lee el diario `-wal` de la base: las páginas de las transacciones confirmadas (la última versión
/// de cada una) y cuántas páginas tiene la base tras la última. Sin él, una base en modo WAL
/// abierta por otro programa ocultaría los cambios recientes.
fn read_wal(path: &Path, page: usize) -> Option<(File, std::collections::HashMap<u64, u64>, u64)> {
    let mut wp = path.as_os_str().to_owned();
    wp.push("-wal");
    let wp = std::path::PathBuf::from(wp);
    let mut f = crate::thumbs::open_regular(&wp)?;
    let len = f.metadata().ok()?.len();
    let mut h = [0u8; 32];
    f.read_exact(&mut h).ok()?;
    let magic = u32::from_be_bytes([h[0], h[1], h[2], h[3]]);
    if magic & !1 != 0x377f0682 {
        return None;
    }
    let big = magic & 1 == 1;
    if u32::from_be_bytes([h[8], h[9], h[10], h[11]]) as usize != page {
        return None;
    }
    let salt = h[16..20].to_vec();
    let salt2 = h[20..24].to_vec();
    let mut sum = wal_sum(&h[..24], big, (0, 0));
    if sum != (u32::from_be_bytes([h[24], h[25], h[26], h[27]]), u32::from_be_bytes([h[28], h[29], h[30], h[31]])) {
        return None;
    }
    let mut map = std::collections::HashMap::new();
    let mut pending: Vec<(u64, u64)> = Vec::new();
    let mut db_pages = 0u64;
    let frame = 24 + page as u64;
    let mut at = 32u64;
    let mut buf = vec![0u8; page];
    // un diario enorme no se recorre entero (es raro: se vuelca a la base cada ~1000 páginas)
    let mut left = 200_000u32;
    while at + frame <= len && left > 0 {
        left -= 1;
        let mut fh = [0u8; 24];
        if f.seek(SeekFrom::Start(at)).is_err() || f.read_exact(&mut fh).is_err() || f.read_exact(&mut buf).is_err() {
            break;
        }
        // marcos de otra generación del diario (sal distinta) o rotos: ahí termina
        if fh[8..12] != salt[..] || fh[12..16] != salt2[..] {
            break;
        }
        sum = wal_sum(&fh[..8], big, sum);
        sum = wal_sum(&buf, big, sum);
        if sum != (u32::from_be_bytes([fh[16], fh[17], fh[18], fh[19]]), u32::from_be_bytes([fh[20], fh[21], fh[22], fh[23]])) {
            break;
        }
        let pno = u32::from_be_bytes([fh[0], fh[1], fh[2], fh[3]]) as u64;
        let commit = u32::from_be_bytes([fh[4], fh[5], fh[6], fh[7]]) as u64;
        pending.push((pno, at + 24));
        if commit > 0 {
            // transacción confirmada: sus páginas valen
            map.extend(pending.drain(..));
            db_pages = commit;
        }
        at += frame;
    }
    (!map.is_empty()).then_some((f, map, db_pages))
}

#[derive(Clone)]
enum Val {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(usize),
}

impl Val {
    fn show(&self) -> String {
        match self {
            Val::Null => String::new(),
            Val::Int(i) => i.to_string(),
            Val::Real(r) => {
                let s = format!("{r:.6}");
                s.trim_end_matches('0').trim_end_matches('.').to_string()
            }
            Val::Text(s) => {
                let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                if s.chars().count() > 240 { s.chars().take(240).collect::<String>() + "…" } else { s }
            }
            Val::Blob(n) => format!("<blob {n} B>"),
        }
    }
}

fn varint(b: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for i in 0..9 {
        let c = *b.get(i)?;
        if i == 8 {
            return Some(((v << 8) | c as u64, 9));
        }
        v = (v << 7) | (c & 0x7F) as u64;
        if c & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

fn be(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |a, x| (a << 8) | *x as u64)
}

impl Db {
    fn open(path: &Path) -> Option<Db> {
        let mut f = crate::thumbs::open_regular(path)?;
        let mut h = [0u8; 100];
        f.read_exact(&mut h).ok()?;
        if &h[..16] != b"SQLite format 3\0" {
            return None;
        }
        let ps = u16::from_be_bytes([h[16], h[17]]) as usize;
        let page = if ps == 1 { 65536 } else { ps };
        if !page.is_power_of_two() || page < 512 {
            return None;
        }
        let usable = page - h[20] as usize;
        // la especificación exige al menos 480: con menos las restas de las celdas desbordarían
        if usable < 480 {
            return None;
        }
        let len = f.metadata().ok()?.len();
        let mut pages = len / page as u64;
        let enc = u32::from_be_bytes([h[56], h[57], h[58], h[59]]);
        let wal = read_wal(path, page).map(|(wf, map, n)| {
            pages = n.max(1);
            (wf, map)
        });
        let mut db = Db { f, visits: 0, page, usable, pages, enc, read: 0, visits_all: 0, kept: 0, wal, skip: 0, visit_cap: 20_000 };
        // la cabecera (página 1) puede estar más al día en el diario
        if db.wal.as_ref().is_some_and(|w| w.1.contains_key(&1)) {
            if let Some(p1) = db.page(1) {
                db.enc = u32::from_be_bytes([p1[56], p1[57], p1[58], p1[59]]);
            }
            db.read = 0;
        }
        Some(db)
    }

    /// ¿Se ha agotado el presupuesto de lectura?
    fn spent(&self) -> bool {
        self.read.saturating_add(self.page as u64) > MAX_READ_BYTES
    }

    fn page(&mut self, n: u64) -> Option<Vec<u8>> {
        if n == 0 || n > self.pages {
            return None;
        }
        // presupuesto de lectura agotado: se deja de leer (lo ya leído se muestra)
        self.read = self.read.checked_add(self.page as u64).filter(|r| *r <= MAX_READ_BYTES)?;
        let mut v = vec![0u8; self.page];
        // la versión del diario WAL, si la hay, es la vigente
        if let Some((wf, map)) = &mut self.wal {
            if let Some(&off) = map.get(&n) {
                wf.seek(SeekFrom::Start(off)).ok()?;
                wf.read_exact(&mut v).ok()?;
                return Some(v);
            }
        }
        self.f.seek(SeekFrom::Start((n - 1).checked_mul(self.page as u64)?)).ok()?;
        self.f.read_exact(&mut v).ok()?;
        Some(v)
    }

    /// Carga útil completa de una celda (siguiendo las páginas de desbordamiento).
    fn payload(&mut self, page: &[u8], at: usize, total: usize) -> Option<Vec<u8>> {
        self.payload_k(page, at, total, false)
    }

    /// Como `payload`; en un árbol de índice (`index`) cabe menos en la propia página.
    fn payload_k(&mut self, page: &[u8], at: usize, total: usize, index: bool) -> Option<Vec<u8>> {
        let u = self.usable;
        let x = if index { ((u - 12) * 64 / 255) - 23 } else { u - 35 };
        if total <= x {
            return page.get(at..at + total).map(|s| s.to_vec());
        }
        let m = ((u - 12) * 32 / 255) - 23;
        let k = m + (total - m) % (u - 4);
        let local = if k <= x { k } else { m };
        let mut out = page.get(at..at + local)?.to_vec();
        let mut next = be(page.get(at + local..at + local + 4)?);
        // una cadena de desbordamiento no puede tener más páginas que las necesarias (corta ciclos)
        let mut hops = total / (u - 4).max(1) + 2;
        while out.len() < total && next != 0 {
            hops = hops.checked_sub(1)?;
            let p = self.page(next)?;
            let take = (total - out.len()).min(u - 4);
            out.extend_from_slice(p.get(4..4 + take)?);
            next = be(&p[..4]);
        }
        (out.len() == total).then_some(out)
    }

    fn record(&self, b: &[u8]) -> Option<Vec<Val>> {
        let (hl, n) = varint(b)?;
        let hl = usize::try_from(hl).ok().filter(|h| *h <= b.len())?;
        let mut types = Vec::new();
        let mut p = n;
        while p < hl && types.len() < 2000 {
            let (t, k) = varint(b.get(p..)?)?;
            types.push(t);
            p += k;
        }
        let mut q = hl;
        let mut vals = Vec::with_capacity(types.len());
        for t in types {
            let size = match t {
                0 | 8 | 9 => 0,
                1 => 1,
                2 => 2,
                3 => 3,
                4 => 4,
                5 => 6,
                6 | 7 => 8,
                n if n >= 12 => usize::try_from((n - 12) / 2).ok()?,
                _ => return None,
            };
            let end = q.checked_add(size)?;
            let d = b.get(q..end)?;
            q = end;
            vals.push(match t {
                0 => Val::Null,
                8 => Val::Int(0),
                9 => Val::Int(1),
                1..=6 => {
                    let v = be(d);
                    let bits = size * 8;
                    Val::Int(if bits < 64 && v >> (bits - 1) & 1 == 1 { (v as i64) - (1i64 << bits) } else { v as i64 })
                }
                7 => Val::Real(f64::from_bits(be(d))),
                n if n % 2 == 0 => Val::Blob(size),
                _ => Val::Text(match self.enc {
                    2 => String::from_utf16_lossy(&d.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()),
                    3 => String::from_utf16_lossy(&d.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>()),
                    _ => String::from_utf8_lossy(d).into_owned(),
                }),
            });
        }
        Some(vals)
    }

    /// Recorre un árbol B de tabla en orden de clave y entrega (rowid, valores).
    fn walk(&mut self, root: u64, limit: usize, out: &mut Vec<(i64, Vec<Val>)>, depth: u32) -> Option<()> {
        if depth == 0 {
            self.visits = 0;
            self.kept = 0;
        }
        // un archivo con páginas que se apuntan entre sí no puede hacernos dar vueltas sin fin
        self.visits += 1;
        self.visits_all = self.visits_all.saturating_add(1);
        if depth > 12 || out.len() >= limit || self.visits > self.visit_cap || self.visits_all > MAX_VISITS || self.kept >= MAX_KEEP_BYTES {
            return Some(());
        }
        let page = match self.page(root) {
            Some(p) => p,
            None if self.spent() => return Some(()),
            None => return None,
        };
        let hdr = if root == 1 { 100 } else { 0 };
        let kind = *page.get(hdr)?;
        let n = u16::from_be_bytes([*page.get(hdr + 3)?, *page.get(hdr + 4)?]) as usize;
        match kind {
            0x0d => {
                for i in 0..n {
                    if out.len() >= limit || self.kept >= MAX_KEEP_BYTES {
                        break;
                    }
                    if self.skip > 0 {
                        self.skip -= 1;
                        continue;
                    }
                    let cp = u16::from_be_bytes([*page.get(hdr + 8 + 2 * i)?, *page.get(hdr + 9 + 2 * i)?]) as usize;
                    let (size, a) = varint(page.get(cp..)?)?;
                    let (rowid, b) = varint(page.get(cp + a..)?)?;
                    if size > 1 << 20 {
                        continue;
                    }
                    let Some(data) = self.payload(&page, cp + a + b, size as usize) else {
                        // sin presupuesto de lectura: se queda lo que hay
                        if self.spent() {
                            break;
                        }
                        return None;
                    };
                    if let Some(vals) = self.record(&data) {
                        self.kept += data.len();
                        out.push((rowid as i64, vals));
                    }
                }
            }
            0x05 => {
                for i in 0..n {
                    let cp = u16::from_be_bytes([*page.get(hdr + 12 + 2 * i)?, *page.get(hdr + 13 + 2 * i)?]) as usize;
                    let child = be(page.get(cp..cp + 4)?);
                    self.walk(child, limit, out, depth + 1)?;
                    if out.len() >= limit {
                        return Some(());
                    }
                }
                let right = be(page.get(hdr + 8..hdr + 12)?);
                self.walk(right, limit, out, depth + 1)?;
            }
            _ => {}
        }
        Some(())
    }
}

impl Db {
    /// Recorre un árbol B de índice (las tablas `WITHOUT ROWID` se guardan así) en orden.
    fn walk_index(&mut self, root: u64, limit: usize, out: &mut Vec<(i64, Vec<Val>)>, depth: u32) -> Option<()> {
        if depth == 0 {
            self.visits = 0;
            self.kept = 0;
        }
        self.visits += 1;
        self.visits_all = self.visits_all.saturating_add(1);
        if depth > 12 || out.len() >= limit || self.visits > self.visit_cap || self.visits_all > MAX_VISITS || self.kept >= MAX_KEEP_BYTES {
            return Some(());
        }
        let page = match self.page(root) {
            Some(p) => p,
            None if self.spent() => return Some(()),
            None => return None,
        };
        let kind = *page.first()?;
        let n = u16::from_be_bytes([*page.get(3)?, *page.get(4)?]) as usize;
        let interior = kind == 0x02;
        if kind != 0x02 && kind != 0x0a {
            return Some(());
        }
        let head = if interior { 12 } else { 8 };
        for i in 0..n {
            if out.len() >= limit || self.kept >= MAX_KEEP_BYTES {
                return Some(());
            }
            let cp = u16::from_be_bytes([*page.get(head + 2 * i)?, *page.get(head + 1 + 2 * i)?]) as usize;
            let mut at = cp;
            if interior {
                // primero lo que va antes de esta entrada; la entrada misma, después
                let child = be(page.get(cp..cp + 4)?);
                self.walk_index(child, limit, out, depth + 1)?;
                at += 4;
            }
            if self.skip > 0 {
                self.skip -= 1;
                continue;
            }
            let (size, a) = varint(page.get(at..)?)?;
            if size > 1 << 20 {
                continue;
            }
            let Some(data) = self.payload_k(&page, at + a, size as usize, true) else {
                if self.spent() {
                    return Some(());
                }
                return None;
            };
            if out.len() < limit {
                if let Some(vals) = self.record(&data) {
                    self.kept += data.len();
                    out.push((0, vals));
                }
            }
        }
        if interior {
            let right = be(page.get(8..12)?);
            self.walk_index(right, limit, out, depth + 1)?;
        }
        Some(())
    }
}

/// Columnas de la clave primaria de una tabla `WITHOUT ROWID` (por su posición en `cols`).
fn pk_columns(sql: &str, cols: &[String]) -> Vec<usize> {
    let up = sql.to_uppercase();
    let idx = |name: &str| cols.iter().position(|c| c.eq_ignore_ascii_case(name.trim().trim_matches(['"', '`', '[', ']'])));
    // PRIMARY KEY (a, b) como restricción de la tabla
    let mut from = 0;
    while let Some(k) = up[from..].find("PRIMARY KEY") {
        let at = from + k + "PRIMARY KEY".len();
        let rest = sql[at..].trim_start();
        if let Some(r) = rest.strip_prefix('(') {
            if let Some(end) = r.find(')') {
                return r[..end].split(',').filter_map(|c| idx(c.split_whitespace().next().unwrap_or(""))).collect();
            }
        }
        from = at;
    }
    // o como propiedad de una columna
    let body = sql.find('(').map(|o| &sql[o + 1..]).unwrap_or("");
    for seg in body.split(',') {
        let u = seg.to_uppercase();
        if u.contains("PRIMARY KEY") && !u.trim_start().starts_with("PRIMARY") && !u.trim_start().starts_with("CONSTRAINT") {
            let name = seg.trim().split_whitespace().next().unwrap_or("");
            if let Some(i) = idx(name) {
                return vec![i];
            }
        }
    }
    Vec::new()
}

/// Columnas de un `CREATE TABLE` y la posición de la clave de fila (INTEGER PRIMARY KEY).
fn columns(sql: &str) -> (Vec<String>, Option<usize>) {
    let Some(open) = sql.find('(') else { return (Vec::new(), None) };
    let body = &sql[open + 1..];
    let (mut depth, mut seg, mut segs) = (0i32, String::new(), Vec::new());
    for c in body.chars() {
        match c {
            '(' => {
                depth += 1;
                seg.push(c);
            }
            ')' if depth == 0 => break,
            ')' => {
                depth -= 1;
                seg.push(c);
            }
            ',' if depth == 0 => segs.push(std::mem::take(&mut seg)),
            _ => seg.push(c),
        }
    }
    segs.push(seg);
    let mut cols = Vec::new();
    let mut rowid = None;
    for s in segs {
        let s = s.trim();
        let up = s.to_uppercase();
        if ["PRIMARY", "UNIQUE", "FOREIGN", "CHECK", "CONSTRAINT"].iter().any(|k| up.starts_with(k)) {
            continue;
        }
        let name = if let Some(r) = s.strip_prefix(['"', '`', '[']) {
            r.split(['"', '`', ']']).next().unwrap_or("").to_string()
        } else {
            s.split_whitespace().next().unwrap_or("").to_string()
        };
        if up.contains("INTEGER") && up.contains("PRIMARY KEY") {
            rowid = Some(cols.len());
        }
        cols.push(name);
    }
    (cols, rowid)
}

/// Filas que se leen de una vez (una «página» de la tabla).
pub const PAGE_ROWS: usize = MAX_ROWS;

/// Tablas de la base: (nombre, contenido de las primeras filas).
pub fn read(path: &Path) -> Result<Vec<(String, Table)>, String> {
    let fail = || crate::i18n::t("No se pudo mostrar el documento").to_string();
    let mut db = Db::open(path).ok_or_else(fail)?;
    let mut master = Vec::new();
    db.walk(1, 5000, &mut master, 0).ok_or_else(fail)?;
    let mut out = Vec::new();
    for (_, v) in master {
        if out.len() >= MAX_TABLES {
            break;
        }
        if let Some(t) = load_table(&mut db, &v, 0) {
            out.push(t);
        }
    }
    if out.is_empty() {
        return Err(crate::i18n::t("Sin datos").into());
    }
    Ok(out)
}

/// Las filas de la tabla `name` desde la `offset` (la página siguiente o anterior de una tabla grande).
pub fn read_page(path: &Path, name: &str, offset: usize) -> Result<Table, String> {
    let fail = || crate::i18n::t("No se pudo mostrar el documento").to_string();
    let mut db = Db::open(path).ok_or_else(fail)?;
    let mut master = Vec::new();
    db.walk(1, 5000, &mut master, 0).ok_or_else(fail)?;
    let v = master.into_iter().map(|(_, v)| v).find(|v| matches!(v.get(1), Some(Val::Text(n)) if n == name)).ok_or_else(fail)?;
    // saltar muchas filas visita muchas páginas (sólo sus punteros, sin leer las filas)
    db.visit_cap = MAX_VISITS;
    db.visits_all = 0;
    load_table(&mut db, &v, offset).map(|(_, t)| t).ok_or_else(fail)
}

/// Una tabla del catálogo (fila de `sqlite_master`), desde la fila `offset`.
fn load_table(db: &mut Db, v: &[Val], offset: usize) -> Option<(String, Table)> {
    let (Some(Val::Text(ty)), Some(Val::Text(name))) = (v.first(), v.get(1)) else { return None };
    let sql_up = match v.get(4) {
        Some(Val::Text(s)) => s.to_uppercase(),
        _ => String::new(),
    };
    // tabla virtual (raíz 0): FTS guarda el texto en «<nombre>_content», que se muestra con sus
    // columnas; las demás (R-Tree…) se dicen tal cual
    if ty == "table" && sql_up.starts_with("CREATE VIRTUAL") {
        let fts = sql_up.contains("USING FTS");
        let note = if fts { tf("Tabla de búsqueda de texto: su contenido está en «{}»", &[&format!("{name}_content")]) } else { t("Tabla virtual: sin vista previa").to_string() };
        return Some((name.clone(), Table { head: vec![note], ..Default::default() }));
    }
    let Some(Val::Int(root)) = v.get(3) else { return None };
    if ty != "table" || name.starts_with("sqlite_") || *root <= 0 {
        return None;
    }
    let sql = match v.get(4) {
        Some(Val::Text(s)) => s.clone(),
        _ => String::new(),
    };
    let up = sql.to_uppercase();
    let without_rowid = up.contains("WITHOUT ROWID");
    let (mut cols, rowid_col) = columns(&sql);
    let mut rows = Vec::new();
    db.skip = offset;
    if without_rowid {
        db.walk_index(*root as u64, MAX_ROWS + 1, &mut rows, 0);
        // el registro guarda primero la clave primaria y luego el resto, en su orden
        let pk = pk_columns(&sql, &cols);
        if !pk.is_empty() {
            let mut order = pk.clone();
            order.extend((0..cols.len()).filter(|c| !pk.contains(c)));
            cols = order.iter().map(|&c| cols[c].clone()).collect();
        }
    } else {
        db.walk(*root as u64, MAX_ROWS + 1, &mut rows, 0);
    }
    db.skip = 0;
    let rowid_col = if without_rowid { None } else { rowid_col };
    let truncated = rows.len() > MAX_ROWS || db.kept >= MAX_KEEP_BYTES;
    rows.truncate(MAX_ROWS);
    let width = rows.iter().map(|r| r.1.len()).max().unwrap_or(0).max(cols.len()).min(MAX_COLS);
    while cols.len() < width {
        cols.push(format!("c{}", cols.len() + 1));
    }
    cols.truncate(width);
    let body = rows
        .into_iter()
        .map(|(id, mut vals)| {
            if let Some(c) = rowid_col {
                if matches!(vals.get(c), Some(Val::Null)) {
                    vals[c] = Val::Int(id);
                }
            }
            vals.truncate(width);
            let mut row: Vec<String> = vals.iter().map(|v| v.show()).collect();
            row.resize(width, String::new());
            row
        })
        .collect();
    Some((name.clone(), Table { head: cols, rows: body, truncated, offset, paged: true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_and_columns() {
        assert_eq!(varint(&[0x81, 0x00]), Some((128, 2)));
        assert_eq!(varint(&[0x05]), Some((5, 1)));
        let (c, r) = columns("CREATE TABLE t (id INTEGER PRIMARY KEY, \"nombre\" TEXT, x NUMERIC(10,2), PRIMARY KEY(id))");
        assert_eq!(c, ["id", "nombre", "x"]);
        assert_eq!(r, Some(0));
    }

    fn put_varint(out: &mut Vec<u8>, v: u64) {
        let mut g = Vec::new();
        let mut x = v;
        loop {
            g.push((x & 0x7F) as u8);
            x >>= 7;
            if x == 0 {
                break;
            }
        }
        for (i, b) in g.iter().rev().enumerate() {
            out.push(if i + 1 < g.len() { b | 0x80 } else { *b });
        }
    }

    /// Página 1 con 5 000 celdas que apuntan a la misma celda de 1 MB cuyo desbordamiento
    /// es una página que se apunta a sí misma.
    #[test]
    fn aliased_cells_and_overflow_cycle_are_budgeted() {
        let ps = 65536usize;
        let mut f = vec![0u8; ps * 3];
        f[..16].copy_from_slice(b"SQLite format 3\0");
        f[16..18].copy_from_slice(&1u16.to_be_bytes()); // 1 = 65 536
        f[56..60].copy_from_slice(&1u32.to_be_bytes());
        let n = 5000u16;
        f[100] = 0x0d;
        f[103..105].copy_from_slice(&n.to_be_bytes());
        let cp = 20_000usize;
        for i in 0..n as usize {
            f[108 + 2 * i..110 + 2 * i].copy_from_slice(&(cp as u16).to_be_bytes());
        }
        let total = 1u64 << 20;
        let mut cell = Vec::new();
        put_varint(&mut cell, total);
        put_varint(&mut cell, 1);
        // registro: cabecera de 5 bytes con un texto que ocupa el resto
        let mut rec = Vec::new();
        rec.push(5);
        put_varint(&mut rec, 2 * (total - 5) + 13);
        assert_eq!(rec.len(), 5);
        rec.resize(8199, b'a');
        cell.extend_from_slice(&rec);
        cell.extend_from_slice(&3u32.to_be_bytes());
        f[cp..cp + cell.len()].copy_from_slice(&cell);
        // la página 3 de desbordamiento apunta a sí misma
        f[2 * ps..2 * ps + 4].copy_from_slice(&3u32.to_be_bytes());
        for b in &mut f[2 * ps + 4..] {
            *b = b'b';
        }
        let dir = std::env::temp_dir().join(format!("fb-sqlite-budget-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("x.sqlite");
        std::fs::write(&p, &f).unwrap();
        let t = std::time::Instant::now();
        let mut db = Db::open(&p).unwrap();
        let mut out = Vec::new();
        assert!(db.walk(1, 5000, &mut out, 0).is_some());
        assert!(db.read <= MAX_READ_BYTES);
        assert!(!out.is_empty() && out.len() <= MAX_KEEP_BYTES / (1 << 20) + 1, "{}", out.len());
        // la lectura completa termina y no encuentra tablas
        assert!(read(&p).is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(20), "{:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
