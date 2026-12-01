//! What this build can actually import.
//!
//! The import surface is the extractor that is linked into this binary, not the
//! format list on a website. [`SUPPORTED_EXTENSIONS`] is
//! `xberg::list_supported_formats()` for the pinned Xberg revision and the
//! features `insight-core` enables (`pdf`, `office`, `excel`, `ocr`,
//! `bundle-tessdata-eng`), which Xberg filters against the extractors it
//! actually registered at runtime. Entries without a registered extractor,
//! formats behind a feature this build does not enable, and formats Xberg only
//! detects dynamically (source code) are not in it.
//!
//! The list was produced by running `xberg::list_supported_formats()` against
//! the pinned revision with exactly those features, so it is the surface this
//! build routes, not every format the crate knows about. It is a constant
//! because the app has no dependency edge on Xberg itself: the extractor is
//! reached only through `insight-core`.
//!
//! A file whose extension is absent here can still be stored: acceptance
//! depends on the bytes, and an unsupported input is reported per file as a
//! `Failed` extraction, never as a truncated success.

/// File extensions (without the dot) Xberg extracts in this build.
///
/// Sorted, as Xberg returns them. 94 entries; representative members are
/// `pdf`, `docx`, `pptx`, `xlsx`, `txt`, `md`, `csv` and the image formats
/// behind OCR.
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "adoc",
    "asciidoc",
    "avcs",
    "avif",
    "bib",
    "bmp",
    "commonmark",
    "csv",
    "dbf",
    "dj",
    "djot",
    "doc",
    "docm",
    "doctags",
    "docx",
    "dot",
    "dotm",
    "dotx",
    "enw",
    "epub",
    "fb2",
    "geojson",
    "gif",
    "heic",
    "heics",
    "heif",
    "heifs",
    "hif",
    "htm",
    "html",
    "ipynb",
    "j2c",
    "j2k",
    "jb2",
    "jbig2",
    "jp2",
    "jpc",
    "jpeg",
    "jpg",
    "jpg2",
    "json",
    "jsonl",
    "latex",
    "markdown",
    "md",
    "nbib",
    "ndjson",
    "odp",
    "ods",
    "odt",
    "opml",
    "org",
    "pbm",
    "pdf",
    "pgm",
    "png",
    "pnm",
    "pot",
    "potm",
    "potx",
    "ppm",
    "pps",
    "ppsx",
    "ppt",
    "pptm",
    "pptx",
    "qmd",
    "ris",
    "rmd",
    "rst",
    "rtf",
    "tex",
    "tif",
    "tiff",
    "toml",
    "tsv",
    "txt",
    "typ",
    "typst",
    "vtt",
    "webp",
    "xht",
    "xhtml",
    "xla",
    "xlam",
    "xls",
    "xlsb",
    "xlsm",
    "xlsx",
    "xlt",
    "xltm",
    "xltx",
    "yaml",
    "yml",
];
