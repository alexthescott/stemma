//! JSON API: projects, history, trees, file/zip downloads, forks.

use crate::model::Hash;

mod content;
mod lines;
mod members;
mod merge;
mod projects;
pub use content::*;
pub use lines::*;
pub use members::*;
pub use merge::*;
pub use projects::*;

const DEFAULT_REF: &str = "main";

fn hex(h: &Hash) -> String {
    h.to_hex()
}
