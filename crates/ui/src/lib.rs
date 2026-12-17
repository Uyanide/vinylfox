#[cfg(test)]
extern crate self as ui;
pub mod action;
pub mod rows;
pub mod search;
mod spectrum;
mod views;
pub use views::*;
#[cfg(test)]
#[path = "../../app/src/search.rs"]
mod runner;
