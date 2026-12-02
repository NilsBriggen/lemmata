//! Everything Lemmata needs from the TeX distribution: finding it, telling
//! the user how to install it, and running builds.

pub mod build;
pub mod detect;
mod format;
pub mod os;
pub mod tectonic;

pub use build::{
    BuildOptions, Outcome, PdfFreshness, Profile, Status, build, build_with, build_with_early,
    clean, is_valid_pdf, last_good_pdf, last_good_pdf_path, last_good_synctex,
    last_good_synctex_path, up_to_date, up_to_date_with_tree, usable_pdf, usable_synctex,
};
pub use detect::{Detection, Distribution, detect};
pub use format::{stop_background, stop_background_async, wait_background};
