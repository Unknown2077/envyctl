//! Fast, memory-safe GPU mode switcher for NVIDIA Optimus Linux laptops.
//!
//! `envyctl` is primarily distributed as a CLI binary for switching between
//! `integrated`, `hybrid`, and `nvidia` graphics modes. The modules below are
//! exposed to support integration tests and are not a stability-guaranteed
//! library API.

pub mod cache;
pub mod cli;
pub mod error;
pub mod fs_ops;
pub mod paths;
pub mod pci;
pub mod switcher;
pub mod system;
pub mod templates;
