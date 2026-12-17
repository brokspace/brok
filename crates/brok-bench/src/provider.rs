//! A stub model provider for deterministic quality and token scenarios
//! (brokspace/brok#71, token-efficiency suite).
//!
//! It answers nothing and calls no network: it turns a prompt into the
//! usage a provider would report, estimated from its length. Scenarios
//! record only the counts, and mark them `estimated`, so an estimate is never
//! mistaken for a provider-reported number. Real models stay opt-in
//! (`llm-answer`, `--llm`).

/// Who would consume the tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The coding agent the user talks to.
    Primary,
    /// A helper model doing bulk work for it.
    #[cfg_attr(not(test), allow(dead_code))]
    Worker,
}

/// Token usage of one call: counts only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    /// Who consumed it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub role: Role,
    /// Prompt tokens.
    pub input_tokens: u64,
    /// Answer tokens.
    #[cfg_attr(not(test), allow(dead_code))]
    pub output_tokens: u64,
    /// Estimated here, not reported by a provider.
    #[cfg_attr(not(test), allow(dead_code))]
    pub estimated: bool,
}

/// Estimated tokens of `text`: one per 4 characters, rounded up (the
/// estimate `brok pack` budgets with).
pub fn estimate_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(4)
}

/// A provider that answers with a fixed number of tokens.
#[derive(Debug, Clone, Copy, Default)]
pub struct StubProvider {
    /// Tokens of every answer.
    pub output_tokens: u64,
}

impl StubProvider {
    /// The usage of sending `prompt` as `role`. The prompt is not kept.
    pub fn complete(&self, role: Role, prompt: &str) -> Usage {
        Usage { role, input_tokens: estimate_tokens(prompt), output_tokens: self.output_tokens, estimated: true }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_is_deterministic_and_marks_its_estimates() {
        let stub = StubProvider { output_tokens: 7 };
        let usage = stub.complete(Role::Worker, "abcdefghi");
        assert_eq!(usage, Usage { role: Role::Worker, input_tokens: 3, output_tokens: 7, estimated: true });
        assert_eq!(stub.complete(Role::Primary, "").input_tokens, 0);
    }
}
