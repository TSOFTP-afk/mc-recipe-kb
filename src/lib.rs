#![forbid(unsafe_code)]

//! Verified storage and retrieval for Minecraft Java recipe data.
//!
//! Open a [RecipeStore], import an [ImportRequest], and retrieve structured recipes
//! with evidence. Other consumers can use the same request and response types as
//! the command-line interface.

mod archive;
mod diagram;
mod diagram_png;
mod import;
mod locales;
mod model;
mod query;
mod semantic;
mod store;
mod tools;
mod version_store;

pub use diagram::*;
pub use diagram_png::{diagram_png_base64, render_diagram_png, render_process_diagram_png};
pub use locales::{LocaleImportReport, LocaleImportRequest, LocaleVersionReport};
pub use model::*;
pub use semantic::SemanticRuntime;
pub use store::RecipeStore;
pub use tools::{ToolError, ToolService, split_version_prefix, tool_definitions};
