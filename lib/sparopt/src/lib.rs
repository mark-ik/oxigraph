#![cfg_attr(doc, doc = include_str!("../README.md"))]
#![doc(test(attr(deny(warnings))))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(html_favicon_url = "https://raw.githubusercontent.com/oxigraph/oxigraph/main/logo.svg")]
#![doc(html_logo_url = "https://raw.githubusercontent.com/oxigraph/oxigraph/main/logo.svg")]

pub use crate::estimate::{QuadsEstimate, Statistics, TermsEstimate};
pub use crate::known_values::{KnownValue, split_known_values};
pub use crate::optimizer::Optimizer;

pub mod algebra;
mod estimate;
mod join_planner;
mod known_values;
mod optimizer;
mod type_inference;
