//! The PDF standard security handler.
//!
//! Implements ISO 32000-2 §7.6: the RC4 (revisions 2–4) and AES (revisions 4–6)
//! variants, both for reading already-protected files and for writing new ones.
//!
//! Every primitive is implemented here or taken from a pure-Rust crypto crate:
//! there is no dependency on a PDF library.

use std::collections::HashMap;

use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use md5::{Digest, Md5};
use sha2::{Sha256, Sha384, Sha512};

use crate::error::{Error, Result};
use crate::object::{Dict, Object};

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;
type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;
type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;
type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;

/// The 32-byte padding string from ISO 32000-2, Algorithm 2.
const PAD: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
    0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

/// How object data is protected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// No encryption (the `/Identity` crypt filter).
    Identity,
    /// RC4 with a 40-bit key (revision 2).
    Rc4_40,
    /// RC4 with a key of `bits` length (revisions 3 and 4).
    Rc4_128,
    /// AES-128 in CBC mode with a per-object key (revision 4, `/AESV2`).
    Aes128,
    /// AES-256 in CBC mode with a document-wide key (revisions 5 and 6).
    Aes256,
}

impl Method {
    pub fn is_aes(self) -> bool {
        matches!(self, Method::Aes128 | Method::Aes256)
    }

    pub fn label(self) -> &'static str {
        match self {
            Method::Identity => "none",
            Method::Rc4_40 => "RC4 40-bit",
            Method::Rc4_128 => "RC4 128-bit",
            Method::Aes128 => "AES-128",
            Method::Aes256 => "AES-256",
        }
    }
}

/// Permission bit flags from `/P`.
pub mod permissions {
    pub const PRINT: u32 = 1 << 2;
    pub const MODIFY: u32 = 1 << 3;
    pub const COPY: u32 = 1 << 4;
    pub const ANNOTATE: u32 = 1 << 5;
    pub const FILL_FORMS: u32 = 1 << 8;
    pub const EXTRACT_FOR_ACCESS: u32 = 1 << 9;
    pub const ASSEMBLE: u32 = 1 << 10;
    pub const PRINT_HIGH: u32 = 1 << 11;

    /// Everything a reader is normally allowed to do.
    pub const ALL: u32 =
        PRINT | MODIFY | COPY | ANNOTATE | FILL_FORMS | EXTRACT_FOR_ACCESS | ASSEMBLE | PRINT_HIGH;
}

/// A ready-to-use security handler, holding the file encryption key.
#[derive(Clone)]
pub struct SecurityHandler {
    /// The document file key.
    pub key: Vec<u8>,
    /// Which cipher protects streams and strings.
    pub method: Method,
    /// The `/P` permission bitfield.
    pub permissions: i32,
    /// The revision (`/R`).
    pub revision: i32,
    /// The algorithm version (`/V`).
    pub version: i32,
    /// Whether metadata streams are encrypted.
    pub encrypt_metadata: bool,
    /// The `/O` entry.
    pub owner_entry: Vec<u8>,
    /// The `/U` entry.
    pub user_entry: Vec<u8>,
    /// `/OE`, for revision 5 and 6.
    pub owner_key: Vec<u8>,
    /// `/UE`, for revision 5 and 6.
    pub user_key: Vec<u8>,
    /// `/Perms`, for revision 5 and 6.
    pub perms: Vec<u8>,
    /// The crypt filter map as read from the file.
    pub crypt_filters: Dict,
    /// The first element of the trailer `/ID`, needed to re-test a password.
    pub id0: Vec<u8>,
}

impl std::fmt::Debug for SecurityHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecurityHandler")
            .field("method", &self.method)
            .field("revision", &self.revision)
            .field("permissions", &self.permissions)
            .finish_non_exhaustive()
    }
}

impl SecurityHandler {
    /// Parse an `/Encrypt` dictionary and derive the file key from `password`.
    ///
    /// `id0` is the first element of the trailer `/ID` array.
    pub fn from_encrypt(
        encrypt: &Dict,
        id0: &[u8],
        password: &[u8],
    ) -> Result<SecurityHandler> {
        let filter = encrypt
            .get("Filter")
            .and_then(|o| o.as_name())
            .unwrap_or("Standard");
        if filter != "Standard" {
            return Err(Error::Unsupported(format!(
                "security handler /{filter} is not supported"
            )));
        }

        let version = encrypt.get("V").and_then(|o| o.as_i64()).unwrap_or(0) as i32;
        let revision = encrypt.get("R").and_then(|o| o.as_i64()).unwrap_or(2) as i32;
        let permissions = encrypt.get("P").and_then(|o| o.as_i64()).unwrap_or(-1) as i32;
        let encrypt_metadata = encrypt
            .get("EncryptMetadata")
            .and_then(|o| o.as_bool())
            .unwrap_or(true);
        let owner_entry = str_of(encrypt.get("O"));
        let user_entry = str_of(encrypt.get("U"));
        let owner_key = str_of(encrypt.get("OE"));
        let user_key = str_of(encrypt.get("UE"));
        let perms = str_of(encrypt.get("Perms"));
        let crypt_filters = encrypt
            .get("CF")
            .and_then(|o| o.as_dict())
            .cloned()
            .unwrap_or_default();

        let mut method = match version {
            1 => Method::Rc4_40,
            2 => Method::Rc4_128,
            4 | 5 => Method::Aes256,
            _ => Method::Rc4_128,
        };
        let mut key_bits = encrypt.get("Length").and_then(|o| o.as_i64()).unwrap_or(40) as usize;

        // Revision 4 selects the cipher per crypt filter.
        if version == 4 && revision <= 4 {
            method = Method::Identity;
            let stmf = encrypt
                .get("StmF")
                .and_then(|o| o.as_name())
                .unwrap_or("Identity");
            if let Some(cf) = crypt_filters.get(stmf).and_then(|o| o.as_dict()) {
                let cfm = cf.get("CFM").and_then(|o| o.as_name()).unwrap_or("None");
                method = match cfm {
                    "V2" => Method::Rc4_128,
                    "AESV2" => Method::Aes128,
                    _ => Method::Identity,
                };
                if let Some(len) = cf.get("Length").and_then(|o| o.as_i64()) {
                    // The /CF /Length is in bytes for legacy files.
                    key_bits = if len <= 32 { (len as usize) * 8 } else { len as usize };
                }
            }
            if method == Method::Identity {
                // Fall back to the document-level crypt filter.
                method = Method::Aes128;
            }
        }
        if version == 5 {
            method = Method::Aes256;
        }

        if revision >= 5 {
            let file_key = derive_key_r6(password, &user_entry, &owner_entry, &user_key, &owner_key, revision)
                .ok_or_else(|| Error::Password)?;
            return Ok(SecurityHandler {
                key: file_key,
                method: Method::Aes256,
                permissions,
                revision,
                version,
                encrypt_metadata,
                owner_entry,
                user_entry,
                owner_key,
                user_key,
                perms,
                crypt_filters,
                id0: id0.to_vec(),
            });
        }

        let n = match revision {
            2 => 5,
            _ => (key_bits / 8).clamp(5, 16),
        };

        // First try the supplied password as the user password, then as the
        // owner password (which encrypts the user password inside /O).
        let mut file_key = try_user_password(
            password,
            &owner_entry,
            &user_entry,
            permissions,
            id0,
            n,
            revision,
            encrypt_metadata,
        );
        if file_key.is_none() && !owner_entry.is_empty() {
            if let Some(user_pw) = recover_user_password(password, &owner_entry, n, revision) {
                file_key = try_user_password(
                    &user_pw,
                    &owner_entry,
                    &user_entry,
                    permissions,
                    id0,
                    n,
                    revision,
                    encrypt_metadata,
                );
            }
        }
        let key = file_key.ok_or(Error::Password)?;
        Ok(SecurityHandler {
            key,
            method,
            permissions,
            revision,
            version,
            encrypt_metadata,
            owner_entry,
            user_entry,
            owner_key,
            user_key,
            perms,
            crypt_filters,
            id0: id0.to_vec(),
        })
    }

    /// Decrypt the bytes of one object (a string or a stream body).
    pub fn decrypt(&self, num: u32, gen: u16, data: &[u8]) -> Result<Vec<u8>> {
        match self.method {
            Method::Identity => Ok(data.to_vec()),
            Method::Aes256 => Ok(aes_decrypt(&self.key, data, 32)),
            Method::Rc4_40 | Method::Rc4_128 => {
                let key = self.object_key(num, gen, false);
                Ok(rc4(&key, data))
            }
            Method::Aes128 => {
                let key = self.object_key(num, gen, true);
                Ok(aes_decrypt(&key, data, 16))
            }
        }
    }

    /// Encrypt the bytes of one object (a string or a stream body).
    pub fn encrypt(&self, num: u32, gen: u16, data: &[u8]) -> Result<Vec<u8>> {
        match self.method {
            Method::Identity => Ok(data.to_vec()),
            Method::Aes256 => Ok(aes_encrypt(&self.key, data, 32)),
            Method::Rc4_40 | Method::Rc4_128 => {
                let key = self.object_key(num, gen, false);
                Ok(rc4(&key, data))
            }
            Method::Aes128 => {
                let key = self.object_key(num, gen, true);
                Ok(aes_encrypt(&key, data, 16))
            }
        }
    }

    /// Derive the per-object key (ISO 32000-2, Algorithm 1).
    fn object_key(&self, num: u32, gen: u16, aes: bool) -> Vec<u8> {
        let mut h = Md5::new();
        h.update(&self.key);
        h.update([
            (num & 0xFF) as u8,
            ((num >> 8) & 0xFF) as u8,
            ((num >> 16) & 0xFF) as u8,
            (gen & 0xFF) as u8,
            ((gen >> 8) & 0xFF) as u8,
        ]);
        if aes {
            h.update(b"sAlT");
        }
        let digest = h.finalize();
        let n = (self.key.len() + 5).min(16);
        digest[..n].to_vec()
    }

    /// Human-readable summary for the document properties panel.
    pub fn summary(&self) -> String {
        format!(
            "{} (R{}, V{})",
            self.method.label(),
            self.revision,
            self.version
        )
    }

    /// True when this document can be opened without a password.
    pub fn has_user_password(&self) -> bool {
        // An empty user password means the file opens directly, even though the
        // owner password may still restrict printing and copying.
        match self.revision {
            5 | 6 => derive_key_r6(
                b"",
                &self.user_entry,
                &self.owner_entry,
                &self.user_key,
                &self.owner_key,
                self.revision,
            )
            .is_some(),
            _ => {
                // Re-derive the key with no password: it only succeeds when the
                // /U entry was built from an empty user password.
                let n = match self.revision {
                    2 => 5,
                    _ => self.key.len().clamp(5, 16),
                };
                try_user_password(
                    b"",
                    &self.owner_entry,
                    &self.user_entry,
                    self.permissions,
                    &self.id0,
                    n,
                    self.revision,
                    self.encrypt_metadata,
                )
                .is_some()
            }
        }
    }

    /// Build a fresh AES-128 standard security handler (revision 4).
    pub fn new_aes128(
        user_password: &str,
        owner_password: &str,
        permission_bits: u32,
        id0: &[u8],
    ) -> SecurityHandler {
        let (owner, user, key) = make_keys_r4(
            user_password.as_bytes(),
            owner_password.as_bytes(),
            permission_bits as i32,
            id0,
            true,
        );
        SecurityHandler {
            key,
            method: Method::Aes128,
            permissions: permission_bits as i32,
            revision: 4,
            version: 4,
            encrypt_metadata: true,
            owner_entry: owner,
            user_entry: user,
            owner_key: Vec::new(),
            user_key: Vec::new(),
            perms: Vec::new(),
            crypt_filters: aes_crypt_filters(),
            id0: id0.to_vec(),
        }
    }

    /// Build a fresh RC4-128 standard security handler (revision 3).
    ///
    /// Weak by modern standards — kept because some archival workflows require
    /// a file that every reader from 2001 onwards can open.
    pub fn new_rc4_128(
        user_password: &str,
        owner_password: &str,
        permission_bits: u32,
        id0: &[u8],
    ) -> SecurityHandler {
        let (owner, user, key) = make_keys_r4(
            user_password.as_bytes(),
            owner_password.as_bytes(),
            permission_bits as i32,
            id0,
            true,
        );
        SecurityHandler {
            key,
            method: Method::Rc4_128,
            permissions: permission_bits as i32,
            revision: 3,
            version: 2,
            encrypt_metadata: true,
            owner_entry: owner,
            user_entry: user,
            owner_key: Vec::new(),
            user_key: Vec::new(),
            perms: Vec::new(),
            // Revision 3 has no crypt filter dictionary.
            crypt_filters: Dict::new(),
            id0: id0.to_vec(),
        }
    }

    /// Build a fresh AES-256 standard security handler (revision 6).
    pub fn new_aes256(
        user_password: &str,
        owner_password: &str,
        permission_bits: u32,
        id0: &[u8],
    ) -> SecurityHandler {
        // Revision 6 derives every key from the passwords alone: the file
        // identifier is not part of the algorithm.
        let _ = id0;
        let mut file_key = [0u8; 32];
        fill_random(&mut file_key);

        let mut u = [0u8; 48];
        fill_random(&mut u[32..40]);
        fill_random(&mut u[40..48]);
        let uh = hash_2b(user_password.as_bytes(), &u[32..40], &[]);
        u[..32].copy_from_slice(&uh);

        let mut o = [0u8; 48];
        fill_random(&mut o[32..40]);
        fill_random(&mut o[40..48]);
        let oh = hash_2b(owner_password.as_bytes(), &o[32..40], &u);
        o[..32].copy_from_slice(&oh);

        // /UE wraps the file key with the user password.
        let mut ue_key = hash_2b(user_password.as_bytes(), &u[40..48], &[]);
        let ue = aes256_encrypt_no_pad(&ue_key, &file_key);
        // /OE wraps it with the owner password and the user entry as extra data.
        let mut oe_key = hash_2b(owner_password.as_bytes(), &o[40..48], &u);
        let oe = aes256_encrypt_no_pad(&oe_key, &file_key);

        // /Perms: permissions and "adb" marker, encrypted with the file key.
        let mut perms = [0u8; 16];
        perms[..4].copy_from_slice(&(permission_bits as i32).to_le_bytes());
        perms[4..8].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        perms[8] = b'T';
        perms[9] = b'a';
        perms[10] = b'd';
        perms[11] = b'b';
        fill_random(&mut perms[12..16]);
        let perms = aes256_encrypt_no_pad(&file_key, &perms);

        // Zeroise the transient intermediate keys.
        ue_key.iter_mut().for_each(|b| *b = 0);
        oe_key.iter_mut().for_each(|b| *b = 0);

        SecurityHandler {
            key: file_key.to_vec(),
            method: Method::Aes256,
            permissions: permission_bits as i32,
            revision: 6,
            version: 5,
            encrypt_metadata: true,
            owner_entry: o.to_vec(),
            user_entry: u.to_vec(),
            owner_key: oe,
            user_key: ue,
            perms,
            crypt_filters: aes_crypt_filters(),
            id0: id0.to_vec(),
        }
    }

    /// Serialise the `/Encrypt` dictionary for this handler.
    pub fn encrypt_dict(&self) -> Dict {
        let mut d = Dict::new();
        d.insert("Filter".into(), Object::name("Standard"));
        d.insert("V".into(), Object::Int(self.version as i64));
        d.insert("R".into(), Object::Int(self.revision as i64));
        d.insert("P".into(), Object::Int(self.permissions as i64));
        d.insert("O".into(), Object::Str(self.owner_entry.clone()));
        d.insert("U".into(), Object::Str(self.user_entry.clone()));
        if self.revision >= 5 {
            d.insert("OE".into(), Object::Str(self.owner_key.clone()));
            d.insert("UE".into(), Object::Str(self.user_key.clone()));
            d.insert("Perms".into(), Object::Str(self.perms.clone()));
            d.insert("Length".into(), Object::Int(256));
        } else {
            d.insert("Length".into(), Object::Int(128));
        }
        if self.version >= 4 {
            d.insert("CF".into(), Object::Dict(self.crypt_filters.clone()));
            d.insert("StmF".into(), Object::name("StdCF"));
            d.insert("StrF".into(), Object::name("StdCF"));
        }
        if !self.encrypt_metadata {
            d.insert("EncryptMetadata".into(), Object::Bool(false));
        }
        d
    }
}

fn aes_crypt_filters() -> Dict {
    let mut cf = Dict::new();
    let mut std = Dict::new();
    std.insert("CFM".into(), Object::name("AESV2"));
    std.insert("AuthEvent".into(), Object::name("DocOpen"));
    std.insert("Length".into(), Object::Int(16));
    cf.insert("StdCF".into(), Object::Dict(std));
    cf
}

fn str_of(obj: Option<&Object>) -> Vec<u8> {
    obj.and_then(|o| o.as_str_bytes()).unwrap_or(&[]).to_vec()
}

// --------------------------------------------------------------------- RC4

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    if key.is_empty() {
        return data.to_vec();
    }
    let mut s: [u8; 256] = [0; 256];
    for (i, slot) in s.iter_mut().enumerate() {
        *slot = i as u8;
    }
    let mut j: u8 = 0;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let mut out = Vec::with_capacity(data.len());
    let (mut i, mut j) = (0u8, 0u8);
    for &byte in data {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[i as usize]);
        s.swap(i as usize, j as usize);
        let k = s[s[i as usize].wrapping_add(s[j as usize]) as usize];
        out.push(byte ^ k);
    }
    out
}

// --------------------------------------------------------------------- AES

fn aes_decrypt(key: &[u8], data: &[u8], key_len: usize) -> Vec<u8> {
    if data.len() < 16 {
        return Vec::new();
    }
    let (iv, body) = data.split_at(16);
    let body = &body[..body.len() - body.len() % 16];
    if body.is_empty() {
        return Vec::new();
    }
    let mut buf = body.to_vec();
    let plain = if key_len == 32 {
        if key.len() < 32 {
            return Vec::new();
        }
        match Aes256CbcDec::new_from_slices(&key[..32], iv) {
            Ok(d) => d.decrypt_padded_mut::<NoPadding>(&mut buf).map(|p| p.to_vec()),
            Err(_) => return Vec::new(),
        }
    } else {
        match Aes128CbcDec::new_from_slices(&key[..key.len().min(16)], iv) {
            Ok(d) => d.decrypt_padded_mut::<NoPadding>(&mut buf).map(|p| p.to_vec()),
            Err(_) => return Vec::new(),
        }
    };
    let mut out = match plain {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    strip_pkcs7(&mut out);
    out
}

fn aes_encrypt(key: &[u8], data: &[u8], key_len: usize) -> Vec<u8> {
    let mut padded = data.to_vec();
    let pad = 16 - (padded.len() % 16);
    padded.extend(std::iter::repeat(pad as u8).take(pad));
    let mut iv = [0u8; 16];
    fill_random(&mut iv);
    let body = encrypt_body(key, key_len, &iv, &padded);
    let mut out = Vec::with_capacity(16 + body.len());
    out.extend_from_slice(&iv);
    out.extend_from_slice(&body);
    out
}

fn encrypt_body(key: &[u8], key_len: usize, iv: &[u8], data: &[u8]) -> Vec<u8> {
    if data.len() % 16 != 0 {
        return Vec::new();
    }
    let mut buf = data.to_vec();
    if key_len == 32 {
        if key.len() < 32 {
            return Vec::new();
        }
        match Aes256CbcEnc::new_from_slices(&key[..32], iv) {
            Ok(e) => match e.encrypt_padded_mut::<NoPadding>(&mut buf, data.len()) {
                Ok(out) => out.to_vec(),
                Err(_) => Vec::new(),
            },
            Err(_) => Vec::new(),
        }
    } else {
        match Aes128CbcEnc::new_from_slices(&key[..key.len().min(16)], iv) {
            Ok(e) => match e.encrypt_padded_mut::<NoPadding>(&mut buf, data.len()) {
                Ok(out) => out.to_vec(),
                Err(_) => Vec::new(),
            },
            Err(_) => Vec::new(),
        }
    }
}

/// AES-256-CBC with a zero IV and no padding, for `/UE`, `/OE` and `/Perms`.
fn aes256_encrypt_no_pad(key: &[u8], data: &[u8]) -> Vec<u8> {
    encrypt_body(key, 32, &[0u8; 16], data)
}

fn strip_pkcs7(out: &mut Vec<u8>) {
    if let Some(&last) = out.last() {
        let n = last as usize;
        if (1..=16).contains(&n) && out.len() >= n {
            let tail = &out[out.len() - n..];
            if tail.iter().all(|&b| b == last) {
                out.truncate(out.len() - n);
            }
        }
    }
}

fn fill_random(dest: &mut [u8]) {
    // The OS is the only portable source of entropy available without a crate.
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            if f.read_exact(dest).is_ok() {
                return;
            }
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        extern "system" {
            fn SystemFunction036(buffer: *mut u8, len: u32) -> u8;
        }
        // RtlGenRandom is exported from advapi32 as SystemFunction036.
        let ok = unsafe { SystemFunction036(dest.as_mut_ptr(), dest.len() as u32) };
        if ok == 1 {
            return;
        }
    }
    // Last resort: mix the clock, a counter and the address space.
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E3779B97F4A7C15);
    let mut x = nanos ^ (dest.as_ptr() as u64) ^ 0xA5A5_5A5A_C3C3_3C3C;
    for slot in dest.iter_mut() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *slot = (x >> 24) as u8;
    }
}

// ------------------------------------------------------- key derivation, R2-R4

fn pad_password(pw: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let n = pw.len().min(32);
    out[..n].copy_from_slice(&pw[..n]);
    out[n..].copy_from_slice(&PAD[..32 - n]);
    out
}

fn compute_key(
    pw: &[u8],
    owner_entry: &[u8],
    permissions: i32,
    id0: &[u8],
    n: usize,
    revision: i32,
    encrypt_metadata: bool,
) -> Vec<u8> {
    let mut h = Md5::new();
    h.update(pad_password(pw));
    h.update(&owner_entry[..owner_entry.len().min(32)]);
    h.update(permissions.to_le_bytes());
    h.update(id0);
    if revision >= 4 && !encrypt_metadata {
        h.update([0xFF, 0xFF, 0xFF, 0xFF]);
    }
    let mut digest = h.finalize().to_vec();
    if revision >= 3 {
        for _ in 0..50 {
            digest = Md5::digest(&digest[..n]).to_vec();
        }
    }
    digest[..n].to_vec()
}

#[allow(clippy::too_many_arguments)]
fn try_user_password(
    pw: &[u8],
    owner_entry: &[u8],
    user_entry: &[u8],
    permissions: i32,
    id0: &[u8],
    n: usize,
    revision: i32,
    encrypt_metadata: bool,
) -> Option<Vec<u8>> {
    let key = compute_key(pw, owner_entry, permissions, id0, n, revision, encrypt_metadata);
    // Algorithm 6: the key must reproduce the /U entry.
    if verify_user(&key, user_entry, id0, revision) {
        Some(key)
    } else {
        None
    }
}

/// True when `key` reproduces the `/U` entry.
fn verify_user(key: &[u8], user_entry: &[u8], id0: &[u8], revision: i32) -> bool {
    if user_entry.is_empty() {
        return true;
    }
    if revision == 2 {
        let u = rc4(key, &PAD);
        return u[..user_entry.len().min(32)] == user_entry[..user_entry.len().min(32)];
    }
    let mut h = Md5::new();
    h.update(&PAD);
    h.update(id0);
    let mut u = rc4(key, &h.finalize());
    for i in 1u8..=19 {
        let mut k = key.to_vec();
        for b in k.iter_mut() {
            *b ^= i;
        }
        u = rc4(&k, &u);
    }
    u[..16] == user_entry[..user_entry.len().min(16)]
}

/// Algorithm 7: strip the owner password layer to recover the user password.
fn recover_user_password(owner_pw: &[u8], owner_entry: &[u8], n: usize, revision: i32) -> Option<Vec<u8>> {
    let mut digest = Md5::digest(pad_password(owner_pw)).to_vec();
    if revision >= 3 {
        for _ in 0..50 {
            digest = Md5::digest(&digest[..n]).to_vec();
        }
    }
    let key = digest[..n].to_vec();
    let mut data = owner_entry.to_vec();
    if revision == 2 {
        return Some(rc4(&key, &data));
    }
    for i in (0u8..=19).rev() {
        let mut k = key.clone();
        for b in k.iter_mut() {
            *b ^= i;
        }
        data = rc4(&k, &data);
    }
    Some(data)
}

/// Create `/O` and `/U` and the file key for a fresh revision-4 document.
fn make_keys_r4(
    user_pw: &[u8],
    owner_pw: &[u8],
    permissions: i32,
    id0: &[u8],
    encrypt_metadata: bool,
) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let n = 16;
    // Algorithm 3: /O from the owner password.
    let mut digest = Md5::digest(pad_password(owner_pw)).to_vec();
    for _ in 0..50 {
        digest = Md5::digest(&digest[..n]).to_vec();
    }
    let owner_key = digest[..n].to_vec();
    let mut owner_entry = rc4(&owner_key, &pad_password(user_pw));
    for i in 1u8..=19 {
        let mut k = owner_key.clone();
        for b in k.iter_mut() {
            *b ^= i;
        }
        owner_entry = rc4(&k, &owner_entry);
    }

    let key = compute_key(user_pw, &owner_entry, permissions, id0, n, 4, encrypt_metadata);

    // Algorithm 5: /U as a 32-byte value.
    let mut h = Md5::new();
    h.update(&PAD);
    h.update(id0);
    let mut user_entry = rc4(&key, &h.finalize());
    for i in 1u8..=19 {
        let mut k = key.clone();
        for b in k.iter_mut() {
            *b ^= i;
        }
        user_entry = rc4(&k, &user_entry);
    }
    user_entry.extend_from_slice(&[0u8; 16]);

    (owner_entry, user_entry, key)
}

// ------------------------------------------------------- key derivation, R5-R6

/// Algorithm 2.A / 2.B: the iterated hash used by revisions 5 and 6.
fn hash_2b(password: &[u8], salt: &[u8], udata: &[u8]) -> Vec<u8> {
    let mut input = Vec::with_capacity(password.len() + salt.len() + udata.len());
    input.extend_from_slice(password);
    input.extend_from_slice(salt);
    input.extend_from_slice(udata);
    let mut k: Vec<u8> = Sha256::digest(&input).to_vec();

    let mut round = 0u32;
    loop {
        let mut block = Vec::with_capacity(64 * (password.len() + 32 + udata.len()));
        for _ in 0..64 {
            block.extend_from_slice(password);
            block.extend_from_slice(&k);
            block.extend_from_slice(udata);
        }
        // Encrypt with key = K[0..16] and IV = K[16..32], no padding.
        let e = encrypt_body(&k[..16], 16, &k[16..32], &block);
        if e.is_empty() {
            break;
        }
        let selector: u32 = e[..16].iter().map(|&b| b as u32).sum();
        k = match selector % 3 {
            0 => Sha256::digest(&e).to_vec(),
            1 => Sha384::digest(&e).to_vec(),
            _ => Sha512::digest(&e).to_vec(),
        };
        round += 1;
        // At least 64 rounds, then stop once the tail byte has decayed.
        if round >= 64 {
            let last = *e.last().unwrap_or(&0) as i64;
            if last <= round as i64 - 32 {
                break;
            }
        }
        if round > 4096 {
            break;
        }
    }
    k.truncate(32);
    k
}

/// Algorithm 2.A: hand back the file key when the password opens the document.
fn derive_key_r6(
    password: &[u8],
    user_entry: &[u8],
    owner_entry: &[u8],
    user_key: &[u8],
    owner_key: &[u8],
    revision: i32,
) -> Option<Vec<u8>> {
    let hash = |pw: &[u8], salt: &[u8], udata: &[u8]| -> Vec<u8> {
        if revision >= 6 {
            hash_2b(pw, salt, udata)
        } else {
            let mut input = Vec::new();
            input.extend_from_slice(pw);
            input.extend_from_slice(salt);
            input.extend_from_slice(udata);
            Sha256::digest(&input).to_vec()
        }
    };

    if user_entry.len() >= 40 && user_key.len() >= 32 {
        let computed = hash(password, &user_entry[32..40], &[]);
        if computed[..32] == user_entry[..32] {
            let wrap = hash(password, &user_entry[40..48], &[]);
            let key = aes_decrypt_no_pad(&wrap[..32], &user_key[..32]);
            if key.len() == 32 {
                return Some(key);
            }
        }
    }
    if owner_entry.len() >= 48 && owner_key.len() >= 32 {
        let computed = hash(password, &owner_entry[32..40], user_entry);
        if computed[..32] == owner_entry[..32] {
            let wrap = hash(password, &owner_entry[40..48], user_entry);
            let key = aes_decrypt_no_pad(&wrap[..32], &owner_key[..32]);
            if key.len() == 32 {
                return Some(key);
            }
        }
    }
    None
}

/// AES-256-CBC decryption with a zero IV and no padding.
fn aes_decrypt_no_pad(key: &[u8], data: &[u8]) -> Vec<u8> {
    if key.len() < 32 || data.len() < 16 {
        return Vec::new();
    }
    let body = &data[..data.len() - data.len() % 16];
    let mut buf = body.to_vec();
    match Aes256CbcDec::new_from_slices(&key[..32], &[0u8; 16]) {
        Ok(d) => d
            .decrypt_padded_mut::<NoPadding>(&mut buf)
            .map(|p| p.to_vec())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

// ------------------------------------------------------------ unlock helpers

/// Everything a caller needs to decide whether to prompt for a password.
pub struct EncryptionInfo {
    pub method: Method,
    pub revision: i32,
    pub needs_password: bool,
    pub permissions: i32,
}

/// Inspect an `/Encrypt` dictionary without fully opening the document.
pub fn describe(encrypt: &Dict, id0: &[u8]) -> EncryptionInfo {
    let handler = SecurityHandler::from_encrypt(encrypt, id0, b"");
    let (needs_password, method, revision, permissions) = match handler {
        Ok(h) => (false, h.method, h.revision, h.permissions),
        Err(_) => {
            let version = encrypt.get("V").and_then(|o| o.as_i64()).unwrap_or(0) as i32;
            let revision = encrypt.get("R").and_then(|o| o.as_i64()).unwrap_or(2) as i32;
            let method = match (version, revision) {
                (5, r) if r >= 5 => Method::Aes256,
                (4, _) => Method::Aes128,
                (2, _) => Method::Rc4_128,
                _ => Method::Rc4_40,
            };
            let permissions = encrypt.get("P").and_then(|o| o.as_i64()).unwrap_or(-1) as i32;
            (true, method, revision, permissions)
        }
    };
    // `id0` is only used for key derivation, which is not needed to describe.
    let _ = id0;
    EncryptionInfo {
        method,
        revision,
        needs_password,
        permissions,
    }
}

/// Crypt filter map reused by the writer.
pub fn default_crypt_filters() -> Dict {
    aes_crypt_filters()
}

/// Cache used by tests and callers that need object-key bookkeeping.
pub type KeyCache = HashMap<u32, Vec<u8>>;

/// Verify helper exposed for unit tests.
#[doc(hidden)]
pub fn verify_user_test(key: &[u8], u: &[u8], id0: &[u8], rev: i32) -> bool {
    verify_user(key, u, id0, rev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc4_matches_known_vector() {
        // RFC 6229 test vector: key "Key", plaintext "Plaintext".
        let out = rc4(b"Key", b"Plaintext");
        assert_eq!(
            out,
            vec![0xBB, 0xF3, 0x16, 0xE8, 0xD9, 0x40, 0xAF, 0x0A, 0xD3]
        );
    }

    #[test]
    fn aes_round_trip() {
        let key = [7u8; 32];
        let data = b"the quick brown fox jumps over the lazy dog";
        let enc = aes_encrypt(&key, data, 32);
        assert_ne!(enc, data);
        let dec = aes_decrypt(&key, &enc, 32);
        assert_eq!(dec, data);
    }

    #[test]
    fn r4_user_and_owner_passwords_both_open() {
        let id0 = b"0123456789abcdef";
        let (o, u, key) = make_keys_r4(b"user", b"owner", -3904, id0, true);

        let by_user = compute_key(b"user", &o, -3904, id0, 16, 4, true);
        assert_eq!(by_user, key);
        assert!(verify_user(&by_user, &u, id0, 4));

        let recovered = recover_user_password(b"owner", &o, 16, 4).unwrap();
        assert_eq!(&recovered[..4], b"user");
        assert!(verify_user(&key, &u, id0, 4));
    }

    #[test]
    fn wrong_password_is_rejected() {
        let id0 = b"0123456789abcdef";
        let (o, u, _) = make_keys_r4(b"user", b"owner", -3904, id0, true);
        let bad = compute_key(b"nope", &o, -3904, id0, 16, 4, true);
        assert!(!verify_user(&bad, &u, id0, 4));
    }

    #[test]
    fn aes256_wraps_the_file_key() {
        let h = SecurityHandler::new_aes256("secret", "owner", permissions::ALL, b"id");
        let again = derive_key_r6(
            b"secret",
            &h.user_entry,
            &h.owner_entry,
            &h.user_key,
            &h.owner_key,
            6,
        )
        .expect("user password must unlock");
        assert_eq!(again, h.key);
        let with_owner = derive_key_r6(
            b"owner",
            &h.user_entry,
            &h.owner_entry,
            &h.user_key,
            &h.owner_key,
            6,
        )
        .expect("owner password must unlock");
        assert_eq!(with_owner, h.key);
        assert!(derive_key_r6(
            b"wrong",
            &h.user_entry,
            &h.owner_entry,
            &h.user_key,
            &h.owner_key,
            6
        )
        .is_none());
    }

    #[test]
    fn aes256_stream_round_trip() {
        let h = SecurityHandler::new_aes256("pw", "pw", permissions::ALL, b"id");
        let enc = h.encrypt(7, 0, b"stream contents").unwrap();
        assert_ne!(&enc[..], b"stream contents");
        let dec = h.decrypt(7, 0, &enc).unwrap();
        assert_eq!(dec, b"stream contents");
    }

    #[test]
    fn per_object_keys_differ() {
        let h = SecurityHandler::new_aes128("", "o", permissions::ALL, b"id");
        let a = h.object_key(1, 0, true);
        let b = h.object_key(2, 0, true);
        assert_ne!(a, b);
    }
}

