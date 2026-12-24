//! Cargo entry point of the acceptance suite in `/tests`. See docs/acceptance.md.
#![cfg(feature = "insecure-loopback")]

#[path = "../../../tests/multiplayer.rs"]
mod suite;
