//! # acroforge-render
//!
//! Turns a PDF page into pixels, and into text.
//!
//! The pipeline is: [`page::pages`] walks the page tree and resolves inherited
//! attributes; [`content::render_page`] runs the content stream through an
//! interpreter that drives a [`canvas::Canvas`] (backed by `tiny-skia`);
//! [`content::extract_page_text`] runs the same interpreter without painting,
//! collecting positioned text instead.
//!
//! ```no_run
//! use acroforge_cos::Document;
//! use acroforge_render::{pages, RenderOptions, render_page};
//!
//! let doc = Document::open("document.pdf").unwrap();
//! let pages = pages(&doc).unwrap();
//! let pixmap = render_page(&doc, &pages[0], &RenderOptions::default()).unwrap();
//! pixmap.save_png("page1.png").unwrap();
//! ```

pub mod annot;
pub mod canvas;
pub mod content;
pub mod error;
pub mod font;
pub mod fontres;
pub mod geom;
pub mod image;
pub mod matrix;
pub mod page;

pub use annot::draw_annotations;
pub use content::{extract_page_text, render_page, RenderOptions, TextItem};
pub use error::{Error, Result};
pub use font::FontFamily;
pub use geom::{Color, ColorSpace, Path, PathSeg};
pub use matrix::Matrix;
pub use page::{pages, PageInfo};
