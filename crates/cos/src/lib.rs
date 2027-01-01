//! # acroforge-cos
//!
//! The AcroForge PDF object layer. It reads and writes PDF files from first
//! principles: tokenizer, object model, cross-reference engine (tables,
//! streams, hybrid files), object streams, stream filters and the incremental
//! save model.
//!
//! ```no_run
//! use acroforge_cos::Document;
//! let bytes = std::fs::read("document.pdf").unwrap();
//! let doc = Document::from_bytes(bytes).unwrap();
//! println!("PDF {} with {} objects", doc.version, doc.object_count());
//! ```

pub mod build;
pub mod error;
pub mod filter;
pub mod lexer;
pub mod object;
pub mod parser;
pub mod repair;
pub mod security;
pub mod text;
pub mod writer;

pub use build::{import_object, reachable, PdfBuilder};
pub use error::{Error, Result};
pub use lexer::{is_delimiter, is_regular, is_whitespace, Lexer, Token};
pub use object::{format_number, Dict, Name, Object, Ref, Stream};
pub use parser::{
    decode_stream, dict_name, stream_decode_parms, stream_filters, Document, XrefEntry,
};
pub use repair::{repair_pdf, repair_pdf_with_options, RepairOptions, RepairReport};
pub use security::{permissions, EncryptionInfo, Method, SecurityHandler};
pub use text::{decode_text_string, encode_text_string, PdfDate};
pub use writer::{find_startxref, write_object, IncrementalWriter};
