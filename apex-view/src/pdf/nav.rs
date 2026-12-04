//! A PDF's navigation: its outline (bookmarks) and the links on its pages.

use std::collections::HashSet;

use super::file::{PageRef, PdfFile};
use super::obj::{Dict, Obj};
use crate::{Link, LinkTarget, OutlineItem};

/// Outline entries read at most (a cyclic or huge outline stops there).
const MAX_ITEMS: usize = 5000;
const MAX_DEPTH: u32 = 32;

/// The page a page object (by object number) is.
fn page_of(pages: &[PageRef], id: u32) -> Option<usize> {
    pages.iter().position(|p| p.id == Some(id))
}

/// Looks `key` up in a name tree (`/Names` pairs, `/Kids` below).
fn name_tree(f: &PdfFile, node: &Dict, key: &[u8], depth: u32, seen: &mut HashSet<u32>) -> Option<Obj> {
    if depth > 24 {
        return None;
    }
    if let Obj::Array(a) = f.key(node, "Names") {
        for pair in a.chunks(2) {
            if let [k, v] = pair
                && f.resolve(k).bytes() == Some(key)
            {
                return Some(f.resolve(v));
            }
        }
    }
    if let Obj::Array(kids) = f.key(node, "Kids") {
        for k in kids {
            if let Obj::Ref(n, _) = &k
                && !seen.insert(*n)
            {
                continue;
            }
            let Some(kd) = f.resolve(&k).dict().cloned() else { continue };
            // the limits say whether the key can be under this kid
            if let Obj::Array(l) = f.key(&kd, "Limits")
                && let (Some(lo), Some(hi)) = (l.first().map(|o| f.resolve(o)), l.get(1).map(|o| f.resolve(o)))
                && let (Some(lo), Some(hi)) = (lo.bytes(), hi.bytes())
                && (key < lo || key > hi)
            {
                continue;
            }
            if let Some(v) = name_tree(f, &kd, key, depth + 1, seen) {
                return Some(v);
            }
        }
    }
    None
}

/// The page a destination goes to: an explicit `[page /XYZ …]`, or a
/// name looked up in the catalog's `/Dests` or `/Names /Dests`.
fn dest_page(f: &PdfFile, pages: &[PageRef], dest: &Obj, depth: u32) -> Option<usize> {
    if depth > 4 {
        return None;
    }
    match f.resolve(dest) {
        Obj::Array(a) => match a.first()? {
            Obj::Ref(n, _) => page_of(pages, *n),
            // a page number (remote destinations; some writers use it locally)
            Obj::Int(i) => usize::try_from(*i).ok().filter(|&i| i < pages.len()),
            _ => None,
        },
        // `<< /D [...] >>` as named destinations sometimes are
        Obj::Dict(d) => dest_page(f, pages, d.get("D")?, depth + 1),
        o @ (Obj::Name(_) | Obj::Str(_)) => {
            let key: Vec<u8> = match &o {
                Obj::Name(n) => n.as_bytes().to_vec(),
                Obj::Str(s) => s.clone(),
                _ => return None,
            };
            let cat = f.catalog()?;
            if let Some(d) = f.key_dict(&cat, "Dests")
                && let Some(v) = d.0.iter().find(|(k, _)| k.as_bytes() == key.as_slice()).map(|(_, v)| v.clone())
            {
                return dest_page(f, pages, &v, depth + 1);
            }
            let names = f.key_dict(&cat, "Names")?;
            let tree = f.key_dict(&names, "Dests")?;
            let v = name_tree(f, &tree, &key, 0, &mut HashSet::new())?;
            dest_page(f, pages, &v, depth + 1)
        }
        _ => None,
    }
}

/// Where an outline item or a link annotation goes: its `/Dest`, or its
/// action (`/GoTo`, `/URI`).
fn target(f: &PdfFile, pages: &[PageRef], d: &Dict) -> Option<LinkTarget> {
    if let Some(dest) = d.get("Dest") {
        return dest_page(f, pages, dest, 0).map(LinkTarget::Page);
    }
    let a = f.key_dict(d, "A")?;
    match f.key(&a, "S").name()? {
        "GoTo" => dest_page(f, pages, a.get("D")?, 0).map(LinkTarget::Page),
        "URI" => {
            let u = f.key(&a, "URI");
            let s = String::from_utf8_lossy(u.bytes()?).trim().to_string();
            // only what a browser opens safely
            let low = s.to_ascii_lowercase();
            (low.starts_with("http://") || low.starts_with("https://") || low.starts_with("mailto:")).then_some(LinkTarget::Uri(s))
        }
        _ => None,
    }
}

/// The document's outline, depth first, as shown in a viewer's side bar.
pub(crate) fn outline(f: &PdfFile, pages: &[PageRef]) -> Vec<OutlineItem> {
    let mut out = Vec::new();
    let Some(cat) = f.catalog() else { return out };
    let Some(root) = f.key_dict(&cat, "Outlines") else { return out };
    let mut seen = HashSet::new();
    let mut stack: Vec<(Obj, u32)> = Vec::new();
    if let Some(first) = root.get("First") {
        stack.push((first.clone(), 0));
    }
    // siblings are a chain (/Next), children start at /First: a stack in
    // pre-order (child before the next sibling), so a long or cyclic
    // outline neither recurses deeply nor loops
    while let Some((n, level)) = stack.pop() {
        if out.len() >= MAX_ITEMS {
            break;
        }
        if let Obj::Ref(id, _) = n
            && !seen.insert(id)
        {
            continue;
        }
        let Some(d) = f.resolve(&n).dict().cloned() else { continue };
        let title = f.key(&d, "Title").bytes().map(super::text_string).unwrap_or_default();
        let title = title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string();
        let page = match target(f, pages, &d) {
            Some(LinkTarget::Page(p)) => Some(p),
            _ => None,
        };
        out.push(OutlineItem { level, title, page });
        if let Some(next) = d.get("Next") {
            stack.push((next.clone(), level));
        }
        if level < MAX_DEPTH
            && let Some(first) = d.get("First")
        {
            stack.push((first.clone(), level + 1));
        }
    }
    out
}

/// The links on a page: where each is (fractions of the page as shown,
/// top-left origin) and where it goes.
pub(crate) fn links(f: &PdfFile, pages: &[PageRef], page: usize, matrix: vello_cpu::kurbo::Affine, size: (f64, f64)) -> Vec<Link> {
    let mut out = Vec::new();
    let Some(p) = pages.get(page) else { return out };
    let Obj::Array(annots) = f.key(&p.dict, "Annots") else { return out };
    for a in annots.iter().take(2000) {
        let Some(d) = f.resolve(a).dict().cloned() else { continue };
        if f.key(&d, "Subtype").name() != Some("Link") {
            continue;
        }
        let r = f.nums(&f.key(&d, "Rect"));
        if r.len() != 4 {
            continue;
        }
        let Some(to) = target(f, pages, &d) else { continue };
        let (w, h) = (size.0.max(1.0), size.1.max(1.0));
        let corners = [(r[0], r[1]), (r[2], r[3]), (r[0], r[3]), (r[2], r[1])].map(|(x, y)| matrix * vello_cpu::kurbo::Point::new(x, y));
        let x0 = corners.iter().map(|q| q.x).fold(f64::MAX, f64::min) / w;
        let x1 = corners.iter().map(|q| q.x).fold(f64::MIN, f64::max) / w;
        let y0 = corners.iter().map(|q| q.y).fold(f64::MAX, f64::min) / h;
        let y1 = corners.iter().map(|q| q.y).fold(f64::MIN, f64::max) / h;
        if !(x1 > x0 && y1 > y0) {
            continue;
        }
        out.push(Link { rect: [x0.clamp(0.0, 1.0) as f32, y0.clamp(0.0, 1.0) as f32, x1.clamp(0.0, 1.0) as f32, y1.clamp(0.0, 1.0) as f32], target: to });
    }
    out
}
