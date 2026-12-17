//! Events this shard publishes: one type per topic in `publishes_to`.
//! [`Payload`] binds each to its topic, so `emit` and `decode` stay typed.

use brok_sdk::Payload;
use serde::{Deserialize, Serialize};

/// Published on `todo:found`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoFound {
    /// The topic of the event it answers.
    pub source: String,
}

impl Payload for TodoFound {
    const TOPIC: &'static str = "todo:found";
}
