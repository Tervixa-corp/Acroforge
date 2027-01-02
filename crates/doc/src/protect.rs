//! Adding and removing password protection.
//!
//! Protection is not an incremental edit: the whole file has to be rewritten so
//! that every string and stream is encrypted with the new key. [`assemble`]
//! already rebuilds a document from a page plan, and
//! [`assemble_encrypted`](acroforge_ops::assemble_encrypted) rebuilds it
//! encrypting on the way out, so protection and page surgery share one code
//! path — which means a protected file gets the same structural care as any
//! other.

use acroforge_cos::{permissions, Document, Error, Result, SecurityHandler};
use acroforge_ops::{assemble_encrypted, assemble_unencrypted, Plan};

/// What a reader is allowed to do once the file is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions {
    pub print: bool,
    /// High-resolution printing. Only meaningful when `print` is set.
    pub print_high: bool,
    pub modify: bool,
    pub copy: bool,
    pub annotate: bool,
    pub fill_forms: bool,
    pub extract_for_access: bool,
    pub assemble: bool,
}

impl Default for Permissions {
    fn default() -> Self {
        // Acrobat's default: everything on.
        Self {
            print: true,
            print_high: true,
            modify: true,
            copy: true,
            annotate: true,
            fill_forms: true,
            extract_for_access: true,
            assemble: true,
        }
    }
}

impl Permissions {
    /// Open the document for reading and printing only.
    pub fn read_only() -> Self {
        Self {
            print: true,
            print_high: true,
            modify: false,
            copy: false,
            annotate: false,
            fill_forms: false,
            extract_for_access: true,
            assemble: false,
        }
    }

    /// Nothing beyond viewing.
    pub fn view_only() -> Self {
        Self {
            print: false,
            print_high: false,
            modify: false,
            copy: false,
            annotate: false,
            fill_forms: false,
            extract_for_access: false,
            assemble: false,
        }
    }

    pub fn bits(self) -> u32 {
        let mut bits = 0u32;
        if self.print {
            bits |= permissions::PRINT;
        }
        if self.print_high {
            bits |= permissions::PRINT_HIGH;
        }
        if self.modify {
            bits |= permissions::MODIFY;
        }
        if self.copy {
            bits |= permissions::COPY;
        }
        if self.annotate {
            bits |= permissions::ANNOTATE;
        }
        if self.fill_forms {
            bits |= permissions::FILL_FORMS;
        }
        if self.extract_for_access {
            bits |= permissions::EXTRACT_FOR_ACCESS;
        }
        if self.assemble {
            bits |= permissions::ASSEMBLE;
        }
        bits
    }
}

/// Which encryption algorithm to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strength {
    /// RC4-128, revision 3. Universally readable, weak by modern standards.
    Rc4_128,
    /// AES-128, revision 4. The safe default: works in every reader.
    Aes128,
    /// AES-256, revision 6. Strongest, but needs a reader from the last decade.
    Aes256,
}

impl Default for Strength {
    fn default() -> Self {
        Strength::Aes256
    }
}

/// Encrypt a document, returning the new file image.
///
/// An empty user password means the file opens without a prompt but is still
/// encrypted and still carries the owner restrictions — the same model Acrobat
/// uses. The owner password is what lifts those restrictions, so leaving it
/// empty falls back to the user password.
pub fn protect(
    doc: &Document,
    user_password: &str,
    owner_password: &str,
    perms: Permissions,
    strength: Strength,
) -> Result<Vec<u8>> {
    let owner = if owner_password.is_empty() {
        user_password
    } else {
        owner_password
    };

    let plan = Plan::all(&[doc])?;
    if plan.is_empty() {
        return Err(Error::Unsupported("document has no pages".into()));
    }

    let id = doc.file_id().to_vec();
    let id0: &[u8] = &id;
    let security = match strength {
        Strength::Rc4_128 => SecurityHandler::new_rc4_128(user_password, owner, perms.bits(), id0),
        Strength::Aes128 => SecurityHandler::new_aes128(user_password, owner, perms.bits(), id0),
        Strength::Aes256 => SecurityHandler::new_aes256(user_password, owner, perms.bits(), id0),
    };
    assemble_encrypted(&[doc], &plan, &security)
}

/// Rewrite a document without encryption.
///
/// This needs the file to already be open, so the caller must have supplied the
/// password. It cannot recover a forgotten password.
pub fn remove_protection(doc: &Document) -> Result<Vec<u8>> {
    let plan = Plan::all(&[doc])?;
    if plan.is_empty() {
        return Err(Error::Unsupported("document has no pages".into()));
    }
    assemble_unencrypted(&[doc], &plan)
}

/// A plain-language description of the document's protection, for the UI.
#[derive(Clone, Debug, PartialEq)]
pub struct ProtectionInfo {
    pub encrypted: bool,
    pub method: String,
    /// True when the file opens without a password.
    pub opens_without_password: bool,
    pub permissions: u32,
}

impl ProtectionInfo {
    pub fn allows(&self, flag: u32) -> bool {
        self.permissions & flag != 0
    }
}

/// Describe the protection on an already-open document.
pub fn describe(doc: &Document) -> ProtectionInfo {
    match doc.security() {
        Some(handler) => ProtectionInfo {
            encrypted: true,
            method: handler.summary(),
            opens_without_password: handler.has_user_password(),
            permissions: handler.permissions as u32,
        },
        None => ProtectionInfo {
            encrypted: false,
            method: "None".into(),
            opens_without_password: true,
            permissions: permissions::ALL,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blank_document;

    #[test]
    fn aes256_round_trip() {
        let doc = Document::from_bytes(blank_document()).unwrap();
        let protected = protect(
            &doc,
            "user",
            "owner",
            Permissions::read_only(),
            Strength::Aes256,
        )
        .unwrap();

        // Opens with the password we set.
        let reopened = Document::from_bytes_with_password(protected.clone(), b"user").unwrap();
        assert_eq!(acroforge_ops::collect_pages(&reopened).unwrap().len(), 1);

        // And refuses the wrong one.
        assert!(Document::from_bytes_with_password(protected.clone(), b"nope").is_err());
    }

    #[test]
    fn aes128_round_trip() {
        let doc = Document::from_bytes(blank_document()).unwrap();
        let protected = protect(&doc, "pw", "owner", Permissions::view_only(), Strength::Aes128).unwrap();
        let reopened = Document::from_bytes_with_password(protected, b"pw").unwrap();
        assert_eq!(acroforge_ops::collect_pages(&reopened).unwrap().len(), 1);
    }

    #[test]
    fn empty_user_password_still_encrypts() {
        let doc = Document::from_bytes(blank_document()).unwrap();
        let protected = protect(
            &doc,
            "",
            "owner",
            Permissions::read_only(),
            Strength::Aes128,
        )
        .unwrap();
        let reopened = Document::from_bytes(protected).unwrap();
        assert!(reopened.security().is_some(), "file was not encrypted");
    }

    #[test]
    fn removing_protection_produces_a_plain_file() {
        let doc = Document::from_bytes(blank_document()).unwrap();
        let protected = protect(&doc, "pw", "owner", Permissions::read_only(), Strength::Aes128).unwrap();
        let reopened = Document::from_bytes_with_password(protected, b"pw").unwrap();
        let plain = remove_protection(&reopened).unwrap();
        let plain_doc = Document::from_bytes(plain).unwrap();
        assert!(plain_doc.security().is_none());
        assert_eq!(acroforge_ops::collect_pages(&plain_doc).unwrap().len(), 1);
    }

    #[test]
    fn permission_bits_compose() {
        let p = Permissions::read_only();
        assert!(p.bits() & permissions::PRINT != 0);
        assert!(p.bits() & permissions::MODIFY == 0);
        assert_eq!(Permissions::default().bits(), permissions::ALL);
    }

    #[test]
    fn describe_reports_the_truth() {
        let doc = Document::from_bytes(blank_document()).unwrap();
        let info = describe(&doc);
        assert!(!info.encrypted);
        assert!(info.opens_without_password);

        let protected = protect(&doc, "pw", "owner", Permissions::read_only(), Strength::Aes128).unwrap();
        let reopened = Document::from_bytes_with_password(protected, b"pw").unwrap();
        let info = describe(&reopened);
        assert!(info.encrypted);
        assert!(!info.opens_without_password);
        assert!(!info.allows(permissions::MODIFY));
    }

    #[test]
    fn protection_changes_preserve_forms_and_attachments() {
        let base = Document::from_bytes(blank_document()).unwrap();
        let with_field = crate::advanced::create_text_field(
            &base,
            0,
            "Email",
            [72.0, 200.0, 240.0, 224.0],
            "qa@tervixa.in",
        )
        .unwrap();
        let with_att = crate::advanced::add_attachment(
            &Document::from_bytes(with_field).unwrap(),
            "note.txt",
            b"preserve me",
            "Test attachment",
        )
        .unwrap();
        let src = Document::from_bytes(with_att).unwrap();
        assert_eq!(crate::forms::read_fields(&src).unwrap().len(), 1);
        assert_eq!(crate::advanced::list_attachments(&src).len(), 1);

        let enc = protect(&src, "pw", "owner", Permissions::default(), Strength::Aes128).unwrap();
        let enc_doc = Document::from_bytes_with_password(enc, b"pw").unwrap();
        assert_eq!(crate::forms::read_fields(&enc_doc).unwrap().len(), 1);
        assert_eq!(crate::advanced::list_attachments(&enc_doc).len(), 1);

        let plain = remove_protection(&enc_doc).unwrap();
        let plain_doc = Document::from_bytes(plain).unwrap();
        assert!(plain_doc.security().is_none());
        assert_eq!(crate::forms::read_fields(&plain_doc).unwrap().len(), 1);
        assert_eq!(crate::advanced::list_attachments(&plain_doc).len(), 1);
    }
}
