//! What was limited while a step ran, in the words of brokspace/brok#97. A
//! limit is called `enforced` only where a test shows it holding.

use serde::Serialize;

/// Whether one kind of access is limited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Limited, by the kernel or the WebAssembly runtime.
    Enforced,
    /// brok does not limit it.
    NotEnforced,
    /// A limit was asked for, and this platform, kernel or build cannot.
    Unsupported,
}

/// What does the limiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mechanism {
    /// Linux Landlock, for native programs.
    Landlock,
    /// The WebAssembly runtime, for `.wasm` modules.
    Wasi,
}

/// The limits of one step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Confinement {
    /// `None` when nothing could be applied.
    pub mechanism: Option<Mechanism>,
    /// Writing files.
    pub write: Access,
    /// Reading files.
    pub read: Access,
    /// Reaching the network.
    pub network: Access,
}
