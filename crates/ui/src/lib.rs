#[cfg(test)]
extern crate self as ui;
pub mod action;
pub mod rows;
pub mod search;
mod spectrum;
mod views;
pub use views::*;

// The page tests drive the same request runner as the binary.
#[cfg(test)]
#[path = "../../app/src/search.rs"]
mod runner;
