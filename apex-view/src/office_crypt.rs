//! Office files protected with a password (ECMA-376 encryption): an OLE
//! file holding `EncryptionInfo` and `EncryptedPackage`, the package being
//! the usual zip once decrypted. Both kinds Office writes are read: Agile
//! (Office 2010 and later; AES with SHA-1/256/384/512) and Standard
//! (Office 2007; AES-ECB with SHA-1).

use sha2::Digest as _;

use crate::crypto::{Aes, cbc_decrypt};
use crate::ole::Ole;
use crate::{Error, Limits};

/// Spins of the key derivation accepted at most (Office uses 100 000): a
/// file asking for billions would hang the reader.
const MAX_SPIN: u32 = 10_000_000;

/// The package inside `data`, decrypted with `password`.
pub(crate) fn decrypt(data: &[u8], password: &str, limits: &Limits) -> Result<Vec<u8>, Error> {
    let ole = Ole::open(data, limits)?;
    let info = ole.stream("EncryptionInfo").ok_or(Error::Unsupported)?;
    let pkg = ole.stream("EncryptedPackage").ok_or(Error::Unsupported)?;
    if info.len() < 8 || pkg.len() < 8 {
        return Err(Error::Malformed("broken encryption header".into()));
    }
    let (major, minor) = (u16::from_le_bytes([info[0], info[1]]), u16::from_le_bytes([info[2], info[3]]));
    let size = u64::from_le_bytes(pkg[..8].try_into().unwrap_or_default());
    if size > limits.max_file_bytes.saturating_mul(4) {
        return Err(Error::TooLarge);
    }
    let body = &pkg[8..];
    let mut out = match (major, minor) {
        (4, 4) => agile(&info[8..], body, password)?,
        (2..=4, 2) => standard(&info[8..], body, password)?,
        _ => return Err(Error::Unsupported),
    };
    out.truncate(size as usize);
    Ok(out)
}

// ---------------------------------------------------------------- hashes

#[derive(Clone, Copy)]
enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    fn by_name(n: &str) -> Option<Hash> {
        Some(match n.to_ascii_uppercase().replace('-', "").as_str() {
            "SHA1" => Hash::Sha1,
            "SHA256" => Hash::Sha256,
            "SHA384" => Hash::Sha384,
            "SHA512" => Hash::Sha512,
            _ => return None,
        })
    }

    fn of(self, parts: &[&[u8]]) -> Vec<u8> {
        match self {
            Hash::Sha1 => {
                let mut v = Vec::new();
                for p in parts {
                    v.extend_from_slice(p);
                }
                sha1(&v).to_vec()
            }
            Hash::Sha256 => parts.iter().fold(sha2::Sha256::new(), |h, p| h.chain_update(p)).finalize().to_vec(),
            Hash::Sha384 => parts.iter().fold(sha2::Sha384::new(), |h, p| h.chain_update(p)).finalize().to_vec(),
            Hash::Sha512 => parts.iter().fold(sha2::Sha512::new(), |h, p| h.chain_update(p)).finalize().to_vec(),
        }
    }
}

/// SHA-1 (only for the key derivation of Office files).
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// `v` cut or padded (with 0x36) to `n` bytes, as the key and IV
/// derivations ask.
fn fit(mut v: Vec<u8>, n: usize) -> Vec<u8> {
    v.resize(n, 0x36);
    v
}

// ---------------------------------------------------------------- agile

fn b64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let clean: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=').collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for q in clean.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in q.iter().enumerate() {
            acc |= val(c)? << (18 - 6 * i);
        }
        let n = match q.len() {
            4 => 3,
            3 => 2,
            2 => 1,
            _ => return None,
        };
        out.extend_from_slice(&acc.to_be_bytes()[1..1 + n]);
    }
    Some(out)
}

/// The attributes of the first element named `name` (any prefix).
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(i) = xml[from..].find(name) {
        let at = from + i;
        let before = xml[..at].chars().next_back();
        let after = xml[at + name.len()..].chars().next();
        if matches!(before, Some('<' | ':')) && after.is_some_and(|c| c.is_whitespace() || c == '/' || c == '>') {
            let end = xml[at..].find('>')? + at;
            return Some(&xml[at + name.len()..end]);
        }
        from = at + name.len();
    }
    None
}

fn attr<'a>(el: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(i) = el[from..].find(name) {
        let at = from + i;
        let rest = &el[at + name.len()..];
        let ok_before = at == 0 || el[..at].ends_with(char::is_whitespace);
        if ok_before && let Some(r) = rest.trim_start().strip_prefix('=') {
            let r = r.trim_start();
            let q = r.chars().next()?;
            if q == '"' || q == '\'' {
                let v = &r[1..];
                return v.find(q).map(|e| &v[..e]);
            }
        }
        from = at + name.len();
    }
    None
}

fn agile(xml: &[u8], body: &[u8], password: &str) -> Result<Vec<u8>, Error> {
    let bad = || Error::Malformed("broken encryption description".into());
    let xml = String::from_utf8_lossy(xml);
    let kd = element(&xml, "keyData").ok_or_else(bad)?;
    let ek = element(&xml, "encryptedKey").ok_or_else(bad)?;
    let num = |el: &str, n: &str| attr(el, n).and_then(|v| v.trim().parse::<u32>().ok()).ok_or_else(bad);
    let bin = |el: &str, n: &str| attr(el, n).and_then(b64).ok_or_else(bad);
    for el in [kd, ek] {
        if !attr(el, "cipherAlgorithm").is_some_and(|a| a.eq_ignore_ascii_case("AES")) || !attr(el, "cipherChaining").is_some_and(|c| c.eq_ignore_ascii_case("ChainingModeCBC")) {
            return Err(Error::Unsupported);
        }
    }
    let hk = Hash::by_name(attr(ek, "hashAlgorithm").unwrap_or("")).ok_or(Error::Unsupported)?;
    let hd = Hash::by_name(attr(kd, "hashAlgorithm").unwrap_or("")).ok_or(Error::Unsupported)?;
    let spin = num(ek, "spinCount")?;
    if spin > MAX_SPIN {
        return Err(Error::Unsupported);
    }
    let key_bytes = (num(ek, "keyBits")? / 8) as usize;
    let block = num(ek, "blockSize")? as usize;
    let salt = bin(ek, "saltValue")?;
    // H0 = H(salt + password), then `spin` rounds of H(i + H)
    let mut h = hk.of(&[&salt, &utf16(password)]);
    for i in 0..spin {
        h = hk.of(&[&i.to_le_bytes(), &h]);
    }
    let derive = |blk: &[u8]| fit(hk.of(&[&h, blk]), key_bytes);
    let iv = fit(salt.clone(), block);
    let dec = |blk: &[u8], name: &str| -> Result<Vec<u8>, Error> { cbc_decrypt(&derive(blk), &iv, &bin(ek, name)?).map_err(|_| bad()) };
    let input = dec(&[0xfe, 0xa7, 0xd2, 0x76, 0x3b, 0x4b, 0x9e, 0x79], "encryptedVerifierHashInput")?;
    let value = dec(&[0xd7, 0xaa, 0x0f, 0x6d, 0x30, 0x61, 0x34, 0x4e], "encryptedVerifierHashValue")?;
    let salt_size = num(ek, "saltSize")? as usize;
    let hash_size = num(ek, "hashSize")? as usize;
    let check = hk.of(&[input.get(..salt_size).ok_or_else(bad)?]);
    if check.get(..hash_size) != value.get(..hash_size) || check.len() < hash_size {
        return Err(Error::WrongPassword);
    }
    let secret = dec(&[0x14, 0x6e, 0x0b, 0xe7, 0xab, 0xac, 0xd0, 0xd6], "encryptedKeyValue")?;
    let secret = secret.get(..(num(kd, "keyBits")? / 8) as usize).ok_or_else(bad)?.to_vec();
    let data_salt = bin(kd, "saltValue")?;
    let data_block = num(kd, "blockSize")? as usize;
    // segments of 4096 bytes, each with its own IV: H(salt + segment number)
    let mut out = Vec::with_capacity(body.len());
    for (i, seg) in body.chunks(4096).enumerate() {
        let iv = fit(hd.of(&[&data_salt, &(i as u32).to_le_bytes()]), data_block);
        out.extend(cbc_decrypt(&secret, &iv, seg).map_err(|_| bad())?);
    }
    Ok(out)
}

// ---------------------------------------------------------------- standard

fn standard(info: &[u8], body: &[u8], password: &str) -> Result<Vec<u8>, Error> {
    let bad = || Error::Malformed("broken encryption header".into());
    let u32_at = |b: &[u8], i: usize| b.get(i..i + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]])).ok_or_else(bad);
    // after the version: flags, header size, header, verifier
    let header_size = u32_at(info, 4)? as usize;
    let header = info.get(8..8 + header_size).ok_or_else(bad)?;
    let alg = u32_at(header, 8)?;
    let key_bits = u32_at(header, 16)?;
    // 0x660E/0x660F/0x6610: AES-128/192/256 (RC4 is not used by Office 2007 for these files)
    if !matches!(alg, 0x660E | 0x660F | 0x6610) {
        return Err(Error::Unsupported);
    }
    let v = info.get(8 + header_size..).ok_or_else(bad)?;
    let salt_size = u32_at(v, 0)? as usize;
    let salt = v.get(4..4 + salt_size).ok_or_else(bad)?;
    let enc_verifier = v.get(4 + salt_size..20 + salt_size).ok_or_else(bad)?;
    let enc_hash = v.get(24 + salt_size..56 + salt_size).ok_or_else(bad)?;
    let mut h = sha1(&[salt, &utf16(password)].concat()).to_vec();
    for i in 0..50_000u32 {
        h = sha1(&[&i.to_le_bytes()[..], &h].concat()).to_vec();
    }
    let hf = sha1(&[&h[..], &0u32.to_le_bytes()].concat());
    let mut b1 = [0x36u8; 64];
    let mut b2 = [0x5cu8; 64];
    for i in 0..20 {
        b1[i] ^= hf[i];
        b2[i] ^= hf[i];
    }
    let key: Vec<u8> = [sha1(&b1), sha1(&b2)].concat()[..(key_bits / 8) as usize].to_vec();
    let aes = Aes::new(&key).map_err(|_| Error::Unsupported)?;
    let ecb = |data: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        for c in data.chunks_exact(16) {
            let mut b = [0u8; 16];
            b.copy_from_slice(c);
            aes.decrypt(&mut b);
            out.extend_from_slice(&b);
        }
        out
    };
    let verifier = ecb(enc_verifier);
    let vhash = ecb(enc_hash);
    if sha1(&verifier)[..] != vhash[..20] {
        return Err(Error::WrongPassword);
    }
    Ok(ecb(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_and_base64() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(b64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(b64("aGk=").unwrap(), b"hi");
        let x = r#"<encryption><keyData saltSize="16" hashAlgorithm="SHA512"/><p:encryptedKey spinCount="100000" keyBits='256'/></encryption>"#;
        assert_eq!(attr(element(x, "keyData").unwrap(), "hashAlgorithm"), Some("SHA512"));
        assert_eq!(attr(element(x, "encryptedKey").unwrap(), "keyBits"), Some("256"));
        assert_eq!(attr(element(x, "encryptedKey").unwrap(), "spinCount"), Some("100000"));
    }

    fn cbc_encrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Vec<u8> {
        let aes = Aes::new(key).unwrap();
        let mut prev = [0u8; 16];
        prev.copy_from_slice(&iv[..16]);
        let mut out = Vec::new();
        for c in data.chunks(16) {
            let mut b = [0u8; 16];
            b[..c.len()].copy_from_slice(c);
            for (x, p) in b.iter_mut().zip(prev) {
                *x ^= p;
            }
            aes.encrypt(&mut b);
            out.extend_from_slice(&b);
            prev = b;
        }
        out
    }

    fn b64e(d: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in d.chunks(3) {
            let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                s.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
            }
        }
        s
    }

    /// Un paquete cifrado como lo hace Office (Agile, AES-128, SHA-512) se descifra con su contraseña y
    /// no con otra.
    #[test]
    fn agile_roundtrip() {
        let hk = Hash::Sha512;
        let (pw, salt, spin) = ("contraseña", [3u8; 16], 50u32);
        let mut h = hk.of(&[&salt, &utf16(pw)]);
        for i in 0..spin {
            h = hk.of(&[&i.to_le_bytes(), &h]);
        }
        let derive = |blk: &[u8]| fit(hk.of(&[&h, blk]), 16);
        let secret = [9u8; 16];
        let input = [5u8; 16];
        let ek_in = cbc_encrypt(&derive(&[0xfe, 0xa7, 0xd2, 0x76, 0x3b, 0x4b, 0x9e, 0x79]), &salt, &input);
        let ek_val = cbc_encrypt(&derive(&[0xd7, 0xaa, 0x0f, 0x6d, 0x30, 0x61, 0x34, 0x4e]), &salt, &hk.of(&[&input]));
        let ek_key = cbc_encrypt(&derive(&[0x14, 0x6e, 0x0b, 0xe7, 0xab, 0xac, 0xd0, 0xd6]), &salt, &secret);
        let data_salt = [7u8; 16];
        let pkg: Vec<u8> = (0..5000u32).map(|i| (i * 31 % 251) as u8).collect();
        let mut body = (pkg.len() as u64).to_le_bytes().to_vec();
        for (i, seg) in pkg.chunks(4096).enumerate() {
            let iv = fit(hk.of(&[&data_salt, &(i as u32).to_le_bytes()]), 16);
            body.extend(cbc_encrypt(&secret, &iv, seg));
        }
        let xml = format!(
            r#"<?xml version="1.0"?><encryption xmlns="http://schemas.microsoft.com/office/2006/encryption" xmlns:p="http://schemas.microsoft.com/office/2006/keyEncryptor/password"><keyData saltSize="16" blockSize="16" keyBits="128" hashSize="64" cipherAlgorithm="AES" cipherChaining="ChainingModeCBC" hashAlgorithm="SHA512" saltValue="{}"/><keyEncryptors><keyEncryptor uri="http://schemas.microsoft.com/office/2006/keyEncryptor/password"><p:encryptedKey spinCount="{spin}" saltSize="16" blockSize="16" keyBits="128" hashSize="64" cipherAlgorithm="AES" cipherChaining="ChainingModeCBC" hashAlgorithm="SHA512" saltValue="{}" encryptedVerifierHashInput="{}" encryptedVerifierHashValue="{}" encryptedKeyValue="{}"/></keyEncryptor></keyEncryptors></encryption>"#,
            b64e(&data_salt),
            b64e(&salt),
            b64e(&ek_in),
            b64e(&ek_val),
            b64e(&ek_key)
        );
        let mut info = vec![4, 0, 4, 0, 0x40, 0, 0, 0];
        info.extend(xml.as_bytes());
        let file = crate::ole::test_file(&[("EncryptionInfo", &info), ("EncryptedPackage", &body)], false);
        assert!(crate::encrypted_package(&file));
        assert_eq!(decrypt(&file, pw, &Limits::default()).unwrap(), pkg);
        assert!(matches!(decrypt(&file, "otra", &Limits::default()), Err(Error::WrongPassword)));
    }
}
