//! Flows: several agents and commands, in an order a file gives.
//!
//! The order, the limits and what counts as done are decided here and never
//! by a model. Nothing in this module knows of the window.

pub mod acts;
pub mod api;
pub mod builtin;
pub mod cli;
pub mod deed;
pub mod def;
pub mod guide;
pub mod redact;
pub mod remove;
pub mod rules;
pub mod runner;
pub mod sandbox;
pub mod state;
pub mod store;

#[cfg(test)]
mod tests;
